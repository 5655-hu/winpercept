//! Worker boundary implementation speaking Day-1 `serde`-serializable
//! `WorkerRequest` / `WorkerResponse`.
//!
//! `v0.1`/`v0.2` executes on a dedicated in-process `MTA` worker thread with hard
//! channel timeouts; `v0.3` can swap in `current_exe() --worker-mode` behind
//! the exact same `WorkerClient` trait without changing `wp-core` or `daemon/`.

use crate::win;
use crate::win::events::WatchCache;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::{WorkerRequest, WorkerResponse};
use wp_core::takeover::ModifierTracker;

pub trait WorkerClient: Send + Sync {
    fn execute(&self, req: WorkerRequest, timeout: Duration) -> WorkerResponse;
}

/// Shared wakeup handle backed by `WatchCache`'s `Condvar` so M2B's `Raw Input`
/// takeover / `SessionControl(Pause)` wakes blocked `WaitForEvents` / `EffectWitness`
/// loops in `< 1ms` without exposing `win::events` internals to `daemon/`.
#[derive(Clone)]
pub struct WorkerWakeHandle {
    inner: Arc<(Mutex<u64>, Condvar)>,
}

impl WorkerWakeHandle {
    pub fn notify_all(&self) {
        if let Ok(mut guard) = self.inner.0.lock() {
            *guard = guard.wrapping_add(1);
        }
        self.inner.1.notify_all();
    }
}

/// Dedicated single-thread COM `MTA` worker with hard call deadlines.
pub struct InProcessMtaWorker {
    tx: mpsc::Sender<(WorkerRequest, mpsc::Sender<WorkerResponse>)>,
}

impl InProcessMtaWorker {
    #[allow(dead_code)]
    pub fn spawn() -> Self {
        let takeover_flag = Arc::new(AtomicBool::new(false));
        let modifier_tracker = Arc::new(ModifierTracker::new());
        let (worker, _wake) = Self::spawn_with_control(takeover_flag, modifier_tracker);
        worker
    }

    pub fn spawn_with_control(
        takeover_flag: Arc<AtomicBool>,
        modifier_tracker: Arc<ModifierTracker>,
    ) -> (Self, WorkerWakeHandle) {
        let wake_pair = Arc::new((Mutex::new(0u64), Condvar::new()));
        let wake_handle = WorkerWakeHandle {
            inner: Arc::clone(&wake_pair),
        };
        let (tx, rx) = mpsc::channel::<(WorkerRequest, mpsc::Sender<WorkerResponse>)>();

        std::thread::Builder::new()
            .name("wp-mta-worker".into())
            .spawn(move || {
                win::init_process_dpi();
                let _com = match win::init_com_mta() {
                    Ok(g) => g,
                    Err(e) => {
                        eprintln!("[wp-worker] COM MTA init failed: {e}");
                        return;
                    }
                };
                let mut watch_cache = WatchCache::new(wake_pair);
                while let Ok((req, reply_tx)) = rx.recv() {
                    let resp = dispatch_on_mta(
                        req,
                        &mut watch_cache,
                        &takeover_flag,
                        &modifier_tracker,
                    );
                    let _ = reply_tx.send(resp);
                }
            })
            .expect("spawn wp-mta-worker thread");

        (Self { tx }, wake_handle)
    }
}

impl WorkerClient for InProcessMtaWorker {
    fn execute(&self, req: WorkerRequest, timeout: Duration) -> WorkerResponse {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.send((req, reply_tx)).is_err() {
            return WorkerResponse::Error(WpError::new(
                ErrorCode::InternalError,
                "in-process MTA worker channel closed",
            ));
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(resp) => resp,
            Err(mpsc::RecvTimeoutError::Timeout) => WorkerResponse::Error(WpError::new(
                ErrorCode::WorkerTimeout,
                format!("worker call timed out after {}ms", timeout.as_millis()),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => WorkerResponse::Error(WpError::new(
                ErrorCode::InternalError,
                "worker terminated unexpectedly before replying",
            )),
        }
    }
}

fn dispatch_on_mta(
    req: WorkerRequest,
    watch_cache: &mut WatchCache,
    takeover_flag: &AtomicBool,
    modifier_tracker: &ModifierTracker,
) -> WorkerResponse {
    match req {
        WorkerRequest::ListWindows => match win::list_visible_windows() {
            Ok(windows) => WorkerResponse::Windows { windows },
            Err(e) => WorkerResponse::Error(e),
        },
        WorkerRequest::WalkWindow {
            target,
            max_visited,
            max_depth,
            timeout_ms,
        } => match win::walk_window_with_cancel(
            &target,
            max_visited,
            max_depth,
            timeout_ms,
            takeover_flag,
        ) {
            Ok((window, root, visited, timed_out, elapsed_ms)) => {
                watch_cache.mark_refreshed(window.hwnd);
                WorkerResponse::WindowTree {
                    window,
                    root,
                    visited,
                    timed_out,
                    elapsed_ms,
                }
            }
            Err(e) => WorkerResponse::Error(e),
        },
        WorkerRequest::HitTest5Pt {
            hwnd,
            rect,
            expected_name,
        } => match win::hit_test_5pt(hwnd, rect, expected_name.as_deref()) {
            Ok((hwnd_matches, uia_matches, occluder_title, max_drift_x, max_drift_y)) => {
                WorkerResponse::HitTestResult {
                    hwnd_matches,
                    uia_matches,
                    occluder_title,
                    max_drift_x,
                    max_drift_y,
                }
            }
            Err(e) => WorkerResponse::Error(e),
        },
        WorkerRequest::ExecuteAction {
            hwnd,
            fingerprint,
            action,
            allow_pointer_fallback,
            settle_ms,
            expect,
            force_pointer,
        } => match win::execute_action(
            hwnd,
            &fingerprint,
            &action,
            allow_pointer_fallback,
            settle_ms,
            expect.as_ref(),
            force_pointer,
            watch_cache,
            takeover_flag,
            modifier_tracker,
        ) {
            Ok(res) => WorkerResponse::ActionExecuted {
                channel: res.channel,
                verified_by_readback: res.verified_by_readback,
                detail: res.detail,
                witness: Some(res.witness),
            },
            Err(e) => WorkerResponse::Error(e),
        },
        WorkerRequest::WatchWindow { hwnd } => match watch_cache.watch_window(hwnd) {
            Ok(watched_hwnds) => WorkerResponse::WatchUpdated { watched_hwnds },
            Err(e) => WorkerResponse::Error(e),
        },
        WorkerRequest::UnwatchWindow { hwnd } => WorkerResponse::WatchUpdated {
            watched_hwnds: watch_cache.unwatch_window(hwnd),
        },
        WorkerRequest::WaitForEvents {
            hwnd,
            since_seq,
            timeout_ms,
        } => {
            let outcome = watch_cache.wait_for_events(hwnd, since_seq, timeout_ms, takeover_flag);
            WorkerResponse::Events {
                events: outcome.events,
                latest_seq: outcome.latest_seq,
                dirty: outcome.dirty,
                last_location_change_ms: outcome.last_location_change_ms,
                aborted_by_takeover: outcome.aborted_by_takeover,
            }
        }
        WorkerRequest::CheckWindowGates { hwnd } => match win::gates::check_window_gates(hwnd) {
            Ok((uipi_ok, desktop_name, process_name, detail)) => {
                WorkerResponse::WindowGatesChecked {
                    uipi_ok,
                    desktop_name,
                    process_name,
                    detail,
                }
            }
            Err(e) => WorkerResponse::Error(e),
        },
    }
}
