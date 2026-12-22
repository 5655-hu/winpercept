//! `ch-sys`: local non-GUI Windows system channel (processes, file stat/tail, clipboard).
//!
//! All text egress passes through `wp_core::redact` secret/Bidi scrubbing and
//! hard UTF-8 byte caps before returning to `wp-daemon`.

use serde_json::json;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::time::{Instant, UNIX_EPOCH};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Storage::FileSystem::{
    GetFinalPathNameByHandleW, FILE_FLAG_BACKUP_SEMANTICS, GETFINALPATHNAMEBYHANDLE_FLAGS,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use wp_core::error::{ErrorCode, WpError};
use wp_core::pack::truncate_utf8;
use wp_core::policy::check_resolved_sys_path;
use wp_core::protocol::{ChannelKind, ChannelResponse, SysOp, SysReadGuard, SysWriteGuard};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

const CF_UNICODETEXT_ID: u32 = 13;
const MAX_PROCESS_LIST: usize = 200;

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn execute_sys(
    op: SysOp,
    sys_guard: Option<SysReadGuard>,
    sys_write_guard: Option<SysWriteGuard>,
) -> Result<ChannelResponse, WpError> {
    let t0 = Instant::now();
    match op {
        SysOp::ListProcesses => list_processes(t0),
        SysOp::FileStat { path } => file_stat(&path, sys_guard.as_ref(), t0),
        SysOp::ReadFileTail { path, max_bytes } => {
            read_file_tail(&path, max_bytes, sys_guard.as_ref(), t0)
        }
        SysOp::ListDir { .. }
        | SysOp::WriteFileText { .. }
        | SysOp::CopyFile { .. }
        | SysOp::MoveFile { .. } => {
            let _ = sys_write_guard;
            Err(WpError::new(
                ErrorCode::ActionUnsupported,
                "ch-sys extended file ops not initialized yet (Stage 5)",
            ))
        }
        SysOp::GetClipboardText => get_clipboard_text(t0),
        SysOp::SetClipboardText { text } => set_clipboard_text(&text, t0),
    }
}

/// Resolve the final normalized Windows path of an already-opened kernel `File` handle
/// via `GetFinalPathNameByHandleW` to close path check-vs-open (TOCTOU) races.
fn verify_handle_against_guard(
    file: &File,
    display_path: &str,
    guard: &SysReadGuard,
) -> Result<(), WpError> {
    let handle = HANDLE(file.as_raw_handle());
    let flags = GETFINALPATHNAMEBYHANDLE_FLAGS(0); // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, flags) } as usize;
    if len == 0 {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!(
                "ch-sys file read denied: GetFinalPathNameByHandleW failed for '{}'",
                display_path
            ),
        ));
    }
    let final_utf16 = if len >= buf.len() {
        buf.resize(len + 1, 0);
        let len2 = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, flags) } as usize;
        if len2 == 0 || len2 >= buf.len() {
            return Err(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "ch-sys file read denied: GetFinalPathNameByHandleW retry failed for '{}'",
                    display_path
                ),
            ));
        }
        &buf[..len2]
    } else {
        &buf[..len]
    };
    let final_path = PathBuf::from(String::from_utf16_lossy(final_utf16));
    check_resolved_sys_path(
        &final_path,
        &guard.allowed_read_roots,
        &guard.denied_path_patterns,
        display_path,
    )
}

fn list_processes(t0: Instant) -> Result<ChannelResponse, WpError> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("CreateToolhelp32Snapshot failed: {e:?}"),
            )
        })?;

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        let mut procs = Vec::new();
        let mut total = 0usize;
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                total += 1;
                if procs.len() < MAX_PROCESS_LIST {
                    let nul = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..nul]);
                    procs.push(json!({
                        "pid": entry.th32ProcessID,
                        "ppid": entry.th32ParentProcessID,
                        "threads": entry.cntThreads,
                        "name": name,
                    }));
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);

        Ok(ChannelResponse {
            channel: ChannelKind::Sys,
            ok: true,
            summary: format!("listed {}/{} processes", procs.len(), total),
            data: json!({
                "total": total,
                "truncated": total > procs.len(),
                "processes": procs,
            }),
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

fn file_stat(
    path: &str,
    sys_guard: Option<&SysReadGuard>,
    t0: Instant,
) -> Result<ChannelResponse, WpError> {
    if path.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "file_stat requires a non-empty 'path'",
        ));
    }
    let opened = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path);
    match opened {
        Ok(file) => {
            if let Some(guard) = sys_guard {
                verify_handle_against_guard(&file, path, guard)?;
            }
            let meta = file.metadata().map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("file_stat metadata failed for '{path}': {e}"),
                )
            })?;
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
            let len = meta.len();
            Ok(ChannelResponse {
                channel: ChannelKind::Sys,
                ok: true,
                summary: format!("exists=true size={}B path={}", len, path),
                data: json!({
                    "exists": true,
                    "path": path,
                    "is_file": meta.is_file(),
                    "is_dir": meta.is_dir(),
                    "size_bytes": len,
                    "readonly": meta.permissions().readonly(),
                    "modified_epoch_ms": modified_ms,
                }),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ChannelResponse {
            channel: ChannelKind::Sys,
            ok: false,
            summary: format!("exists=false path={}", path),
            data: json!({
                "exists": false,
                "path": path,
            }),
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        }),
        Err(e) => Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("file_stat failed for '{path}': {e}"),
        )),
    }
}

fn read_file_tail(
    path: &str,
    max_bytes: Option<usize>,
    sys_guard: Option<&SysReadGuard>,
    t0: Instant,
) -> Result<ChannelResponse, WpError> {
    if path.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "read_file_tail requires a non-empty 'path'",
        ));
    }
    let cap = max_bytes.unwrap_or(4096).clamp(128, 32_768);
    let mut file = File::open(path).map_err(|e| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("failed to open '{path}': {e}"),
        )
    })?;
    if let Some(guard) = sys_guard {
        verify_handle_against_guard(&file, path, guard)?;
    }
    let total_len = file
        .metadata()
        .map_err(|e| WpError::new(ErrorCode::InternalError, format!("metadata failed: {e}")))?
        .len();

    let read_len = (total_len.min(cap as u64)) as usize;
    let start_offset = total_len.saturating_sub(read_len as u64);
    file.seek(SeekFrom::Start(start_offset))
        .map_err(|e| WpError::new(ErrorCode::InternalError, format!("seek failed: {e}")))?;

    let mut raw = vec![0u8; read_len];
    file.read_exact(&mut raw)
        .map_err(|e| WpError::new(ErrorCode::InternalError, format!("read_exact failed: {e}")))?;

    // If we sliced mid-UTF-8 codepoint at start_offset > 0, drop leading continuation bytes.
    let start_trim = if start_offset > 0 {
        raw.iter()
            .position(|&b| (b & 0b1100_0000) != 0b1000_0000)
            .unwrap_or(raw.len())
    } else {
        0
    };
    let lossy = String::from_utf8_lossy(&raw[start_trim..]);
    let scrubbed = scrub_secrets(&strip_invisible_chars(&lossy));
    let bounded = truncate_utf8(&scrubbed, cap).to_string();
    let bytes_used = bounded.len();

    Ok(ChannelResponse {
        channel: ChannelKind::Sys,
        ok: true,
        summary: format!("read tail {}B/{}B from {}", bytes_used, total_len, path),
        data: json!({
            "path": path,
            "total_bytes": total_len,
            "bytes_used": bytes_used,
            "truncated": start_offset > 0 || scrubbed.len() > bytes_used,
            "text": bounded,
        }),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

fn open_clipboard_with_retry() -> Result<ClipboardGuard, WpError> {
    for _ in 0..5 {
        if unsafe { OpenClipboard(HWND::default()) }.is_ok() {
            return Ok(ClipboardGuard);
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    Err(WpError::new(
        ErrorCode::InternalError,
        "OpenClipboard failed (clipboard busy)",
    ))
}

fn get_clipboard_text(t0: Instant) -> Result<ChannelResponse, WpError> {
    let _guard = open_clipboard_with_retry()?;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT_ID).is_err() {
            return Ok(ChannelResponse {
                channel: ChannelKind::Sys,
                ok: true,
                summary: "clipboard empty (no CF_UNICODETEXT)".into(),
                data: json!({ "has_text": false, "text": "" }),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            });
        }

        let handle = GetClipboardData(CF_UNICODETEXT_ID).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("GetClipboardData failed: {e:?}"),
            )
        })?;
        let hglobal = HGLOBAL(handle.0);
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            return Err(WpError::new(
                ErrorCode::InternalError,
                "GlobalLock on clipboard handle returned null",
            ));
        }

        let mut len = 0usize;
        while len < 1_048_576 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let raw_text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hglobal);

        let clean = scrub_secrets(&strip_invisible_chars(&raw_text));
        let bounded = truncate_utf8(&clean, 4096).to_string();
        let bytes_used = bounded.len();

        Ok(ChannelResponse {
            channel: ChannelKind::Sys,
            ok: true,
            summary: format!("clipboard text {}B", bytes_used),
            data: json!({
                "has_text": true,
                "bytes_used": bytes_used,
                "text": bounded,
            }),
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

fn set_clipboard_text(text: &str, t0: Instant) -> Result<ChannelResponse, WpError> {
    let _guard = open_clipboard_with_retry()?;
    unsafe {
        EmptyClipboard().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("EmptyClipboard failed: {e:?}"),
            )
        })?;

        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0);
        let byte_len = wide.len() * std::mem::size_of::<u16>();

        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("GlobalAlloc failed: {e:?}"),
            )
        })?;

        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            return Err(WpError::new(
                ErrorCode::InternalError,
                "GlobalLock failed for SetClipboardData",
            ));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hmem);

        if let Err(e) = SetClipboardData(CF_UNICODETEXT_ID, HANDLE(hmem.0 as *mut c_void)) {
            let _ = GlobalFree(hmem);
            return Err(WpError::new(
                ErrorCode::InternalError,
                format!("SetClipboardData failed: {e:?}"),
            ));
        }
    }

    Ok(ChannelResponse {
        channel: ChannelKind::Sys,
        ok: true,
        summary: format!("clipboard updated ({} chars)", text.chars().count()),
        data: json!({
            "chars_written": text.chars().count(),
        }),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}
