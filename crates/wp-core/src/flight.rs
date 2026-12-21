//! Opt-in post-redaction `flight_recorder` (`F1–F6` replay zip bundles).
//!
//! Disabled by default (`enabled = false`). Every recorded event, JSON payload,
//! `RawNode`/`compact_text` pair, and whitelisted environment metadata struct is
//! scrubbed through `wp_core::redact` before buffering or zip export.

use crate::error::{ActionStatus, ErrorCode, WpError};
use crate::protocol::{FlightRecordReceipt, RawNode};
use crate::redact::{redact_raw_node, scrub_secrets, strip_invisible_chars, REDACTED_SECRET};
use crate::zip_store::build_stored_zip;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

pub const REDACTED_IMAGE_OMITTED: &str = "[REDACTED:IMAGE_OMITTED]";

/// `F1–F6` failure taxonomy for replayable flight bundles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureTaxonomy {
    F1ChannelBlind,
    F2IdentityDrift,
    F3BudgetDroppedTarget,
    F4ActionNoop,
    F5WitnessMiss,
    F6AgentReasoning,
}

impl FailureTaxonomy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::F1ChannelBlind => "f1_channel_blind",
            Self::F2IdentityDrift => "f2_identity_drift",
            Self::F3BudgetDroppedTarget => "f3_budget_dropped_target",
            Self::F4ActionNoop => "f4_action_noop",
            Self::F5WitnessMiss => "f5_witness_miss",
            Self::F6AgentReasoning => "f6_agent_reasoning",
        }
    }
}

/// Deterministic `F1–F6` classifier from structured error, action status, OCR escalation, and truncation.
pub fn classify_outcome(
    error_code: Option<ErrorCode>,
    status: Option<ActionStatus>,
    escalate_ocr: bool,
    truncated: usize,
) -> Option<FailureTaxonomy> {
    if let Some(code) = error_code {
        return Some(match code {
            ErrorCode::ActionUnsupported
            | ErrorCode::UipiAccessDenied
            | ErrorCode::ExcelEditMode
            | ErrorCode::ExcelUnavailable
            | ErrorCode::CdpUnavailable
            | ErrorCode::VisualCircuitOpen
            | ErrorCode::WorkerTimeout
            | ErrorCode::WorkerCrashed
            | ErrorCode::WorkerRestartExhausted
            | ErrorCode::InternalError => FailureTaxonomy::F1ChannelBlind,
            ErrorCode::WindowNotFound
            | ErrorCode::RefNotFound
            | ErrorCode::RefTombstoned
            | ErrorCode::TargetAmbiguous
            | ErrorCode::DestructiveRebindForbidden
            | ErrorCode::TargetMutated
            | ErrorCode::TargetUnstable
            | ErrorCode::CaptureStale => FailureTaxonomy::F2IdentityDrift,
            ErrorCode::TargetOccluded
            | ErrorCode::ControlDisabled
            | ErrorCode::ControlReadOnly
            | ErrorCode::ZeroBounds => FailureTaxonomy::F4ActionNoop,
            ErrorCode::InvalidRequest
            | ErrorCode::IdempotencyKeyConflict
            | ErrorCode::PolicyDenied
            | ErrorCode::ConsentRequired
            | ErrorCode::PrivacyAppBlocked
            | ErrorCode::UserTakeoverActive => FailureTaxonomy::F6AgentReasoning,
        });
    }
    match status {
        Some(ActionStatus::Unknown) => return Some(FailureTaxonomy::F5WitnessMiss),
        Some(ActionStatus::Refused) => return Some(FailureTaxonomy::F4ActionNoop),
        Some(ActionStatus::NeedsHuman) => return Some(FailureTaxonomy::F6AgentReasoning),
        _ => {}
    }
    if escalate_ocr {
        return Some(FailureTaxonomy::F1ChannelBlind);
    }
    if truncated > 0 {
        return Some(FailureTaxonomy::F3BudgetDroppedTarget);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlightConfig {
    pub enabled: bool,
    pub max_events: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<String>,
}

impl Default for FlightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_events: 256,
            output_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlightEvent {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taxonomy: Option<FailureTaxonomy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ErrorCode>,
    pub summary: String,
    pub payload_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreePairRecord {
    pub timestamp_ms: u64,
    pub hwnd: u64,
    pub snapshot_id: String,
    pub raw_tree: RawNode,
    pub compact_text: String,
}

/// Strictly whitelisted environment metadata exported as `env.json` (never `std::env::vars()`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlightEnvMeta {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub policy_profile: String,
    pub daemon_pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_pid: Option<u32>,
    pub dpi_awareness: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FlightManifest {
    version: String,
    event_count: usize,
    taxonomy_counts: BTreeMap<String, usize>,
    redacted: bool,
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("secret")
        || lower.contains("api_key")
        || lower.contains("token")
}

/// Recursively sanitize JSON values in place:
/// - Masks `image_b64` -> `[REDACTED:IMAGE_OMITTED]`
/// - Masks secret-named keys (`password`/`passwd`/`secret`/`api_key`/`token`) -> `[REDACTED:SECRET]`
/// - Runs `scrub_secrets(&strip_invisible_chars(...))` on every string value.
pub fn sanitize_json_value(val: &mut Value) {
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k.eq_ignore_ascii_case("image_b64") {
                    if !v.is_null() {
                        *v = Value::String(REDACTED_IMAGE_OMITTED.to_string());
                    }
                } else if is_secret_key(k) {
                    if !v.is_null() {
                        *v = Value::String(REDACTED_SECRET.to_string());
                    }
                } else {
                    sanitize_json_value(v);
                }
            }
        }
        Value::Array(arr) => arr.iter_mut().for_each(sanitize_json_value),
        Value::String(s) => *s = scrub_secrets(&strip_invisible_chars(s)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn sanitize_filename_tag(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('_');
    if trimmed.is_empty() {
        "event".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Bounded in-memory ring buffer + post-redaction PKZIP exporter (`enabled = false` by default).
#[derive(Debug, Clone)]
pub struct FlightRecorder {
    enabled: bool,
    max_events: usize,
    output_dir: Option<PathBuf>,
    next_seq: u64,
    events: VecDeque<FlightEvent>,
    last_tree_pair: Option<TreePairRecord>,
}

impl Default for FlightRecorder {
    fn default() -> Self {
        Self::new(FlightConfig::default())
    }
}

impl FlightRecorder {
    pub fn new(config: FlightConfig) -> Self {
        let output_dir = config
            .output_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self {
            enabled: config.enabled,
            max_events: config.max_events.clamp(1, 4096),
            output_dir,
            next_seq: 1,
            events: VecDeque::new(),
            last_tree_pair: None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    pub fn auto_export_dir(&self) -> Option<&Path> {
        self.output_dir.as_deref()
    }
    pub fn events_count(&self) -> usize {
        self.events.len()
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.last_tree_pair = None;
    }

    pub fn taxonomy_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for ev in &self.events {
            if let Some(tax) = ev.taxonomy {
                *counts.entry(tax.as_str().to_string()).or_insert(0) += 1;
            }
        }
        counts
    }

    pub fn status_receipt(&self) -> FlightRecordReceipt {
        FlightRecordReceipt {
            enabled: self.enabled,
            events_count: self.events.len(),
            taxonomy_counts: self.taxonomy_counts(),
            exported_path: None,
            bytes_written: 0,
        }
    }

    pub fn build_auto_export_path(
        &self,
        ts_ms: u64,
        seq: u64,
        code_or_op: &str,
    ) -> Option<PathBuf> {
        let dir = self.output_dir.as_ref()?;
        Some(dir.join(format!(
            "{ts_ms}_{seq:06}_{}.zip",
            sanitize_filename_tag(code_or_op)
        )))
    }

    /// Record a `(raw_tree, compact_text)` pair after 3-layer redaction (no-op when disabled).
    pub fn record_tree_pair(
        &mut self,
        timestamp_ms: u64,
        hwnd: u64,
        snapshot_id: impl Into<String>,
        mut raw_tree: RawNode,
        compact_text: &str,
    ) {
        if !self.enabled {
            return;
        }
        redact_raw_node(&mut raw_tree);
        self.last_tree_pair = Some(TreePairRecord {
            timestamp_ms,
            hwnd,
            snapshot_id: scrub_secrets(&strip_invisible_chars(&snapshot_id.into())),
            raw_tree,
            compact_text: scrub_secrets(&strip_invisible_chars(compact_text)),
        });
    }

    /// Record an event after recursive JSON sanitization and secret scrubbing (no-op when disabled).
    pub fn record_event(
        &mut self,
        timestamp_ms: u64,
        op: &str,
        taxonomy: Option<FailureTaxonomy>,
        error_code: Option<ErrorCode>,
        summary: &str,
        mut payload: Value,
    ) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        sanitize_json_value(&mut payload);
        let raw_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if self.events.len() >= self.max_events {
            self.events.pop_front();
        }
        self.events.push_back(FlightEvent {
            seq,
            timestamp_ms,
            op: scrub_secrets(&strip_invisible_chars(op)),
            taxonomy,
            error_code,
            summary: scrub_secrets(&strip_invisible_chars(summary)),
            payload_json: scrub_secrets(&strip_invisible_chars(&raw_json)),
        });
        Some(seq)
    }

    /// Export redacted `manifest.json`, `env.json`, `trace.jsonl`, and `tree_pair.json` to a zip file.
    pub fn export_zip(
        &self,
        dest_path: &Path,
        env_meta: &FlightEnvMeta,
    ) -> Result<FlightRecordReceipt, WpError> {
        let taxonomy_counts = self.taxonomy_counts();
        let manifest = FlightManifest {
            version: "1.0.0".to_string(),
            event_count: self.events.len(),
            taxonomy_counts: taxonomy_counts.clone(),
            redacted: true,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("serialize manifest.json failed: {e}"),
            )
        })?;

        let safe_env = FlightEnvMeta {
            version: scrub_secrets(&strip_invisible_chars(&env_meta.version)),
            os: scrub_secrets(&strip_invisible_chars(&env_meta.os)),
            arch: scrub_secrets(&strip_invisible_chars(&env_meta.arch)),
            policy_profile: scrub_secrets(&strip_invisible_chars(&env_meta.policy_profile)),
            daemon_pid: env_meta.daemon_pid,
            worker_pid: env_meta.worker_pid,
            dpi_awareness: scrub_secrets(&strip_invisible_chars(&env_meta.dpi_awareness)),
        };
        let env_bytes = serde_json::to_vec_pretty(&safe_env).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("serialize env.json failed: {e}"),
            )
        })?;

        let mut trace_jsonl = String::new();
        for ev in &self.events {
            let line = serde_json::to_string(ev).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("serialize trace.jsonl event failed: {e}"),
                )
            })?;
            trace_jsonl.push_str(&line);
            trace_jsonl.push('\n');
        }
        let tree_pair_bytes = serde_json::to_vec_pretty(&self.last_tree_pair).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("serialize tree_pair.json failed: {e}"),
            )
        })?;

        let zip_bytes = build_stored_zip(&[
            ("manifest.json", &manifest_bytes),
            ("env.json", &env_bytes),
            ("trace.jsonl", trace_jsonl.as_bytes()),
            ("tree_pair.json", &tree_pair_bytes),
        ])?;

        if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("create flight export dir failed: {e}"),
                )
            })?;
        }
        std::fs::write(dest_path, &zip_bytes).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("write flight zip '{}' failed: {e}", dest_path.display()),
            )
        })?;

        Ok(FlightRecordReceipt {
            enabled: self.enabled,
            events_count: self.events.len(),
            taxonomy_counts,
            exported_path: Some(dest_path.to_string_lossy().to_string()),
            bytes_written: zip_bytes.len(),
        })
    }
}
