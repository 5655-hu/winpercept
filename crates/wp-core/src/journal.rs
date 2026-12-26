//! Crash-safe SQLite WAL Idempotency Journal with `request_hash` conflict guard.
//!
//! Configured with `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=1000;`
//! per `MASTER_PLAN.md` so rapid `batch` writes and crash recoveries avoid `SQLITE_BUSY`
//! and never double-fire non-idempotent actions.

use crate::error::{ActionStatus, ErrorCode, WpError};
use crate::protocol::{
    ActRequest, ActionReceipt, BatchReceipt, BatchRequest, VisualActRequest, WindowActionRequest,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Metadata snapshot for a journal database file or its `-wal`/`-shm` sidecars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalFileMeta {
    pub kind: String,
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
    pub readonly: bool,
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
}

/// Structured check entry emitted by `doctor` and `diagnose_journal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticCheck {
    pub name: String,
    /// `"ok"`, `"warn"`, or `"fail"`.
    pub status: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl DiagnosticCheck {
    pub fn ok(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: "ok".into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn warn(
        name: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            status: "warn".into(),
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    pub fn fail(
        name: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            status: "fail".into(),
            message: message.into(),
            hint: Some(hint.into()),
        }
    }
}

/// Read-only / low-risk diagnostic report for a SQLite WAL journal path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalDiagnosticReport {
    pub path: String,
    pub ok: bool,
    pub files: Vec<JournalFileMeta>,
    pub checks: Vec<DiagnosticCheck>,
}

/// Outcome of atomically moving `journal.db*` into a timestamped backup directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuarantineReport {
    pub ok: bool,
    #[serde(default)]
    pub noop: bool,
    pub backup_dir: Option<String>,
    pub moved_files: Vec<String>,
    pub note: String,
}

struct TempDirCleanup(PathBuf);

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TempFileCleanup(PathBuf);

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn now_nanos_u128() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn abs_display(path: &Path) -> String {
    if path.is_absolute() {
        path.display().to_string()
    } else if let Ok(abs) = std::path::absolute(path) {
        abs.display().to_string()
    } else {
        path.display().to_string()
    }
}

fn strip_windows_verbatim_prefix(p: &Path) -> PathBuf {
    let raw = p.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

/// Canonicalize a path for identity comparisons, resolving existing symlinks/junctions,
/// `..` segments, relative paths, 8.3 short names, and Windows verbatim `\\?\` prefixes.
/// When the target file does not yet exist, canonicalizes its nearest existing ancestor.
pub fn canonicalize_path_for_compare(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut tail = Vec::new();
    let mut cur = abs.as_path();
    let resolved = loop {
        if cur.exists() {
            if let Ok(canon) = std::fs::canonicalize(cur) {
                break canon;
            }
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) if !parent.as_os_str().is_empty() => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => break abs.clone(),
        }
    };
    let mut out = resolved;
    for part in tail.into_iter().rev() {
        out.push(part);
    }
    strip_windows_verbatim_prefix(&out)
}

/// Compare two filesystem paths after canonicalization (case-insensitive on Windows).
pub fn same_path(a: &Path, b: &Path) -> bool {
    let ca = canonicalize_path_for_compare(a);
    let cb = canonicalize_path_for_compare(b);
    #[cfg(windows)]
    {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        ca == cb
    }
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Collect metadata for `journal.db`, `journal.db-wal`, and `journal.db-shm`.
pub fn describe_journal_files(path: &Path) -> Vec<JournalFileMeta> {
    let specs = [
        ("db", path.to_path_buf()),
        ("wal", sidecar_path(path, "-wal")),
        ("shm", sidecar_path(path, "-shm")),
    ];
    specs
        .into_iter()
        .map(|(kind, p)| match std::fs::metadata(&p) {
            Ok(meta) => {
                let modified_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64);
                JournalFileMeta {
                    kind: kind.into(),
                    path: abs_display(&p),
                    exists: true,
                    is_dir: meta.is_dir(),
                    readonly: meta.permissions().readonly(),
                    size_bytes: Some(meta.len()),
                    modified_ms,
                }
            }
            Err(_) => JournalFileMeta {
                kind: kind.into(),
                path: abs_display(&p),
                exists: false,
                is_dir: false,
                readonly: false,
                size_bytes: None,
                modified_ms: None,
            },
        })
        .collect()
}

/// Format compact single-line metadata summary for journal + sidecars.
pub fn format_sidecars_summary(files: &[JournalFileMeta]) -> String {
    files
        .iter()
        .map(|f| {
            if !f.exists {
                format!("{}=absent", f.kind)
            } else if f.is_dir {
                format!("{}=DIR", f.kind)
            } else {
                let mode = if f.readonly { "ro" } else { "rw" };
                let size = f.size_bytes.unwrap_or(0);
                match f.modified_ms {
                    Some(ms) => format!("{}={size}B({mode},t={ms})", f.kind),
                    None => format!("{}={size}B({mode})", f.kind),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn sqlite_error_codes(err: &rusqlite::Error) -> Option<(i32, i32)> {
    match err {
        rusqlite::Error::SqliteFailure(ffi, _) => Some((ffi.code as i32, ffi.extended_code)),
        _ => None,
    }
}

fn build_journal_error(
    stage: &str,
    path: Option<&Path>,
    err_msg: String,
    sqlite_codes: Option<(i32, i32)>,
    os_error: Option<i32>,
) -> WpError {
    let mut parts = vec![format!("stage={stage}")];
    if let Some(p) = path {
        parts.push(format!("path={}", abs_display(p)));
    }
    if let Some((code, ext)) = sqlite_codes {
        parts.push(format!("sqlite_code={code} sqlite_ext={ext}"));
    }
    if let Some(os) = os_error {
        parts.push(format!("os_error={os}"));
    }
    let msg = format!("SQLite journal failed ({}): {err_msg}", parts.join(" "));
    let mut err = WpError::new(ErrorCode::InternalError, msg);
    if let Some(p) = path {
        let sidecars = format_sidecars_summary(&describe_journal_files(p));
        let hint = match sqlite_codes.map(|(c, _)| c) {
            Some(10) => "check ACL/file lock/AV/WAL-SHM state; run 'winpercept doctor --json' or 'winpercept doctor --quarantine-journal --yes'",
            Some(11) | Some(26) => "database header/pages may be corrupt; run 'winpercept doctor --json' then 'winpercept doctor --quarantine-journal --yes'",
            Some(5) | Some(6) => "database is locked by another process; stop competing daemons and retry",
            Some(8) | Some(14) => "journal path/directory is read-only or inaccessible; check permissions or pass --journal <PATH>",
            _ => "run 'winpercept doctor --json' to inspect directory, header, WAL, and disk state",
        };
        err = err.with_details(format!("sidecars=[{sidecars}]; hint={hint}"));
    }
    err
}

fn run_pragma_quick_check(conn: &Connection) -> Result<String, rusqlite::Error> {
    conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
}

fn probe_copy_quick_check(path: &Path) -> DiagnosticCheck {
    let nonce = format!("wp_jdiag_{}_{}", std::process::id(), now_nanos_u128());
    let temp_dir = std::env::temp_dir().join(nonce);
    if let Err(e) = std::fs::create_dir_all(&temp_dir) {
        return DiagnosticCheck::warn(
            "sqlite_temp_copy_check",
            format!("unable to create temp dir for copy check: {e}"),
            "verify %TEMP% is writable",
        );
    }
    let _guard = TempDirCleanup(temp_dir.clone());
    let copy_db = temp_dir.join("journal.db");
    if let Err(e) = std::fs::copy(path, &copy_db) {
        return DiagnosticCheck::fail(
            "sqlite_temp_copy_check",
            format!("failed to copy journal for isolated check: {e}"),
            "file may be exclusively locked or blocked by AV/ACL",
        );
    }
    let wal_src = sidecar_path(path, "-wal");
    let wal_copied = if wal_src.is_file() {
        std::fs::copy(&wal_src, sidecar_path(&copy_db, "-wal")).is_ok()
    } else {
        false
    };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    match Connection::open_with_flags(&copy_db, flags) {
        Ok(conn) => {
            let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
            match run_pragma_quick_check(&conn) {
                Ok(res) if res.eq_ignore_ascii_case("ok") => DiagnosticCheck::warn(
                    "sqlite_temp_copy_check",
                    format!("isolated temp copy passed quick_check (wal_copied={wal_copied})"),
                    "main DB pages look readable; failure likely involves live lock, stale -shm, ACL, or filter driver in journal dir",
                ),
                Ok(res) => DiagnosticCheck::fail(
                    "sqlite_temp_copy_check",
                    format!("isolated temp copy quick_check reported: {res}"),
                    "run 'winpercept doctor --quarantine-journal --yes' to back up and rebuild",
                ),
                Err(e) => {
                    let codes = sqlite_error_codes(&e);
                    DiagnosticCheck::fail(
                        "sqlite_temp_copy_check",
                        format!("isolated temp copy quick_check failed ({codes:?}): {e}"),
                        "run 'winpercept doctor --quarantine-journal --yes' to back up and rebuild",
                    )
                }
            }
        }
        Err(e) => {
            let codes = sqlite_error_codes(&e);
            DiagnosticCheck::fail(
                "sqlite_temp_copy_check",
                format!("isolated temp copy open failed ({codes:?}): {e}"),
                "database may be corrupt; run 'winpercept doctor --quarantine-journal --yes' to back up and rebuild",
            )
        }
    }
}

/// Perform read-only (and optional temp-file write/WAL probe) diagnostics on a journal path.
/// Never modifies or deletes an existing journal database.
pub fn diagnose_journal(path: &Path, run_write_probe: bool) -> JournalDiagnosticReport {
    let files = describe_journal_files(path);
    let mut checks = Vec::new();
    let db_meta = &files[0];

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut parent_writable = false;

    if !parent.exists() {
        let mut anc = parent;
        while !anc.exists() {
            match anc.parent() {
                Some(p) if !p.as_os_str().is_empty() => anc = p,
                _ => break,
            }
        }
        checks.push(DiagnosticCheck::warn(
            "parent_dir",
            format!(
                "parent directory '{}' does not exist yet (nearest ancestor: '{}')",
                abs_display(parent),
                abs_display(anc)
            ),
            "daemon will create it on first start if permissions allow",
        ));
    } else if !parent.is_dir() {
        checks.push(DiagnosticCheck::fail(
            "parent_dir",
            format!("parent path '{}' is not a directory", abs_display(parent)),
            "choose a valid directory or pass --journal <PATH>",
        ));
    } else if run_write_probe {
        let probe_path = parent.join(format!(
            ".wp-write-probe-{}-{}",
            std::process::id(),
            now_nanos_u128()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_path)
        {
            Ok(_) => {
                let _guard = TempFileCleanup(probe_path);
                parent_writable = true;
                checks.push(DiagnosticCheck::ok(
                    "parent_dir",
                    format!("writable directory: {}", abs_display(parent)),
                ));
            }
            Err(e) => {
                checks.push(DiagnosticCheck::fail(
                    "parent_dir",
                    format!(
                        "directory '{}' is not writable (os_error={:?}): {e}",
                        abs_display(parent),
                        e.raw_os_error()
                    ),
                    "check folder ACL/read-only/AV controls or pass --journal <PATH>",
                ));
            }
        }
    } else {
        checks.push(DiagnosticCheck::ok(
            "parent_dir",
            format!("directory exists: {}", abs_display(parent)),
        ));
    }

    if db_meta.is_dir {
        checks.push(DiagnosticCheck::fail(
            "journal_files",
            format!("journal path '{}' is a directory, not a file", db_meta.path),
            "remove/rename the directory or pass a file path via --journal <PATH>",
        ));
    } else if db_meta.exists && db_meta.readonly {
        checks.push(DiagnosticCheck::fail(
            "journal_files",
            format!("journal file is read-only ({})", format_sidecars_summary(&files)),
            "clear read-only attribute/ACL or quarantine via 'winpercept doctor --quarantine-journal --yes'",
        ));
    } else if db_meta.exists {
        let wal = &files[1];
        let shm = &files[2];
        if (wal.exists && wal.readonly) || (shm.exists && shm.readonly) {
            checks.push(DiagnosticCheck::fail(
                "journal_files",
                format!("sidecar file is read-only ({})", format_sidecars_summary(&files)),
                "clear read-only attribute/ACL on -wal/-shm or run 'winpercept doctor --quarantine-journal --yes'",
            ));
        } else {
            checks.push(DiagnosticCheck::ok(
                "journal_files",
                format_sidecars_summary(&files),
            ));
        }
    } else {
        checks.push(DiagnosticCheck::ok(
            "journal_files",
            format!(
                "no existing journal yet ({})",
                format_sidecars_summary(&files)
            ),
        ));
    }

    if db_meta.exists && !db_meta.is_dir {
        let mut header_valid = false;
        let db_size = db_meta.size_bytes.unwrap_or(0);
        if db_size == 0 {
            checks.push(DiagnosticCheck::warn(
                "sqlite_header",
                "journal file is 0 bytes (empty/uninitialized)",
                "SQLite will initialize it on next daemon start",
            ));
        } else if db_size < 16 {
            checks.push(DiagnosticCheck::fail(
                "sqlite_header",
                format!("journal file is truncated ({db_size} bytes < 16)"),
                "back up and reset with 'winpercept doctor --quarantine-journal --yes'",
            ));
        } else {
            match std::fs::File::open(path) {
                Ok(mut f) => {
                    use std::io::Read;
                    let mut hdr = [0u8; 16];
                    match f.read_exact(&mut hdr) {
                        Ok(()) if &hdr == SQLITE_HEADER_MAGIC => {
                            header_valid = true;
                            checks.push(DiagnosticCheck::ok(
                                "sqlite_header",
                                "valid SQLite 3 header",
                            ));
                        }
                        Ok(()) => {
                            checks.push(DiagnosticCheck::fail(
                                "sqlite_header",
                                "invalid SQLite 3 file header (corrupt or non-SQLite file)",
                                "back up and reset with 'winpercept doctor --quarantine-journal --yes'",
                            ));
                        }
                        Err(e) => {
                            checks.push(DiagnosticCheck::fail(
                                "sqlite_header",
                                format!(
                                    "failed reading header (os_error={:?}): {e}",
                                    e.raw_os_error()
                                ),
                                "check file lock, AV, or disk/filter driver errors",
                            ));
                        }
                    }
                }
                Err(e) => {
                    checks.push(DiagnosticCheck::fail(
                        "sqlite_header",
                        format!(
                            "failed opening file for header check (os_error={:?}): {e}",
                            e.raw_os_error()
                        ),
                        "check ACL, exclusive lock, or AV blocking access",
                    ));
                }
            }
        }

        // Skip direct SQLite open when header is invalid or when an orphaned -wal exists without -shm
        // (SQLite can create a -shm sidecar even under SQLITE_OPEN_READ_ONLY).
        let orphaned_wal = files[1].exists && !files[2].exists;
        if header_valid && orphaned_wal {
            checks.push(DiagnosticCheck::warn(
                "sqlite_readonly_open",
                "skipped direct open because -wal exists without -shm (avoiding sidecar creation)",
                "running isolated temp copy check instead",
            ));
            checks.push(probe_copy_quick_check(path));
        } else if header_valid {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            match Connection::open_with_flags(path, flags) {
                Ok(conn) => {
                    let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
                    checks.push(DiagnosticCheck::ok(
                        "sqlite_readonly_open",
                        "opened read-only",
                    ));
                    match run_pragma_quick_check(&conn) {
                        Ok(res) if res.eq_ignore_ascii_case("ok") => {
                            checks.push(DiagnosticCheck::ok("sqlite_quick_check", "ok"));
                        }
                        Ok(res) => {
                            checks.push(DiagnosticCheck::fail(
                                "sqlite_quick_check",
                                format!("quick_check returned: {res}"),
                                "back up and reset with 'winpercept doctor --quarantine-journal --yes'",
                            ));
                        }
                        Err(e) => {
                            let codes = sqlite_error_codes(&e);
                            checks.push(DiagnosticCheck::fail(
                                "sqlite_quick_check",
                                format!("quick_check failed ({codes:?}): {e}"),
                                "back up and reset with 'winpercept doctor --quarantine-journal --yes'",
                            ));
                            checks.push(probe_copy_quick_check(path));
                        }
                    }
                }
                Err(e) => {
                    let codes = sqlite_error_codes(&e);
                    checks.push(DiagnosticCheck::fail(
                        "sqlite_readonly_open",
                        format!("read-only open failed ({codes:?}): {e}"),
                        "check WAL/SHM state, file lock, ACL, or AV; see sqlite_temp_copy_check",
                    ));
                    checks.push(probe_copy_quick_check(path));
                }
            }
        }
    }

    if run_write_probe && parent_writable {
        let probe_db = parent.join(format!(
            ".wp-wal-probe-{}-{}.db",
            std::process::id(),
            now_nanos_u128()
        ));
        let probe_wal = sidecar_path(&probe_db, "-wal");
        let probe_shm = sidecar_path(&probe_db, "-shm");
        let probe_res = IdempotencyJournal::open(&probe_db).map(|_| ());
        let _ = std::fs::remove_file(&probe_db);
        let _ = std::fs::remove_file(&probe_wal);
        let _ = std::fs::remove_file(&probe_shm);
        match probe_res {
            Ok(()) => checks.push(DiagnosticCheck::ok(
                "wal_mode_probe",
                "temporary SQLite WAL probe succeeded in parent directory",
            )),
            Err(e) => checks.push(DiagnosticCheck::fail(
                "wal_mode_probe",
                format!("temporary SQLite WAL probe failed in parent directory: {}", e.message),
                "SQLite WAL is blocked in this directory (AV, sync folder, ACL, or filter driver); pass --journal <PATH>",
            )),
        }
    }

    let ok = checks.iter().all(|c| c.status != "fail");
    JournalDiagnosticReport {
        path: abs_display(path),
        ok,
        files,
        checks,
    }
}

/// Atomically move `journal.db`, `journal.db-wal`, and `journal.db-shm` into a
/// timestamped backup directory alongside the journal. Never deletes files permanently.
pub fn quarantine_journal(path: &Path) -> Result<QuarantineReport, WpError> {
    let files = describe_journal_files(path);
    let existing: Vec<&JournalFileMeta> = files.iter().filter(|f| f.exists).collect();
    if existing.is_empty() {
        return Ok(QuarantineReport {
            ok: true,
            noop: true,
            backup_dir: None,
            moved_files: Vec::new(),
            note: format!("no journal files found at {}", abs_display(path)),
        });
    }
    if existing.iter().any(|f| f.is_dir) {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!(
                "cannot quarantine '{}': path is a directory, not a file",
                abs_display(path)
            ),
        ));
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stamp = now_ms_u64();
    let mut backup_dir = parent.join(format!("journal-backup-{stamp}"));
    let mut suffix = 1u32;
    while backup_dir.exists() {
        backup_dir = parent.join(format!("journal-backup-{stamp}-{suffix}"));
        suffix += 1;
    }
    std::fs::create_dir_all(&backup_dir).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!(
                "failed to create backup dir '{}' (os_error={:?}): {e}",
                abs_display(&backup_dir),
                e.raw_os_error()
            ),
        )
    })?;

    let mut moved_files = Vec::new();
    for f in existing {
        let src = PathBuf::from(&f.path);
        let Some(name) = src.file_name() else {
            continue;
        };
        let dst = backup_dir.join(name);
        std::fs::rename(&src, &dst).map_err(|e| {
            let os = e.raw_os_error();
            let in_use = matches!(os, Some(32) | Some(33));
            let empty_backup_removed = if moved_files.is_empty() {
                std::fs::remove_dir(&backup_dir).is_ok()
            } else {
                false
            };
            let prefix = if in_use {
                "JOURNAL_IN_USE: file is locked by another process; "
            } else {
                ""
            };
            let hint = if in_use {
                "stop the daemon or process holding this journal (e.g. 'winpercept session-control shutdown --pipe <PIPE>') and retry"
            } else {
                "inspect directory permissions and file locks before retrying"
            };
            WpError::new(
                ErrorCode::InternalError,
                format!(
                    "{prefix}failed moving '{}' -> '{}' (os_error={os:?}): {e}",
                    src.display(),
                    dst.display()
                ),
            )
            .with_details(format!(
                "already_moved={moved_files:?}; backup_dir={}; empty_backup_dir_removed={empty_backup_removed}; hint={hint}",
                abs_display(&backup_dir)
            ))
        })?;
        moved_files.push(abs_display(&dst));
    }

    Ok(QuarantineReport {
        ok: true,
        noop: false,
        backup_dir: Some(abs_display(&backup_dir)),
        moved_files,
        note: "old idempotency_key replay history was preserved in backup_dir and will NOT migrate to the new journal".into(),
    })
}

/// Result of checking an `idempotency_key` before executing an action.
#[derive(Debug, Clone)]
pub enum JournalCheck {
    /// Key has never been seen; safe to execute and record.
    Proceed,
    /// Key matched the exact same `request_hash`; return replayed receipt without re-executing.
    Replay(ActionReceipt),
}

/// Result of checking an `idempotency_key` before executing a `batch`.
#[derive(Debug, Clone)]
pub enum BatchJournalCheck {
    /// Key has never been seen; safe to execute and record.
    Proceed,
    /// Key matched the exact same batch `request_hash`; return replayed receipt without re-executing.
    Replay(BatchReceipt),
}

pub struct IdempotencyJournal {
    conn: Connection,
}

impl IdempotencyJournal {
    /// Open or create a persistent SQLite WAL journal at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WpError> {
        let path = path.as_ref();
        if path.is_dir() {
            return Err(build_journal_error(
                "create_dir",
                Some(path),
                "journal path is a directory, not a file".into(),
                None,
                None,
            ));
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    build_journal_error(
                        "create_dir",
                        Some(path),
                        e.to_string(),
                        None,
                        e.raw_os_error(),
                    )
                })?;
            }
        }
        let conn = Connection::open(path).map_err(|e| {
            build_journal_error(
                "open",
                Some(path),
                e.to_string(),
                sqlite_error_codes(&e),
                None,
            )
        })?;
        Self::init_with_path(conn, Some(path))
    }

    /// Open an in-memory SQLite journal (useful for unit tests).
    pub fn open_in_memory() -> Result<Self, WpError> {
        let conn = Connection::open_in_memory().map_err(|e| {
            build_journal_error(
                "open_in_memory",
                None,
                e.to_string(),
                sqlite_error_codes(&e),
                None,
            )
        })?;
        Self::init_with_path(conn, None)
    }

    fn init_with_path(conn: Connection, path: Option<&Path>) -> Result<Self, WpError> {
        conn.execute_batch("PRAGMA busy_timeout=1000;")
            .map_err(|e| {
                build_journal_error(
                    "pragma_busy_timeout",
                    path,
                    e.to_string(),
                    sqlite_error_codes(&e),
                    None,
                )
            })?;
        conn.execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(|e| {
                build_journal_error(
                    "pragma_journal_mode_wal",
                    path,
                    e.to_string(),
                    sqlite_error_codes(&e),
                    None,
                )
            })?;
        conn.execute_batch("PRAGMA synchronous=NORMAL;")
            .map_err(|e| {
                build_journal_error(
                    "pragma_synchronous",
                    path,
                    e.to_string(),
                    sqlite_error_codes(&e),
                    None,
                )
            })?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS idempotency_journal (
                 idempotency_key TEXT PRIMARY KEY,
                 request_hash    TEXT NOT NULL,
                 receipt_json    TEXT NOT NULL,
                 created_at_ms   INTEGER NOT NULL
             );",
        )
        .map_err(|e| {
            build_journal_error(
                "create_schema",
                path,
                e.to_string(),
                sqlite_error_codes(&e),
                None,
            )
        })?;
        Ok(Self { conn })
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for b in digest {
            hex.push_str(&format!("{b:02x}"));
        }
        hex
    }

    /// Compute a deterministic SHA-256 hex digest of an `ActRequest` (excluding the key itself).
    pub fn compute_request_hash(req: &ActRequest) -> String {
        let canonical = serde_json::json!({
            "kind": "act",
            "ref_id": req.ref_id,
            "action": req.action,
            "allow_pointer_fallback": req.allow_pointer_fallback,
            "expect": req.expect,
            "settle_ms": req.settle_ms,
            "consent_token": req.consent_token,
            "force_pointer": req.force_pointer,
        });
        Self::sha256_hex(canonical.to_string().as_bytes())
    }

    /// Compute a deterministic SHA-256 hex digest of a `BatchRequest` (excluding the key itself).
    pub fn compute_batch_hash(req: &BatchRequest) -> String {
        let mut canonical = serde_json::json!({
            "kind": "batch",
            "steps": req.steps,
            "stop_on_error": req.stop_on_error,
            "max_steps": req.max_steps,
        });
        if req.skip_delta {
            canonical["skip_delta"] = serde_json::Value::Bool(true);
        }
        Self::sha256_hex(canonical.to_string().as_bytes())
    }

    /// Compute a deterministic SHA-256 hex digest of a `VisualActRequest`,
    /// ignoring `idempotency_key` and `consent_token` so replays with the same
    /// key and a different payload fail with `IdempotencyKeyConflict`.
    pub fn compute_visual_act_hash(req: &VisualActRequest) -> String {
        let canonical = serde_json::json!({
            "kind": "visual_act",
            "capture_id": req.capture_id,
            "mark_id": req.mark_id,
            "rel_point": req.rel_point,
            "action": req.action,
            "settle_ms": req.settle_ms,
            "expect": req.expect,
        });
        Self::sha256_hex(canonical.to_string().as_bytes())
    }

    /// Compute a deterministic SHA-256 hex digest of a `WindowActionRequest`.
    pub fn compute_window_action_hash(req: &WindowActionRequest, resolved_hwnd: u64) -> String {
        let canonical = serde_json::json!({
            "kind": "window_action",
            "hwnd": resolved_hwnd,
            "action": req.action,
            "settle_ms": req.settle_ms,
            "wait_closed_ms": req.wait_closed_ms,
        });
        Self::sha256_hex(canonical.to_string().as_bytes())
    }

    fn lookup_row(&self, key: &str) -> Result<Option<(String, String)>, WpError> {
        self.conn
            .query_row(
                "SELECT request_hash, receipt_json FROM idempotency_journal WHERE idempotency_key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("SQLite journal lookup failed: {e}"),
                )
            })
    }

    fn insert_row(&self, key: &str, request_hash: &str, json: &str) -> Result<(), WpError> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        self.conn
            .execute(
                "INSERT OR REPLACE INTO idempotency_journal
                 (idempotency_key, request_hash, receipt_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![key, request_hash, json, now_ms],
            )
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("SQLite journal insert failed: {e}"),
                )
            })?;
        Ok(())
    }

    /// Check whether `key` was previously executed for an `act` request.
    /// - Same `request_hash` -> `JournalCheck::Replay(receipt)` (with `IdempotentReplay` status).
    /// - Different `request_hash` (including `act`-vs-`batch` collision) -> `Err(IDEMPOTENCY_KEY_CONFLICT)`.
    pub fn check(&self, key: &str, request_hash: &str) -> Result<JournalCheck, WpError> {
        let Some((stored_hash, receipt_json)) = self.lookup_row(key)? else {
            return Ok(JournalCheck::Proceed);
        };

        if stored_hash != request_hash {
            return Err(WpError::new(
                ErrorCode::IdempotencyKeyConflict,
                format!(
                    "idempotency_key '{key}' was already used with a different request payload"
                ),
            ));
        }

        let mut receipt: ActionReceipt = serde_json::from_str(&receipt_json).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("corrupt receipt JSON in SQLite journal: {e}"),
            )
        })?;
        receipt.status = ActionStatus::IdempotentReplay;
        Ok(JournalCheck::Replay(receipt))
    }

    /// Persist a completed action receipt under `key` + `request_hash`.
    pub fn record(
        &self,
        key: &str,
        request_hash: &str,
        receipt: &ActionReceipt,
    ) -> Result<(), WpError> {
        let json = serde_json::to_string(receipt).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to serialize receipt: {e}"),
            )
        })?;
        self.insert_row(key, request_hash, &json)
    }

    /// Check whether `key` was previously executed for a `batch` request.
    /// - Same `request_hash` -> `BatchJournalCheck::Replay(receipt)` (with `IdempotentReplay` status).
    /// - Different `request_hash` (including `act`-vs-`batch` collision) -> `Err(IDEMPOTENCY_KEY_CONFLICT)`.
    pub fn check_batch(&self, key: &str, request_hash: &str) -> Result<BatchJournalCheck, WpError> {
        let Some((stored_hash, receipt_json)) = self.lookup_row(key)? else {
            return Ok(BatchJournalCheck::Proceed);
        };

        if stored_hash != request_hash {
            return Err(WpError::new(
                ErrorCode::IdempotencyKeyConflict,
                format!(
                    "idempotency_key '{key}' was already used with a different request payload"
                ),
            ));
        }

        let mut receipt: BatchReceipt = serde_json::from_str(&receipt_json).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("corrupt batch receipt JSON in SQLite journal: {e}"),
            )
        })?;
        receipt.status = ActionStatus::IdempotentReplay;
        Ok(BatchJournalCheck::Replay(receipt))
    }

    /// Persist a completed batch receipt under `key` + `request_hash`.
    pub fn record_batch(
        &self,
        key: &str,
        request_hash: &str,
        receipt: &BatchReceipt,
    ) -> Result<(), WpError> {
        let json = serde_json::to_string(receipt).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to serialize batch receipt: {e}"),
            )
        })?;
        self.insert_row(key, request_hash, &json)
    }

    pub fn count(&self) -> usize {
        self.conn
            .query_row("SELECT COUNT(*) FROM idempotency_journal", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0) as usize
    }
}
