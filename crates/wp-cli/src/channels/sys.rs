//! `ch-sys`: local non-GUI Windows system channel (processes, file stat/tail, clipboard).
//!
//! All text egress passes through `wp_core::redact` secret/Bidi scrubbing and
//! hard UTF-8 byte caps before returning to `wp-daemon`.

use serde_json::json;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Storage::FileSystem::{
    GetFinalPathNameByHandleW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, GETFINALPATHNAMEBYHANDLE_FLAGS,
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
use wp_core::policy::{check_resolved_sys_path, check_resolved_sys_write_path};
use wp_core::protocol::{ChannelKind, ChannelResponse, SysOp, SysReadGuard, SysWriteGuard};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

const CF_UNICODETEXT_ID: u32 = 13;
const MAX_PROCESS_LIST: usize = 200;
const MAX_WRITE_TEXT_BYTES: usize = 1024 * 1024;
const MAX_COPY_FILE_BYTES: u64 = 16 * 1024 * 1024;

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
        SysOp::ListDir { path, max_entries } => {
            list_dir(&path, max_entries, sys_guard.as_ref(), t0)
        }
        SysOp::WriteFileText {
            path,
            content,
            create_if_missing,
        } => write_file_text(
            &path,
            &content,
            create_if_missing,
            sys_write_guard.as_ref(),
            t0,
        ),
        SysOp::CopyFile {
            src,
            dst,
            overwrite,
        } => copy_file(
            &src,
            &dst,
            overwrite,
            sys_guard.as_ref(),
            sys_write_guard.as_ref(),
            t0,
        ),
        SysOp::MoveFile {
            src,
            dst,
            overwrite,
        } => move_file(&src, &dst, overwrite, sys_write_guard.as_ref(), t0),
        SysOp::GetClipboardText => get_clipboard_text(t0),
        SysOp::SetClipboardText { text } => set_clipboard_text(&text, t0),
    }
}

fn resolve_final_handle_path(
    file: &File,
    display_path: &str,
    verb: &str,
) -> Result<PathBuf, WpError> {
    let handle = HANDLE(file.as_raw_handle());
    let flags = GETFINALPATHNAMEBYHANDLE_FLAGS(0); // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, flags) } as usize;
    if len == 0 {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!(
                "ch-sys file {verb} denied: GetFinalPathNameByHandleW failed for '{display_path}'"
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
                    "ch-sys file {verb} denied: GetFinalPathNameByHandleW retry failed for '{display_path}'"
                ),
            ));
        }
        &buf[..len2]
    } else {
        &buf[..len]
    };
    Ok(PathBuf::from(String::from_utf16_lossy(final_utf16)))
}

/// Resolve the final normalized Windows path of an already-opened kernel `File` handle
/// via `GetFinalPathNameByHandleW` to close path check-vs-open (TOCTOU) races.
fn verify_handle_against_guard(
    file: &File,
    display_path: &str,
    guard: &SysReadGuard,
) -> Result<(), WpError> {
    let final_path = resolve_final_handle_path(file, display_path, "read")?;
    check_resolved_sys_path(
        &final_path,
        &guard.allowed_read_roots,
        &guard.denied_path_patterns,
        display_path,
    )
}

fn verify_write_handle_against_guard(
    file: &File,
    display_path: &str,
    guard: &SysWriteGuard,
) -> Result<PathBuf, WpError> {
    let final_path = resolve_final_handle_path(file, display_path, "write")?;
    check_resolved_sys_write_path(
        &final_path,
        &guard.allowed_write_roots,
        &guard.denied_path_patterns,
        display_path,
    )?;
    Ok(final_path)
}

fn reject_reparse_point(file: &File, display_path: &str, verb: &str) -> Result<(), WpError> {
    use std::os::windows::fs::MetadataExt;
    let meta = file.metadata().map_err(|e| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("ch-sys {verb} metadata check failed for '{display_path}': {e}"),
        )
    })?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!("ch-sys {verb} denied: target '{display_path}' is a symlink or reparse point"),
        ));
    }
    Ok(())
}

fn verify_parent_dir_write_guard(
    dst_path: &Path,
    display_path: &str,
    guard: &SysWriteGuard,
) -> Result<PathBuf, WpError> {
    let parent = dst_path.parent().ok_or_else(|| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("ch-sys write path '{display_path}' has no parent directory"),
        )
    })?;
    let dir_file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(parent)
        .map_err(|e| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("ch-sys destination parent dir unavailable for '{display_path}': {e}"),
            )
        })?;
    reject_reparse_point(&dir_file, display_path, "write")?;
    verify_write_handle_against_guard(&dir_file, display_path, guard)
}

fn open_verified_write_dest(
    dst: &str,
    create_if_missing: bool,
    overwrite: bool,
    guard: Option<&SysWriteGuard>,
) -> Result<(File, bool), WpError> {
    let dst_path = Path::new(dst);
    if let Some(g) = guard {
        let parent_final = verify_parent_dir_write_guard(dst_path, dst, g)?;
        if let Some(fname) = dst_path.file_name() {
            let candidate = parent_final.join(fname);
            check_resolved_sys_write_path(
                &candidate,
                &g.allowed_write_roots,
                &g.denied_path_patterns,
                dst,
            )?;
        }
    }
    if dst_path.exists() {
        if !overwrite {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("ch-sys destination already exists and overwrite=false: '{dst}'"),
            ));
        }
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(dst_path)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("ch-sys failed to open destination '{dst}': {e}"),
                )
            })?;
        reject_reparse_point(&file, dst, "write")?;
        if let Some(g) = guard {
            verify_write_handle_against_guard(&file, dst, g)?;
        }
        Ok((file, false))
    } else {
        if !create_if_missing {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("ch-sys target does not exist and create_if_missing=false: '{dst}'"),
            ));
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(dst_path)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("ch-sys failed to create destination '{dst}': {e}"),
                )
            })?;
        if let Err(e) = reject_reparse_point(&file, dst, "write") {
            drop(file);
            let _ = std::fs::remove_file(dst_path);
            return Err(e);
        }
        if let Some(g) = guard {
            if let Err(e) = verify_write_handle_against_guard(&file, dst, g) {
                drop(file);
                let _ = std::fs::remove_file(dst_path);
                return Err(e);
            }
        }
        Ok((file, true))
    }
}

fn list_dir(
    path: &str,
    max_entries: Option<usize>,
    sys_guard: Option<&SysReadGuard>,
    t0: Instant,
) -> Result<ChannelResponse, WpError> {
    if path.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "list_dir requires a non-empty 'path'",
        ));
    }
    let dir_handle = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|e| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("list_dir open failed for '{path}': {e}"),
            )
        })?;
    reject_reparse_point(&dir_handle, path, "read")?;
    let verified_dir = if let Some(guard) = sys_guard {
        let fp = resolve_final_handle_path(&dir_handle, path, "read")?;
        check_resolved_sys_path(
            &fp,
            &guard.allowed_read_roots,
            &guard.denied_path_patterns,
            path,
        )?;
        fp
    } else {
        PathBuf::from(path)
    };
    let cap = max_entries.unwrap_or(100).clamp(1, 500);
    let mut entries = Vec::new();
    let mut truncated = false;
    let rd = std::fs::read_dir(&verified_dir).map_err(|e| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("list_dir failed for '{path}': {e}"),
        )
    })?;
    for item in rd.flatten() {
        if entries.len() >= cap {
            truncated = true;
            break;
        }
        let ep = item.path();
        if let Some(guard) = sys_guard {
            if check_resolved_sys_path(
                &ep,
                &guard.allowed_read_roots,
                &guard.denied_path_patterns,
                path,
            )
            .is_err()
            {
                continue;
            }
        }
        let meta = item.metadata().ok();
        let name = scrub_secrets(&strip_invisible_chars(&item.file_name().to_string_lossy()));
        entries.push(json!({
            "name": name,
            "is_file": meta.as_ref().map(|m| m.is_file()).unwrap_or(false),
            "is_dir": meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
            "size_bytes": meta.as_ref().map(|m| m.len()).unwrap_or(0),
        }));
    }
    Ok(ChannelResponse {
        channel: ChannelKind::Sys,
        ok: true,
        summary: format!(
            "listed {} entries in {}{}",
            entries.len(),
            path,
            if truncated { " (truncated)" } else { "" }
        ),
        data: json!({
            "path": path,
            "count": entries.len(),
            "truncated": truncated,
            "entries": entries,
        }),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

fn write_file_text(
    path: &str,
    content: &str,
    create_if_missing: bool,
    sys_write_guard: Option<&SysWriteGuard>,
    t0: Instant,
) -> Result<ChannelResponse, WpError> {
    if path.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "write_file_text requires a non-empty 'path'",
        ));
    }
    if content.len() > MAX_WRITE_TEXT_BYTES {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!(
                "write_file_text content {}B exceeds {}B limit",
                content.len(),
                MAX_WRITE_TEXT_BYTES
            ),
        ));
    }
    let (mut file, created) =
        open_verified_write_dest(path, create_if_missing, true, sys_write_guard)?;
    // Truncate only AFTER the kernel handle has passed reparse + root containment checks.
    if !created {
        file.set_len(0).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("write_file_text truncate failed for '{path}': {e}"),
            )
        })?;
    }
    if let Err(e) = file
        .write_all(content.as_bytes())
        .and_then(|_| file.flush())
    {
        if created {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
        return Err(WpError::new(
            ErrorCode::InternalError,
            format!("write_file_text write failed for '{path}': {e}"),
        ));
    }
    Ok(ChannelResponse {
        channel: ChannelKind::Sys,
        ok: true,
        summary: format!("wrote {}B to {} (created={created})", content.len(), path),
        data: json!({
            "path": path,
            "bytes_written": content.len(),
            "created": created,
        }),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

fn copy_file(
    src: &str,
    dst: &str,
    overwrite: bool,
    sys_read_guard: Option<&SysReadGuard>,
    sys_write_guard: Option<&SysWriteGuard>,
    t0: Instant,
) -> Result<ChannelResponse, WpError> {
    if src.trim().is_empty() || dst.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "copy_file requires non-empty 'src' and 'dst'",
        ));
    }
    let mut src_file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(src)
        .map_err(|e| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("copy_file failed to open src '{src}': {e}"),
            )
        })?;
    reject_reparse_point(&src_file, src, "read")?;
    if let Some(guard) = sys_read_guard {
        verify_handle_against_guard(&src_file, src, guard)?;
    }
    let src_len = src_file
        .metadata()
        .map_err(|e| WpError::new(ErrorCode::InternalError, format!("copy_file src meta: {e}")))?
        .len();
    if src_len > MAX_COPY_FILE_BYTES {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("copy_file src {src_len}B exceeds {MAX_COPY_FILE_BYTES}B limit"),
        ));
    }
    let (mut dst_file, created) = open_verified_write_dest(dst, true, overwrite, sys_write_guard)?;
    if !created {
        dst_file.set_len(0).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("copy_file truncate failed for '{dst}': {e}"),
            )
        })?;
    }
    let copied = match std::io::copy(&mut src_file, &mut dst_file).and_then(|n| {
        dst_file.flush()?;
        Ok(n)
    }) {
        Ok(n) => n,
        Err(e) => {
            if created {
                drop(dst_file);
                let _ = std::fs::remove_file(dst);
            }
            return Err(WpError::new(
                ErrorCode::InternalError,
                format!("copy_file failed '{src}' -> '{dst}': {e}"),
            ));
        }
    };
    Ok(ChannelResponse {
        channel: ChannelKind::Sys,
        ok: true,
        summary: format!("copied {copied}B from {src} to {dst}"),
        data: json!({
            "src": src,
            "dst": dst,
            "bytes_copied": copied,
            "overwrite": overwrite,
        }),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}

fn move_file(
    src: &str,
    dst: &str,
    overwrite: bool,
    sys_write_guard: Option<&SysWriteGuard>,
    t0: Instant,
) -> Result<ChannelResponse, WpError> {
    if src.trim().is_empty() || dst.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "move_file requires non-empty 'src' and 'dst'",
        ));
    }
    let src_handle = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(src)
        .map_err(|e| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("move_file failed to open src '{src}': {e}"),
            )
        })?;
    reject_reparse_point(&src_handle, src, "move")?;
    if let Some(guard) = sys_write_guard {
        verify_write_handle_against_guard(&src_handle, src, guard)?;
    }
    drop(src_handle);

    let dst_path = Path::new(dst);
    if let Some(guard) = sys_write_guard {
        let parent_final = verify_parent_dir_write_guard(dst_path, dst, guard)?;
        if let Some(fname) = dst_path.file_name() {
            check_resolved_sys_write_path(
                &parent_final.join(fname),
                &guard.allowed_write_roots,
                &guard.denied_path_patterns,
                dst,
            )?;
        }
    }
    if dst_path.exists() {
        if !overwrite {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("move_file destination exists and overwrite=false: '{dst}'"),
            ));
        }
        let dst_handle = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(dst_path)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("move_file failed to inspect dst '{dst}': {e}"),
                )
            })?;
        reject_reparse_point(&dst_handle, dst, "move")?;
        if let Some(guard) = sys_write_guard {
            verify_write_handle_against_guard(&dst_handle, dst, guard)?;
        }
        drop(dst_handle);
        let _ = std::fs::remove_file(dst_path);
    }
    std::fs::rename(src, dst_path).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("move_file rename failed '{src}' -> '{dst}': {e}"),
        )
    })?;
    Ok(ChannelResponse {
        channel: ChannelKind::Sys,
        ok: true,
        summary: format!("moved {src} to {dst}"),
        data: json!({
            "src": src,
            "dst": dst,
            "overwrite": overwrite,
        }),
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_extended_file_ops_enforce_root_containment_and_overwrite() {
        let base = std::env::temp_dir().join(format!("wp_sys_ext_test_{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("wp_sys_ext_out_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let r_guard = SysReadGuard {
            allowed_read_roots: vec![base.to_string_lossy().into_owned()],
            denied_path_patterns: vec![".env".into()],
        };
        let w_guard = SysWriteGuard {
            allowed_write_roots: vec![base.to_string_lossy().into_owned()],
            denied_path_patterns: vec![".env".into()],
        };

        let f1 = base.join("a.txt").to_string_lossy().into_owned();
        let f2 = base.join("b.txt").to_string_lossy().into_owned();
        let f3 = base.join("c.txt").to_string_lossy().into_owned();
        let env_file = base.join(".env").to_string_lossy().into_owned();
        let out_file = outside.join("escape.txt").to_string_lossy().into_owned();

        // 1. Write inside root ok; denylist & outside root denied.
        let wr = execute_sys(
            SysOp::WriteFileText {
                path: f1.clone(),
                content: "hello-stage5".into(),
                create_if_missing: true,
            },
            Some(r_guard.clone()),
            Some(w_guard.clone()),
        )
        .unwrap();
        assert_eq!(wr.data["bytes_written"], 12);
        assert_eq!(
            execute_sys(
                SysOp::WriteFileText {
                    path: env_file.clone(),
                    content: "SECRET=1".into(),
                    create_if_missing: true,
                },
                Some(r_guard.clone()),
                Some(w_guard.clone()),
            )
            .unwrap_err()
            .code,
            ErrorCode::PolicyDenied
        );
        assert_eq!(
            execute_sys(
                SysOp::WriteFileText {
                    path: out_file,
                    content: "x".into(),
                    create_if_missing: true,
                },
                Some(r_guard.clone()),
                Some(w_guard.clone()),
            )
            .unwrap_err()
            .code,
            ErrorCode::PolicyDenied
        );

        // 2. Copy, refuse overwrite when overwrite=false, then Move.
        execute_sys(
            SysOp::CopyFile {
                src: f1.clone(),
                dst: f2.clone(),
                overwrite: false,
            },
            Some(r_guard.clone()),
            Some(w_guard.clone()),
        )
        .unwrap();
        assert_eq!(
            execute_sys(
                SysOp::CopyFile {
                    src: f1.clone(),
                    dst: f2.clone(),
                    overwrite: false,
                },
                Some(r_guard.clone()),
                Some(w_guard.clone()),
            )
            .unwrap_err()
            .code,
            ErrorCode::InvalidRequest
        );
        execute_sys(
            SysOp::MoveFile {
                src: f2,
                dst: f3.clone(),
                overwrite: false,
            },
            Some(r_guard.clone()),
            Some(w_guard),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&f3).unwrap(), "hello-stage5");

        // 3. ListDir skips denylist entries.
        std::fs::write(&env_file, "API=1").unwrap();
        let ls = execute_sys(
            SysOp::ListDir {
                path: base.to_string_lossy().into_owned(),
                max_entries: Some(20),
            },
            Some(r_guard),
            None,
        )
        .unwrap();
        let names: Vec<&str> = ls.data["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["name"].as_str())
            .collect();
        assert!(names.contains(&"a.txt"));
        assert!(names.contains(&"c.txt"));
        assert!(!names.contains(&".env"));

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
