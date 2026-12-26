//! Sequential stop-on-error `batch` executor and event-driven `wait_for` engine.

use super::{scrub_wp_error, DaemonEngine};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use wp_core::diff::compute_diff;
use wp_core::error::{ActionStatus, ErrorCode, WpError};
use wp_core::evidence::Evidence;
use wp_core::identity::{fingerprint_score, RefRegistry};
use wp_core::journal::{BatchJournalCheck, IdempotencyJournal};
use wp_core::pack::{filter_nodes, truncate_utf8};
use wp_core::protocol::{
    BatchReceipt, BatchRequest, BatchStep, BatchStepResult, DaemonResponse, FlatNode,
    WaitCondition, WaitForReceipt, WaitForRequest, WindowSummary, WindowTarget, WorkerRequest,
    WorkerResponse,
};

const DEFAULT_BATCH_MAX_STEPS: usize = 12;
const HARD_BATCH_MAX_STEPS: usize = 20;
const DEFAULT_WAIT_TIMEOUT_MS: u64 = 3000;
const WAIT_UIA_FALLBACK_POLL_MS: u64 = 400;
const WAIT_WINDOW_FALLBACK_POLL_MS: u64 = 200;

fn condition_name(cond: &WaitCondition) -> &'static str {
    match cond {
        WaitCondition::WindowOpen { .. } => "window_open",
        WaitCondition::WindowClosed { .. } => "window_closed",
        WaitCondition::ControlAppear { .. } => "control_appear",
        WaitCondition::ControlDisappear { .. } => "control_disappear",
        WaitCondition::ControlEnabled { .. } => "control_enabled",
        WaitCondition::ValueChanged { .. } => "value_changed",
        WaitCondition::UiIdle { .. } => "ui_idle",
    }
}

fn match_window_target(win: &WindowSummary, target: &WindowTarget) -> bool {
    match target {
        WindowTarget::Hwnd(h) => win.hwnd == *h,
        WindowTarget::TitleContains(needle) => {
            let n = needle.to_lowercase();
            win.title.to_lowercase().contains(&n) || win.class_name.to_lowercase().contains(&n)
        }
        WindowTarget::Foreground => win.is_foreground,
    }
}

fn node_matches_bound(bound: &wp_core::identity::BoundRef, node: &FlatNode) -> bool {
    if let Some(rid) = bound.fingerprint.runtime_id.as_known() {
        if !rid.is_empty() && node.fingerprint.runtime_id.as_known() == Some(rid) {
            return true;
        }
    }
    fingerprint_score(&bound.fingerprint, &node.fingerprint) >= 75
}

fn find_existing_ref_for_node(
    registry: &RefRegistry,
    hwnd: u64,
    node: &FlatNode,
) -> Option<String> {
    let base = registry.baseline_nodes(hwnd)?;
    if let Some(rid) = node.fingerprint.runtime_id.as_known() {
        if !rid.is_empty() {
            if let Some(m) = base
                .iter()
                .find(|b| b.fingerprint.runtime_id.as_known() == Some(rid))
            {
                return Some(m.ref_id.clone());
            }
        }
    }
    base.iter()
        .find(|b| fingerprint_score(&b.fingerprint, &node.fingerprint) >= 75)
        .map(|b| b.ref_id.clone())
}

fn takeover_wait_receipt(
    engine: &DaemonEngine,
    cond: &str,
    elapsed_ms: u64,
    in_flight: bool,
) -> WaitForReceipt {
    let lat = if in_flight {
        engine.takeover_controller().measure_freeze_latency()
    } else {
        engine.takeover_controller().last_freeze_latency_ms()
    };
    WaitForReceipt {
        satisfied: false,
        elapsed_ms,
        condition: cond.to_string(),
        matched_ref_id: None,
        freeze_latency_ms: lat,
        error: Some(WpError::new(
            ErrorCode::UserTakeoverActive,
            "wait_for aborted immediately: user takeover active",
        )),
    }
}

fn wait_events_slice(
    engine: &DaemonEngine,
    hwnd: u64,
    since_seq: u64,
    slice_ms: u64,
) -> (u64, bool, bool) {
    let wreq = WorkerRequest::WaitForEvents {
        hwnd,
        since_seq,
        timeout_ms: slice_ms,
    };
    match engine
        .worker_client()
        .execute(wreq, Duration::from_millis(slice_ms + 1500))
    {
        WorkerResponse::Events {
            events,
            latest_seq,
            aborted_by_takeover,
            ..
        } => (latest_seq, !events.is_empty(), aborted_by_takeover),
        _ => (since_seq, false, engine.is_frozen_or_paused()),
    }
}

pub(crate) fn eval_wait_for_inner(
    engine: &mut DaemonEngine,
    req: WaitForRequest,
) -> Result<WaitForReceipt, WpError> {
    engine.apply_pending_invalidation();
    let cond_label = condition_name(&req.condition).to_string();
    let start = Instant::now();

    if engine.is_frozen_or_paused() {
        return Ok(takeover_wait_receipt(engine, &cond_label, 0, false));
    }

    let timeout_ms = req
        .timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .clamp(50, 30_000);
    let deadline = start + Duration::from_millis(timeout_ms);

    // Pre-flight & setup depending on condition kind
    let mut watched_hwnd = 0u64;
    let mut baseline_value: Evidence<String> = Evidence::Absent;
    let mut baseline_name: Evidence<String> = Evidence::Absent;

    match &req.condition {
        WaitCondition::WindowOpen { .. } | WaitCondition::WindowClosed { .. } => {}
        WaitCondition::ControlAppear { .. } | WaitCondition::UiIdle { .. } => {
            watched_hwnd = engine.preflight_window_read(req.target.as_ref())?;
        }
        WaitCondition::ControlDisappear { ref_id, filter } => {
            if let Some(rid) = ref_id {
                let bound = engine.registry().resolve(rid)?.clone();
                engine.preflight_hwnd_read(bound.hwnd)?;
                watched_hwnd = bound.hwnd;
            } else if filter.is_some() {
                watched_hwnd = engine.preflight_window_read(req.target.as_ref())?;
            } else {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    "control_disappear requires ref_id or filter",
                ));
            }
        }
        WaitCondition::ControlEnabled { ref_id } => {
            let bound = engine.registry().resolve(ref_id)?.clone();
            engine.preflight_hwnd_read(bound.hwnd)?;
            watched_hwnd = bound.hwnd;
        }
        WaitCondition::ValueChanged { ref_id, .. } => {
            let bound = engine.registry().resolve(ref_id)?.clone();
            engine.preflight_hwnd_read(bound.hwnd)?;
            watched_hwnd = bound.hwnd;
            if let Some(base) = engine.registry().baseline_nodes(watched_hwnd) {
                if let Some(bnode) = base.iter().find(|n| n.ref_id == bound.ref_id) {
                    baseline_value = bnode.value.clone();
                    baseline_name = bnode.name.clone();
                }
            }
        }
    }

    if watched_hwnd != 0 {
        let _ = engine.ensure_watched(watched_hwnd);
    }

    // Initialize event sequence cursor
    let (mut since_seq, _, aborted0) = wait_events_slice(engine, watched_hwnd, u64::MAX, 0);
    if aborted0 || engine.is_frozen_or_paused() {
        return Ok(takeover_wait_receipt(
            engine,
            &cond_label,
            start.elapsed().as_millis() as u64,
            true,
        ));
    }

    if let WaitCondition::UiIdle { quiet_ms } = &req.condition {
        let quiet = (*quiet_ms).clamp(40, 5000);
        let mut quiet_start = Instant::now();
        loop {
            if engine.is_frozen_or_paused()
                || engine.invalidate_pending_flag().load(Ordering::Acquire)
            {
                return Ok(takeover_wait_receipt(
                    engine,
                    &cond_label,
                    start.elapsed().as_millis() as u64,
                    true,
                ));
            }
            let now = Instant::now();
            if quiet_start.elapsed().as_millis() as u64 >= quiet {
                return Ok(WaitForReceipt {
                    satisfied: true,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    condition: cond_label,
                    matched_ref_id: None,
                    freeze_latency_ms: None,
                    error: None,
                });
            }
            if now >= deadline {
                break;
            }
            let quiet_rem = quiet.saturating_sub(quiet_start.elapsed().as_millis() as u64);
            let total_rem = deadline.saturating_duration_since(now).as_millis() as u64;
            let slice = quiet_rem.min(total_rem).max(1);
            let (next_seq, got_events, aborted) =
                wait_events_slice(engine, watched_hwnd, since_seq, slice);
            since_seq = next_seq;
            if aborted || engine.is_frozen_or_paused() {
                return Ok(takeover_wait_receipt(
                    engine,
                    &cond_label,
                    start.elapsed().as_millis() as u64,
                    true,
                ));
            }
            if got_events {
                quiet_start = Instant::now();
            }
        }
        return Ok(WaitForReceipt {
            satisfied: false,
            elapsed_ms: start.elapsed().as_millis() as u64,
            condition: cond_label,
            matched_ref_id: None,
            freeze_latency_ms: None,
            error: Some(WpError::new(
                ErrorCode::WorkerTimeout,
                format!("wait_for ui_idle timed out after {timeout_ms}ms"),
            )),
        });
    }

    let fallback_poll_ms = if watched_hwnd == 0 {
        WAIT_WINDOW_FALLBACK_POLL_MS
    } else {
        WAIT_UIA_FALLBACK_POLL_MS
    };
    let mut last_poll_at = Instant::now();
    let mut should_eval = true;

    loop {
        if engine.is_frozen_or_paused() || engine.invalidate_pending_flag().load(Ordering::Acquire)
        {
            return Ok(takeover_wait_receipt(
                engine,
                &cond_label,
                start.elapsed().as_millis() as u64,
                true,
            ));
        }

        if should_eval {
            last_poll_at = Instant::now();

            let check_res: Result<Option<Option<String>>, WpError> = match &req.condition {
                WaitCondition::WindowOpen { target } => {
                    let wins = engine.list_raw_windows()?;
                    if let Some(w) = wins.into_iter().find(|w| match_window_target(w, target)) {
                        engine.preflight_hwnd_read(w.hwnd)?;
                        Ok(Some(None))
                    } else {
                        Ok(None)
                    }
                }
                WaitCondition::WindowClosed { target } => {
                    let wins = engine.list_raw_windows()?;
                    if wins.iter().any(|w| match_window_target(w, target)) {
                        Ok(None)
                    } else {
                        Ok(Some(None))
                    }
                }
                WaitCondition::ControlAppear { filter } => {
                    let (_, fresh) = engine.walk_and_redact(watched_hwnd)?;
                    let hits = filter_nodes(&fresh, filter);
                    if let Some(first) = hits.first() {
                        let existing =
                            find_existing_ref_for_node(engine.registry(), watched_hwnd, first);
                        Ok(Some(existing))
                    } else {
                        Ok(None)
                    }
                }
                WaitCondition::ControlDisappear { ref_id, filter } => {
                    let (_, fresh) = engine.walk_and_redact(watched_hwnd)?;
                    let gone = if let Some(rid) = ref_id {
                        let bound = engine.registry().resolve(rid)?;
                        !fresh.iter().any(|n| node_matches_bound(bound, n))
                    } else if let Some(f) = filter {
                        filter_nodes(&fresh, f).is_empty()
                    } else {
                        false
                    };
                    if gone {
                        Ok(Some(ref_id.clone()))
                    } else {
                        Ok(None)
                    }
                }
                WaitCondition::ControlEnabled { ref_id } => {
                    let bound = engine.registry().resolve(ref_id)?.clone();
                    let (_, fresh) = engine.walk_and_redact(watched_hwnd)?;
                    match RefRegistry::match_fresh(&bound, &fresh) {
                        Ok(node) if node.is_enabled => Ok(Some(Some(bound.ref_id))),
                        _ => Ok(None),
                    }
                }
                WaitCondition::ValueChanged { ref_id, expected } => {
                    let bound = engine.registry().resolve(ref_id)?.clone();
                    let (_, fresh) = engine.walk_and_redact(watched_hwnd)?;
                    match RefRegistry::match_fresh(&bound, &fresh) {
                        Ok(node) => {
                            let matched = if let Some(exp) = expected {
                                node.value.as_known().map(|v| v == exp).unwrap_or(false)
                                    || (node.value.is_absent()
                                        && node.name.as_known().map(|n| n == exp).unwrap_or(false))
                            } else {
                                node.value != baseline_value
                                    || (node.value.is_absent()
                                        && baseline_value.is_absent()
                                        && node.name != baseline_name)
                            };
                            if matched {
                                Ok(Some(Some(bound.ref_id)))
                            } else {
                                Ok(None)
                            }
                        }
                        _ => Ok(None),
                    }
                }
                WaitCondition::UiIdle { .. } => unreachable!(),
            };

            if engine.is_frozen_or_paused()
                || engine.invalidate_pending_flag().load(Ordering::Acquire)
            {
                return Ok(takeover_wait_receipt(
                    engine,
                    &cond_label,
                    start.elapsed().as_millis() as u64,
                    true,
                ));
            }

            match check_res {
                Ok(Some(matched_ref_id)) => {
                    return Ok(WaitForReceipt {
                        satisfied: true,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        condition: cond_label,
                        matched_ref_id,
                        freeze_latency_ms: None,
                        error: None,
                    });
                }
                Ok(None) => {}
                Err(e) => return Err(scrub_wp_error(e)),
            }
        }

        let now = Instant::now();
        if now >= deadline {
            return Ok(WaitForReceipt {
                satisfied: false,
                elapsed_ms: start.elapsed().as_millis() as u64,
                condition: cond_label.clone(),
                matched_ref_id: None,
                freeze_latency_ms: None,
                error: Some(WpError::new(
                    ErrorCode::WorkerTimeout,
                    format!("wait_for '{cond_label}' timed out after {timeout_ms}ms"),
                )),
            });
        }

        let poll_rem = fallback_poll_ms
            .saturating_sub(last_poll_at.elapsed().as_millis() as u64)
            .max(1);
        let total_rem = (deadline.saturating_duration_since(now).as_millis() as u64).max(1);
        let slice = total_rem.min(poll_rem);
        let (next_seq, got_events, aborted) =
            wait_events_slice(engine, watched_hwnd, since_seq, slice);
        since_seq = next_seq;
        if aborted
            || engine.is_frozen_or_paused()
            || engine.invalidate_pending_flag().load(Ordering::Acquire)
        {
            return Ok(takeover_wait_receipt(
                engine,
                &cond_label,
                start.elapsed().as_millis() as u64,
                true,
            ));
        }
        should_eval =
            got_events || last_poll_at.elapsed() >= Duration::from_millis(fallback_poll_ms);
    }
}

pub(crate) fn handle_wait_for(engine: &mut DaemonEngine, req: WaitForRequest) -> DaemonResponse {
    match eval_wait_for_inner(engine, req) {
        Ok(receipt) => DaemonResponse::WaitFor(receipt),
        Err(err) => DaemonResponse::Error(scrub_wp_error(err)),
    }
}

pub(crate) fn handle_batch(engine: &mut DaemonEngine, req: BatchRequest) -> DaemonResponse {
    engine.apply_pending_invalidation();

    if engine.is_frozen_or_paused() {
        let lat = engine.takeover_controller().last_freeze_latency_ms();
        return DaemonResponse::Batch(BatchReceipt {
            status: ActionStatus::Refused,
            total_steps: req.steps.len(),
            completed_steps: 0,
            failed_step_index: Some(0),
            step_results: Vec::new(),
            error: Some(WpError::new(
                ErrorCode::UserTakeoverActive,
                "batch aborted: user takeover or manual pause active",
            )),
            freeze_latency_ms: lat,
            delta_compact: None,
        });
    }

    let cap = req
        .max_steps
        .unwrap_or(DEFAULT_BATCH_MAX_STEPS)
        .clamp(1, HARD_BATCH_MAX_STEPS);
    if req.steps.is_empty() || req.steps.len() > cap {
        return DaemonResponse::Error(WpError::new(
            ErrorCode::InvalidRequest,
            format!(
                "batch steps count {} outside allowed range 1..={cap}",
                req.steps.len()
            ),
        ));
    }

    let batch_hash = IdempotencyJournal::compute_batch_hash(&req);
    if let Some(ref key) = req.idempotency_key {
        match engine.journal().check_batch(key, &batch_hash) {
            Ok(BatchJournalCheck::Replay(receipt)) => return DaemonResponse::Batch(receipt),
            Ok(BatchJournalCheck::Proceed) => {}
            Err(e) => return DaemonResponse::Error(e),
        }
    }

    let total_steps = req.steps.len();
    let mut step_results = Vec::with_capacity(total_steps);
    let mut completed_steps = 0usize;
    let mut failed_step_index: Option<usize> = None;
    let mut first_error: Option<WpError> = None;
    let mut freeze_latency_ms: Option<f64> = None;
    let mut overall_status = ActionStatus::Verified;
    let mut last_act_hwnd: Option<u64> = None;

    for (idx, step) in req.steps.iter().enumerate() {
        if engine.is_frozen_or_paused() || engine.invalidate_pending_flag().load(Ordering::Acquire)
        {
            freeze_latency_ms = engine.takeover_controller().measure_freeze_latency();
            let err = WpError::new(
                ErrorCode::UserTakeoverActive,
                "batch aborted mid-flight: user takeover or resume invalidation triggered",
            );
            failed_step_index = Some(idx);
            first_error = Some(err);
            overall_status = ActionStatus::Refused;
            break;
        }

        match step {
            BatchStep::Act(act_req) => {
                if let Ok(b) = engine.registry().resolve(&act_req.ref_id) {
                    last_act_hwnd = Some(b.hwnd);
                }
                let r = engine.execute_act_receipt(act_req.clone());
                let step_failed = matches!(
                    r.status,
                    ActionStatus::Refused | ActionStatus::NeedsHuman | ActionStatus::Unknown
                );
                if r.error.as_ref().map(|e| e.code) == Some(ErrorCode::UserTakeoverActive) {
                    freeze_latency_ms = engine.takeover_controller().measure_freeze_latency();
                }
                if r.status == ActionStatus::AcceptedUnverified
                    && overall_status == ActionStatus::Verified
                {
                    overall_status = ActionStatus::AcceptedUnverified;
                }
                if step_failed {
                    if failed_step_index.is_none() {
                        failed_step_index = Some(idx);
                        first_error = r.error.clone().or_else(|| {
                            Some(WpError::new(ErrorCode::InternalError, r.detail.clone()))
                        });
                        overall_status = r.status;
                    }
                    step_results.push(BatchStepResult::Act(r));
                    if req.stop_on_error {
                        break;
                    }
                } else {
                    completed_steps += 1;
                    step_results.push(BatchStepResult::Act(r));
                }
            }
            BatchStep::WaitFor(wf_req) => {
                let wf = match eval_wait_for_inner(engine, wf_req.clone()) {
                    Ok(r) => r,
                    Err(e) => WaitForReceipt {
                        satisfied: false,
                        elapsed_ms: 0,
                        condition: condition_name(&wf_req.condition).to_string(),
                        matched_ref_id: None,
                        freeze_latency_ms: None,
                        error: Some(scrub_wp_error(e)),
                    },
                };
                if wf.freeze_latency_ms.is_some() {
                    freeze_latency_ms = wf.freeze_latency_ms;
                }
                if !wf.satisfied {
                    if failed_step_index.is_none() {
                        failed_step_index = Some(idx);
                        first_error = wf.error.clone().or_else(|| {
                            Some(WpError::new(
                                ErrorCode::WorkerTimeout,
                                format!("wait_for '{}' not satisfied", wf.condition),
                            ))
                        });
                        overall_status = ActionStatus::Refused;
                    }
                    step_results.push(BatchStepResult::WaitFor(wf));
                    if req.stop_on_error {
                        break;
                    }
                } else {
                    completed_steps += 1;
                    step_results.push(BatchStepResult::WaitFor(wf));
                }
            }
        }
    }

    // Compute bounded delta_compact <= 1200B unless caller opted into skip_delta.
    let delta_compact =
        if !req.skip_delta && freeze_latency_ms.is_none() && !engine.is_frozen_or_paused() {
            last_act_hwnd
                .or_else(|| engine.registry().last_hwnd())
                .and_then(|hwnd| build_readonly_delta_compact(engine, hwnd))
        } else {
            None
        };

    let receipt = BatchReceipt {
        status: overall_status,
        total_steps,
        completed_steps,
        failed_step_index,
        step_results,
        error: first_error,
        freeze_latency_ms,
        delta_compact,
    };

    if let Some(ref key) = req.idempotency_key {
        if !matches!(
            receipt.status,
            ActionStatus::Refused | ActionStatus::NeedsHuman
        ) && receipt.freeze_latency_ms.is_none()
        {
            let _ = engine.journal().record_batch(key, &batch_hash, &receipt);
        }
    }

    DaemonResponse::Batch(receipt)
}

fn build_readonly_delta_compact(engine: &mut DaemonEngine, hwnd: u64) -> Option<String> {
    let base = engine.registry().baseline_nodes(hwnd)?.to_vec();
    let (win, fresh) = engine.walk_and_redact(hwnd).ok()?;
    let header = format!("batch_delta hwnd=0x{:X} \"{}\"", win.hwnd, win.title);
    let mut tmp_reg = RefRegistry::new();
    let diff = compute_diff(
        &header,
        &base,
        fresh,
        &mut tmp_reg,
        &engine.config().diff,
        &engine.config().observe,
    );
    let max_b = engine.config().diff.max_bytes.min(1200);
    Some(truncate_utf8(&diff.compact_text, max_b).to_string())
}
