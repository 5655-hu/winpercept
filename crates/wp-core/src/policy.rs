//! 4-tier deterministic risk policy (`Read`, `MutateSafe`, `DestructiveExternal`, `BlockedAuthSecurity`).

use crate::config::{RiskBlockedConfig, RuntimeConfig, SafetyConfig};
use crate::error::{ErrorCode, WpError};
use crate::evidence::Evidence;
use crate::identity::{is_destructive_with_keywords, BoundRef};
use crate::protocol::ActionKind;
use serde::{Deserialize, Serialize};

/// 4-tier operational risk classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    /// Tier 0: read-only observation/query/status.
    Read,
    /// Tier 1: non-destructive UI state mutation.
    MutateSafe,
    /// Tier 2: destructive or externally irreversible UI action.
    DestructiveExternal,
    /// Tier 3: UAC / security / registry / credential UI.
    BlockedAuthSecurity,
}

/// Active policy enforcement profile loaded from `config/policy.standard.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyProfile {
    Readonly,
    #[default]
    Standard,
    VmSandbox,
}

impl PolicyProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Readonly => "readonly",
            Self::Standard => "standard",
            Self::VmSandbox => "vm_sandbox",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "readonly" | "read_only" => Some(Self::Readonly),
            "standard" => Some(Self::Standard),
            "vm_sandbox" | "vmsandbox" | "sandbox" => Some(Self::VmSandbox),
            _ => None,
        }
    }
}

/// Outcome of evaluating an operation against `PolicyEngine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    RequireConsent {
        reason: String,
        expected_scope: String,
    },
    Deny(WpError),
}

impl PolicyDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }

    pub fn into_result(self) -> Result<(), WpError> {
        match self {
            Self::Allow => Ok(()),
            Self::RequireConsent {
                reason,
                expected_scope,
            } => Err(WpError::new(ErrorCode::ConsentRequired, reason)
                .with_details(format!("expected_consent_token={expected_scope}"))),
            Self::Deny(err) => Err(err),
        }
    }
}

fn exe_basename(process_name: &str) -> &str {
    let trimmed = process_name.trim();
    trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
}

/// Deterministic 4-tier policy evaluator.
#[derive(Debug, Clone)]
pub struct PolicyEngine {
    profile: PolicyProfile,
    safety: SafetyConfig,
    destructive_keywords: Vec<String>,
    pii_deny_apps: Vec<String>,
    risk_blocked: RiskBlockedConfig,
}

impl PolicyEngine {
    pub fn from_config(cfg: &RuntimeConfig) -> Self {
        Self {
            profile: cfg.profile,
            safety: cfg.safety.clone(),
            destructive_keywords: cfg.destructive_keywords.clone(),
            pii_deny_apps: cfg.pii_deny_apps.clone(),
            risk_blocked: cfg.risk_blocked.clone(),
        }
    }

    pub fn profile(&self) -> PolicyProfile {
        self.profile
    }

    pub fn safety(&self) -> &SafetyConfig {
        &self.safety
    }

    /// Returns true if the target process matches `[pii_deny_apps]` (blocked across ALL profiles).
    pub fn is_privacy_blocked(&self, process_name: &str, title: &str) -> bool {
        let base = exe_basename(process_name);
        if !base.is_empty()
            && self
                .pii_deny_apps
                .iter()
                .any(|deny| deny.eq_ignore_ascii_case(base))
        {
            return true;
        }
        // Defense-in-depth if process_name lookup returned empty: match exact app stem prefix/word.
        if base.is_empty() && !title.trim().is_empty() {
            let lower_title = title.to_lowercase();
            return self.pii_deny_apps.iter().any(|deny| {
                let stem = deny
                    .strip_suffix(".exe")
                    .or_else(|| deny.strip_suffix(".EXE"))
                    .unwrap_or(deny)
                    .to_lowercase();
                !stem.is_empty()
                    && (lower_title == stem
                        || lower_title.starts_with(&format!("{stem} "))
                        || lower_title.starts_with(&format!("{stem} -"))
                        || lower_title.ends_with(&format!("- {stem}")))
            });
        }
        false
    }

    /// Returns true if target process or window title matches Tier 3 `[risk_blocked]`.
    pub fn is_risk_blocked(&self, process_name: &str, title: &str) -> bool {
        let base = exe_basename(process_name);
        if !base.is_empty()
            && self
                .risk_blocked
                .process_names
                .iter()
                .any(|blk| blk.eq_ignore_ascii_case(base))
        {
            return true;
        }
        let lower_title = title.to_lowercase();
        self.risk_blocked.title_keywords.iter().any(|kw| {
            let k = kw.trim().to_lowercase();
            !k.is_empty() && lower_title.contains(&k)
        })
    }

    pub fn is_destructive(&self, name: &Evidence<String>, automation_id: &Evidence<String>) -> bool {
        is_destructive_with_keywords(name, automation_id, &self.destructive_keywords)
    }

    pub fn classify_action(
        &self,
        process_name: &str,
        title: &str,
        is_destructive: bool,
    ) -> RiskTier {
        if self.is_risk_blocked(process_name, title) {
            RiskTier::BlockedAuthSecurity
        } else if is_destructive {
            RiskTier::DestructiveExternal
        } else {
            RiskTier::MutateSafe
        }
    }

    pub fn action_tag(action: &ActionKind) -> &'static str {
        match action {
            ActionKind::Click => "click",
            ActionKind::DoubleClick => "double_click",
            ActionKind::Focus => "focus",
            ActionKind::Toggle => "toggle",
            ActionKind::SetValue { .. } => "set_value",
        }
    }

    pub fn expected_consent_scope(snapshot_id: &str, ref_id: &str, action: &ActionKind) -> String {
        format!("{snapshot_id}:{ref_id}:{}", Self::action_tag(action))
    }

    /// Evaluate Tier 0 read operations (`observe`, `query`, `wait_for`).
    pub fn evaluate_read(&self, process_name: &str, title: &str) -> PolicyDecision {
        if self.is_privacy_blocked(process_name, title) {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PrivacyAppBlocked,
                format!(
                    "access to privacy-protected application '{}' is blocked by [pii_deny_apps]",
                    if process_name.is_empty() { title } else { process_name }
                ),
            ));
        }

        if self.is_risk_blocked(process_name, title) && self.profile != PolicyProfile::VmSandbox {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "Tier 3 security/admin window '{}' is blocked under '{}' profile",
                    if process_name.is_empty() { title } else { process_name },
                    self.profile.as_str()
                ),
            ));
        }

        PolicyDecision::Allow
    }

    /// Evaluate visual capture (`inspect_visual`): enforces `[pii_deny_apps]` and Tier 3 blocks.
    pub fn evaluate_visual(&self, process_name: &str, title: &str) -> PolicyDecision {
        self.evaluate_read(process_name, title)
    }

    /// Evaluate mutating `act` / `batch` step against 4-tier policy and consent scope.
    pub fn evaluate_act(
        &self,
        process_name: &str,
        title: &str,
        snapshot_id: &str,
        bound: &BoundRef,
        action: &ActionKind,
        consent_token: Option<&str>,
    ) -> PolicyDecision {
        if self.is_privacy_blocked(process_name, title) {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PrivacyAppBlocked,
                format!(
                    "access to privacy-protected application '{}' is blocked by [pii_deny_apps]",
                    if process_name.is_empty() { title } else { process_name }
                ),
            ));
        }

        let target_destructive = bound.is_destructive
            || self.is_destructive(&bound.fingerprint.name, &bound.fingerprint.automation_id);
        let tier = self.classify_action(process_name, title, target_destructive);

        if tier == RiskTier::BlockedAuthSecurity && self.profile != PolicyProfile::VmSandbox {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "Tier 3 security/registry/auth target '{}' is denied under '{}' profile",
                    if process_name.is_empty() { title } else { process_name },
                    self.profile.as_str()
                ),
            ));
        }

        match self.profile {
            PolicyProfile::Readonly => PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "action '{}' on '{}' is denied under 'readonly' policy profile",
                    Self::action_tag(action),
                    bound.ref_id
                ),
            )),
            PolicyProfile::VmSandbox => PolicyDecision::Allow,
            PolicyProfile::Standard => {
                if tier == RiskTier::DestructiveExternal && self.safety.require_consent_on_destructive
                {
                    let expected_scope =
                        Self::expected_consent_scope(snapshot_id, &bound.ref_id, action);
                    if consent_token == Some(expected_scope.as_str()) {
                        PolicyDecision::Allow
                    } else {
                        PolicyDecision::RequireConsent {
                            reason: format!(
                                "destructive action '{}' on ref '{}' ('{}') requires explicit consent token",
                                Self::action_tag(action),
                                bound.ref_id,
                                bound.fingerprint.name.as_str()
                            ),
                            expected_scope,
                        }
                    }
                } else {
                    PolicyDecision::Allow
                }
            }
        }
    }
}
