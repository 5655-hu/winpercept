//! Chromium/Edge Native Messaging stdio host (`winpercept native-host`) and opt-in
//! per-user manifest installer (`winpercept browser-ext install|uninstall`).
//!
//! Speaks Chromium's 4-byte little-endian length-prefixed JSON protocol on `stdin`/`stdout`
//! and forwards messages to the per-user DACL-locked Named Pipe `\\.\pipe\winpercept-ext-<user>`.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::FlushFileBuffers;
use windows::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};
use wp_core::error::{ErrorCode, WpError};

pub const NATIVE_HOST_NAME: &str = "com.winpercept.bridge";
const MAX_NATIVE_MSG_BYTES: usize = 4 * 1024 * 1024;

pub fn default_ext_pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let clean: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!(r"\\.\pipe\winpercept-ext-{clean}")
}

/// Read one 4-byte LE length-prefixed JSON frame from `reader`. Returns `Ok(None)` on clean EOF.
pub fn read_native_frame<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_NATIVE_MSG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("native messaging frame size {len} out of bounds"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// Write one 4-byte LE length-prefixed JSON frame to `writer`.
pub fn write_native_frame<W: Write>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_NATIVE_MSG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "native messaging payload exceeds 4 MiB limit",
        ));
    }
    let len = (payload.len() as u32).to_le_bytes();
    writer.write_all(&len)?;
    writer.write_all(payload)?;
    writer.flush()
}

/// Run the stdio relay hosting the per-user DACL-locked Named Pipe `pipe_name`
/// and forwarding `browser_ext` RPC requests to the MV3 extension over Native Messaging.
///
/// The extension spawns `winpercept native-host` and keeps `stdin`/`stdout` open.
/// `browser_ext.rs` connects to `pipe_name`, writes one JSON line `{ id, op, params }\n`,
/// and receives the matching JSON reply line from `background.js`.
pub fn run_native_host(pipe_name: &str) -> Result<(), WpError> {
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let pending: Arc<Mutex<HashMap<String, mpsc::Sender<String>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let stop = Arc::new(AtomicBool::new(false));

    // Reader thread drains extension replies from stdin and routes them by `id`.
    let reader_pending = Arc::clone(&pending);
    let reader_stop = Arc::clone(&stop);
    let wake_pipe = pipe_name.to_string();
    std::thread::Builder::new()
        .name("wp-native-host-in".into())
        .spawn(move || {
            let stdin = io::stdin();
            let mut in_lock = stdin.lock();
            loop {
                match read_native_frame(&mut in_lock) {
                    Ok(Some(frame)) => {
                        let Ok(text) = String::from_utf8(frame) else {
                            continue;
                        };
                        let id_opt = serde_json::from_str::<Value>(&text)
                            .ok()
                            .and_then(|v| v.get("id").and_then(|s| s.as_str()).map(String::from));
                        if let Some(id) = id_opt {
                            let tx_opt = reader_pending
                                .lock()
                                .ok()
                                .and_then(|mut map| map.remove(&id));
                            if let Some(tx) = tx_opt {
                                let _ = tx.send(text);
                            }
                        }
                    }
                    Ok(None) | Err(_) => {
                        reader_stop.store(true, Ordering::Release);
                        let _ = OpenOptions::new().read(true).write(true).open(&wake_pipe);
                        break;
                    }
                }
            }
        })
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to spawn native-host stdin reader: {e}"),
            )
        })?;

    while !stop.load(Ordering::Acquire) {
        let pipe = unsafe { crate::daemon::ipc::create_dacl_pipe(pipe_name)? };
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
        if stop.load(Ordering::Acquire) {
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
                let _ = CloseHandle(pipe);
            }
            break;
        }
        let pipe_raw = pipe.0 as usize;
        let out = Arc::clone(&stdout);
        let pend = Arc::clone(&pending);
        std::thread::spawn(move || {
            let handle = HANDLE(pipe_raw as *mut c_void);
            let reply = match crate::daemon::ipc::read_pipe_line(handle) {
                Ok(line) => {
                    let trimmed = line.trim();
                    let parsed = serde_json::from_str::<Value>(trimmed).ok();
                    let req_id = parsed
                        .as_ref()
                        .and_then(|v| v.get("id").and_then(|s| s.as_str()).map(String::from));
                    if let Some(id) = req_id {
                        let (tx, rx) = mpsc::channel::<String>();
                        if let Ok(mut map) = pend.lock() {
                            map.insert(id.clone(), tx);
                        }
                        let write_res = out.lock().map_err(|_| ()).and_then(|mut guard| {
                            write_native_frame(&mut *guard, trimmed.as_bytes()).map_err(|_| ())
                        });
                        if write_res.is_err() {
                            if let Ok(mut map) = pend.lock() {
                                map.remove(&id);
                            }
                            json!({ "id": id, "ok": false, "error": "native-host stdout write failed" }).to_string()
                        } else {
                            match rx.recv_timeout(Duration::from_secs(5)) {
                                Ok(resp_json) => resp_json,
                                Err(_) => {
                                    if let Ok(mut map) = pend.lock() {
                                        map.remove(&id);
                                    }
                                    json!({ "id": id, "ok": false, "error": "browser_ext extension reply timed out (5s)" }).to_string()
                                }
                            }
                        }
                    } else {
                        json!({ "ok": false, "error": "browser_ext request missing string 'id'" })
                            .to_string()
                    }
                }
                Err(e) => {
                    json!({ "ok": false, "error": format!("browser_ext pipe read error: {e}") })
                        .to_string()
                }
            };
            let mut bytes = reply.into_bytes();
            bytes.push(b'\n');
            let _ = crate::daemon::ipc::write_pipe_all(handle, &bytes);
            unsafe {
                let _ = FlushFileBuffers(handle);
                let _ = DisconnectNamedPipe(handle);
                let _ = CloseHandle(handle);
            }
        });
    }
    Ok(())
}

fn manifest_path() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local)
            .join("WinPercept")
            .join(format!("{NATIVE_HOST_NAME}.json"))
    } else {
        std::env::temp_dir()
            .join("WinPercept")
            .join(format!("{NATIVE_HOST_NAME}.json"))
    }
}

fn reg_key_for_browser(browser: &str) -> Result<String, WpError> {
    match browser.trim().to_ascii_lowercase().as_str() {
        "edge" => Ok(format!(
            r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\{NATIVE_HOST_NAME}"
        )),
        "chrome" => Ok(format!(
            r"HKCU\Software\Google\Chrome\NativeMessagingHosts\{NATIVE_HOST_NAME}"
        )),
        other => Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("unsupported browser '{other}' (expected edge|chrome)"),
        )),
    }
}

/// Opt-in per-user registration for the MV3 extension Native Messaging Host.
pub fn install_native_host(browser: &str, extension_id: &str) -> Result<PathBuf, WpError> {
    let ext_id = extension_id.trim();
    if ext_id.len() != 32 || !ext_id.chars().all(|c| ('a'..='p').contains(&c)) {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "extension_id must be a 32-character Chromium extension ID (a-p)",
        ));
    }
    let reg_key = reg_key_for_browser(browser)?;
    let exe = std::env::current_exe().map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("failed to resolve current exe path: {e}"),
        )
    })?;
    let mpath = manifest_path();
    if let Some(parent) = mpath.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to create {}: {e}", parent.display()),
            )
        })?;
    }
    let manifest = json!({
        "name": NATIVE_HOST_NAME,
        "description": "WinPercept local MV3 browser bridge",
        "path": exe.display().to_string(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{ext_id}/")]
    });
    std::fs::write(&mpath, serde_json::to_string_pretty(&manifest).unwrap()).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("failed to write manifest {}: {e}", mpath.display()),
        )
    })?;

    let output = Command::new("reg.exe")
        .args([
            "add",
            &reg_key,
            "/ve",
            "/t",
            "REG_SZ",
            "/d",
            &mpath.display().to_string(),
            "/f",
        ])
        .output()
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to run reg.exe: {e}"),
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("reg.exe add failed for {reg_key}")
        } else {
            format!("reg.exe add failed for {reg_key}: {stderr}")
        };
        return Err(WpError::new(ErrorCode::InternalError, detail));
    }
    Ok(mpath)
}

pub fn uninstall_native_host(browser: &str) -> Result<(), WpError> {
    let reg_key = reg_key_for_browser(browser)?;
    let _ = Command::new("reg.exe")
        .args(["delete", &reg_key, "/f"])
        .output();
    let mpath = manifest_path();
    let _ = std::fs::remove_file(&mpath);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_messaging_frame_roundtrip_and_bounds() {
        let mut buf = Vec::new();
        let body = br#"{"op":"list_approved_tabs"}"#;
        write_native_frame(&mut buf, body).unwrap();
        let mut cursor = io::Cursor::new(buf);
        let back = read_native_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(back, body);
        assert!(read_native_frame(&mut cursor).unwrap().is_none());

        let mut bad = io::Cursor::new(0u32.to_le_bytes());
        assert!(read_native_frame(&mut bad).is_err());
    }
}
