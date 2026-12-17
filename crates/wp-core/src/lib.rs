//! `wp-core`: pure-Rust fail-closed perception core for WinPercept.
//!
//! Contains zero Win32/COM calls so every invariant (tri-state evidence,
//! 5-tier fingerprinting, tombstoned non-recycled refs, hard UTF-8 byte/node
//! budgets, SQLite WAL idempotency journal, and `WorkerRequest`/`WorkerResponse`
//! contracts) can be deterministically verified via `cargo test -p wp-core`.

pub mod error;
pub mod evidence;
pub mod identity;
pub mod journal;
pub mod pack;
pub mod protocol;
