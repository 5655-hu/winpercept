//! Out-of-process killable `--worker-mode` child process supervisor with Windows
//! `Job Object` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) isolation.
//!
//! Ensures hung UIA/COM target apps are cleanly terminated and restarted
//! without blocking `wp-daemon`'s `Raw Input` takeover thread, `RefRegistry`,
//! or `SQLite WAL` idempotency journal.

use super::{dispatch_on_mta, WorkerClient, WorkerWakeHandle};
use crate::channels::ChannelRouter;
use crate::daemon::takeover_win32::ModifierGuard;
use crate::win;
use crate::win::events::WatchCache;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use wp_core::config::WorkerConfig;
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::{WorkerFrame, WorkerReplyFrame, WorkerRequest, WorkerResponse};
use wp_core::takeover::ModifierTracker;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// RAII wrapper around a Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
pub struct JobObject {
    handle: HANDLE,
}

unsafe impl Send for JobObject {}
unsafe impl Sync for JobObject {}

impl JobObject {
    /// Create a new anonymous Job Object that kills all assigned processes on close.
    pub fn new_kill_on_close() -> Result<Self, WpError> {
        unsafe {
            let handle = CreateJobObjectW(None, None).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("CreateJobObjectW failed: {e:?}"),
                )
            })?;
            if handle.is_invalid() {
                return Err(WpError::new(
                    ErrorCode::InternalError,
                    "CreateJobObjectW returned invalid handle",
                ));
            }

            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let res = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if let Err(e) = res {
                let _ = CloseHandle(handle);
                return Err(WpError::new(
                    ErrorCode::InternalError,
                    format!("SetInformationJobObject(KILL_ON_JOB_CLOSE) failed: {e:?}"),
                ));
            }
            Ok(Self { handle })
        }
    }

    /// Assign a spawned `Child` process to this Job Object.
    pub fn assign_process(&self, child: &Child) -> Result<(), WpError> {
        let proc_handle = HANDLE(child.as_raw_handle());
        unsafe {
            AssignProcessToJobObject(self.handle, proc_handle).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("AssignProcessToJobObject failed: {e:?}"),
                )
            })
        }
    }

    /// Forcefully terminate all processes inside this Job Object immediately.
    pub fn terminate(&self, exit_code: u32) -> Result<(), WpError> {
        unsafe {
            TerminateJobObject(self.handle, exit_code).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("TerminateJobObject failed: {e:?}"),
                )
            })
        }
    }
}

impl Drop for JobObject {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

struct ActiveChild {
    child: Child,
    job: Option<JobObject>,
    tx: mpsc::Sender<WorkerFrame>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<WorkerResponse>>>>,
    next_id: u64,
    writer_join: Option<JoinHandle<()>>,
    reader_join: Option<JoinHandle<()>>,
}

/// Out-of-process worker supervisor managing `current_exe() --worker-mode`
/// inside a Win32 `JobObject` with automatic timeout kill & restart recovery.
pub struct ProcessWorker {
    exe_path: PathBuf,
    child_args: Vec<String>,
    child_env: Vec<(String, String)>,
    takeover_flag: Arc<AtomicBool>,
    modifier_tracker: Arc<ModifierTracker>,
    wake_handle: WorkerWakeHandle,
    worker_pid: Arc<AtomicU32>,
    restarts: Arc<AtomicU64>,
    max_restarts: u64,
    ping_timeout: Duration,
    exhausted: AtomicBool,
    state: Mutex<Option<ActiveChild>>,
}

impl ProcessWorker {
    #[allow(dead_code)]
    pub fn spawn_with_control(
        takeover_flag: Arc<AtomicBool>,
        modifier_tracker: Arc<ModifierTracker>,
    ) -> Result<(Self, WorkerWakeHandle), WpError> {
        Self::spawn_with_config(takeover_flag, modifier_tracker, &WorkerConfig::default())
    }

    pub fn spawn_with_config(
        takeover_flag: Arc<AtomicBool>,
        modifier_tracker: Arc<ModifierTracker>,
        worker_cfg: &WorkerConfig,
    ) -> Result<(Self, WorkerWakeHandle), WpError> {
        let exe_path = std::env::current_exe().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to resolve current_exe for --worker-mode: {e}"),
            )
        })?;
        Self::spawn_with_command_config(
            exe_path,
            vec!["--worker-mode".to_string()],
            Vec::new(),
            takeover_flag,
            modifier_tracker,
            worker_cfg.max_restarts,
            worker_cfg.ping_timeout_ms,
        )
    }

    #[allow(dead_code)]
    pub fn spawn_with_exe(
        exe_path: PathBuf,
        takeover_flag: Arc<AtomicBool>,
        modifier_tracker: Arc<ModifierTracker>,
    ) -> Result<(Self, WorkerWakeHandle), WpError> {
        Self::spawn_with_command(
            exe_path,
            vec!["--worker-mode".to_string()],
            Vec::new(),
            takeover_flag,
            modifier_tracker,
        )
    }

    pub(crate) fn spawn_with_command(
        exe_path: PathBuf,
        child_args: Vec<String>,
        child_env: Vec<(String, String)>,
        takeover_flag: Arc<AtomicBool>,
        modifier_tracker: Arc<ModifierTracker>,
    ) -> Result<(Self, WorkerWakeHandle), WpError> {
        let defaults = WorkerConfig::default();
        Self::spawn_with_command_config(
            exe_path,
            child_args,
            child_env,
            takeover_flag,
            modifier_tracker,
            defaults.max_restarts,
            defaults.ping_timeout_ms,
        )
    }

    pub(crate) fn spawn_with_command_config(
        exe_path: PathBuf,
        child_args: Vec<String>,
        child_env: Vec<(String, String)>,
        takeover_flag: Arc<AtomicBool>,
        modifier_tracker: Arc<ModifierTracker>,
        max_restarts: u64,
        ping_timeout_ms: u64,
    ) -> Result<(Self, WorkerWakeHandle), WpError> {
        let wake_handle = WorkerWakeHandle::new_process(Arc::clone(&takeover_flag));
        let worker_pid = Arc::new(AtomicU32::new(0));
        let restarts = Arc::new(AtomicU64::new(0));

        let active = Self::spawn_child(
            &exe_path,
            &child_args,
            &child_env,
            &takeover_flag,
            &wake_handle,
            &worker_pid,
        )?;
        let worker = Self {
            exe_path,
            child_args,
            child_env,
            takeover_flag,
            modifier_tracker,
            wake_handle: wake_handle.clone(),
            worker_pid,
            restarts,
            max_restarts,
            ping_timeout: Duration::from_millis(ping_timeout_ms.max(1)),
            exhausted: AtomicBool::new(false),
            state: Mutex::new(Some(active)),
        };
        Ok((worker, wake_handle))
    }

    fn spawn_child(
        exe_path: &PathBuf,
        child_args: &[String],
        child_env: &[(String, String)],
        takeover_flag: &Arc<AtomicBool>,
        wake_handle: &WorkerWakeHandle,
        worker_pid: &AtomicU32,
    ) -> Result<ActiveChild, WpError> {
        let mut cmd = Command::new(exe_path);
        cmd.args(child_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .creation_flags(CREATE_NO_WINDOW);
        for (k, v) in child_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| {
            WpError::new(
                ErrorCode::WorkerCrashed,
                format!(
                    "failed to spawn --worker-mode child ({}): {e}",
                    exe_path.display()
                ),
            )
        })?;

        let pid = child.id();
        let job = match JobObject::new_kill_on_close() {
            Ok(j) => match j.assign_process(&child) {
                Ok(()) => Some(j),
                Err(e) => {
                    eprintln!("[wp-worker-sup] warning: AssignProcessToJobObject failed: {e}");
                    None
                }
            },
            Err(e) => {
                eprintln!("[wp-worker-sup] warning: CreateJobObjectW failed: {e}");
                None
            }
        };

        let stdin = child.stdin.take().ok_or_else(|| {
            WpError::new(ErrorCode::InternalError, "worker child missing piped stdin")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            WpError::new(
                ErrorCode::InternalError,
                "worker child missing piped stdout",
            )
        })?;

        let (tx, rx) = mpsc::channel::<WorkerFrame>();
        let pending: Arc<Mutex<HashMap<u64, mpsc::Sender<WorkerResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let writer_join = std::thread::Builder::new()
            .name("wp-worker-stdin".into())
            .spawn(move || {
                let mut writer = BufWriter::new(stdin);
                while let Ok(frame) = rx.recv() {
                    let is_shutdown = matches!(frame, WorkerFrame::Shutdown);
                    match serde_json::to_string(&frame) {
                        Ok(line) => {
                            if writer.write_all(line.as_bytes()).is_err()
                                || writer.write_all(b"\n").is_err()
                                || writer.flush().is_err()
                            {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                    if is_shutdown {
                        break;
                    }
                }
            })
            .ok();

        let pending_reader = Arc::clone(&pending);
        let reader_join = std::thread::Builder::new()
            .name("wp-worker-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(reply) = serde_json::from_str::<WorkerReplyFrame>(trimmed) {
                                let reply_tx = pending_reader
                                    .lock()
                                    .ok()
                                    .and_then(|mut map| map.remove(&reply.id));
                                if let Some(ch) = reply_tx {
                                    let _ = ch.send(reply.resp);
                                }
                            }
                        }
                    }
                }
                if let Ok(mut map) = pending_reader.lock() {
                    map.clear();
                }
            })
            .ok();

        wake_handle.set_control_tx(Some(tx.clone()));
        if takeover_flag.load(Ordering::Acquire) {
            let _ = tx.send(WorkerFrame::SetTakeover { frozen: true });
        }
        worker_pid.store(pid, Ordering::Release);

        Ok(ActiveChild {
            child,
            job,
            tx,
            pending,
            next_id: 1,
            writer_join,
            reader_join,
        })
    }

    fn kill_and_clear(
        slot: &mut Option<ActiveChild>,
        wake_handle: &WorkerWakeHandle,
        worker_pid: &AtomicU32,
        modifier_tracker: &ModifierTracker,
        graceful: bool,
    ) {
        wake_handle.set_control_tx(None);
        worker_pid.store(0, Ordering::Release);

        let Some(mut active) = slot.take() else {
            return;
        };

        if graceful {
            let _ = active.tx.send(WorkerFrame::Shutdown);
        }
        drop(active.tx);

        if let Ok(mut map) = active.pending.lock() {
            map.clear();
        }

        if graceful {
            let deadline = std::time::Instant::now() + Duration::from_millis(250);
            while std::time::Instant::now() < deadline {
                if matches!(active.child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        if !matches!(active.child.try_wait(), Ok(Some(_))) {
            if let Some(ref job) = active.job {
                let _ = job.terminate(1);
            }
            let _ = active.child.kill();
        }
        let _ = active.child.wait();
        drop(active.job);

        if let Some(j) = active.writer_join.take() {
            let _ = j.join();
        }
        if let Some(j) = active.reader_join.take() {
            let _ = j.join();
        }

        if !graceful {
            ModifierGuard::release_all(modifier_tracker);
        }
    }

    fn handle_worker_failure(
        &self,
        guard: &mut Option<ActiveChild>,
        err: WpError,
    ) -> WorkerResponse {
        Self::kill_and_clear(
            guard,
            &self.wake_handle,
            &self.worker_pid,
            &self.modifier_tracker,
            false,
        );
        let used = self.restarts.load(Ordering::Acquire);
        if used >= self.max_restarts {
            self.exhausted.store(true, Ordering::Release);
            return WorkerResponse::Error(WpError::new(
                ErrorCode::WorkerRestartExhausted,
                format!(
                    "worker restart budget exhausted ({used}/{}): {}",
                    self.max_restarts, err.message
                ),
            ));
        }
        self.restarts.fetch_add(1, Ordering::AcqRel);
        if let Ok(fresh) = Self::spawn_child(
            &self.exe_path,
            &self.child_args,
            &self.child_env,
            &self.takeover_flag,
            &self.wake_handle,
            &self.worker_pid,
        ) {
            *guard = Some(fresh);
        }
        WorkerResponse::Error(err)
    }
}

impl Drop for ProcessWorker {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            Self::kill_and_clear(
                &mut guard,
                &self.wake_handle,
                &self.worker_pid,
                &self.modifier_tracker,
                true,
            );
        }
    }
}

impl WorkerClient for ProcessWorker {
    fn execute(&self, req: WorkerRequest, timeout: Duration) -> WorkerResponse {
        if self.exhausted.load(Ordering::Acquire) {
            return WorkerResponse::Error(WpError::new(
                ErrorCode::WorkerRestartExhausted,
                format!(
                    "worker restart budget exhausted ({}/{})",
                    self.restarts.load(Ordering::Acquire),
                    self.max_restarts
                ),
            ));
        }

        let wait_timeout = if matches!(req, WorkerRequest::Ping) {
            timeout.min(self.ping_timeout)
        } else {
            timeout
        };

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.exhausted.load(Ordering::Acquire) {
            return WorkerResponse::Error(WpError::new(
                ErrorCode::WorkerRestartExhausted,
                format!(
                    "worker restart budget exhausted ({}/{})",
                    self.restarts.load(Ordering::Acquire),
                    self.max_restarts
                ),
            ));
        }

        // Reap and respawn if the previous child exited unexpectedly between calls.
        let needs_respawn = match guard.as_mut() {
            Some(active) => matches!(active.child.try_wait(), Ok(Some(_)) | Err(_)),
            None => true,
        };
        if needs_respawn {
            if guard.is_some() {
                Self::kill_and_clear(
                    &mut guard,
                    &self.wake_handle,
                    &self.worker_pid,
                    &self.modifier_tracker,
                    false,
                );
                let used = self.restarts.load(Ordering::Acquire);
                if used >= self.max_restarts {
                    self.exhausted.store(true, Ordering::Release);
                    return WorkerResponse::Error(WpError::new(
                        ErrorCode::WorkerRestartExhausted,
                        format!(
                            "worker restart budget exhausted ({used}/{})",
                            self.max_restarts
                        ),
                    ));
                }
                self.restarts.fetch_add(1, Ordering::AcqRel);
            } else if self.restarts.load(Ordering::Acquire) >= self.max_restarts {
                self.exhausted.store(true, Ordering::Release);
                return WorkerResponse::Error(WpError::new(
                    ErrorCode::WorkerRestartExhausted,
                    format!(
                        "worker restart budget exhausted ({}/{})",
                        self.restarts.load(Ordering::Acquire),
                        self.max_restarts
                    ),
                ));
            }
            match Self::spawn_child(
                &self.exe_path,
                &self.child_args,
                &self.child_env,
                &self.takeover_flag,
                &self.wake_handle,
                &self.worker_pid,
            ) {
                Ok(active) => *guard = Some(active),
                Err(e) => {
                    if self.restarts.load(Ordering::Acquire) >= self.max_restarts {
                        self.exhausted.store(true, Ordering::Release);
                        return WorkerResponse::Error(WpError::new(
                            ErrorCode::WorkerRestartExhausted,
                            format!("worker restart budget exhausted: {}", e.message),
                        ));
                    }
                    return WorkerResponse::Error(e);
                }
            }
        }

        let (id, reply_rx) = {
            let active = guard.as_mut().expect("active worker initialized");
            let id = active.next_id;
            active.next_id = active.next_id.saturating_add(1);
            let (reply_tx, reply_rx) = mpsc::channel();
            if let Ok(mut map) = active.pending.lock() {
                map.insert(id, reply_tx);
            }
            if active.tx.send(WorkerFrame::Request { id, req }).is_err() {
                if let Ok(mut map) = active.pending.lock() {
                    map.remove(&id);
                }
                return self.handle_worker_failure(
                    &mut guard,
                    WpError::new(
                        ErrorCode::WorkerCrashed,
                        "worker stdin pipe closed unexpectedly; child restarted",
                    ),
                );
            }
            (id, reply_rx)
        };

        match reply_rx.recv_timeout(wait_timeout) {
            Ok(resp) => resp,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(ref active) = *guard {
                    if let Ok(mut map) = active.pending.lock() {
                        map.remove(&id);
                    }
                }
                self.handle_worker_failure(
                    &mut guard,
                    WpError::new(
                        ErrorCode::WorkerTimeout,
                        format!(
                            "worker call timed out after {}ms; hung worker killed via Job Object and restarted",
                            wait_timeout.as_millis()
                        ),
                    ),
                )
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => self.handle_worker_failure(
                &mut guard,
                WpError::new(
                    ErrorCode::WorkerCrashed,
                    "worker process terminated unexpectedly before replying; restarted",
                ),
            ),
        }
    }

    fn worker_pid(&self) -> Option<u32> {
        let pid = self.worker_pid.load(Ordering::Acquire);
        if pid == 0 {
            None
        } else {
            Some(pid)
        }
    }

    fn restart_count(&self) -> u64 {
        self.restarts.load(Ordering::Acquire)
    }

    fn is_exhausted(&self) -> bool {
        self.exhausted.load(Ordering::Acquire)
    }

    fn ping_health(&self) -> Result<u32, WpError> {
        match self.execute(WorkerRequest::Ping, self.ping_timeout) {
            WorkerResponse::Pong { pid } => Ok(pid),
            WorkerResponse::Error(e) => Err(e),
            _ => Err(WpError::new(
                ErrorCode::InternalError,
                "unexpected worker response for Ping",
            )),
        }
    }
}

/// Entrypoint for `winpercept.exe --worker-mode`.
/// Reads `WorkerFrame` JSON lines from `stdin` and writes `WorkerReplyFrame` JSON lines to `stdout`.
pub fn run_worker_stdio() -> Result<(), WpError> {
    win::init_process_dpi();
    let stdin = io::stdin();
    let stdout = io::stdout();
    run_worker_io(BufReader::new(stdin.lock()), BufWriter::new(stdout))
}

/// Generic stdio worker loop (separated for deterministic unit testing).
pub fn run_worker_io<R: BufRead, W: Write + Send + 'static>(
    mut reader: R,
    writer: W,
) -> Result<(), WpError> {
    let takeover_flag = Arc::new(AtomicBool::new(false));
    let modifier_tracker = Arc::new(ModifierTracker::new());
    ModifierGuard::install_panic_hook(Arc::clone(&modifier_tracker));
    let _mod_guard = ModifierGuard::new(Arc::clone(&modifier_tracker));

    let wake_pair = Arc::new((Mutex::new(0u64), Condvar::new()));
    let wake_handle = WorkerWakeHandle::new_local(Arc::clone(&wake_pair));

    let (req_tx, req_rx) = mpsc::channel::<(u64, WorkerRequest)>();
    let (reply_tx, reply_rx) = mpsc::channel::<WorkerReplyFrame>();

    let writer_join = std::thread::Builder::new()
        .name("wp-worker-reply".into())
        .spawn(move || {
            let mut out = writer;
            while let Ok(frame) = reply_rx.recv() {
                if let Ok(json) = serde_json::to_string(&frame) {
                    if out.write_all(json.as_bytes()).is_err()
                        || out.write_all(b"\n").is_err()
                        || out.flush().is_err()
                    {
                        break;
                    }
                }
            }
        })
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to spawn wp-worker-reply thread: {e}"),
            )
        })?;

    let mta_takeover = Arc::clone(&takeover_flag);
    let mta_tracker = Arc::clone(&modifier_tracker);
    let mta_join = std::thread::Builder::new()
        .name("wp-worker-mta".into())
        .spawn(move || {
            win::init_process_dpi();
            let _com = match win::init_com_mta() {
                Ok(g) => Some(g),
                Err(e) => {
                    eprintln!("[wp-worker-mode] COM MTA init failed: {e}");
                    None
                }
            };
            let mut watch_cache = WatchCache::new(wake_pair);
            let channels = ChannelRouter::new();
            while let Ok((id, req)) = req_rx.recv() {
                let resp = dispatch_on_mta(
                    req,
                    &mut watch_cache,
                    &channels,
                    &mta_takeover,
                    &mta_tracker,
                );
                if reply_tx.send(WorkerReplyFrame { id, resp }).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to spawn wp-worker-mta thread: {e}"),
            )
        })?;

    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<WorkerFrame>(trimmed) {
                    Ok(WorkerFrame::Request { id, req }) => {
                        if req_tx.send((id, req)).is_err() {
                            break;
                        }
                    }
                    Ok(WorkerFrame::SetTakeover { frozen }) => {
                        takeover_flag.store(frozen, Ordering::Release);
                        wake_handle.notify_all();
                    }
                    Ok(WorkerFrame::Shutdown) => break,
                    Err(e) => {
                        eprintln!("[wp-worker-mode] malformed WorkerFrame JSON: {e}");
                    }
                }
            }
        }
    }

    drop(req_tx);
    let _ = mta_join.join();
    let _ = writer_join.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn job_object_kills_assigned_child_process_on_terminate_and_drop() {
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn cmd child");

        let job = JobObject::new_kill_on_close().expect("create JobObject");
        if job.assign_process(&child).is_ok() {
            assert!(matches!(child.try_wait(), Ok(None)));
            job.terminate(1).expect("terminate JobObject");
            let status = child.wait().expect("wait terminated child");
            assert!(!status.success());
        } else {
            // Fallback if parent CI sandbox forbids nested jobs without breakaway
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    #[test]
    fn worker_io_loop_handles_ping_and_takeover_frames() {
        let input = format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&WorkerFrame::SetTakeover { frozen: true }).unwrap(),
            serde_json::to_string(&WorkerFrame::Request {
                id: 42,
                req: WorkerRequest::Ping,
            })
            .unwrap(),
            serde_json::to_string(&WorkerFrame::Shutdown).unwrap(),
        );
        let shared_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct SharedWriter(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        run_worker_io(
            Cursor::new(input.into_bytes()),
            SharedWriter(Arc::clone(&shared_buf)),
        )
        .expect("run_worker_io");

        let raw = String::from_utf8(shared_buf.lock().unwrap().clone()).unwrap();
        let reply: WorkerReplyFrame = serde_json::from_str(raw.trim()).unwrap();
        assert_eq!(reply.id, 42);
        assert!(matches!(reply.resp, WorkerResponse::Pong { pid } if pid == std::process::id()));
    }

    #[test]
    fn mock_worker_child_entry() {
        if std::env::var_os("WP_TEST_MOCK_WORKER").is_none() {
            return;
        }
        let always_hang = std::env::var_os("WP_TEST_ALWAYS_HANG").is_some();
        let should_hang = if always_hang {
            true
        } else {
            let marker = std::env::var_os("WP_TEST_HANG_MARKER").expect("WP_TEST_HANG_MARKER");
            let marker_path = PathBuf::from(marker);
            let hang = !marker_path.exists();
            if hang {
                let _ = std::fs::write(&marker_path, b"hung");
            }
            hang
        };

        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut out = BufWriter::new(stdout.lock());
        let mut line = String::new();
        let mut reader = BufReader::new(stdin.lock());
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<WorkerFrame>(trimmed) {
                        Ok(WorkerFrame::Request {
                            id,
                            req: WorkerRequest::Ping,
                        }) => {
                            if should_hang {
                                std::thread::sleep(Duration::from_secs(30));
                            }
                            let frame = WorkerReplyFrame {
                                id,
                                resp: WorkerResponse::Pong {
                                    pid: std::process::id(),
                                },
                            };
                            let json = serde_json::to_string(&frame).unwrap();
                            let _ = writeln!(out, "{json}");
                            let _ = out.flush();
                        }
                        Ok(WorkerFrame::Shutdown) => break,
                        _ => {}
                    }
                }
            }
        }
    }

    #[test]
    fn process_worker_timeout_kills_hung_child_and_recovers() {
        let exe = std::env::current_exe().expect("current_exe");
        let marker = std::env::temp_dir().join(format!(
            "wp_hang_marker_{}_{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&marker);

        let frozen = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ModifierTracker::new());
        let (worker, _wake) = ProcessWorker::spawn_with_command(
            exe,
            vec![
                "--exact".into(),
                "worker::process::tests::mock_worker_child_entry".into(),
                "--nocapture".into(),
            ],
            vec![
                ("WP_TEST_MOCK_WORKER".into(), "1".into()),
                (
                    "WP_TEST_HANG_MARKER".into(),
                    marker.to_string_lossy().to_string(),
                ),
            ],
            frozen,
            tracker,
        )
        .expect("spawn mock ProcessWorker");

        let pid1 = worker.worker_pid().expect("initial worker_pid");
        assert_eq!(worker.restart_count(), 0);

        let resp1 = worker.execute(WorkerRequest::Ping, Duration::from_millis(250));
        match resp1 {
            WorkerResponse::Error(e) => assert_eq!(e.code, ErrorCode::WorkerTimeout),
            other => panic!("expected WorkerTimeout, got {other:?}"),
        }

        assert_eq!(worker.restart_count(), 1);
        let pid2 = worker.worker_pid().expect("respawned worker_pid");
        assert_ne!(pid1, pid2, "respawned child must have a new PID");

        let resp2 = worker.execute(WorkerRequest::Ping, Duration::from_secs(3));
        assert!(
            matches!(resp2, WorkerResponse::Pong { pid } if pid == pid2),
            "expected Pong from new PID {pid2}, got {resp2:?}"
        );

        drop(worker);
        let _ = std::fs::remove_file(&marker);
    }

    #[test]
    fn process_worker_enforces_max_restarts_and_returns_fatal_disposition() {
        use wp_core::error::ErrorDisposition;

        let exe = std::env::current_exe().expect("current_exe");
        let frozen = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ModifierTracker::new());
        let (worker, _wake) = ProcessWorker::spawn_with_command_config(
            exe,
            vec![
                "--exact".into(),
                "worker::process::tests::mock_worker_child_entry".into(),
                "--nocapture".into(),
            ],
            vec![
                ("WP_TEST_MOCK_WORKER".into(), "1".into()),
                ("WP_TEST_ALWAYS_HANG".into(), "1".into()),
            ],
            frozen,
            tracker,
            1,
            120,
        )
        .expect("spawn mock ProcessWorker");

        assert_eq!(worker.restart_count(), 0);
        assert!(!worker.is_exhausted());

        match worker.execute(WorkerRequest::Ping, Duration::from_millis(500)) {
            WorkerResponse::Error(e) => {
                assert_eq!(e.code, ErrorCode::WorkerTimeout);
                assert_eq!(e.disposition, ErrorDisposition::SafeRetry);
            }
            other => panic!("expected WorkerTimeout on 1st hang, got {other:?}"),
        }
        assert_eq!(worker.restart_count(), 1);
        assert!(!worker.is_exhausted());

        match worker.execute(WorkerRequest::Ping, Duration::from_millis(500)) {
            WorkerResponse::Error(e) => {
                assert_eq!(e.code, ErrorCode::WorkerRestartExhausted);
                assert_eq!(e.disposition, ErrorDisposition::Fatal);
            }
            other => panic!("expected WorkerRestartExhausted on 2nd hang, got {other:?}"),
        }
        assert!(worker.is_exhausted());
        assert_eq!(worker.worker_pid(), None);
        assert_eq!(worker.restart_count(), 1);

        let started = std::time::Instant::now();
        match worker.execute(WorkerRequest::Ping, Duration::from_secs(5)) {
            WorkerResponse::Error(e) => {
                assert_eq!(e.code, ErrorCode::WorkerRestartExhausted);
                assert_eq!(e.disposition, ErrorDisposition::Fatal);
            }
            other => panic!("expected immediate WorkerRestartExhausted on 3rd call, got {other:?}"),
        }
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(worker.worker_pid(), None);
    }

    #[test]
    fn process_worker_enforces_ping_timeout_ms() {
        let exe = std::env::current_exe().expect("current_exe");
        let frozen = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ModifierTracker::new());
        let (worker, _wake) = ProcessWorker::spawn_with_command_config(
            exe,
            vec![
                "--exact".into(),
                "worker::process::tests::mock_worker_child_entry".into(),
                "--nocapture".into(),
            ],
            vec![
                ("WP_TEST_MOCK_WORKER".into(), "1".into()),
                ("WP_TEST_ALWAYS_HANG".into(), "1".into()),
            ],
            frozen,
            tracker,
            2,
            120,
        )
        .expect("spawn mock ProcessWorker");

        let started = std::time::Instant::now();
        match worker.execute(WorkerRequest::Ping, Duration::from_secs(5)) {
            WorkerResponse::Error(e) => assert_eq!(e.code, ErrorCode::WorkerTimeout),
            other => panic!("expected WorkerTimeout, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_millis(1000),
            "Ping should obey ping_timeout_ms (120ms) rather than 5s caller timeout, elapsed={:?}",
            started.elapsed()
        );

        let started_health = std::time::Instant::now();
        let err = worker
            .ping_health()
            .expect_err("ping_health should enforce ping_timeout_ms");
        assert_eq!(err.code, ErrorCode::WorkerTimeout);
        assert!(started_health.elapsed() < Duration::from_millis(1000));
    }
}
