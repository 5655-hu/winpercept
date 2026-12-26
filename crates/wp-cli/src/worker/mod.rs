//! Worker boundary implementation speaking Day-1 `serde`-serializable
//! `WorkerRequest` / `WorkerResponse`.
//!
//! `v0.1`/`v0.2` executes on a dedicated in-process `MTA` worker thread with hard
//! channel timeouts; `v0.3` can swap in `current_exe() --worker-mode` behind
//! the exact same `WorkerClient` trait without changing `wp-core` or `daemon/`.

pub mod process;

pub use process::{run_worker_stdio, ProcessWorker};

use crate::channels::ChannelRouter;
use crate::win;
use crate::win::events::WatchCache;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::{WindowTarget, WorkerFrame, WorkerRequest, WorkerResponse};
use wp_core::takeover::ModifierTracker;

pub trait WorkerClient: Send + Sync {
    fn execute(&self, req: WorkerRequest, timeout: Duration) -> WorkerResponse;

    fn worker_pid(&self) -> Option<u32> {
        None
    }

    fn restart_count(&self) -> u64 {
        0
    }

    fn is_exhausted(&self) -> bool {
        false
    }

    #[allow(dead_code)]
    fn ping_health(&self) -> Result<u32, WpError> {
        match self.execute(WorkerRequest::Ping, Duration::from_millis(1500)) {
            WorkerResponse::Pong { pid } => Ok(pid),
            WorkerResponse::Error(e) => Err(e),
            _ => Err(WpError::new(
                ErrorCode::InternalError,
                "unexpected worker response for Ping",
            )),
        }
    }
}

/// Shared wakeup handle backed by `WatchCache`'s `Condvar` (in-process) and/or
/// non-blocking `WorkerFrame::SetTakeover` channel (out-of-process `--worker-mode`),
/// so `Raw Input` takeover / `SessionControl` wakes `WaitForEvents` in `< 1ms`.
#[derive(Clone)]
pub struct WorkerWakeHandle {
    inner: Arc<(Mutex<u64>, Condvar)>,
    takeover_flag: Option<Arc<AtomicBool>>,
    control_tx: Arc<Mutex<Option<mpsc::Sender<WorkerFrame>>>>,
}

impl WorkerWakeHandle {
    pub fn new_local(inner: Arc<(Mutex<u64>, Condvar)>) -> Self {
        Self {
            inner,
            takeover_flag: None,
            control_tx: Arc::new(Mutex::new(None)),
        }
    }

    pub fn new_process(takeover_flag: Arc<AtomicBool>) -> Self {
        Self {
            inner: Arc::new((Mutex::new(0u64), Condvar::new())),
            takeover_flag: Some(takeover_flag),
            control_tx: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_control_tx(&self, tx: Option<mpsc::Sender<WorkerFrame>>) {
        if let Ok(mut guard) = self.control_tx.lock() {
            *guard = tx;
        }
    }

    pub fn notify_all(&self) {
        if let Ok(mut guard) = self.inner.0.lock() {
            *guard = guard.wrapping_add(1);
        }
        self.inner.1.notify_all();

        if let Some(ref flag) = self.takeover_flag {
            let frozen = flag.load(Ordering::Acquire);
            let tx_opt = self.control_tx.lock().ok().and_then(|g| g.clone());
            if let Some(tx) = tx_opt {
                let _ = tx.send(WorkerFrame::SetTakeover { frozen });
            }
        }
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
        let wake_handle = WorkerWakeHandle::new_local(Arc::clone(&wake_pair));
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
                let channels = ChannelRouter::new();
                while let Ok((req, reply_tx)) = rx.recv() {
                    let resp = dispatch_on_mta(
                        req,
                        &mut watch_cache,
                        &channels,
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

    fn worker_pid(&self) -> Option<u32> {
        Some(std::process::id())
    }
}

pub(crate) fn dispatch_on_mta(
    req: WorkerRequest,
    watch_cache: &mut WatchCache,
    channels: &ChannelRouter,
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
            enable_msaa_fallback,
            clean_check,
        } => {
            if let (WindowTarget::Hwnd(hwnd), Some(chk)) = (&target, clean_check.as_ref()) {
                if watch_cache.is_clean_within(*hwnd, chk.max_age_ms) {
                    let t0 = std::time::Instant::now();
                    if let Ok(window) = win::inspect_hwnd(windows::Win32::Foundation::HWND(
                        *hwnd as usize as *mut _,
                    )) {
                        if window.title == chk.expected_title
                            && window.rect == chk.expected_rect
                            && window.dpi == chk.expected_dpi
                            && window.is_foreground == chk.expected_foreground
                        {
                            return WorkerResponse::WindowTreeUnchanged {
                                window,
                                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                            };
                        }
                    }
                }
            }
            let pre_stamp = match &target {
                WindowTarget::Hwnd(hwnd) => Some((*hwnd, watch_cache.event_stamp(*hwnd))),
                _ => None,
            };
            match win::walk_window_with_cancel_and_backend(
                &target,
                max_visited,
                max_depth,
                timeout_ms,
                takeover_flag,
                enable_msaa_fallback,
            ) {
                Ok((window, root, visited, timed_out, elapsed_ms, backend)) => {
                    if let Some((h, stamp)) = pre_stamp {
                        if h == window.hwnd {
                            watch_cache.mark_refreshed_if_clean(window.hwnd, stamp);
                        } else {
                            watch_cache.mark_refreshed(window.hwnd);
                        }
                    } else {
                        watch_cache.mark_refreshed(window.hwnd);
                    }
                    WorkerResponse::WindowTree {
                        window,
                        root,
                        visited,
                        timed_out,
                        elapsed_ms,
                        a11y_backend: Some(backend.to_string()),
                    }
                }
                Err(e) => WorkerResponse::Error(e),
            }
        }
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
        WorkerRequest::Ping => WorkerResponse::Pong {
            pid: std::process::id(),
        },
        WorkerRequest::Channel {
            req: ch_req,
            sys_guard,
            sys_write_guard,
            cdp_guard,
            excel_guard,
            office_guard,
        } => {
            match channels.execute(
                ch_req,
                sys_guard,
                sys_write_guard,
                cdp_guard,
                excel_guard,
                office_guard,
            ) {
                Ok(resp) => WorkerResponse::Channel(resp),
                Err(e) => WorkerResponse::Error(e),
            }
        }
        WorkerRequest::CaptureVisual(vreq) => match win::visual::capture_visual(&vreq) {
            Ok(data) => WorkerResponse::VisualCaptured(data),
            Err(e) => WorkerResponse::Error(e),
        },
        WorkerRequest::ExecuteVisualAction(vact) => match win::visual::execute_visual_action(
            &vact,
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
        WorkerRequest::WindowAction {
            hwnd,
            action,
            settle_ms,
            wait_closed_ms,
        } => match win::input::execute_window_action(
            hwnd,
            action,
            settle_ms,
            wait_closed_ms,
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
    }
}
