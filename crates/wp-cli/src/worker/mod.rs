//! Worker boundary implementation speaking Day-1 `serde`-serializable
//! `WorkerRequest` / `WorkerResponse`.
//!
//! `v0.1` executes on a dedicated in-process `MTA` worker thread with hard
//! channel timeouts; `v0.3` can swap in `current_exe() --worker-mode` behind
//! the exact same `WorkerClient` trait without changing `wp-core` or `daemon/`.

use crate::win;
use std::sync::mpsc;
use std::time::Duration;
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::{WorkerRequest, WorkerResponse};

pub trait WorkerClient: Send + Sync {
    fn execute(&self, req: WorkerRequest, timeout: Duration) -> WorkerResponse;
}

/// Dedicated single-thread COM `MTA` worker with hard call deadlines.
pub struct InProcessMtaWorker {
    tx: mpsc::Sender<(WorkerRequest, mpsc::Sender<WorkerResponse>)>,
}

impl InProcessMtaWorker {
    pub fn spawn() -> Self {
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
                while let Ok((req, reply_tx)) = rx.recv() {
                    let resp = dispatch_on_mta(req);
                    let _ = reply_tx.send(resp);
                }
            })
            .expect("spawn wp-mta-worker thread");
        Self { tx }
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

fn dispatch_on_mta(req: WorkerRequest) -> WorkerResponse {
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
        } => match win::walk_window(&target, max_visited, max_depth, timeout_ms) {
            Ok((window, root, visited, timed_out, elapsed_ms)) => WorkerResponse::WindowTree {
                window,
                root,
                visited,
                timed_out,
                elapsed_ms,
            },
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
        } => match win::execute_action(hwnd, &fingerprint, &action, allow_pointer_fallback) {
            Ok((channel, verified_by_readback, detail)) => WorkerResponse::ActionExecuted {
                channel,
                verified_by_readback,
                detail,
            },
            Err(e) => WorkerResponse::Error(e),
        },
    }
}
