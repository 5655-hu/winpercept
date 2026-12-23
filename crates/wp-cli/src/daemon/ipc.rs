//! Concurrent DACL-locked Named Pipe server, non-blocking `SessionControl` fast-path,
//! `WaitNamedPipeW` (`ERROR_PIPE_BUSY`) retry, and auto-spawn client helper.

use super::{DaemonEngine, StatusSnapshot};
use crate::daemon::takeover_win32::{spawn_raw_input_thread, ModifierGuard, TakeoverController};
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use wp_core::config::RuntimeConfig;
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::{DaemonRequest, DaemonResponse, SessionAction, SessionStatus};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const ERROR_PIPE_BUSY_CODE: i32 = 231;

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

/// Create a DACL-locked Named Pipe server instance accessible ONLY to Owner (`OW`) and SYSTEM (`SY`).
pub(crate) unsafe fn create_dacl_pipe(pipe_name: &str) -> Result<HANDLE, WpError> {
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

fn dispatch_engine_request(
    eng: &Mutex<DaemonEngine>,
    sc: &Mutex<StatusSnapshot>,
    sd: &AtomicBool,
    consent_ui_lock: &Mutex<()>,
    req: DaemonRequest,
) -> (DaemonResponse, bool) {
    let can_defer = !matches!(req, DaemonRequest::Batch(_));
    let (resp, pending, wake) = {
        let mut guard = eng.lock().unwrap_or_else(|e| e.into_inner());
        let resp = if can_defer {
            guard.handle_with_consent_defer(req.clone())
        } else {
            guard.handle(req.clone())
        };
        let pending = guard.take_pending_native_consent();
        if let Ok(mut cache) = sc.lock() {
            *cache = guard.status_snapshot();
        }
        let wake = guard.should_shutdown();
        if wake {
            sd.store(true, Ordering::Release);
        }
        (resp, pending, wake)
    };

    let Some(pending) = pending else {
        return (resp, wake);
    };

    // Prompt outside `eng.lock()` so read-only RPCs (`desktop_list`, `observe`, `query`, etc.)
    // stay responsive while the native Win32 confirmation dialog waits for human input.
    let choice_res = {
        let _ui_guard = consent_ui_lock.lock().unwrap_or_else(|e| e.into_inner());
        super::consent_ui::prompt_native_consent(pending.prompt, pending.takeover)
    };

    let mut guard = eng.lock().unwrap_or_else(|e| e.into_inner());
    match choice_res {
        Ok(super::consent_ui::ConsentPromptDecision::ApproveOnce) => {
            match super::consent_ui::generate_random_bytes_32() {
                Ok(rand) => guard.grant_native_consent_once(&pending.expected_scope, rand),
                Err(e) => guard.set_native_consent_denied(pending.expected_scope, e),
            }
        }
        Ok(super::consent_ui::ConsentPromptDecision::ApproveSessionRule) => {
            if let Some(ref prefix) = pending.allow_session_rule {
                guard.grant_native_consent_session_rule(prefix);
            } else {
                match super::consent_ui::generate_random_bytes_32() {
                    Ok(rand) => guard.grant_native_consent_once(&pending.expected_scope, rand),
                    Err(e) => guard.set_native_consent_denied(pending.expected_scope, e),
                }
            }
        }
        Ok(super::consent_ui::ConsentPromptDecision::RejectedInjectedClick) => {
            guard.set_native_consent_denied(
                pending.expected_scope,
                WpError::new(
                    ErrorCode::PolicyDenied,
                    "consent approval rejected: no recent physical hardware input (synthetic click blocked)",
                ),
            );
        }
        Ok(
            super::consent_ui::ConsentPromptDecision::Deny
            | super::consent_ui::ConsentPromptDecision::Timeout,
        ) => {
            guard.set_native_consent_denied(
                pending.expected_scope,
                WpError::new(
                    ErrorCode::ConsentRequired,
                    "action denied by user or native consent dialog timed out",
                ),
            );
        }
        Err(e) => guard.set_native_consent_denied(pending.expected_scope, e),
    }
    // Retry once with the recorded native consent outcome so response wrapping matches the op.
    let final_resp = guard.handle(req);
    if let Ok(mut cache) = sc.lock() {
        *cache = guard.status_snapshot();
    }
    let wake = guard.should_shutdown();
    if wake {
        sd.store(true, Ordering::Release);
    }
    (final_resp, wake)
}

fn wake_accept_loop(pipe_name: &str) {
    let _ = OpenOptions::new().read(true).write(true).open(pipe_name);
}

#[allow(clippy::too_many_arguments)]
fn handle_session_control_fast(
    action: SessionAction,
    takeover: &TakeoverController,
    manual_paused: &AtomicBool,
    shutdown_flag: &AtomicBool,
    invalidate_pending: &AtomicBool,
    status_cache: &Mutex<StatusSnapshot>,
    engine: &Mutex<DaemonEngine>,
    hud_notifier: Option<&super::hud::HudNotifier>,
) -> SessionStatus {
    match action {
        SessionAction::Pause => {
            manual_paused.store(true, Ordering::Release);
            takeover.trigger_manual_pause();
            if let Some(n) = hud_notifier {
                n.notify();
            }
        }
        SessionAction::Resume => {
            takeover.resume();
            manual_paused.store(false, Ordering::Release);
            invalidate_pending.store(true, Ordering::Release);
            if let Ok(mut eng) = engine.try_lock() {
                eng.apply_pending_invalidation();
                if let Ok(mut sc) = status_cache.lock() {
                    *sc = eng.status_snapshot();
                }
            } else if let Ok(mut sc) = status_cache.lock() {
                sc.tombstoned_refs = sc.tombstoned_refs.saturating_add(sc.live_refs);
                sc.live_refs = 0;
                sc.active_snapshot_id = None;
                sc.active_epoch = sc.active_epoch.saturating_add(1);
            }
            if let Some(n) = hud_notifier {
                n.notify();
            }
        }
        SessionAction::Shutdown => {
            shutdown_flag.store(true, Ordering::Release);
            takeover.wake_worker();
            if let Some(n) = hud_notifier {
                n.notify();
            }
        }
        SessionAction::Status => {}
    }

    let snap = status_cache.lock().map(|g| g.clone()).unwrap_or_default();
    let (takeover_active, takeover_reason, takeover_events_count, last_freeze_latency_ms) =
        takeover.snapshot_status();
    let (takeover_episode_count, takeover_events_in_episode) = takeover.episode_counts();
    let takeover_mouse_telemetry = Some(takeover.mouse_telemetry());
    let paused = manual_paused.load(Ordering::Acquire) || takeover_active;

    SessionStatus {
        daemon_pid: std::process::id(),
        paused,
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
        consent_mode: snap.consent_mode,
        active_session_rules: snap.active_session_rules,
    }
}

/// Optional startup flags for `run_daemon_server_with_options`.
#[derive(Debug, Clone, Default)]
pub struct DaemonRunOptions {
    pub record_failures: bool,
    pub flight_dir: Option<PathBuf>,
    pub hud: bool,
    pub no_hud: bool,
    pub allow_read_roots: Vec<String>,
    pub allow_write_roots: Vec<String>,
    pub allow_clipboard_read: bool,
    pub profile: Option<String>,
    pub native_consent: bool,
    pub bridge_dir: Option<PathBuf>,
}

/// Run the concurrent DACL-locked Named Pipe daemon loop until `shutdown` or `idle_secs`.
#[allow(dead_code)]
pub fn run_daemon_server(
    pipe_name: &str,
    journal_path: PathBuf,
    idle_secs: u64,
) -> Result<(), WpError> {
    run_daemon_server_with_options(
        pipe_name,
        journal_path,
        idle_secs,
        DaemonRunOptions::default(),
    )
}

/// Run the concurrent DACL-locked Named Pipe daemon loop with explicit runtime options.
pub fn run_daemon_server_with_options(
    pipe_name: &str,
    journal_path: PathBuf,
    idle_secs: u64,
    opts: DaemonRunOptions,
) -> Result<(), WpError> {
    let mut config = RuntimeConfig::load_default();
    if opts.record_failures {
        config.flight_recorder.enabled = true;
    }
    if let Some(dir) = opts.flight_dir {
        config.flight_recorder.output_dir = Some(dir.to_string_lossy().to_string());
    }
    if !opts.allow_read_roots.is_empty() {
        config
            .channels
            .sys
            .allowed_read_roots
            .extend(opts.allow_read_roots);
    }
    if !opts.allow_write_roots.is_empty() {
        config
            .channels
            .sys
            .allowed_write_roots
            .extend(opts.allow_write_roots);
    }
    if opts.allow_clipboard_read {
        config.channels.sys.allow_clipboard_read = true;
    }
    if let Some(ref prof_str) = opts.profile {
        config.profile = wp_core::policy::PolicyProfile::parse(prof_str).ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("unknown --profile '{prof_str}' (expected standard|readonly|vm_sandbox)"),
            )
        })?;
    }
    if opts.native_consent {
        config.safety.consent_mode = wp_core::consent::ConsentMode::NativePopup;
    }
    let bridge_dir = opts.bridge_dir.clone();
    let mut engine_raw = DaemonEngine::with_config(journal_path, config)?;
    let hud_on = super::hud::hud_enabled_for_runtime(opts.hud, opts.no_hud);
    engine_raw.set_hud_enabled(hud_on);

    let takeover = engine_raw.takeover_controller();
    let manual_paused = engine_raw.manual_paused_flag();
    let shutdown_flag = engine_raw.shutdown_flag();
    let invalidate_pending = engine_raw.invalidate_pending_flag();
    let status_cache = Arc::new(Mutex::new(engine_raw.status_snapshot()));
    let hud_activity = Arc::new(Mutex::new(super::hud::HudActivity::default()));

    let mut hud_notifier: Option<super::hud::HudNotifier> = None;
    let _hud_handle = if hud_on {
        match super::hud::spawn_hud_thread(super::hud::HudStateSource {
            takeover: Arc::clone(&takeover),
            manual_paused: Arc::clone(&manual_paused),
            status_cache: Arc::clone(&status_cache),
            activity: Arc::clone(&hud_activity),
        }) {
            Ok(handle) => {
                let notifier = handle.notifier();
                engine_raw.set_hud_notifier(Some(notifier.clone()));
                hud_notifier = Some(notifier);
                Some(handle)
            }
            Err(e) => {
                eprintln!("[wp-daemon] warning: HUD overlay unavailable: {e}");
                engine_raw.set_hud_enabled(false);
                if let Ok(mut sc) = status_cache.lock() {
                    sc.hud_enabled = false;
                }
                None
            }
        }
    } else {
        None
    };

    let engine = Arc::new(Mutex::new(engine_raw));

    ModifierGuard::install_panic_hook(takeover.modifier_tracker());
    let _mod_guard = ModifierGuard::new(takeover.modifier_tracker());
    let _raw_input = match spawn_raw_input_thread(Arc::clone(&takeover)) {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("[wp-daemon] warning: Raw Input thread unavailable: {e}");
            None
        }
    };

    let start = Instant::now();
    let last_active_ms = Arc::new(AtomicU64::new(0));
    let idle_limit_ms = idle_secs.max(10).saturating_mul(1000);
    let consent_ui_lock = Arc::new(Mutex::new(()));

    // Optional HMAC-authenticated Host <-> Windows Sandbox/VM file-channel bridge.
    if let Some(bdir) = bridge_dir {
        let token = super::bridge::read_bridge_token(&bdir)?;
        let sd = Arc::clone(&shutdown_flag);
        let eng = Arc::clone(&engine);
        let sc = Arc::clone(&status_cache);
        let la = Arc::clone(&last_active_ms);
        let cu = Arc::clone(&consent_ui_lock);
        let pname = pipe_name.to_string();
        std::thread::Builder::new()
            .name("wp-sandbox-bridge".into())
            .spawn(move || {
                let mut replay = super::bridge::BridgeReplayFilter::default();
                while !sd.load(Ordering::Acquire) {
                    super::bridge::poll_bridge_once_with_replay(
                        &bdir,
                        &token,
                        &mut replay,
                        |req| {
                            la.store(start.elapsed().as_millis() as u64, Ordering::Release);
                            let (resp, wake) = dispatch_engine_request(&eng, &sc, &sd, &cu, req);
                            if wake {
                                wake_accept_loop(&pname);
                            }
                            resp
                        },
                    );
                    std::thread::sleep(Duration::from_millis(30));
                }
            })
            .ok();
    }

    // Lightweight idle watchdog so idle-exit unblocks ConnectNamedPipe cleanly.
    {
        let sd = Arc::clone(&shutdown_flag);
        let la = Arc::clone(&last_active_ms);
        let pname = pipe_name.to_string();
        std::thread::Builder::new()
            .name("wp-daemon-idle".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(500));
                if sd.load(Ordering::Acquire) {
                    break;
                }
                let now_ms = start.elapsed().as_millis() as u64;
                if now_ms.saturating_sub(la.load(Ordering::Acquire)) >= idle_limit_ms {
                    sd.store(true, Ordering::Release);
                    wake_accept_loop(&pname);
                    break;
                }
            })
            .ok();
    }

    while !shutdown_flag.load(Ordering::Acquire) {
        let pipe = unsafe { create_dacl_pipe(pipe_name)? };
        let connected = unsafe { ConnectNamedPipe(pipe, None) };
        if connected.is_err() {
            let code = connected.unwrap_err().code().0 as u32;
            if code != 0x8007_0217 {
                unsafe {
                    let _ = CloseHandle(pipe);
                }
                continue;
            }
        }

        if shutdown_flag.load(Ordering::Acquire) {
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
                let _ = CloseHandle(pipe);
            }
            break;
        }

        last_active_ms.store(start.elapsed().as_millis() as u64, Ordering::Release);

        let pipe_raw = pipe.0 as usize;
        let eng = Arc::clone(&engine);
        let tk = Arc::clone(&takeover);
        let mp = Arc::clone(&manual_paused);
        let sd = Arc::clone(&shutdown_flag);
        let ip = Arc::clone(&invalidate_pending);
        let sc = Arc::clone(&status_cache);
        let la = Arc::clone(&last_active_ms);
        let cu = Arc::clone(&consent_ui_lock);
        let hn = hud_notifier.clone();
        let pname = pipe_name.to_string();

        std::thread::spawn(move || {
            let handle = HANDLE(pipe_raw as *mut c_void);
            let mut wake_on_shutdown = false;

            let response = match read_pipe_line(handle) {
                Ok(line) => match serde_json::from_str::<DaemonRequest>(&line) {
                    Ok(DaemonRequest::SessionControl { action }) => {
                        wake_on_shutdown = matches!(action, SessionAction::Shutdown);
                        DaemonResponse::SessionStatus(handle_session_control_fast(
                            action,
                            &tk,
                            &mp,
                            &sd,
                            &ip,
                            &sc,
                            &eng,
                            hn.as_ref(),
                        ))
                    }
                    Ok(req) => {
                        let _op_guard = super::hud::hud_op_tag(&req)
                            .and_then(|tag| hn.as_ref().map(|n| n.begin_op(tag)));
                        let (resp, wake) = dispatch_engine_request(&eng, &sc, &sd, &cu, req);
                        if wake {
                            wake_on_shutdown = true;
                        }
                        resp
                    }
                    Err(e) => DaemonResponse::Error(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid DaemonRequest JSON: {e}"),
                    )),
                },
                Err(e) => DaemonResponse::Error(e),
            };

            if let Ok(mut out) = serde_json::to_string(&response) {
                out.push('\n');
                let _ = write_pipe_all(handle, out.as_bytes());
            }

            unsafe {
                let _ = FlushFileBuffers(handle);
                let _ = DisconnectNamedPipe(handle);
                let _ = CloseHandle(handle);
            }

            la.store(start.elapsed().as_millis() as u64, Ordering::Release);
            if wake_on_shutdown {
                wake_accept_loop(&pname);
            }
        });
    }

    Ok(())
}

pub(crate) fn read_pipe_line(pipe: HANDLE) -> Result<String, WpError> {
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
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("non-UTF8 pipe payload: {e}"),
        )
    })
}

pub(crate) fn write_pipe_all(pipe: HANDLE, mut data: &[u8]) -> Result<(), WpError> {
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

/// Non-spawning probe querying an already-running `wp-daemon` on `pipe_name`.
pub fn probe_daemon_status(pipe_name: &str) -> Result<SessionStatus, WpError> {
    let req = DaemonRequest::SessionControl {
        action: SessionAction::Status,
    };
    match send_with_busy_retry(pipe_name, &req, 2, 250)? {
        DaemonResponse::SessionStatus(st) => Ok(st),
        DaemonResponse::Error(e) => Err(e),
        _ => Err(WpError::new(
            ErrorCode::InternalError,
            "unexpected response to daemon status probe",
        )),
    }
}

struct SpawnMutexGuard {
    handle: HANDLE,
    locked: bool,
}

impl SpawnMutexGuard {
    fn acquire(pipe_name: &str, timeout_ms: u32) -> Option<Self> {
        // Stable FNV-1a hash of lowercase pipe name for per-pipe spawn serialization.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in pipe_name.to_ascii_lowercase().bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let mutex_name = HSTRING::from(format!(r"Local\winpercept-spawn-{hash:016x}"));
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())).ok()?;
            let wait = WaitForSingleObject(handle, timeout_ms);
            let locked = wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED;
            if !locked {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle, locked })
        }
    }
}

impl Drop for SpawnMutexGuard {
    fn drop(&mut self) {
        unsafe {
            if self.locked {
                let _ = ReleaseMutex(self.handle);
            }
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Send one `DaemonRequest` over the Named Pipe, retrying `ERROR_PIPE_BUSY` (`WaitNamedPipeW`)
/// up to 3 attempts before auto-spawning `wp-daemon` (serialized per pipe via a named mutex,
/// surfacing early daemon exit stderr immediately).
pub fn call_or_spawn_daemon(
    pipe_name: &str,
    req: &DaemonRequest,
) -> Result<DaemonResponse, WpError> {
    if let Ok(resp) = send_with_busy_retry(pipe_name, req, 3, 1000) {
        return Ok(resp);
    }

    // Serialize concurrent client spawns for the same pipe (e.g. MCP + CLI racing on startup).
    let _spawn_guard = SpawnMutexGuard::acquire(pipe_name, 3000);
    if let Ok(resp) = send_with_busy_retry(pipe_name, req, 2, 250) {
        return Ok(resp);
    }

    let exe = std::env::current_exe().map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("failed to locate current_exe for daemon spawn: {e}"),
        )
    })?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let err_log_path = std::env::temp_dir().join(format!(
        "wp-daemon-spawn-{}-{nonce}.err",
        std::process::id()
    ));
    let stderr_stdio = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&err_log_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let mut child = Command::new(exe)
        .args(["daemon", "--pipe", pipe_name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_stdio)
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_file(&err_log_path);
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to spawn wp-daemon: {e}"),
            )
        })?;

    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(60));
        if let Ok(resp) = send_with_busy_retry(pipe_name, req, 2, 250) {
            let _ = std::fs::remove_file(&err_log_path);
            return Ok(resp);
        }
        if let Ok(Some(status)) = child.try_wait() {
            // One last probe in case a sibling daemon won the pipe race.
            if let Ok(resp) = send_with_busy_retry(pipe_name, req, 2, 250) {
                let _ = std::fs::remove_file(&err_log_path);
                return Ok(resp);
            }
            let raw_err = std::fs::read_to_string(&err_log_path).unwrap_or_default();
            let _ = std::fs::remove_file(&err_log_path);
            let trimmed = wp_core::redact::scrub_secrets(raw_err.trim());
            let snippet = wp_core::pack::truncate_utf8(&trimmed, 1024);
            let msg = if snippet.is_empty() {
                format!("wp-daemon exited early ({status}) before serving {pipe_name}")
            } else {
                format!("wp-daemon exited early ({status}) before serving {pipe_name}: {snippet}")
            };
            return Err(WpError::new(ErrorCode::InternalError, msg));
        }
    }

    let _ = std::fs::remove_file(&err_log_path);
    Err(WpError::new(
        ErrorCode::WorkerTimeout,
        format!("timed out connecting to wp-daemon at {pipe_name}"),
    ))
}

fn send_with_busy_retry(
    pipe_name: &str,
    req: &DaemonRequest,
    max_attempts: usize,
    wait_ms: u32,
) -> Result<DaemonResponse, WpError> {
    let wide = HSTRING::from(pipe_name);
    for attempt in 0..max_attempts {
        match send_once(pipe_name, req) {
            Ok(resp) => return Ok(resp),
            Err(SendOnceErr::Busy(err)) if attempt + 1 < max_attempts => {
                let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), wait_ms) };
                if attempt + 2 == max_attempts {
                    // Final busy retry also gets a brief yield.
                    std::thread::sleep(Duration::from_millis(10));
                }
                let _ = err;
            }
            Err(SendOnceErr::Busy(err)) | Err(SendOnceErr::Other(err)) => return Err(err),
        }
    }
    Err(WpError::new(
        ErrorCode::WorkerTimeout,
        format!("pipe busy retries exhausted for {pipe_name}"),
    ))
}

enum SendOnceErr {
    Busy(WpError),
    Other(WpError),
}

fn send_once(pipe_name: &str, req: &DaemonRequest) -> Result<DaemonResponse, SendOnceErr> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_name)
        .map_err(|e| {
            let wp_err = WpError::new(
                ErrorCode::InternalError,
                format!("pipe open failed ({pipe_name}): {e}"),
            );
            if e.raw_os_error() == Some(ERROR_PIPE_BUSY_CODE) {
                SendOnceErr::Busy(wp_err)
            } else {
                SendOnceErr::Other(wp_err)
            }
        })?;

    let mut payload = serde_json::to_string(req).map_err(|e| {
        SendOnceErr::Other(WpError::new(
            ErrorCode::InvalidRequest,
            format!("serialize failed: {e}"),
        ))
    })?;
    payload.push('\n');
    file.write_all(payload.as_bytes()).map_err(|e| {
        SendOnceErr::Other(WpError::new(
            ErrorCode::InternalError,
            format!("pipe write failed: {e}"),
        ))
    })?;
    file.flush().map_err(|e| {
        SendOnceErr::Other(WpError::new(
            ErrorCode::InternalError,
            format!("pipe flush failed: {e}"),
        ))
    })?;

    let mut reader = BufReader::new(file);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| {
        SendOnceErr::Other(WpError::new(
            ErrorCode::InternalError,
            format!("pipe read failed: {e}"),
        ))
    })?;
    serde_json::from_str::<DaemonResponse>(&line).map_err(|e| {
        SendOnceErr::Other(WpError::new(
            ErrorCode::InternalError,
            format!("invalid DaemonResponse JSON from daemon: {e}"),
        ))
    })
}
