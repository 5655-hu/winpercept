//! `wp-core`: pure-Rust fail-closed perception core for WinPercept.
//!
//! Contains zero Win32/COM calls so every invariant (tri-state evidence,
//! 5-tier fingerprinting, tombstoned non-recycled refs, hard UTF-8 byte/node
//! budgets, SQLite WAL idempotency journal, 3-layer PII redaction,
//! 4-tier risk policy, semantic diff, takeover core, and
//! `WorkerRequest`/`WorkerResponse` contracts) can be deterministically
//! verified via `cargo test -p wp-core`.

pub mod config;
pub mod consent;
pub mod diff;
pub mod error;
pub mod evidence;
pub mod flight;
pub mod hotkey;
pub mod identity;
pub mod journal;
pub mod pack;
pub mod policy;
pub mod protocol;
pub mod redact;
pub mod takeover;
pub mod visual;
pub mod zip_store;
