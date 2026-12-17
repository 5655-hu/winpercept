//! Crash-safe SQLite WAL Idempotency Journal with `request_hash` conflict guard.
//!
//! Configured with `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=1000;`
//! per `MASTER_PLAN.md` so rapid `batch` writes and crash recoveries avoid `SQLITE_BUSY`
//! and never double-fire non-idempotent actions.

use crate::error::{ActionStatus, ErrorCode, WpError};
use crate::protocol::{ActRequest, ActionReceipt, BatchReceipt, BatchRequest, VisualActRequest};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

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
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    WpError::new(
                        ErrorCode::InternalError,
                        format!("failed to create journal directory: {e}"),
                    )
                })?;
            }
        }
        let conn = Connection::open(path).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to open SQLite journal: {e}"),
            )
        })?;
        Self::init(conn)
    }

    /// Open an in-memory SQLite journal (useful for unit tests).
    pub fn open_in_memory() -> Result<Self, WpError> {
        let conn = Connection::open_in_memory().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to open in-memory SQLite journal: {e}"),
            )
        })?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, WpError> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=1000;
             CREATE TABLE IF NOT EXISTS idempotency_journal (
                 idempotency_key TEXT PRIMARY KEY,
                 request_hash    TEXT NOT NULL,
                 receipt_json    TEXT NOT NULL,
                 created_at_ms   INTEGER NOT NULL
             );",
        )
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to initialize SQLite journal schema: {e}"),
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
        let canonical = serde_json::json!({
            "kind": "batch",
            "steps": req.steps,
            "stop_on_error": req.stop_on_error,
            "max_steps": req.max_steps,
        });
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
            "action": req.action,
            "settle_ms": req.settle_ms,
            "expect": req.expect,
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
