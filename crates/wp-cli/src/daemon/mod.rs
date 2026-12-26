//! Persistent `wp-daemon` engine: 4-tier policy enforcement, 3-layer PII redaction,
//! semantic `diff`, `EffectWitness` dispatch, `batch`/`wait_for`, and takeover control.

mod batch_wait;
pub mod bridge;
pub mod consent_ui;
pub mod hud;
pub mod ipc;
pub mod takeover_win32;
#[cfg(test)]
mod tests;

pub use ipc::{
    call_or_spawn_daemon, default_journal_path, default_pipe_name, probe_daemon_status,
    run_daemon_server_with_options, DaemonRunOptions,
};

pub(crate) fn scrub_wp_error(mut err: wp_core::error::WpError) -> wp_core::error::WpError {
    err.message = wp_core::redact::scrub_secrets(&err.message);
    if err.code != wp_core::error::ErrorCode::ConsentRequired {
        if let Some(ref mut d) = err.details {
            *d = wp_core::redact::scrub_secrets(d);
        }
    }
    err
}

use crate::daemon::takeover_win32::TakeoverController;
use crate::worker::{InProcessMtaWorker, ProcessWorker, WorkerClient, WorkerWakeHandle};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use wp_core::config::RuntimeConfig;
use wp_core::diff::compute_and_commit_diff;
use wp_core::error::{ActionStatus, ErrorCode, WpError};
use wp_core::evidence::Evidence;
use wp_core::flight::{classify_outcome, sanitize_json_value, FlightEnvMeta, FlightRecorder};
use wp_core::identity::RefRegistry;
use wp_core::journal::{IdempotencyJournal, JournalCheck};
use wp_core::pack::{
    compute_uia_quality_score, count_raw_nodes, filter_nodes, fold_and_assign_refs, fold_raw_nodes,
    format_compact_line, pack_compact, sanitize_label, summarize_snapshot_roles, truncate_utf8,
};
use wp_core::policy::{PolicyEngine, PolicyProfile};
use wp_core::protocol::{
    ActRequest, ActionReceipt, CdpOp, ChannelOpRequest, ChannelRequest, DaemonRequest,
    DaemonResponse, ExcelOp, FlatNode, FlightRecordAction, InspectVisualReceipt,
    InspectVisualRequest, ObserveMode, ObserveReceipt, QueryReceipt, Rect, SessionAction,
    SessionStatus, SysOp, VisualActRequest, VisualActionRequest, VisualCaptureRequest,
    WindowActionKind, WindowActionRequest, WindowSummary, WindowTarget, WorkerRequest,
    WorkerResponse,
};
use wp_core::redact::{redact_raw_node, redact_window_summary, scrub_secrets};
use wp_core::takeover::ModifierTracker;
use wp_core::visual::{
    collect_password_rects, VisualCaptureStore, VisualCircuitBreaker, VisualStage,
};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct StatusSnapshot {
    pub active_epoch: u64,
    pub active_snapshot_id: Option<String>,
    pub live_refs: usize,
    pub tombstoned_refs: usize,
    pub journal_entries: usize,
    pub watched_hwnds: usize,
    pub policy_profile: String,
    pub worker_pid: Option<u32>,
    pub worker_restarts: u64,
    pub worker_exhausted: bool,
    pub flight_recorder_enabled: bool,
    pub flight_events_count: usize,
    pub hud_enabled: bool,
    pub journal_path: Option<String>,
    pub consent_mode: String,
    pub active_session_rules: usize,
}

pub(crate) struct PendingNativeConsent {
    pub prompt: consent_ui::ConsentPromptRequest,
    pub expected_scope: String,
    pub allow_session_rule: Option<String>,
    pub takeover: Arc<TakeoverController>,
}

enum NativeConsentOutcome {
    Approved(String),
    Denied { scope: String, error: WpError },
}

/// Core stateful engine owned by `wp-daemon` (also usable directly for in-process testing).
pub struct DaemonEngine {
    worker: Box<dyn WorkerClient>,
    registry: RefRegistry,
    journal: IdempotencyJournal,
    journal_path: Option<String>,
    config: RuntimeConfig,
    policy: PolicyEngine,
    takeover: Arc<TakeoverController>,
    manual_paused: Arc<AtomicBool>,
    shutdown_requested: Arc<AtomicBool>,
    invalidate_pending: Arc<AtomicBool>,
    window_meta: HashMap<u64, (String, String)>,
    last_window_summary: HashMap<u64, WindowSummary>,
    watched_hwnds: Vec<u64>,
    visual_store: VisualCaptureStore,
    capture_win_rects: HashMap<String, Rect>,
    visual_breaker: VisualCircuitBreaker,
    flight: FlightRecorder,
    hud_enabled: bool,
    hud_notifier: Option<hud::HudNotifier>,
    consent_broker: wp_core::consent::ConsentBroker,
    defer_native_consent: bool,
    pending_native_consent: Option<PendingNativeConsent>,
    native_consent_outcome: Option<NativeConsentOutcome>,
    #[cfg(test)]
    cdp_context_override: Option<wp_core::protocol::CdpPageGuard>,
}

impl DaemonEngine {
    #[allow(dead_code)]
    pub fn new(journal_path: PathBuf) -> Result<Self, WpError> {
        Self::with_config(journal_path, RuntimeConfig::load_default())
    }

    pub fn with_config(journal_path: PathBuf, config: RuntimeConfig) -> Result<Self, WpError> {
        let canonical_journal = wp_core::journal::canonicalize_path_for_compare(&journal_path)
            .display()
            .to_string();
        let journal = IdempotencyJournal::open(journal_path)?;
        let policy = PolicyEngine::from_config(&config);
        let frozen = Arc::new(AtomicBool::new(false));
        let modifier_tracker = Arc::new(ModifierTracker::new());
        let use_isolated = config.worker.isolated_worker
            && std::env::var_os("WINPERCEPT_IN_PROCESS_WORKER").is_none();
        let (worker, wake): (Box<dyn WorkerClient>, WorkerWakeHandle) = if use_isolated {
            let (w, wk) = ProcessWorker::spawn_with_config(
                Arc::clone(&frozen),
                Arc::clone(&modifier_tracker),
                &config.worker,
            )?;
            (Box::new(w), wk)
        } else {
            let (w, wk) = InProcessMtaWorker::spawn_with_control(
                Arc::clone(&frozen),
                Arc::clone(&modifier_tracker),
            );
            (Box::new(w), wk)
        };
        let takeover = Arc::new(TakeoverController::new(
            config.takeover.raw_input_window_ms,
            config.takeover.raw_input_threshold_units,
            frozen,
            modifier_tracker,
            wake,
        ));
        let visual_store = VisualCaptureStore::with_limits(
            16,
            config.visual.capture_ttl_ms,
            config.visual.max_dhash_distance,
        );
        let visual_breaker = VisualCircuitBreaker::new(config.visual.max_consecutive_visual);
        let flight = FlightRecorder::new(config.flight_recorder.clone());
        Ok(Self {
            worker,
            registry: RefRegistry::new(),
            journal,
            journal_path: Some(canonical_journal),
            config,
            policy,
            takeover,
            manual_paused: Arc::new(AtomicBool::new(false)),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            invalidate_pending: Arc::new(AtomicBool::new(false)),
            window_meta: HashMap::new(),
            last_window_summary: HashMap::new(),
            watched_hwnds: Vec::new(),
            visual_store,
            capture_win_rects: HashMap::new(),
            visual_breaker,
            flight,
            hud_enabled: false,
            hud_notifier: None,
            consent_broker: wp_core::consent::ConsentBroker::default(),
            defer_native_consent: false,
            pending_native_consent: None,
            native_consent_outcome: None,
            #[cfg(test)]
            cdp_context_override: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn set_cdp_context_override(
        &mut self,
        ctx: Option<wp_core::protocol::CdpPageGuard>,
    ) {
        self.cdp_context_override = ctx;
    }

    #[cfg(test)]
    pub(crate) fn with_worker(
        journal: IdempotencyJournal,
        config: RuntimeConfig,
        worker: Box<dyn WorkerClient>,
        takeover: Arc<TakeoverController>,
    ) -> Self {
        let policy = PolicyEngine::from_config(&config);
        let visual_store = VisualCaptureStore::with_limits(
            16,
            config.visual.capture_ttl_ms,
            config.visual.max_dhash_distance,
        );
        let visual_breaker = VisualCircuitBreaker::new(config.visual.max_consecutive_visual);
        let flight = FlightRecorder::new(config.flight_recorder.clone());
        Self {
            worker,
            registry: RefRegistry::new(),
            journal,
            journal_path: None,
            config,
            policy,
            takeover,
            manual_paused: Arc::new(AtomicBool::new(false)),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            invalidate_pending: Arc::new(AtomicBool::new(false)),
            window_meta: HashMap::new(),
            last_window_summary: HashMap::new(),
            watched_hwnds: Vec::new(),
            visual_store,
            capture_win_rects: HashMap::new(),
            visual_breaker,
            flight,
            hud_enabled: false,
            hud_notifier: None,
            consent_broker: wp_core::consent::ConsentBroker::default(),
            defer_native_consent: false,
            pending_native_consent: None,
            native_consent_outcome: None,
            #[cfg(test)]
            cdp_context_override: None,
        }
    }

    pub fn should_shutdown(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    pub(crate) fn is_frozen_or_paused(&self) -> bool {
        self.manual_paused.load(Ordering::Acquire) || self.takeover.is_frozen()
    }

    pub(crate) fn takeover_controller(&self) -> Arc<TakeoverController> {
        Arc::clone(&self.takeover)
    }

    pub(crate) fn manual_paused_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.manual_paused)
    }

    pub(crate) fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown_requested)
    }

    pub(crate) fn invalidate_pending_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.invalidate_pending)
    }

    pub(crate) fn set_hud_enabled(&mut self, enabled: bool) {
        self.hud_enabled = enabled;
    }

    pub(crate) fn set_hud_notifier(&mut self, notifier: Option<hud::HudNotifier>) {
        self.hud_notifier = notifier;
    }

    pub(crate) fn notify_hud(&self) {
        if let Some(ref n) = self.hud_notifier {
            n.notify();
        }
    }

    pub(crate) fn worker_client(&self) -> &dyn WorkerClient {
        self.worker.as_ref()
    }

    pub(crate) fn registry(&self) -> &RefRegistry {
        &self.registry
    }

    pub(crate) fn journal(&self) -> &IdempotencyJournal {
        &self.journal
    }

    pub(crate) fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    pub(crate) fn apply_pending_invalidation(&mut self) {
        if self.invalidate_pending.swap(false, Ordering::AcqRel) {
            self.registry.invalidate_all();
            self.last_window_summary.clear();
            self.visual_store.invalidate_all();
            self.capture_win_rects.clear();
            self.visual_breaker.reset_all();
        }
    }

    pub(crate) fn status_snapshot(&self) -> StatusSnapshot {
        StatusSnapshot {
            active_epoch: self.registry.current_epoch(),
            active_snapshot_id: self.registry.current_snapshot_id().map(|s| s.to_string()),
            live_refs: self.registry.live_count(),
            tombstoned_refs: self.registry.tombstone_count(),
            journal_entries: self.journal.count(),
            watched_hwnds: self.watched_hwnds.len(),
            policy_profile: self.policy.profile().as_str().to_string(),
            worker_pid: self.worker.worker_pid(),
            worker_restarts: self.worker.restart_count(),
            worker_exhausted: self.worker.is_exhausted(),
            flight_recorder_enabled: self.flight.is_enabled(),
            flight_events_count: self.flight.events_count(),
            hud_enabled: self.hud_enabled,
            journal_path: self.journal_path.clone(),
            consent_mode: self.config.safety.consent_mode.as_str().to_string(),
            active_session_rules: self.consent_broker.active_rule_count_at(now_ms()),
        }
    }

    pub(crate) fn ensure_watched(&mut self, hwnd: u64) {
        if hwnd == 0 {
            return;
        }
        if let WorkerResponse::WatchUpdated { watched_hwnds } = self.worker.execute(
            WorkerRequest::WatchWindow { hwnd },
            Duration::from_millis(800),
        ) {
            self.watched_hwnds = watched_hwnds;
        }
    }

    pub(crate) fn list_raw_windows(&mut self) -> Result<Vec<WindowSummary>, WpError> {
        match self
            .worker
            .execute(WorkerRequest::ListWindows, Duration::from_secs(3))
        {
            WorkerResponse::Windows { windows } => {
                for w in &windows {
                    if !self.policy.is_privacy_blocked(&w.process_name, &w.title) {
                        self.window_meta
                            .insert(w.hwnd, (w.process_name.clone(), w.title.clone()));
                    }
                }
                Ok(windows)
            }
            WorkerResponse::Error(e) => Err(e),
            _ => Err(WpError::new(
                ErrorCode::InternalError,
                "unexpected worker response for ListWindows",
            )),
        }
    }

    pub(crate) fn preflight_hwnd_read(&mut self, hwnd: u64) -> Result<(String, String), WpError> {
        match self.worker.execute(
            WorkerRequest::CheckWindowGates { hwnd },
            Duration::from_secs(2),
        ) {
            WorkerResponse::WindowGatesChecked {
                uipi_ok,
                process_name,
                detail,
                ..
            } => {
                if !uipi_ok {
                    return Err(WpError::new(ErrorCode::UipiAccessDenied, detail));
                }
                let title = self
                    .window_meta
                    .get(&hwnd)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_default();
                self.policy
                    .evaluate_read(&process_name, &title)
                    .into_result()?;
                if !process_name.is_empty() || !title.is_empty() {
                    self.window_meta
                        .insert(hwnd, (process_name.clone(), title.clone()));
                }
                Ok((process_name, title))
            }
            WorkerResponse::Error(e) => Err(e),
            _ => Err(WpError::new(
                ErrorCode::InternalError,
                "unexpected worker response for CheckWindowGates",
            )),
        }
    }

    pub(crate) fn preflight_window_read(
        &mut self,
        target: Option<&WindowTarget>,
    ) -> Result<u64, WpError> {
        let hwnd = match target {
            Some(WindowTarget::Hwnd(h)) => *h,
            Some(WindowTarget::TitleContains(needle)) => {
                let n = needle.to_lowercase();
                let wins = self.list_raw_windows()?;
                wins.into_iter()
                    .find(|w| {
                        w.title.to_lowercase().contains(&n)
                            || w.class_name.to_lowercase().contains(&n)
                    })
                    .map(|w| w.hwnd)
                    .ok_or_else(|| {
                        WpError::new(
                            ErrorCode::WindowNotFound,
                            format!("no visible window matched '{needle}'"),
                        )
                    })?
            }
            Some(WindowTarget::Foreground) => {
                let wins = self.list_raw_windows()?;
                wins.into_iter()
                    .find(|w| w.is_foreground)
                    .map(|w| w.hwnd)
                    .ok_or_else(|| {
                        WpError::new(
                            ErrorCode::WindowNotFound,
                            "no visible foreground window found",
                        )
                    })?
            }
            None => self.registry.last_hwnd().ok_or_else(|| {
                WpError::new(
                    ErrorCode::WindowNotFound,
                    "no target window provided and no prior observe snapshot exists",
                )
            })?,
        };
        self.preflight_hwnd_read(hwnd)?;
        Ok(hwnd)
    }

    pub(crate) fn walk_and_redact(
        &mut self,
        hwnd: u64,
    ) -> Result<(WindowSummary, Vec<FlatNode>), WpError> {
        let walk_req = WorkerRequest::WalkWindow {
            target: WindowTarget::Hwnd(hwnd),
            max_visited: self.config.observe.max_visited,
            max_depth: self.config.observe.max_depth,
            timeout_ms: self.config.observe.timeout_ms,
            enable_msaa_fallback: self.config.enable_msaa_fallback,
            clean_check: None,
        };
        match self.worker.execute(
            walk_req,
            Duration::from_millis(self.config.observe.timeout_ms + 1000),
        ) {
            WorkerResponse::WindowTree {
                mut window,
                mut root,
                ..
            } => {
                self.policy
                    .evaluate_read(&window.process_name, &window.title)
                    .into_result()?;
                self.window_meta.insert(
                    window.hwnd,
                    (window.process_name.clone(), window.title.clone()),
                );
                redact_window_summary(&mut window, false);
                redact_raw_node(&mut root);
                Ok((window, fold_raw_nodes(&root)))
            }
            WorkerResponse::Error(e) => Err(e),
            _ => Err(WpError::new(
                ErrorCode::InternalError,
                "unexpected worker response for WalkWindow",
            )),
        }
    }

    pub(crate) fn handle_with_consent_defer(&mut self, req: DaemonRequest) -> DaemonResponse {
        // Keep Batch inline so earlier succeeded steps are never re-executed on retry.
        self.defer_native_consent = !matches!(req, DaemonRequest::Batch(_));
        self.pending_native_consent = None;
        let resp = self.handle(req);
        self.defer_native_consent = false;
        self.native_consent_outcome = None;
        resp
    }

    pub(crate) fn take_pending_native_consent(&mut self) -> Option<PendingNativeConsent> {
        self.pending_native_consent.take()
    }

    pub(crate) fn grant_native_consent_once(&mut self, scope: &str, rand: [u8; 32]) {
        let now = now_ms();
        let tok = self.consent_broker.mint_nonce_grant(
            scope,
            rand,
            now,
            self.config.safety.consent_challenge_ttl_ms,
        );
        let _ = self.consent_broker.consume_valid_nonce(&tok, scope, now);
        self.native_consent_outcome = Some(NativeConsentOutcome::Approved(scope.to_string()));
    }

    pub(crate) fn grant_native_consent_session_rule(&mut self, prefix: &str) {
        let _ = self
            .consent_broker
            .grant_session_rule(prefix, now_ms(), 600_000, None);
        self.native_consent_outcome = None;
    }

    pub(crate) fn set_native_consent_denied(&mut self, scope: String, error: WpError) {
        self.native_consent_outcome = Some(NativeConsentOutcome::Denied { scope, error });
    }

    pub fn handle(&mut self, req: DaemonRequest) -> DaemonResponse {
        self.pending_native_consent = None;
        match req {
            DaemonRequest::DesktopList => match self.list_raw_windows() {
                Ok(mut windows) => {
                    for w in &mut windows {
                        let blocked = self.policy.is_privacy_blocked(&w.process_name, &w.title);
                        redact_window_summary(w, blocked);
                    }
                    DaemonResponse::DesktopList(windows)
                }
                Err(e) => DaemonResponse::Error(scrub_wp_error(e)),
            },
            DaemonRequest::Observe {
                target,
                max_bytes,
                max_nodes,
                mode,
            } => {
                let resp = self.handle_observe(target, max_bytes, max_nodes, mode);
                self.record_daemon_outcome("observe", &resp);
                self.notify_hud();
                resp
            }
            DaemonRequest::Query {
                snapshot_id,
                filter,
            } => self.handle_query(snapshot_id, filter),
            DaemonRequest::Act(act_req) => {
                let resp = self.handle_act(act_req);
                if self.pending_native_consent.is_none() {
                    self.record_daemon_outcome("act", &resp);
                    self.notify_hud();
                }
                resp
            }
            DaemonRequest::Batch(batch_req) => {
                let resp = batch_wait::handle_batch(self, batch_req);
                self.record_daemon_outcome("batch", &resp);
                self.notify_hud();
                resp
            }
            DaemonRequest::WaitFor(wf_req) => {
                let resp = batch_wait::handle_wait_for(self, wf_req);
                self.record_daemon_outcome("wait_for", &resp);
                self.notify_hud();
                resp
            }
            DaemonRequest::SessionControl { action } => {
                let resp = self.handle_session_control(action);
                if !matches!(action, SessionAction::Status) {
                    self.notify_hud();
                }
                resp
            }
            DaemonRequest::ChannelOp(ch_req) => {
                let resp = self.handle_channel_op(ch_req);
                if self.pending_native_consent.is_none() {
                    self.record_daemon_outcome("channel_op", &resp);
                }
                resp
            }
            DaemonRequest::InspectVisual(vis_req) => {
                let resp = self.handle_inspect_visual(vis_req);
                self.record_daemon_outcome("inspect_visual", &resp);
                self.notify_hud();
                resp
            }
            DaemonRequest::VisualAct(va_req) => {
                let resp = self.handle_visual_act(va_req);
                if self.pending_native_consent.is_none() {
                    self.record_daemon_outcome("visual_act", &resp);
                    self.notify_hud();
                }
                resp
            }
            DaemonRequest::WindowAction(win_req) => {
                let resp = self.handle_window_action(win_req);
                if self.pending_native_consent.is_none() {
                    self.record_daemon_outcome("window_action", &resp);
                    self.notify_hud();
                }
                resp
            }
            DaemonRequest::FlightRecord { action, out_path } => {
                let resp = self.handle_flight_record(action, out_path);
                self.notify_hud();
                resp
            }
        }
    }

    fn env_meta(&self) -> FlightEnvMeta {
        FlightEnvMeta {
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            policy_profile: self.policy.profile().as_str().to_string(),
            daemon_pid: std::process::id(),
            worker_pid: self.worker.worker_pid(),
            dpi_awareness: "per_monitor_aware_v2".to_string(),
        }
    }

    fn handle_flight_record(
        &mut self,
        action: FlightRecordAction,
        out_path: Option<String>,
    ) -> DaemonResponse {
        match action {
            FlightRecordAction::Status => {
                DaemonResponse::FlightRecord(self.flight.status_receipt())
            }
            FlightRecordAction::Enable => {
                self.flight.set_enabled(true);
                DaemonResponse::FlightRecord(self.flight.status_receipt())
            }
            FlightRecordAction::Disable => {
                self.flight.set_enabled(false);
                DaemonResponse::FlightRecord(self.flight.status_receipt())
            }
            FlightRecordAction::Clear => {
                self.flight.clear();
                DaemonResponse::FlightRecord(self.flight.status_receipt())
            }
            FlightRecordAction::Export => {
                let ts = now_ms();
                let dest = if let Some(raw) =
                    out_path.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    PathBuf::from(raw)
                } else if let Some(dir) = self.flight.auto_export_dir() {
                    dir.join(format!("{ts}_000000_manual.zip"))
                } else if let Ok(local) = std::env::var("LOCALAPPDATA") {
                    PathBuf::from(local)
                        .join("WinPercept")
                        .join("flights")
                        .join(format!("flight_{ts}.zip"))
                } else {
                    std::env::temp_dir()
                        .join("WinPercept")
                        .join("flights")
                        .join(format!("flight_{ts}.zip"))
                };
                match self.flight.export_zip(&dest, &self.env_meta()) {
                    Ok(receipt) => DaemonResponse::FlightRecord(receipt),
                    Err(e) => DaemonResponse::Error(scrub_wp_error(e)),
                }
            }
        }
    }

    fn record_daemon_outcome(&mut self, op: &str, resp: &DaemonResponse) {
        if !self.flight.is_enabled() {
            return;
        }
        let (taxonomy, error_code, summary, is_failure, payload) = match resp {
            DaemonResponse::Observe(o) => {
                let tax = classify_outcome(None, None, o.escalate_ocr, o.nodes_truncated);
                let sum = format!(
                    "observe mode={} bytes={} nodes={} escalate_ocr={}",
                    o.mode_used, o.bytes_used, o.nodes_emitted, o.escalate_ocr
                );
                let val = serde_json::to_value(o).unwrap_or(serde_json::Value::Null);
                (tax, None, sum, false, val)
            }
            DaemonResponse::Act(a) => {
                let ec = a.error.as_ref().map(|e| e.code);
                let tax = classify_outcome(ec, Some(a.status), false, 0);
                let sum = format!(
                    "{op} status={:?} channel={} detail={}",
                    a.status, a.channel, a.detail
                );
                let fail = matches!(
                    a.status,
                    ActionStatus::Refused | ActionStatus::Unknown | ActionStatus::NeedsHuman
                );
                let val = serde_json::to_value(a).unwrap_or(serde_json::Value::Null);
                (tax, ec, sum, fail, val)
            }
            DaemonResponse::Batch(b) => {
                let ec = b.error.as_ref().map(|e| e.code);
                let tax = classify_outcome(ec, Some(b.status), false, 0);
                let sum = format!(
                    "batch status={:?} completed={}/{}",
                    b.status, b.completed_steps, b.total_steps
                );
                let fail = matches!(
                    b.status,
                    ActionStatus::Refused | ActionStatus::Unknown | ActionStatus::NeedsHuman
                );
                let val = serde_json::to_value(b).unwrap_or(serde_json::Value::Null);
                (tax, ec, sum, fail, val)
            }
            DaemonResponse::WaitFor(w) => {
                let ec = w.error.as_ref().map(|e| e.code);
                let st = if w.satisfied {
                    ActionStatus::Verified
                } else {
                    ActionStatus::Refused
                };
                let tax = classify_outcome(ec, Some(st), false, 0);
                let sum = format!(
                    "wait_for cond={} satisfied={} elapsed_ms={}",
                    w.condition, w.satisfied, w.elapsed_ms
                );
                let fail = !w.satisfied || w.error.is_some();
                let val = serde_json::to_value(w).unwrap_or(serde_json::Value::Null);
                (tax, ec, sum, fail, val)
            }
            DaemonResponse::InspectVisual(v) => {
                let tax = classify_outcome(None, None, false, 0);
                let sum = format!(
                    "inspect_visual stage={} marks={} bytes={}",
                    v.stage.as_str(),
                    v.marks.len(),
                    v.bytes_used
                );
                let val = serde_json::to_value(v).unwrap_or(serde_json::Value::Null);
                (tax, None, sum, false, val)
            }
            DaemonResponse::ChannelOp(c) => {
                let st = if c.ok {
                    ActionStatus::Verified
                } else {
                    ActionStatus::Refused
                };
                let tax = classify_outcome(None, Some(st), false, 0);
                let sum = format!("channel_op ok={} summary={}", c.ok, c.summary);
                let val = serde_json::to_value(c).unwrap_or(serde_json::Value::Null);
                (tax, None, sum, !c.ok, val)
            }
            DaemonResponse::Error(e) => {
                let ec = Some(e.code);
                let tax = classify_outcome(ec, Some(ActionStatus::Refused), false, 0);
                let sum = format!("{op} error={:?} msg={}", e.code, e.message);
                let val = serde_json::to_value(e).unwrap_or(serde_json::Value::Null);
                (tax, ec, sum, true, val)
            }
            _ => return,
        };

        let ts = now_ms();
        let seq = self
            .flight
            .record_event(ts, op, taxonomy, error_code, &summary, payload);
        if is_failure {
            if let Some(seq) = seq {
                let tag = error_code
                    .map(|c| format!("{c:?}"))
                    .unwrap_or_else(|| op.to_string());
                if let Some(dest) = self.flight.build_auto_export_path(ts, seq, &tag) {
                    let _ = self.flight.export_zip(&dest, &self.env_meta());
                }
            }
        }
    }

    fn authorize_policy_decision(
        &mut self,
        decision: wp_core::policy::PolicyDecision,
        provided_token: Option<&str>,
        op_label: &str,
        target: &str,
        is_destructive: bool,
    ) -> Result<(), WpError> {
        match decision {
            wp_core::policy::PolicyDecision::Allow => Ok(()),
            wp_core::policy::PolicyDecision::Deny(e) => Err(e),
            wp_core::policy::PolicyDecision::RequireConsent {
                reason,
                expected_scope,
            } => {
                if self.config.safety.consent_mode == wp_core::consent::ConsentMode::Deterministic {
                    return Err(WpError::new(ErrorCode::ConsentRequired, reason)
                        .with_details(format!("expected_consent_token={expected_scope}")));
                }
                if let Some(outcome) = self.native_consent_outcome.take() {
                    match outcome {
                        NativeConsentOutcome::Approved(scope) if scope == expected_scope => {
                            return Ok(());
                        }
                        NativeConsentOutcome::Denied { scope, error }
                            if scope == expected_scope =>
                        {
                            return Err(error);
                        }
                        _ => {}
                    }
                }
                let now = now_ms();
                if self.config.safety.allow_session_consent_rules
                    && self.consent_broker.matches_active_session_rule(
                        &expected_scope,
                        is_destructive,
                        now,
                    )
                {
                    return Ok(());
                }
                if provided_token.is_some_and(|tok| {
                    self.consent_broker
                        .consume_valid_nonce(tok, &expected_scope, now)
                }) {
                    return Ok(());
                }
                let allow_session_rule = if self.config.safety.allow_session_consent_rules {
                    wp_core::consent::ConsentBroker::eligible_session_prefix(
                        &expected_scope,
                        is_destructive,
                    )
                } else {
                    None
                };
                let prompt = consent_ui::ConsentPromptRequest {
                    op_label: op_label.to_string(),
                    target: target.to_string(),
                    summary: reason,
                    allow_session_rule: allow_session_rule.is_some(),
                    timeout_ms: self.config.safety.consent_challenge_ttl_ms,
                };
                if self.defer_native_consent {
                    self.pending_native_consent = Some(PendingNativeConsent {
                        prompt,
                        expected_scope,
                        allow_session_rule,
                        takeover: Arc::clone(&self.takeover),
                    });
                    return Err(WpError::new(
                        ErrorCode::ConsentRequired,
                        "native consent prompt deferred",
                    ));
                }
                let choice = consent_ui::prompt_native_consent(prompt, Arc::clone(&self.takeover))?;
                match choice {
                    consent_ui::ConsentPromptDecision::ApproveOnce => {
                        let rand = consent_ui::generate_random_bytes_32()?;
                        let tok = self.consent_broker.mint_nonce_grant(
                            &expected_scope,
                            rand,
                            now_ms(),
                            self.config.safety.consent_challenge_ttl_ms,
                        );
                        let _ = self
                            .consent_broker
                            .consume_valid_nonce(&tok, &expected_scope, now_ms());
                        Ok(())
                    }
                    consent_ui::ConsentPromptDecision::ApproveSessionRule => {
                        if let Some(prefix) = allow_session_rule {
                            let _ = self.consent_broker.grant_session_rule(
                                &prefix,
                                now_ms(),
                                600_000,
                                None,
                            );
                        }
                        Ok(())
                    }
                    consent_ui::ConsentPromptDecision::RejectedInjectedClick => Err(WpError::new(
                        ErrorCode::PolicyDenied,
                        "consent approval rejected: no recent physical hardware input (synthetic click blocked)",
                    )),
                    consent_ui::ConsentPromptDecision::Deny
                    | consent_ui::ConsentPromptDecision::Timeout => Err(WpError::new(
                        ErrorCode::ConsentRequired,
                        "action denied by user or native consent dialog timed out",
                    )),
                }
            }
        }
    }

    fn is_mutating_channel_op(req: &ChannelRequest) -> bool {
        matches!(
            req,
            ChannelRequest::Sys(
                SysOp::SetClipboardText { .. }
                    | SysOp::WriteFileText { .. }
                    | SysOp::CopyFile { .. }
                    | SysOp::MoveFile { .. }
            ) | ChannelRequest::Excel(ExcelOp::WriteCell { .. } | ExcelOp::WriteRange { .. })
                | ChannelRequest::Office(
                    wp_core::protocol::OfficeOp::ReplaceText { .. }
                        | wp_core::protocol::OfficeOp::SetSlideText { .. }
                )
                | ChannelRequest::Cdp(CdpOp::ClickSelector { .. } | CdpOp::SetValueSelector { .. })
                | ChannelRequest::BrowserExt(
                    wp_core::protocol::BrowserExtOp::ClickSelector { .. }
                        | wp_core::protocol::BrowserExtOp::SetValueSelector { .. }
                )
        )
    }

    fn handle_channel_op(&mut self, op_req: ChannelOpRequest) -> DaemonResponse {
        let mutating = Self::is_mutating_channel_op(&op_req.request);
        if mutating && self.is_frozen_or_paused() {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::UserTakeoverActive,
                "session is frozen/paused; resume via session_control before mutating channel operations",
            ));
        }

        let (cdp_guard, excel_guard) = match &op_req.request {
            ChannelRequest::BrowserExt(ext_op) => {
                if !self.config.channels.browser_ext.enabled {
                    return DaemonResponse::Error(WpError::new(
                        ErrorCode::PolicyDenied,
                        "browser_ext channel is disabled by default; enable [channels.browser_ext].enabled = true",
                    ));
                }
                let pipe_name = if self.config.channels.browser_ext.pipe_name.trim().is_empty() {
                    crate::native_host::default_ext_pipe_name()
                } else {
                    self.config
                        .channels
                        .browser_ext
                        .pipe_name
                        .trim()
                        .to_string()
                };
                let (expected_url, expected_fp) = match ext_op {
                    wp_core::protocol::BrowserExtOp::ClickSelector {
                        tab_id,
                        frame_id,
                        selector,
                    }
                    | wp_core::protocol::BrowserExtOp::SetValueSelector {
                        tab_id,
                        frame_id,
                        selector,
                        ..
                    } => {
                        if self.policy.profile() == PolicyProfile::Standard {
                            let include_text = matches!(
                                ext_op,
                                wp_core::protocol::BrowserExtOp::ClickSelector { .. }
                            );
                            let frame_u32 = match u32::try_from(frame_id.unwrap_or(0)) {
                                Ok(v) => v,
                                Err(_) => {
                                    return DaemonResponse::Error(WpError::new(
                                        ErrorCode::InvalidRequest,
                                        "browser_ext frame_id must be a non-negative 32-bit integer",
                                    ));
                                }
                            };
                            let (origin, url, fp) =
                                match crate::channels::browser_ext::probe_browser_ext_context(
                                    &pipe_name,
                                    *tab_id,
                                    frame_u32,
                                    selector,
                                    include_text,
                                ) {
                                    Ok(ctx) => ctx,
                                    Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
                                };
                            let decision = self.policy.evaluate_browser_ext_mutation_with_context(
                                &op_req.request,
                                op_req.consent_token.as_deref(),
                                &origin,
                                &url,
                                &fp,
                            );
                            if let Err(e) = self.authorize_policy_decision(
                                decision,
                                op_req.consent_token.as_deref(),
                                "browser_ext.mutation",
                                &origin,
                                false,
                            ) {
                                return DaemonResponse::Error(scrub_wp_error(e));
                            }
                            (Some(url), Some(fp))
                        } else {
                            let decision = self.policy.evaluate_channel_op(
                                &op_req.request,
                                op_req.consent_token.as_deref(),
                            );
                            if let Err(e) = self.authorize_policy_decision(
                                decision,
                                op_req.consent_token.as_deref(),
                                "browser_ext.mutation",
                                "browser_ext tab",
                                false,
                            ) {
                                return DaemonResponse::Error(scrub_wp_error(e));
                            }
                            (None, None)
                        }
                    }
                    _ => {
                        let decision = self
                            .policy
                            .evaluate_channel_op(&op_req.request, op_req.consent_token.as_deref());
                        if let Err(e) = self.authorize_policy_decision(
                            decision,
                            op_req.consent_token.as_deref(),
                            "browser_ext.read",
                            "browser_ext tab",
                            false,
                        ) {
                            return DaemonResponse::Error(scrub_wp_error(e));
                        }
                        (None, None)
                    }
                };
                return match crate::channels::browser_ext::execute_browser_ext(
                    ext_op.clone(),
                    &pipe_name,
                    expected_url.as_deref(),
                    expected_fp.as_deref(),
                ) {
                    Ok(mut resp) => {
                        resp.summary = scrub_secrets(&resp.summary);
                        sanitize_json_value(&mut resp.data);
                        DaemonResponse::ChannelOp(resp)
                    }
                    Err(e) => DaemonResponse::Error(scrub_wp_error(e)),
                };
            }
            ChannelRequest::Cdp(
                CdpOp::ClickSelector {
                    port,
                    target_id,
                    frame_id,
                    selector,
                    ..
                }
                | CdpOp::SetValueSelector {
                    port,
                    target_id,
                    frame_id,
                    selector,
                    ..
                },
            ) if self.policy.profile() == PolicyProfile::Standard => {
                if PolicyEngine::is_cdp_target_alias(target_id) {
                    return DaemonResponse::Error(WpError::new(
                        ErrorCode::InvalidRequest,
                        "CDP mutating op requires an explicit target_id (aliases 'first'/'active' are not allowed under 'standard' profile); run cdp targets first",
                    ));
                }
                let include_text = matches!(
                    op_req.request,
                    ChannelRequest::Cdp(CdpOp::ClickSelector { .. })
                );
                let norm_frame = PolicyEngine::normalize_cdp_frame_id(frame_id.as_deref());
                let guard = {
                    #[cfg(test)]
                    let test_ctx = self.cdp_context_override.clone();
                    #[cfg(not(test))]
                    let test_ctx: Option<wp_core::protocol::CdpPageGuard> = None;
                    if let Some(ctx) = test_ctx {
                        ctx
                    } else {
                        match crate::channels::cdp::probe_cdp_page_context_in_frame(
                            port.unwrap_or(9222),
                            target_id,
                            frame_id.as_deref(),
                            selector,
                            include_text,
                        ) {
                            Ok(ctx) => wp_core::protocol::CdpPageGuard {
                                origin: ctx.origin,
                                loader_id: ctx.loader_id,
                                url: ctx.url,
                                dom_fingerprint: ctx.dom_fingerprint,
                                frame_id: norm_frame,
                            },
                            Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
                        }
                    }
                };
                let decision = self.policy.evaluate_cdp_mutation_with_context(
                    &op_req.request,
                    op_req.consent_token.as_deref(),
                    &guard.origin,
                    &guard.loader_id,
                    &guard.url,
                    &guard.dom_fingerprint,
                );
                if let Err(e) = self.authorize_policy_decision(
                    decision,
                    op_req.consent_token.as_deref(),
                    "cdp.mutation",
                    &guard.origin,
                    false,
                ) {
                    return DaemonResponse::Error(scrub_wp_error(e));
                }
                (Some(guard), None)
            }
            _ => {
                let decision = self
                    .policy
                    .evaluate_channel_op(&op_req.request, op_req.consent_token.as_deref());
                let is_sys_write = matches!(
                    &op_req.request,
                    ChannelRequest::Sys(
                        SysOp::WriteFileText { .. }
                            | SysOp::CopyFile { .. }
                            | SysOp::MoveFile { .. }
                            | SysOp::SetClipboardText { .. }
                    )
                );
                if let Err(e) = self.authorize_policy_decision(
                    decision,
                    op_req.consent_token.as_deref(),
                    "channel_op",
                    "configured target",
                    is_sys_write,
                ) {
                    return DaemonResponse::Error(scrub_wp_error(e));
                }
                let eg = match &op_req.request {
                    ChannelRequest::Excel(
                        ExcelOp::WriteCell { workbook, .. } | ExcelOp::WriteRange { workbook, .. },
                    ) if self.policy.profile() == PolicyProfile::Standard => workbook
                        .as_deref()
                        .map(PolicyEngine::canonicalize_excel_workbook_path)
                        .filter(|s| !s.is_empty()),
                    _ => None,
                };
                (None, eg)
            }
        };

        let sys_guard = match &op_req.request {
            ChannelRequest::Sys(
                SysOp::FileStat { .. }
                | SysOp::ReadFileTail { .. }
                | SysOp::ListDir { .. }
                | SysOp::CopyFile { .. },
            ) => self.policy.sys_read_guard(),
            _ => None,
        };
        let sys_write_guard = match &op_req.request {
            ChannelRequest::Sys(
                SysOp::WriteFileText { .. } | SysOp::CopyFile { .. } | SysOp::MoveFile { .. },
            ) => self.policy.sys_write_guard(),
            _ => None,
        };
        let office_guard = match &op_req.request {
            ChannelRequest::Office(
                wp_core::protocol::OfficeOp::ReplaceText { document, .. }
                | wp_core::protocol::OfficeOp::SetSlideText { document, .. },
            ) if self.policy.profile() == PolicyProfile::Standard => document
                .as_deref()
                .map(PolicyEngine::canonicalize_excel_workbook_path)
                .filter(|s| !s.is_empty()),
            _ => None,
        };
        match self.worker.execute(
            WorkerRequest::Channel {
                req: op_req.request,
                sys_guard,
                sys_write_guard,
                cdp_guard,
                excel_guard,
                office_guard,
            },
            Duration::from_secs(6),
        ) {
            WorkerResponse::Channel(mut resp) => {
                resp.summary = scrub_secrets(&resp.summary);
                sanitize_json_value(&mut resp.data);
                DaemonResponse::ChannelOp(resp)
            }
            WorkerResponse::Error(e) => DaemonResponse::Error(scrub_wp_error(e)),
            _ => DaemonResponse::Error(WpError::new(
                ErrorCode::InternalError,
                "unexpected worker response for Channel",
            )),
        }
    }

    fn handle_observe(
        &mut self,
        target: WindowTarget,
        max_bytes: Option<usize>,
        max_nodes: Option<usize>,
        mode: ObserveMode,
    ) -> DaemonResponse {
        self.apply_pending_invalidation();

        let hwnd = match self.preflight_window_read(Some(&target)) {
            Ok(h) => h,
            Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
        };

        let mut cfg = self.config.observe.clone();
        if let Some(mb) = max_bytes {
            cfg.max_bytes = mb.clamp(256, 32_768);
        }
        if let Some(mn) = max_nodes {
            cfg.max_nodes = mn.clamp(1, 200);
        }

        let clean_check = if mode == ObserveMode::Diff {
            if self.registry.baseline_nodes(hwnd).is_some() {
                self.last_window_summary
                    .get(&hwnd)
                    .map(|ws| wp_core::protocol::CleanWindowCheck {
                        max_age_ms: 1500,
                        expected_title: ws.title.clone(),
                        expected_rect: ws.rect,
                        expected_dpi: ws.dpi,
                        expected_foreground: ws.is_foreground,
                    })
            } else {
                None
            }
        } else {
            None
        };

        let walk_req = WorkerRequest::WalkWindow {
            target: WindowTarget::Hwnd(hwnd),
            max_visited: cfg.max_visited,
            max_depth: cfg.max_depth,
            timeout_ms: cfg.timeout_ms,
            enable_msaa_fallback: self.config.enable_msaa_fallback,
            clean_check,
        };
        let (mut window, mut root, timed_out, elapsed_ms, a11y_backend) = match self
            .worker
            .execute(walk_req, Duration::from_millis(cfg.timeout_ms + 1000))
        {
            WorkerResponse::WindowTreeUnchanged {
                mut window,
                elapsed_ms,
            } => {
                if let Err(e) = self
                    .policy
                    .evaluate_read(&window.process_name, &window.title)
                    .into_result()
                {
                    return DaemonResponse::Error(scrub_wp_error(e));
                }
                self.window_meta.insert(
                    window.hwnd,
                    (window.process_name.clone(), window.title.clone()),
                );
                self.last_window_summary.insert(window.hwnd, window.clone());
                redact_window_summary(&mut window, false);
                let baseline_nodes = self
                    .registry
                    .baseline_nodes(window.hwnd)
                    .map(|s| s.to_vec())
                    .unwrap_or_default();
                let folded_nodes = baseline_nodes.len();
                let quality_score = compute_uia_quality_score(window.rect, &baseline_nodes, false);
                let escalate_ocr = quality_score < cfg.quality_threshold;
                let epoch = self.registry.current_epoch();
                let snapshot_id = self
                    .registry
                    .current_snapshot_id()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("snap_{epoch}_{:x}", window.hwnd));
                let diff_cfg = &self.config.diff;
                let max_b = max_bytes
                    .map(|mb| diff_cfg.max_bytes.min(mb.clamp(256, 32_768)))
                    .unwrap_or(diff_cfg.max_bytes);
                let header = format!(
                    "snap={} win=\"{}\" [hwnd=0x{:X} dpi={}({}) mode=diff unchanged=true]\nno_changes",
                    snapshot_id, window.title, window.hwnd, window.dpi, window.awareness
                );
                let compact_text = wp_core::pack::truncate_utf8(&header, max_b).to_string();
                let bytes_used = compact_text.len();
                return DaemonResponse::Observe(ObserveReceipt {
                    snapshot_id,
                    epoch,
                    window,
                    raw_nodes: folded_nodes,
                    folded_nodes,
                    nodes_emitted: 0,
                    nodes_truncated: 0,
                    bytes_used,
                    max_bytes: max_b,
                    quality_score,
                    escalate_ocr,
                    timed_out: false,
                    elapsed_ms,
                    mode_used: "diff".to_string(),
                    diff_change_ratio: Some(0.0),
                    a11y_backend: Some("event_cache".to_string()),
                    compact_text,
                });
            }
            WorkerResponse::WindowTree {
                window,
                root,
                visited: _,
                timed_out,
                elapsed_ms,
                a11y_backend,
            } => (window, root, timed_out, elapsed_ms, a11y_backend),
            WorkerResponse::Error(e) => return DaemonResponse::Error(scrub_wp_error(e)),
            _ => {
                return DaemonResponse::Error(WpError::new(
                    ErrorCode::InternalError,
                    "unexpected worker response for WalkWindow",
                ))
            }
        };

        if let Err(e) = self
            .policy
            .evaluate_read(&window.process_name, &window.title)
            .into_result()
        {
            return DaemonResponse::Error(scrub_wp_error(e));
        }

        self.window_meta.insert(
            window.hwnd,
            (window.process_name.clone(), window.title.clone()),
        );
        self.last_window_summary.insert(window.hwnd, window.clone());
        self.ensure_watched(window.hwnd);

        // Synchronous 3-layer PII redaction BEFORE commit, pack, or diff.
        redact_window_summary(&mut window, false);
        redact_raw_node(&mut root);

        let raw_nodes = count_raw_nodes(&root);
        let next_snap = format!(
            "snap_{}_{:x}",
            self.registry.current_epoch() + 1,
            window.hwnd
        );
        let provisional_quality = if mode == ObserveMode::Full { 0.0 } else { 0.0 };
        let _ = provisional_quality;

        if mode == ObserveMode::Diff {
            let mut diff_cfg = self.config.diff.clone();
            if let Some(mb) = max_bytes {
                diff_cfg.max_bytes = diff_cfg.max_bytes.min(mb.clamp(256, 32_768));
            }
            let header = format!(
                "snap={} win=\"{}\" [hwnd=0x{:X} dpi={}({}) mode=diff timed_out={}]",
                next_snap, window.title, window.hwnd, window.dpi, window.awareness, timed_out
            );
            let (epoch, snapshot_id, diff_res) = compute_and_commit_diff(
                window.hwnd,
                &header,
                &root,
                &mut self.registry,
                &diff_cfg,
                &cfg,
                &self.config.destructive_keywords,
            );
            let folded_nodes = diff_res.committed_nodes.len();
            let quality_score =
                compute_uia_quality_score(window.rect, &diff_res.committed_nodes, timed_out);
            let escalate_ocr = quality_score < cfg.quality_threshold;
            let effective_max_bytes = if diff_res.mode_used == "diff" {
                diff_cfg.max_bytes
            } else {
                cfg.max_bytes
            };
            if self.flight.is_enabled() {
                self.flight.record_tree_pair(
                    now_ms(),
                    window.hwnd,
                    &snapshot_id,
                    root.clone(),
                    &diff_res.compact_text,
                );
            }

            return DaemonResponse::Observe(ObserveReceipt {
                snapshot_id,
                epoch,
                window,
                raw_nodes,
                folded_nodes,
                nodes_emitted: diff_res.nodes_emitted,
                nodes_truncated: diff_res.nodes_truncated,
                bytes_used: diff_res.bytes_used,
                max_bytes: effective_max_bytes,
                quality_score,
                escalate_ocr,
                timed_out,
                elapsed_ms,
                mode_used: diff_res.mode_used,
                diff_change_ratio: Some(diff_res.change_ratio),
                a11y_backend: a11y_backend.clone(),
                compact_text: diff_res.compact_text,
            });
        }

        let flat = fold_and_assign_refs(&root, &mut self.registry);
        let folded_nodes = flat.len();
        let quality_score = compute_uia_quality_score(window.rect, &flat, timed_out);
        let escalate_ocr = quality_score < cfg.quality_threshold;
        let (epoch, snapshot_id) = self.registry.commit_snapshot_with_keywords(
            window.hwnd,
            flat.clone(),
            &self.config.destructive_keywords,
        );
        let header = format!(
            "snap={} win=\"{}\" [hwnd=0x{:X} dpi={}({}) quality={:.2} escalate_ocr={} timed_out={}]",
            snapshot_id,
            window.title,
            window.hwnd,
            window.dpi,
            window.awareness,
            quality_score,
            escalate_ocr,
            timed_out
        );
        let packed = pack_compact(&header, &flat, &cfg);
        if self.flight.is_enabled() {
            self.flight
                .record_tree_pair(now_ms(), window.hwnd, &snapshot_id, root, &packed.text);
        }

        DaemonResponse::Observe(ObserveReceipt {
            snapshot_id,
            epoch,
            window,
            raw_nodes,
            folded_nodes,
            nodes_emitted: packed.nodes_emitted,
            nodes_truncated: packed.nodes_truncated,
            bytes_used: packed.bytes_used,
            max_bytes: cfg.max_bytes,
            quality_score,
            escalate_ocr,
            timed_out,
            elapsed_ms,
            mode_used: "full".to_string(),
            diff_change_ratio: None,
            a11y_backend,
            compact_text: packed.text,
        })
    }

    fn handle_query(
        &mut self,
        snapshot_id: Option<String>,
        filter: wp_core::protocol::QueryFilter,
    ) -> DaemonResponse {
        self.apply_pending_invalidation();

        if self.registry.current_snapshot_id().is_none() {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::RefNotFound,
                "no active snapshot; call observe first",
            ));
        }

        let Some((hwnd, active_id, nodes)) =
            self.registry.nodes_for_snapshot(snapshot_id.as_deref())
        else {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::RefTombstoned,
                format!(
                    "snapshot '{}' is stale or evicted",
                    snapshot_id.as_deref().unwrap_or("")
                ),
            ));
        };

        if let Some((proc_name, title)) = self.window_meta.get(&hwnd) {
            if let Err(e) = self.policy.evaluate_read(proc_name, title).into_result() {
                return DaemonResponse::Error(scrub_wp_error(e));
            }
        }

        let active_id = active_id.to_string();
        let matches = filter_nodes(nodes, &filter);
        let mut text = format!("query snap={active_id} matches={}\n", matches.len());
        let mut ref_ids = Vec::with_capacity(matches.len());
        for m in &matches {
            ref_ids.push(m.ref_id.clone());
            text.push_str(&format_compact_line(m));
        }
        if matches.is_empty() {
            if let Some(role) = filter
                .role
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
            {
                let safe_role = sanitize_label(role, 24);
                let roles = summarize_snapshot_roles(nodes, 6);
                if roles.is_empty() {
                    text.push_str("hint: snapshot has no nodes; try inspect_visual\n");
                } else {
                    text.push_str(&format!(
                        "hint: no exact role='{safe_role}' match (available: {roles}); Electron/custom inputs may use document/pane/group/combobox — try name_contains or inspect_visual\n"
                    ));
                }
            }
        }
        DaemonResponse::Query(QueryReceipt {
            snapshot_id: active_id,
            epoch: self.registry.current_epoch(),
            total_matches: matches.len(),
            compact_text: text,
            ref_ids,
        })
    }

    fn handle_session_control(&mut self, action: SessionAction) -> DaemonResponse {
        match action {
            SessionAction::Pause => {
                self.manual_paused.store(true, Ordering::Release);
                self.takeover.trigger_manual_pause();
            }
            SessionAction::Resume => {
                self.takeover.resume();
                self.manual_paused.store(false, Ordering::Release);
                self.invalidate_pending.store(false, Ordering::Release);
                self.registry.invalidate_all();
                self.visual_store.invalidate_all();
                self.capture_win_rects.clear();
                self.visual_breaker.reset_all();
            }
            SessionAction::Shutdown => {
                self.shutdown_requested.store(true, Ordering::Release);
                self.takeover.wake_worker();
            }
            SessionAction::Status => {
                self.apply_pending_invalidation();
            }
        }
        let snap = self.status_snapshot();
        let (takeover_active, takeover_reason, takeover_events_count, last_freeze_latency_ms) =
            self.takeover.snapshot_status();
        let (takeover_episode_count, takeover_events_in_episode) = self.takeover.episode_counts();
        let takeover_mouse_telemetry = Some(self.takeover.mouse_telemetry());
        DaemonResponse::SessionStatus(SessionStatus {
            daemon_pid: std::process::id(),
            paused: self.is_frozen_or_paused(),
            active_epoch: snap.active_epoch,
            active_snapshot_id: snap.active_snapshot_id,
            live_refs: snap.live_refs,
            tombstoned_refs: snap.tombstoned_refs,
            journal_entries: snap.journal_entries,
            takeover_active,
            takeover_reason,
            takeover_events_count,
            takeover_episode_count,
            takeover_events_in_episode,
            takeover_mouse_telemetry,
            last_freeze_latency_ms,
            watched_hwnds: snap.watched_hwnds,
            policy_profile: snap.policy_profile,
            worker_pid: snap.worker_pid,
            worker_restarts: snap.worker_restarts,
            worker_exhausted: snap.worker_exhausted,
            flight_recorder_enabled: snap.flight_recorder_enabled,
            flight_events_count: snap.flight_events_count,
            hud_enabled: snap.hud_enabled,
            journal_path: snap.journal_path,
            consent_mode: self.config.safety.consent_mode.as_str().to_string(),
            active_session_rules: self.consent_broker.active_rule_count(now_ms()),
        })
    }

    fn handle_act(&mut self, req: ActRequest) -> DaemonResponse {
        self.apply_pending_invalidation();

        if self.is_frozen_or_paused() {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::UserTakeoverActive,
                "session is frozen/paused; resume via session_control before executing actions",
            ));
        }

        let req_hash = IdempotencyJournal::compute_request_hash(&req);
        if let Some(ref key) = req.idempotency_key {
            match self.journal.check(key, &req_hash) {
                Ok(JournalCheck::Replay(receipt)) => return DaemonResponse::Act(receipt),
                Ok(JournalCheck::Proceed) => {}
                Err(e) => return DaemonResponse::Error(e),
            }
        }

        let bound = match self.registry.resolve(&req.ref_id) {
            Ok(b) => b.clone(),
            Err(e) => return DaemonResponse::Error(e),
        };

        let receipt = self.execute_resolved_act(req.clone(), bound, Some(&req_hash));
        DaemonResponse::Act(receipt)
    }

    pub(crate) fn execute_act_receipt(&mut self, req: ActRequest) -> ActionReceipt {
        if self.is_frozen_or_paused() {
            return ActionReceipt {
                status: ActionStatus::Refused,
                ref_id: req.ref_id,
                epoch: self.registry.current_epoch(),
                channel: "none".into(),
                detail: "session is frozen/paused".into(),
                error: Some(WpError::new(
                    ErrorCode::UserTakeoverActive,
                    "session is frozen/paused; user takeover active",
                )),
                witness: None,
                delta_compact: None,
            };
        }

        let req_hash = IdempotencyJournal::compute_request_hash(&req);
        if let Some(ref key) = req.idempotency_key {
            match self.journal.check(key, &req_hash) {
                Ok(JournalCheck::Replay(receipt)) => return receipt,
                Ok(JournalCheck::Proceed) => {}
                Err(e) => {
                    return ActionReceipt {
                        status: ActionStatus::Refused,
                        ref_id: req.ref_id,
                        epoch: self.registry.current_epoch(),
                        channel: "none".into(),
                        detail: e.message.clone(),
                        error: Some(e),
                        witness: None,
                        delta_compact: None,
                    }
                }
            }
        }

        let bound = match self.registry.resolve(&req.ref_id) {
            Ok(b) => b.clone(),
            Err(e) => {
                return ActionReceipt {
                    status: ActionStatus::Refused,
                    ref_id: req.ref_id,
                    epoch: self.registry.current_epoch(),
                    channel: "none".into(),
                    detail: e.message.clone(),
                    error: Some(e),
                    witness: None,
                    delta_compact: None,
                }
            }
        };

        self.execute_resolved_act(req, bound, Some(&req_hash))
    }

    fn execute_resolved_act(
        &mut self,
        req: ActRequest,
        bound: wp_core::identity::BoundRef,
        req_hash: Option<&str>,
    ) -> ActionReceipt {
        // Window-level pre-flight G2 + G7 BEFORE find_live_element / ScrollIntoView.
        let (process_name, title) = match self.preflight_hwnd_read(bound.hwnd) {
            Ok(pt) => pt,
            Err(e) => {
                let safe_err = scrub_wp_error(e);
                return ActionReceipt {
                    status: ActionStatus::Refused,
                    ref_id: bound.ref_id,
                    epoch: bound.epoch,
                    channel: "none".into(),
                    detail: safe_err.message.clone(),
                    error: Some(safe_err),
                    witness: None,
                    delta_compact: None,
                };
            }
        };

        let decision = self.policy.evaluate_act(
            &process_name,
            &title,
            &bound.snapshot_id,
            &bound,
            &req.action,
            req.consent_token.as_deref(),
        );
        if let Err(e) = self.authorize_policy_decision(
            decision,
            req.consent_token.as_deref(),
            PolicyEngine::action_tag(&req.action),
            &bound.ref_id,
            true,
        ) {
            let safe_err = scrub_wp_error(e);
            return ActionReceipt {
                status: ActionStatus::Refused,
                ref_id: bound.ref_id,
                epoch: bound.epoch,
                channel: "none".into(),
                detail: safe_err.message.clone(),
                error: Some(safe_err),
                witness: None,
                delta_compact: None,
            };
        }

        let settle_ms = req.settle_ms.unwrap_or(350).clamp(40, 2000);
        let allow_pointer_fallback =
            req.allow_pointer_fallback || self.config.safety.allow_pointer_fallback_default;
        let wreq = WorkerRequest::ExecuteAction {
            hwnd: bound.hwnd,
            fingerprint: bound.fingerprint.clone(),
            action: req.action.clone(),
            allow_pointer_fallback,
            settle_ms: Some(settle_ms),
            expect: req.expect.clone(),
            force_pointer: req.force_pointer,
        };

        let receipt = match self
            .worker
            .execute(wreq, Duration::from_millis(settle_ms + 2500))
        {
            WorkerResponse::ActionExecuted {
                channel,
                verified_by_readback,
                detail,
                witness,
            } => {
                let expect_unmet = witness
                    .as_ref()
                    .map(|w| w.signals.iter().any(|s| s == "expect_unmet"))
                    .unwrap_or(false);
                let status = if expect_unmet {
                    ActionStatus::Unknown
                } else if verified_by_readback {
                    self.visual_breaker.record_verified_effect(bound.hwnd);
                    ActionStatus::Verified
                } else {
                    ActionStatus::AcceptedUnverified
                };
                ActionReceipt {
                    status,
                    ref_id: bound.ref_id.clone(),
                    epoch: bound.epoch,
                    channel,
                    detail: scrub_secrets(&detail),
                    error: None,
                    witness,
                    delta_compact: None,
                }
            }
            WorkerResponse::Error(err) => {
                let safe_err = scrub_wp_error(err);
                ActionReceipt {
                    status: ActionStatus::Refused,
                    ref_id: bound.ref_id.clone(),
                    epoch: bound.epoch,
                    channel: "none".into(),
                    detail: safe_err.message.clone(),
                    error: Some(safe_err),
                    witness: None,
                    delta_compact: None,
                }
            }
            _ => ActionReceipt {
                status: ActionStatus::Unknown,
                ref_id: bound.ref_id.clone(),
                epoch: bound.epoch,
                channel: "none".into(),
                detail: "unexpected worker response".into(),
                error: None,
                witness: None,
                delta_compact: None,
            },
        };

        if let (Some(ref key), Some(hash)) = (&req.idempotency_key, req_hash) {
            if receipt.status != ActionStatus::Refused {
                let _ = self.journal.record(key, hash, &receipt);
            }
        }
        receipt
    }

    fn handle_inspect_visual(&mut self, req: InspectVisualRequest) -> DaemonResponse {
        self.apply_pending_invalidation();

        let hwnd = match self.preflight_window_read(Some(&req.target)) {
            Ok(h) => h,
            Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
        };

        let effective_stage = if req.stage.is_image_stage() && !req.caller_supports_vision {
            VisualStage::V1Ocr
        } else {
            req.stage
        };

        if let Err(e) = self.visual_breaker.check_allowed(hwnd, effective_stage) {
            return DaemonResponse::Error(scrub_wp_error(e));
        }

        // Fresh non-committing UIA walk for L1 password rects (falls back to empty on opaque windows).
        let password_rects = match self.walk_and_redact(hwnd) {
            Ok((_, nodes)) => collect_password_rects(&nodes),
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::PolicyDenied
                        | ErrorCode::PrivacyAppBlocked
                        | ErrorCode::UipiAccessDenied
                        | ErrorCode::UserTakeoverActive
                ) =>
            {
                return DaemonResponse::Error(scrub_wp_error(e));
            }
            Err(_) => Vec::new(),
        };

        let cap_req = WorkerRequest::CaptureVisual(VisualCaptureRequest {
            hwnd,
            stage: effective_stage,
            roi: req.roi,
            password_rects,
            som_max_edge: self.config.visual.som_max_edge,
            raw_max_edge: self.config.visual.raw_max_edge,
            som_max_marks: self.config.visual.som_max_marks,
            caller_supports_vision: req.caller_supports_vision,
            onnx_sidecar_enabled: self.config.visual.onnx_sidecar_enabled,
            onnx_sidecar_pipe: self.config.visual.onnx_sidecar_pipe.clone(),
            onnx_timeout_ms: self.config.visual.onnx_timeout_ms,
        });
        let timeout = Duration::from_millis(self.config.observe.timeout_ms + 3000);
        let data = match self.worker.execute(cap_req, timeout) {
            WorkerResponse::VisualCaptured(d) => d,
            WorkerResponse::Error(e) => return DaemonResponse::Error(scrub_wp_error(e)),
            _ => {
                return DaemonResponse::Error(WpError::new(
                    ErrorCode::InternalError,
                    "unexpected worker response for CaptureVisual",
                ))
            }
        };

        self.visual_breaker.record_call(data.hwnd, data.stage);
        let cap = self.visual_store.mint_capture_with_meta(
            data.hwnd,
            data.stage,
            data.roi_phys,
            data.roi_dhash,
            data.dpi,
            now_ms(),
            data.marks,
            data.password_rects_phys,
            data.roi_tile_dhashes,
        );
        self.capture_win_rects
            .retain(|cid, _| self.visual_store.contains_capture(cid));
        if let Some(wr) = data.win_rect {
            self.capture_win_rects.insert(cap.capture_id.clone(), wr);
        }

        let mut text = format!(
            "visual cap={} hwnd=0x{:X} stage={} dpi={} roi={},{},{}x{} marks={}\n",
            cap.capture_id,
            cap.hwnd,
            cap.stage.as_str(),
            cap.dpi,
            cap.roi_phys.left,
            cap.roi_phys.top,
            cap.roi_phys.width(),
            cap.roi_phys.height(),
            cap.marks.len()
        );
        for m in &cap.marks {
            let src = m.source.as_deref().unwrap_or("ocr");
            let label = sanitize_label(&m.text, 64);
            text.push_str(&format!(
                "[{}] {} \"{}\" @{},{},{}x{}\n",
                m.id,
                src,
                label,
                m.rect.left,
                m.rect.top,
                m.rect.width(),
                m.rect.height()
            ));
        }
        let max_bytes = req
            .max_bytes
            .unwrap_or(self.config.observe.max_bytes)
            .min(32_768);
        let compact_text = truncate_utf8(&text, max_bytes).to_string();
        let bytes_used = compact_text.len();

        DaemonResponse::InspectVisual(InspectVisualReceipt {
            capture_id: cap.capture_id,
            hwnd: cap.hwnd,
            stage: cap.stage,
            dpi: cap.dpi,
            roi: cap.roi_phys,
            marks: cap.marks,
            compact_text,
            image_b64: data.image_b64,
            image_mime: data.image_mime,
            bytes_used,
            elapsed_ms: data.elapsed_ms,
        })
    }

    fn handle_visual_act(&mut self, req: VisualActRequest) -> DaemonResponse {
        self.apply_pending_invalidation();

        if self.is_frozen_or_paused() {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::UserTakeoverActive,
                "session is frozen/paused; resume via session_control before executing visual actions",
            ));
        }

        let req_hash = IdempotencyJournal::compute_visual_act_hash(&req);
        if let Some(ref key) = req.idempotency_key {
            match self.journal.check(key, &req_hash) {
                Ok(JournalCheck::Replay(receipt)) => return DaemonResponse::Act(receipt),
                Ok(JournalCheck::Proceed) => {}
                Err(e) => return DaemonResponse::Error(e),
            }
        }

        let (hwnd, mark_rect, dhash_rect, mark_dhash, mark_text, ref_label) =
            if let Some(ref mark_id) = req.mark_id {
                match self
                    .visual_store
                    .resolve_mark(&req.capture_id, mark_id, None, now_ms(), None)
                {
                    Ok((cap, mark)) => (
                        cap.hwnd,
                        mark.rect,
                        None,
                        mark.dhash,
                        mark.text.clone(),
                        format!("{}:{}", req.capture_id, mark_id),
                    ),
                    Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
                }
            } else if let Some(rel) = req.rel_point {
                if !self.config.visual.allow_capture_relative_click {
                    return DaemonResponse::Error(WpError::new(
                        ErrorCode::PolicyDenied,
                        "capture-bound relative clicks are disabled in configuration",
                    ));
                }
                match self.visual_store.resolve_relative_point_with_tile(
                    &req.capture_id,
                    rel.x_norm,
                    rel.y_norm,
                    rel.patch_px,
                    None,
                    now_ms(),
                ) {
                    Ok((cap, rect, tile_rect, dhash)) => (
                        cap.hwnd,
                        rect,
                        Some(tile_rect),
                        dhash,
                        format!("rel({:.3},{:.3})", rel.x_norm, rel.y_norm),
                        format!(
                            "{}:rel({:.3},{:.3})",
                            req.capture_id, rel.x_norm, rel.y_norm
                        ),
                    ),
                    Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
                }
            } else {
                return DaemonResponse::Error(WpError::new(
                    ErrorCode::InvalidRequest,
                    "visual act requires 'mark_id' or 'rel_point'",
                ));
            };
        let epoch = self.registry.current_epoch();
        let make_refused = |err: WpError| -> DaemonResponse {
            let safe_err = scrub_wp_error(err);
            DaemonResponse::Act(ActionReceipt {
                status: ActionStatus::Refused,
                ref_id: ref_label.clone(),
                epoch,
                channel: "none".into(),
                detail: safe_err.message.clone(),
                error: Some(safe_err),
                witness: None,
                delta_compact: None,
            })
        };

        if let Err(e) = self.preflight_hwnd_read(hwnd) {
            return make_refused(e);
        }

        if self.policy.profile() == PolicyProfile::Readonly {
            return make_refused(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "visual action '{}' on '{}' is denied under 'readonly' policy profile",
                    PolicyEngine::action_tag(&req.action),
                    ref_label
                ),
            ));
        }

        let hotkey_destructive = match &req.action {
            wp_core::protocol::ActionKind::Hotkey { hotkey } => {
                match self.policy.evaluate_hotkey_guard(hotkey) {
                    Ok(d) => d,
                    Err(e) => return make_refused(e),
                }
            }
            wp_core::protocol::ActionKind::Drag { points, .. } => {
                if points.len() < 2 || points.len() > 256 {
                    return make_refused(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("drag requires 2..=256 points (got {})", points.len()),
                    ));
                }
                false
            }
            wp_core::protocol::ActionKind::Scroll { dx, dy } => {
                if *dx == 0 && *dy == 0 {
                    return make_refused(WpError::new(
                        ErrorCode::InvalidRequest,
                        "scroll requires non-zero dx or dy (120 units = 1 wheel notch)",
                    ));
                }
                if dx.abs() > 2400 || dy.abs() > 2400 {
                    return make_refused(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("scroll delta out of bounds (-2400..=2400): dx={dx}, dy={dy}"),
                    ));
                }
                false
            }
            _ => false,
        };

        if self.policy.profile() == PolicyProfile::Standard
            && self.policy.safety().require_consent_on_destructive
            && (hotkey_destructive
                || self
                    .policy
                    .is_destructive(&Evidence::from_string(mark_text.clone()), &Evidence::Absent))
        {
            let target_key = req.mark_id.as_deref().unwrap_or(ref_label.as_str());
            let expected_scope =
                PolicyEngine::expected_consent_scope(&req.capture_id, target_key, &req.action);
            if req.consent_token.as_deref() != Some(expected_scope.as_str()) {
                let decision = wp_core::policy::PolicyDecision::RequireConsent {
                    reason: format!(
                        "destructive visual action '{}' on '{}' ('{}') requires explicit consent token",
                        PolicyEngine::action_tag(&req.action),
                        ref_label,
                        mark_text
                    ),
                    expected_scope,
                };
                if let Err(e) = self.authorize_policy_decision(
                    decision,
                    req.consent_token.as_deref(),
                    PolicyEngine::action_tag(&req.action),
                    &ref_label,
                    true,
                ) {
                    return make_refused(e);
                }
            }
        }

        if let Err(e) = self.visual_store.consume_capture(&req.capture_id) {
            return DaemonResponse::Error(scrub_wp_error(e));
        }
        let expected_win_rect = self.capture_win_rects.remove(&req.capture_id);

        let settle_ms = req.settle_ms.unwrap_or(250).clamp(40, 2000);
        let wreq = WorkerRequest::ExecuteVisualAction(VisualActionRequest {
            hwnd,
            rect: mark_rect,
            dhash_rect,
            expected_win_rect,
            expected_dhash: mark_dhash,
            max_dhash_distance: self.visual_store.max_dhash_distance(),
            action: req.action.clone(),
            settle_ms: Some(settle_ms),
            expect: req.expect.clone(),
        });

        let receipt = match self
            .worker
            .execute(wreq, Duration::from_millis(settle_ms + 3000))
        {
            WorkerResponse::ActionExecuted {
                channel,
                verified_by_readback,
                detail,
                witness,
            } => {
                let expect_unmet = witness
                    .as_ref()
                    .map(|w| w.signals.iter().any(|s| s == "expect_unmet"))
                    .unwrap_or(false);
                let status = if expect_unmet {
                    ActionStatus::Unknown
                } else if verified_by_readback {
                    self.visual_breaker.record_verified_effect(hwnd);
                    ActionStatus::Verified
                } else {
                    ActionStatus::AcceptedUnverified
                };
                ActionReceipt {
                    status,
                    ref_id: ref_label,
                    epoch,
                    channel,
                    detail: scrub_secrets(&detail),
                    error: None,
                    witness,
                    delta_compact: None,
                }
            }
            WorkerResponse::Error(err) => {
                let safe_err = scrub_wp_error(err);
                ActionReceipt {
                    status: ActionStatus::Refused,
                    ref_id: ref_label,
                    epoch,
                    channel: "none".into(),
                    detail: safe_err.message.clone(),
                    error: Some(safe_err),
                    witness: None,
                    delta_compact: None,
                }
            }
            _ => ActionReceipt {
                status: ActionStatus::Unknown,
                ref_id: ref_label,
                epoch,
                channel: "none".into(),
                detail: "unexpected worker response".into(),
                error: None,
                witness: None,
                delta_compact: None,
            },
        };

        if let Some(ref key) = req.idempotency_key {
            if receipt.status != ActionStatus::Refused {
                let _ = self.journal.record(key, &req_hash, &receipt);
            }
        }
        DaemonResponse::Act(receipt)
    }

    fn handle_window_action(&mut self, req: WindowActionRequest) -> DaemonResponse {
        self.apply_pending_invalidation();

        if self.is_frozen_or_paused() {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::UserTakeoverActive,
                "session is frozen/paused; resume via session_control before window actions",
            ));
        }

        let (hwnd, ref_label) = if let Some(ref rid) = req.ref_id {
            let bound = match self.registry.resolve(rid) {
                Ok(b) => b.clone(),
                Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
            };
            (bound.hwnd, bound.ref_id)
        } else if let Some(ref target) = req.target {
            let h = match self.preflight_window_read(Some(target)) {
                Ok(h) => h,
                Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
            };
            (h, format!("window:0x{h:x}"))
        } else {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::InvalidRequest,
                "window action requires 'hwnd', 'title_contains', 'foreground': true, or 'ref_id'",
            ));
        };

        let req_hash = IdempotencyJournal::compute_window_action_hash(&req, hwnd);
        if let Some(ref key) = req.idempotency_key {
            match self.journal.check(key, &req_hash) {
                Ok(JournalCheck::Replay(receipt)) => return DaemonResponse::Act(receipt),
                Ok(JournalCheck::Proceed) => {}
                Err(e) => return DaemonResponse::Error(e),
            }
        }

        let epoch = self.registry.current_epoch();
        let make_refused = |err: WpError| -> DaemonResponse {
            let safe_err = scrub_wp_error(err);
            DaemonResponse::Act(ActionReceipt {
                status: ActionStatus::Refused,
                ref_id: ref_label.clone(),
                epoch,
                channel: "none".into(),
                detail: safe_err.message.clone(),
                error: Some(safe_err),
                witness: None,
                delta_compact: None,
            })
        };

        let (process_name, title) = match self.preflight_hwnd_read(hwnd) {
            Ok(pt) => pt,
            Err(e) => return make_refused(e),
        };

        if let Err(e) = self
            .policy
            .evaluate_window_action(
                &process_name,
                &title,
                hwnd,
                req.action,
                req.consent_token.as_deref(),
            )
            .into_result()
        {
            return make_refused(e);
        }

        let settle_ms = req.settle_ms.unwrap_or(120).clamp(40, 2000);
        let default_wait = match req.action {
            WindowActionKind::Close => 800,
            WindowActionKind::CloseTab => 400,
        };
        let wait_closed_ms = req.wait_closed_ms.unwrap_or(default_wait).clamp(40, 3000);
        let timeout = Duration::from_millis(wait_closed_ms + settle_ms + 1500);

        let receipt = match self.worker.execute(
            WorkerRequest::WindowAction {
                hwnd,
                action: req.action,
                settle_ms: Some(settle_ms),
                wait_closed_ms: Some(wait_closed_ms),
            },
            timeout,
        ) {
            WorkerResponse::ActionExecuted {
                channel,
                verified_by_readback,
                detail,
                witness,
            } => {
                let status = if verified_by_readback {
                    ActionStatus::Verified
                } else {
                    ActionStatus::AcceptedUnverified
                };
                ActionReceipt {
                    status,
                    ref_id: ref_label,
                    epoch,
                    channel,
                    detail: scrub_secrets(&detail),
                    error: None,
                    witness,
                    delta_compact: None,
                }
            }
            WorkerResponse::Error(err) => {
                let safe_err = scrub_wp_error(err);
                ActionReceipt {
                    status: ActionStatus::Refused,
                    ref_id: ref_label,
                    epoch,
                    channel: "none".into(),
                    detail: safe_err.message.clone(),
                    error: Some(safe_err),
                    witness: None,
                    delta_compact: None,
                }
            }
            _ => ActionReceipt {
                status: ActionStatus::Unknown,
                ref_id: ref_label,
                epoch,
                channel: "none".into(),
                detail: "unexpected worker response".into(),
                error: None,
                witness: None,
                delta_compact: None,
            },
        };

        if let Some(ref key) = req.idempotency_key {
            if receipt.status != ActionStatus::Refused {
                let _ = self.journal.record(key, &req_hash, &receipt);
            }
        }
        DaemonResponse::Act(receipt)
    }
}

#[cfg(test)]
mod flight_daemon_tests {
    use super::*;
    use wp_core::protocol::{ChannelKind, ChannelResponse};

    struct ChannelSecretMockWorker;

    impl WorkerClient for ChannelSecretMockWorker {
        fn execute(&self, req: WorkerRequest, _timeout: Duration) -> WorkerResponse {
            match req {
                WorkerRequest::Channel { .. } => WorkerResponse::Channel(ChannelResponse {
                    channel: ChannelKind::Sys,
                    ok: true,
                    summary: "ok sk-test1234567890abcdefghijklmnop".into(),
                    data: serde_json::json!({
                        "tail": "line1\nkey=sk-test1234567890abcdefghijklmnop",
                        "password": "secret_value"
                    }),
                    elapsed_ms: 1.0,
                }),
                _ => WorkerResponse::Error(WpError::new(ErrorCode::RefNotFound, "not found")),
            }
        }
    }

    #[test]
    fn daemon_flight_recorder_scrubs_channel_data_and_auto_exports_on_failure() {
        let tmp_dir =
            std::env::temp_dir().join(format!("wp_daemon_flight_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let mut cfg = RuntimeConfig::default();
        cfg.flight_recorder.output_dir = Some(tmp_dir.to_string_lossy().to_string());
        let frozen = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ModifierTracker::new());
        let (_w, wake) =
            InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
        let tk = Arc::new(TakeoverController::new(250, 40, frozen, tracker, wake));
        let journal = IdempotencyJournal::open_in_memory().unwrap();
        let mut eng =
            DaemonEngine::with_worker(journal, cfg, Box::new(ChannelSecretMockWorker), tk);

        // Disabled by default -> status shows false and 0 events.
        let DaemonResponse::SessionStatus(st0) = eng.handle(DaemonRequest::SessionControl {
            action: SessionAction::Status,
        }) else {
            panic!("expected SessionStatus");
        };
        assert!(!st0.flight_recorder_enabled);
        assert_eq!(st0.flight_events_count, 0);

        // ChannelOp scrubs ChannelResponse.data even when flight recorder is off.
        let DaemonResponse::ChannelOp(ch) = eng.handle(DaemonRequest::ChannelOp(
            ChannelOpRequest::new(ChannelRequest::Sys(SysOp::ListProcesses)),
        )) else {
            panic!("expected ChannelOp");
        };
        assert_eq!(ch.data["password"], "[REDACTED:SECRET]");
        assert!(!ch.data["tail"].as_str().unwrap().contains("sk-test"));

        // Enable flight recorder -> failure auto-exports zip to output_dir.
        let DaemonResponse::FlightRecord(en) = eng.handle(DaemonRequest::FlightRecord {
            action: FlightRecordAction::Enable,
            out_path: None,
        }) else {
            panic!("expected FlightRecord");
        };
        assert!(en.enabled);

        let DaemonResponse::Error(err) = eng.handle(DaemonRequest::Act(ActRequest {
            ref_id: "missing_ref".into(),
            action: wp_core::protocol::ActionKind::Click,
            idempotency_key: None,
            allow_pointer_fallback: false,
            expect: None,
            settle_ms: None,
            consent_token: None,
            force_pointer: false,
        })) else {
            panic!("expected Error");
        };
        assert_eq!(err.code, ErrorCode::RefNotFound);

        let zips: Vec<_> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("zip"))
            .collect();
        assert_eq!(zips.len(), 1);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
