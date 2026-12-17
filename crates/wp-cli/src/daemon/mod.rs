//! Persistent per-user `wp-daemon` over a DACL-locked Windows Named Pipe,
//! with auto-spawn client helper, idle-exit timer, `RefRegistry`, and `SQLite WAL` journal.

use crate::worker::{InProcessMtaWorker, WorkerClient};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use wp_core::error::{ActionStatus, ErrorCode, WpError};
use wp_core::identity::RefRegistry;
use wp_core::journal::{IdempotencyJournal, JournalCheck};
use wp_core::pack::{
    compute_uia_quality_score, count_raw_nodes, filter_nodes, fold_and_assign_refs,
    format_compact_line, pack_compact,
};
use wp_core::protocol::{
    ActRequest, ActionReceipt, BudgetConfig, DaemonRequest, DaemonResponse, ObserveReceipt,
    QueryReceipt, SessionAction, SessionStatus, WorkerRequest, WorkerResponse,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Per-user Named Pipe path (`\\.\pipe\winpercept-<sanitized-user>`).
pub fn default_pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let clean: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!(r"\\.\pipe\winpercept-{clean}")
}

/// Default persistent SQLite WAL journal path (`%LOCALAPPDATA%\WinPercept\journal.db`).
pub fn default_journal_path() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local).join("WinPercept").join("journal.db")
    } else {
        std::env::temp_dir().join("WinPercept").join("journal.db")
    }
}

/// Core stateful engine owned by `wp-daemon` (also usable directly for in-process testing).
pub struct DaemonEngine {
    worker: Box<dyn WorkerClient>,
    registry: RefRegistry,
    journal: IdempotencyJournal,
    budget: BudgetConfig,
    paused: bool,
    shutdown_requested: bool,
}

impl DaemonEngine {
    pub fn new(journal_path: PathBuf) -> Result<Self, WpError> {
        let journal = IdempotencyJournal::open(journal_path)?;
        Ok(Self {
            worker: Box::new(InProcessMtaWorker::spawn()),
            registry: RefRegistry::new(),
            journal,
            budget: BudgetConfig::default(),
            paused: false,
            shutdown_requested: false,
        })
    }

    pub fn should_shutdown(&self) -> bool {
        self.shutdown_requested
    }

    pub fn handle(&mut self, req: DaemonRequest) -> DaemonResponse {
        match req {
            DaemonRequest::DesktopList => {
                match self
                    .worker
                    .execute(WorkerRequest::ListWindows, Duration::from_secs(3))
                {
                    WorkerResponse::Windows { windows } => DaemonResponse::DesktopList(windows),
                    WorkerResponse::Error(e) => DaemonResponse::Error(e),
                    _ => DaemonResponse::Error(WpError::new(
                        ErrorCode::InternalError,
                        "unexpected worker response for ListWindows",
                    )),
                }
            }
            DaemonRequest::Observe {
                target,
                max_bytes,
                max_nodes,
            } => {
                let mut cfg = self.budget.clone();
                if let Some(mb) = max_bytes {
                    cfg.max_bytes = mb.clamp(256, 32_768);
                }
                if let Some(mn) = max_nodes {
                    cfg.max_nodes = mn.clamp(1, 200);
                }
                let walk_req = WorkerRequest::WalkWindow {
                    target,
                    max_visited: cfg.max_visited,
                    max_depth: cfg.max_depth,
                    timeout_ms: cfg.timeout_ms,
                };
                match self
                    .worker
                    .execute(walk_req, Duration::from_millis(cfg.timeout_ms + 1000))
                {
                    WorkerResponse::WindowTree {
                        window,
                        root,
                        visited: _,
                        timed_out,
                        elapsed_ms,
                    } => {
                        let raw_nodes = count_raw_nodes(&root);
                        let flat = fold_and_assign_refs(&root, &mut self.registry);
                        let folded_nodes = flat.len();
                        let quality_score =
                            compute_uia_quality_score(window.rect, &flat, timed_out);
                        let escalate_ocr = quality_score < cfg.quality_threshold;
                        let (epoch, snapshot_id) =
                            self.registry.commit_snapshot(window.hwnd, flat.clone());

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
                            compact_text: packed.text,
                        })
                    }
                    WorkerResponse::Error(e) => DaemonResponse::Error(e),
                    _ => DaemonResponse::Error(WpError::new(
                        ErrorCode::InternalError,
                        "unexpected worker response for WalkWindow",
                    )),
                }
            }
            DaemonRequest::Query {
                snapshot_id,
                filter,
            } => {
                let Some(active_id) = self.registry.current_snapshot_id().map(|s| s.to_string())
                else {
                    return DaemonResponse::Error(WpError::new(
                        ErrorCode::RefNotFound,
                        "no active snapshot; call observe first",
                    ));
                };
                if let Some(req_id) = snapshot_id {
                    if req_id != active_id {
                        return DaemonResponse::Error(WpError::new(
                            ErrorCode::RefTombstoned,
                            format!(
                                "snapshot '{req_id}' is stale; active snapshot is '{active_id}'"
                            ),
                        ));
                    }
                }
                let matches = filter_nodes(self.registry.last_nodes(), &filter);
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
            DaemonRequest::Act(act_req) => self.handle_act(act_req),
            DaemonRequest::SessionControl { action } => {
                match action {
                    SessionAction::Pause => self.paused = true,
                    SessionAction::Resume => self.paused = false,
                    SessionAction::Shutdown => self.shutdown_requested = true,
                    SessionAction::Status => {}
                }
                DaemonResponse::SessionStatus(SessionStatus {
                    daemon_pid: std::process::id(),
                    paused: self.paused,
                    active_epoch: self.registry.current_epoch(),
                    active_snapshot_id: self.registry.current_snapshot_id().map(|s| s.to_string()),
                    live_refs: self.registry.live_count(),
                    tombstoned_refs: self.registry.tombstone_count(),
                    journal_entries: self.journal.count(),
                })
            }
        }
    }

    fn handle_act(&mut self, req: ActRequest) -> DaemonResponse {
        if self.paused {
            return DaemonResponse::Error(WpError::new(
                ErrorCode::UserTakeoverActive,
                "session is paused; resume via session_control before executing actions",
            ));
        }

        // 1. Check persistent SQLite WAL Idempotency Journal BEFORE touching the target.
        let req_hash = IdempotencyJournal::compute_request_hash(&req);
        if let Some(ref key) = req.idempotency_key {
            match self.journal.check(key, &req_hash) {
                Ok(JournalCheck::Replay(receipt)) => return DaemonResponse::Act(receipt),
                Ok(JournalCheck::Proceed) => {}
                Err(e) => return DaemonResponse::Error(e),
            }
        }

        // 2. Resolve non-recycled tombstoned `ref_id`.
        let bound = match self.registry.resolve(&req.ref_id) {
            Ok(b) => b.clone(),
            Err(e) => return DaemonResponse::Error(e),
        };

        // 3. Dispatch action across serializable WorkerRequest boundary.
        let wreq = WorkerRequest::ExecuteAction {
            hwnd: bound.hwnd,
            fingerprint: bound.fingerprint.clone(),
            action: req.action.clone(),
            allow_pointer_fallback: req.allow_pointer_fallback,
        };
        let receipt = match self.worker.execute(wreq, Duration::from_secs(3)) {
            WorkerResponse::ActionExecuted {
                channel,
                verified_by_readback,
                detail,
            } => ActionReceipt {
                status: if verified_by_readback {
                    ActionStatus::Verified
                } else {
                    ActionStatus::AcceptedUnverified
                },
                ref_id: bound.ref_id.clone(),
                epoch: bound.epoch,
                channel,
                detail,
                error: None,
            },
            WorkerResponse::Error(err) => ActionReceipt {
                status: ActionStatus::Refused,
                ref_id: bound.ref_id.clone(),
                epoch: bound.epoch,
                channel: "none".into(),
                detail: err.message.clone(),
                error: Some(err),
            },
            _ => ActionReceipt {
                status: ActionStatus::Unknown,
                ref_id: bound.ref_id.clone(),
                epoch: bound.epoch,
                channel: "none".into(),
                detail: "unexpected worker response".into(),
                error: None,
            },
        };

        // 4. Record executed receipt in SQLite WAL journal if an idempotency_key was provided.
        if let Some(ref key) = req.idempotency_key {
            if receipt.status != ActionStatus::Refused {
                let _ = self.journal.record(key, &req_hash, &receipt);
            }
        }

        DaemonResponse::Act(receipt)
    }
}

/// Create a DACL-locked Named Pipe server instance accessible ONLY to Owner (`OW`) and SYSTEM (`SY`).
unsafe fn create_dacl_pipe(pipe_name: &str) -> Result<HANDLE, WpError> {
    // SDDL: Protected DACL granting Generic All only to Creator/Owner (OW) and Local System (SY).
    let sddl = HSTRING::from("D:P(A;;GA;;;OW)(A;;GA;;;SY)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    ConvertStringSecurityDescriptorToSecurityDescriptorW(
        PCWSTR(sddl.as_ptr()),
        SDDL_REVISION_1,
        &mut sd,
        None,
    )
    .map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("ConvertStringSecurityDescriptorToSecurityDescriptorW failed: {e:?}"),
        )
    })?;

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    let wide_name = HSTRING::from(pipe_name);
    let handle = CreateNamedPipeW(
        PCWSTR(wide_name.as_ptr()),
        PIPE_ACCESS_DUPLEX,
        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_UNLIMITED_INSTANCES,
        65_536,
        65_536,
        0,
        Some(&sa),
    );

    let _ = LocalFree(HLOCAL(sd.0));

    if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
        return Err(WpError::new(
            ErrorCode::InternalError,
            format!("CreateNamedPipeW failed for {pipe_name}"),
        ));
    }
    Ok(handle)
}

/// Run the persistent DACL-locked Named Pipe daemon loop until `shutdown` or `idle_secs`.
pub fn run_daemon_server(pipe_name: &str, journal_path: PathBuf, idle_secs: u64) -> Result<(), WpError> {
    let mut engine = DaemonEngine::new(journal_path)?;
    let idle_limit = Duration::from_secs(idle_secs.max(10));
    let mut last_active = Instant::now();

    while !engine.should_shutdown() {
        let pipe = unsafe { create_dacl_pipe(pipe_name)? };

        // Wait for a client connection (blocking per instance; client disconnects cleanly after 1 JSON line).
        let connected = unsafe { ConnectNamedPipe(pipe, None) };
        if connected.is_err() {
            // ERROR_PIPE_CONNECTED (0x80070217) means client connected before ConnectNamedPipe ran.
            let code = connected.unwrap_err().code().0 as u32;
            if code != 0x8007_0217 {
                unsafe {
                    let _ = CloseHandle(pipe);
                }
                if last_active.elapsed() >= idle_limit {
                    break;
                }
                continue;
            }
        }

        last_active = Instant::now();
        let response = match read_pipe_line(pipe) {
            Ok(line) => match serde_json::from_str::<DaemonRequest>(&line) {
                Ok(req) => engine.handle(req),
                Err(e) => DaemonResponse::Error(WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid DaemonRequest JSON: {e}"),
                )),
            },
            Err(e) => DaemonResponse::Error(e),
        };

        if let Ok(mut out) = serde_json::to_string(&response) {
            out.push('\n');
            let _ = write_pipe_all(pipe, out.as_bytes());
        }

        unsafe {
            let _ = FlushFileBuffers(pipe);
            let _ = DisconnectNamedPipe(pipe);
            let _ = CloseHandle(pipe);
        }

        if last_active.elapsed() >= idle_limit {
            break;
        }
    }
    Ok(())
}

fn read_pipe_line(pipe: HANDLE) -> Result<String, WpError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let mut bytes_read = 0u32;
        let res = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut bytes_read), None) };
        if bytes_read > 0 {
            buf.extend_from_slice(&chunk[..bytes_read as usize]);
            if buf.contains(&b'\n') || buf.len() >= 1_048_576 {
                break;
            }
        }
        if res.is_err() || bytes_read == 0 {
            break;
        }
    }
    String::from_utf8(buf).map_err(|e| {
        WpError::new(ErrorCode::InvalidRequest, format!("non-UTF8 pipe payload: {e}"))
    })
}

fn write_pipe_all(pipe: HANDLE, mut data: &[u8]) -> Result<(), WpError> {
    while !data.is_empty() {
        let mut written = 0u32;
        unsafe {
            WriteFile(pipe, Some(data), Some(&mut written), None).map_err(|e| {
                WpError::new(ErrorCode::InternalError, format!("WriteFile failed: {e:?}"))
            })?;
        }
        if written == 0 {
            break;
        }
        data = &data[written as usize..];
    }
    Ok(())
}

/// Send one `DaemonRequest` over the Named Pipe, auto-spawning `wp-daemon` if not running.
pub fn call_or_spawn_daemon(pipe_name: &str, req: &DaemonRequest) -> Result<DaemonResponse, WpError> {
    if let Ok(resp) = send_once(pipe_name, req) {
        return Ok(resp);
    }

    // Auto-spawn detached background daemon via `current_exe() daemon`.
    let exe = std::env::current_exe().map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("failed to locate current_exe for daemon spawn: {e}"),
        )
    })?;
    Command::new(exe)
        .args(["daemon", "--pipe", pipe_name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to spawn wp-daemon: {e}"),
            )
        })?;

    // Retry pipe connection with short backoff up to 2.5s.
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(80));
        if let Ok(resp) = send_once(pipe_name, req) {
            return Ok(resp);
        }
    }

    Err(WpError::new(
        ErrorCode::WorkerTimeout,
        format!("timed out connecting to wp-daemon at {pipe_name}"),
    ))
}

fn send_once(pipe_name: &str, req: &DaemonRequest) -> Result<DaemonResponse, WpError> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_name)
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("pipe open failed ({pipe_name}): {e}"),
            )
        })?;

    let mut payload = serde_json::to_string(req).map_err(|e| {
        WpError::new(ErrorCode::InvalidRequest, format!("serialize failed: {e}"))
    })?;
    payload.push('\n');
    file.write_all(payload.as_bytes()).map_err(|e| {
        WpError::new(ErrorCode::InternalError, format!("pipe write failed: {e}"))
    })?;
    file.flush().map_err(|e| {
        WpError::new(ErrorCode::InternalError, format!("pipe flush failed: {e}"))
    })?;

    let mut reader = BufReader::new(file);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| {
        WpError::new(ErrorCode::InternalError, format!("pipe read failed: {e}"))
    })?;
    serde_json::from_str::<DaemonResponse>(&line).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("invalid DaemonResponse JSON from daemon: {e}"),
        )
    })
}
