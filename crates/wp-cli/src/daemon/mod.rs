//! Persistent `wp-daemon` engine: 4-tier policy enforcement, 3-layer PII redaction,
//! semantic `diff`, `EffectWitness` dispatch, `batch`/`wait_for`, and takeover control.

mod batch_wait;
pub mod ipc;
pub mod takeover_win32;
#[cfg(test)]
mod tests;

pub use ipc::{call_or_spawn_daemon, default_journal_path, default_pipe_name, run_daemon_server};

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
use wp_core::identity::RefRegistry;
use wp_core::journal::{IdempotencyJournal, JournalCheck};
use wp_core::pack::{
    compute_uia_quality_score, count_raw_nodes, filter_nodes, fold_and_assign_refs,
    fold_raw_nodes, format_compact_line, pack_compact, sanitize_label, truncate_utf8,
};
use wp_core::policy::{PolicyEngine, PolicyProfile};
use wp_core::protocol::{
    ActRequest, ActionReceipt, CdpOp, ChannelRequest, DaemonRequest, DaemonResponse, ExcelOp,
    FlatNode, InspectVisualReceipt, InspectVisualRequest, ObserveMode, ObserveReceipt,
    QueryReceipt, Rect, SessionAction, SessionStatus, SysOp, VisualActRequest,
    VisualActionRequest, VisualCaptureRequest, WindowSummary, WindowTarget, WorkerRequest,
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
}

/// Core stateful engine owned by `wp-daemon` (also usable directly for in-process testing).
pub struct DaemonEngine {
    worker: Box<dyn WorkerClient>,
    registry: RefRegistry,
    journal: IdempotencyJournal,
    config: RuntimeConfig,
    policy: PolicyEngine,
    takeover: Arc<TakeoverController>,
    manual_paused: Arc<AtomicBool>,
    shutdown_requested: Arc<AtomicBool>,
    invalidate_pending: Arc<AtomicBool>,
    window_meta: HashMap<u64, (String, String)>,
    watched_hwnds: Vec<u64>,
    visual_store: VisualCaptureStore,
    capture_win_rects: HashMap<String, Rect>,
    visual_breaker: VisualCircuitBreaker,
}

impl DaemonEngine {
    pub fn new(journal_path: PathBuf) -> Result<Self, WpError> {
        Self::with_config(journal_path, RuntimeConfig::load_default())
    }

    pub fn with_config(journal_path: PathBuf, config: RuntimeConfig) -> Result<Self, WpError> {
        let journal = IdempotencyJournal::open(journal_path)?;
        let policy = PolicyEngine::from_config(&config);
        let frozen = Arc::new(AtomicBool::new(false));
        let modifier_tracker = Arc::new(ModifierTracker::new());
        let use_isolated = config.worker.isolated_worker
            && std::env::var_os("WINPERCEPT_IN_PROCESS_WORKER").is_none();
        let (worker, wake): (Box<dyn WorkerClient>, WorkerWakeHandle) = if use_isolated {
            let (w, wk) = ProcessWorker::spawn_with_control(
                Arc::clone(&frozen),
                Arc::clone(&modifier_tracker),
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
        Ok(Self {
            worker,
            registry: RefRegistry::new(),
            journal,
            config,
            policy,
            takeover,
            manual_paused: Arc::new(AtomicBool::new(false)),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            invalidate_pending: Arc::new(AtomicBool::new(false)),
            window_meta: HashMap::new(),
            watched_hwnds: Vec::new(),
            visual_store,
            capture_win_rects: HashMap::new(),
            visual_breaker,
        })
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
        Self {
            worker,
            registry: RefRegistry::new(),
            journal,
            config,
            policy,
            takeover,
            manual_paused: Arc::new(AtomicBool::new(false)),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            invalidate_pending: Arc::new(AtomicBool::new(false)),
            window_meta: HashMap::new(),
            watched_hwnds: Vec::new(),
            visual_store,
            capture_win_rects: HashMap::new(),
            visual_breaker,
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
        }
    }

    pub(crate) fn ensure_watched(&mut self, hwnd: u64) {
        if hwnd == 0 {
            return;
        }
        if let WorkerResponse::WatchUpdated { watched_hwnds } = self
            .worker
            .execute(WorkerRequest::WatchWindow { hwnd }, Duration::from_millis(800))
        {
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
        match self
            .worker
            .execute(WorkerRequest::CheckWindowGates { hwnd }, Duration::from_secs(2))
        {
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
                self.policy.evaluate_read(&process_name, &title).into_result()?;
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
                self.window_meta
                    .insert(window.hwnd, (window.process_name.clone(), window.title.clone()));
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

    pub fn handle(&mut self, req: DaemonRequest) -> DaemonResponse {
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
            } => self.handle_observe(target, max_bytes, max_nodes, mode),
            DaemonRequest::Query {
                snapshot_id,
                filter,
            } => self.handle_query(snapshot_id, filter),
            DaemonRequest::Act(act_req) => self.handle_act(act_req),
            DaemonRequest::Batch(batch_req) => batch_wait::handle_batch(self, batch_req),
            DaemonRequest::WaitFor(wf_req) => batch_wait::handle_wait_for(self, wf_req),
            DaemonRequest::SessionControl { action } => self.handle_session_control(action),
            DaemonRequest::ChannelOp(ch_req) => self.handle_channel_op(ch_req),
            DaemonRequest::InspectVisual(vis_req) => self.handle_inspect_visual(vis_req),
            DaemonRequest::VisualAct(va_req) => self.handle_visual_act(va_req),
        }
    }

    fn is_mutating_channel_op(req: &ChannelRequest) -> bool {
        matches!(
            req,
            ChannelRequest::Sys(SysOp::SetClipboardText { .. })
                | ChannelRequest::Excel(ExcelOp::WriteCell { .. } | ExcelOp::WriteRange { .. })
                | ChannelRequest::Cdp(CdpOp::ClickSelector { .. } | CdpOp::SetValueSelector { .. })
        )
    }

    fn handle_channel_op(&mut self, req: ChannelRequest) -> DaemonResponse {
        let mutating = Self::is_mutating_channel_op(&req);
        if mutating && self.is_frozen_or_paused() {
            let _ = self.takeover.measure_freeze_latency();
            return DaemonResponse::Error(WpError::new(
                ErrorCode::UserTakeoverActive,
                "session is frozen/paused; resume via session_control before mutating channel operations",
            ));
        }

        if mutating && self.policy.profile() == PolicyProfile::Readonly {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::PolicyDenied,
                "mutating channel operation denied under 'readonly' policy profile",
            ));
        }

        match self
            .worker
            .execute(WorkerRequest::Channel { req }, Duration::from_secs(6))
        {
            WorkerResponse::Channel(mut resp) => {
                resp.summary = scrub_secrets(&resp.summary);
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

        let walk_req = WorkerRequest::WalkWindow {
            target: WindowTarget::Hwnd(hwnd),
            max_visited: cfg.max_visited,
            max_depth: cfg.max_depth,
            timeout_ms: cfg.timeout_ms,
        };
        let (mut window, mut root, timed_out, elapsed_ms) = match self
            .worker
            .execute(walk_req, Duration::from_millis(cfg.timeout_ms + 1000))
        {
            WorkerResponse::WindowTree {
                window,
                root,
                visited: _,
                timed_out,
                elapsed_ms,
            } => (window, root, timed_out, elapsed_ms),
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

        self.window_meta
            .insert(window.hwnd, (window.process_name.clone(), window.title.clone()));
        self.ensure_watched(window.hwnd);

        // Synchronous 3-layer PII redaction BEFORE commit, pack, or diff.
        redact_window_summary(&mut window, false);
        redact_raw_node(&mut root);

        let raw_nodes = count_raw_nodes(&root);
        let next_snap = format!("snap_{}_{:x}", self.registry.current_epoch() + 1, window.hwnd);
        let provisional_quality = if mode == ObserveMode::Full {
            0.0
        } else {
            0.0
        };
        let _ = provisional_quality;

        if mode == ObserveMode::Diff {
            let mut diff_cfg = self.config.diff.clone();
            if let Some(mb) = max_bytes {
                diff_cfg.max_bytes = diff_cfg.max_bytes.min(mb.clamp(256, 32_768));
            }
            let header = format!(
                "snap={} win=\"{}\" [hwnd=0x{:X} dpi={}({}) mode=diff timed_out={}]",
                next_snap,
                window.title,
                window.hwnd,
                window.dpi,
                window.awareness,
                timed_out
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

        let Some((hwnd, active_id, nodes)) = self.registry.nodes_for_snapshot(snapshot_id.as_deref())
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
            last_freeze_latency_ms,
            watched_hwnds: snap.watched_hwnds,
            policy_profile: snap.policy_profile,
            worker_pid: snap.worker_pid,
            worker_restarts: snap.worker_restarts,
        })
    }

    fn handle_act(&mut self, req: ActRequest) -> DaemonResponse {
        self.apply_pending_invalidation();

        if self.is_frozen_or_paused() {
            let _ = self.takeover.measure_freeze_latency();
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
            let _ = self.takeover.measure_freeze_latency();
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

        if let Err(e) = self
            .policy
            .evaluate_act(
                &process_name,
                &title,
                &bound.snapshot_id,
                &bound,
                &req.action,
                req.consent_token.as_deref(),
            )
            .into_result()
        {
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
        let cap = self.visual_store.mint_capture(
            data.hwnd,
            data.stage,
            data.roi_phys,
            data.roi_dhash,
            data.dpi,
            now_ms(),
            data.marks,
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
            let _ = self.takeover.measure_freeze_latency();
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

        let (hwnd, mark_rect, mark_dhash, mark_text) = match self.visual_store.resolve_mark(
            &req.capture_id,
            &req.mark_id,
            None,
            now_ms(),
            None,
        ) {
            Ok((cap, mark)) => (cap.hwnd, mark.rect, mark.dhash, mark.text.clone()),
            Err(e) => return DaemonResponse::Error(scrub_wp_error(e)),
        };

        let ref_label = format!("{}:{}", req.capture_id, req.mark_id);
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

        if self.policy.profile() == PolicyProfile::Standard
            && self.policy.safety().require_consent_on_destructive
            && self
                .policy
                .is_destructive(&Evidence::from_string(mark_text.clone()), &Evidence::Absent)
        {
            let expected_scope = format!(
                "{}:{}:{}",
                req.capture_id,
                req.mark_id,
                PolicyEngine::action_tag(&req.action)
            );
            if req.consent_token.as_deref() != Some(expected_scope.as_str()) {
                return make_refused(
                    WpError::new(
                        ErrorCode::ConsentRequired,
                        format!(
                            "destructive visual action '{}' on '{}' ('{}') requires explicit consent token",
                            PolicyEngine::action_tag(&req.action),
                            ref_label,
                            mark_text
                        ),
                    )
                    .with_details(format!("expected_consent_token={expected_scope}")),
                );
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
}
