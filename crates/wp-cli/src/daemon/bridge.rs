//! Authenticated Host <-> Windows Sandbox/VM file-channel IPC bridge (`--bridge-dir`).
//!
//! Because Windows Sandbox isolates Named Pipes across the VM boundary, this opt-in bridge
//! exchanges `req_<id>.json` / `resp_<id>.json` frames inside a private shared directory,
//! authenticating every frame with RFC 2104 `HMAC-SHA256` using a per-session 256-bit token.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::{DaemonRequest, DaemonResponse};

pub const BRIDGE_TOKEN_FILE: &str = "bridge.token";
const MAX_BRIDGE_FRAME_BYTES: u64 = 4 * 1024 * 1024;
const MAX_REPLAY_IDS: usize = 1024;

/// Strictly allow `[A-Za-z0-9_-]{1,64}` so `req_<id>.json` / `resp_<id>.json` cannot traverse paths.
pub fn is_valid_bridge_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Bounded in-session replay filter for bridge frame IDs.
#[derive(Default)]
pub struct BridgeReplayFilter {
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl BridgeReplayFilter {
    pub fn check_and_record(&mut self, id: &str) -> bool {
        if self.seen.contains(id) {
            return false;
        }
        if self.order.len() >= MAX_REPLAY_IDS {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            }
        }
        self.seen.insert(id.to_string());
        self.order.push_back(id.to_string());
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedBridgeFrame {
    pub id: String,
    pub payload_json: String,
    pub hmac_sha256: String,
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Pure-Rust RFC 2104 `HMAC-SHA256` using `sha2` (zero extra crates, `V3`-clean).
pub fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let mut hk = Sha256::new();
        hk.update(key);
        let d = hk.finalize();
        k_block[..d.len()].copy_from_slice(&d);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    hex_lower(&outer.finalize())
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn sign_frame(id: &str, payload_json: &str, token: &str) -> SignedBridgeFrame {
    let msg = format!("{id}\n{payload_json}");
    SignedBridgeFrame {
        id: id.to_string(),
        payload_json: payload_json.to_string(),
        hmac_sha256: hmac_sha256_hex(token.as_bytes(), msg.as_bytes()),
    }
}

pub fn verify_frame(frame: &SignedBridgeFrame, token: &str) -> bool {
    if !is_valid_bridge_id(&frame.id) || token.trim().is_empty() {
        return false;
    }
    let msg = format!("{}\n{}", frame.id, frame.payload_json);
    let expected = hmac_sha256_hex(token.as_bytes(), msg.as_bytes());
    constant_time_eq(&expected, &frame.hmac_sha256)
}

pub fn read_bridge_token(dir: &Path) -> Result<String, WpError> {
    let p = dir.join(BRIDGE_TOKEN_FILE);
    let tok = std::fs::read_to_string(&p)
        .map_err(|e| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("failed to read bridge token {}: {e}", p.display()),
            )
        })?
        .trim()
        .to_string();
    if tok.len() < 32 {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "bridge token must be at least 32 characters",
        ));
    }
    Ok(tok)
}

fn write_atomic(dest: &Path, content: &[u8]) -> Result<(), WpError> {
    let tmp = PathBuf::from(format!("{}.tmp", dest.display()));
    std::fs::write(&tmp, content).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("bridge write failed ({}): {e}", tmp.display()),
        )
    })?;
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        WpError::new(
            ErrorCode::InternalError,
            format!("bridge rename failed ({}): {e}", dest.display()),
        )
    })
}

/// Process any pending authenticated request files inside `bridge_dir` once (called by daemon loop).
#[cfg(test)]
pub fn poll_bridge_once<F>(bridge_dir: &Path, token: &str, handle_fn: F)
where
    F: FnMut(DaemonRequest) -> DaemonResponse,
{
    let mut replay = BridgeReplayFilter::default();
    poll_bridge_once_with_replay(bridge_dir, token, &mut replay, handle_fn);
}

/// Process pending authenticated request files with size, frame-ID, and replay guards.
pub fn poll_bridge_once_with_replay<F>(
    bridge_dir: &Path,
    token: &str,
    replay: &mut BridgeReplayFilter,
    mut handle_fn: F,
) where
    F: FnMut(DaemonRequest) -> DaemonResponse,
{
    let Ok(entries) = std::fs::read_dir(bridge_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.starts_with("req_") || !fname.ends_with(".json") {
            continue;
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() && m.len() <= MAX_BRIDGE_FRAME_BYTES => m,
            Ok(_) => {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            Err(_) => continue,
        };
        let _ = meta;
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let _ = std::fs::remove_file(&path);
        let resp = match serde_json::from_str::<SignedBridgeFrame>(&raw) {
            Ok(frame) if !is_valid_bridge_id(&frame.id) => continue,
            Ok(frame) if verify_frame(&frame, token) => {
                if !replay.check_and_record(&frame.id) {
                    (
                        frame.id,
                        DaemonResponse::Error(WpError::new(
                            ErrorCode::PolicyDenied,
                            "bridge frame replay rejected (duplicate frame id)",
                        )),
                    )
                } else {
                    match serde_json::from_str::<DaemonRequest>(&frame.payload_json) {
                        Ok(req) => {
                            let out = handle_fn(req);
                            (frame.id, out)
                        }
                        Err(e) => (
                            frame.id,
                            DaemonResponse::Error(WpError::new(
                                ErrorCode::InvalidRequest,
                                format!("invalid bridge request JSON: {e}"),
                            )),
                        ),
                    }
                }
            }
            Ok(frame) => (
                frame.id,
                DaemonResponse::Error(WpError::new(
                    ErrorCode::PolicyDenied,
                    "bridge frame HMAC verification failed",
                )),
            ),
            Err(_) => continue,
        };
        let resp_json = serde_json::to_string(&resp.1).unwrap_or_default();
        let signed = sign_frame(&resp.0, &resp_json, token);
        if let Ok(bytes) = serde_json::to_vec(&signed) {
            let dest = bridge_dir.join(format!("resp_{}.json", resp.0));
            let _ = write_atomic(&dest, &bytes);
        }
    }
}

/// Host-side helper sending one HMAC-authenticated request into a Sandbox/VM `--bridge-dir`.
#[allow(dead_code)]
pub fn send_bridge_request(
    bridge_dir: &Path,
    token: &str,
    req_id: &str,
    req: &DaemonRequest,
    timeout: Duration,
) -> Result<DaemonResponse, WpError> {
    if !is_valid_bridge_id(req_id) {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "bridge request id must match [A-Za-z0-9_-]{1,64}",
        ));
    }
    let payload = serde_json::to_string(req).map_err(|e| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("failed to serialize bridge request: {e}"),
        )
    })?;
    let frame = sign_frame(req_id, &payload, token);
    let bytes = serde_json::to_vec(&frame).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("failed to serialize signed frame: {e}"),
        )
    })?;
    let req_path = bridge_dir.join(format!("req_{req_id}.json"));
    let resp_path = bridge_dir.join(format!("resp_{req_id}.json"));
    write_atomic(&req_path, &bytes)?;

    let start = Instant::now();
    while start.elapsed() < timeout {
        if resp_path.exists() {
            let raw = std::fs::read_to_string(&resp_path).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("bridge response read failed: {e}"),
                )
            })?;
            let _ = std::fs::remove_file(&resp_path);
            let resp_frame: SignedBridgeFrame = serde_json::from_str(&raw).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("invalid bridge response envelope: {e}"),
                )
            })?;
            if !verify_frame(&resp_frame, token) || resp_frame.id != req_id {
                return Err(WpError::new(
                    ErrorCode::PolicyDenied,
                    "bridge response HMAC verification failed",
                ));
            }
            return serde_json::from_str(&resp_frame.payload_json).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("invalid bridge response JSON: {e}"),
                )
            });
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_file(&req_path);
    Err(WpError::new(
        ErrorCode::WorkerTimeout,
        format!("sandbox bridge timed out waiting for response '{req_id}'"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_hmac_roundtrip_and_tamper_rejection() {
        let tok = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let frame = sign_frame("1", r#"{"method":"desktop_list"}"#, tok);
        assert!(verify_frame(&frame, tok));
        assert!(!verify_frame(&frame, "wrong_token"));
        let mut tampered = frame.clone();
        tampered.payload_json =
            r#"{"method":"session_control","params":{"action":"shutdown"}}"#.into();
        assert!(!verify_frame(&tampered, tok));
    }

    #[test]
    fn bridge_poll_executes_valid_frame_and_rejects_bad_hmac() {
        let dir = std::env::temp_dir().join(format!("wp_bridge_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tok = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

        // Good frame
        let good = sign_frame("ok1", r#"{"method":"desktop_list"}"#, tok);
        std::fs::write(dir.join("req_ok1.json"), serde_json::to_vec(&good).unwrap()).unwrap();
        // Tampered frame
        let mut bad = sign_frame("bad1", r#"{"method":"desktop_list"}"#, tok);
        bad.hmac_sha256 = "0".repeat(64);
        std::fs::write(dir.join("req_bad1.json"), serde_json::to_vec(&bad).unwrap()).unwrap();

        poll_bridge_once(&dir, tok, |_req| DaemonResponse::DesktopList(vec![]));

        let ok_resp: SignedBridgeFrame =
            serde_json::from_slice(&std::fs::read(dir.join("resp_ok1.json")).unwrap()).unwrap();
        assert!(verify_frame(&ok_resp, tok));
        assert!(matches!(
            serde_json::from_str::<DaemonResponse>(&ok_resp.payload_json).unwrap(),
            DaemonResponse::DesktopList(_)
        ));

        let bad_resp: SignedBridgeFrame =
            serde_json::from_slice(&std::fs::read(dir.join("resp_bad1.json")).unwrap()).unwrap();
        assert!(verify_frame(&bad_resp, tok));
        assert!(matches!(
            serde_json::from_str::<DaemonResponse>(&bad_resp.payload_json).unwrap(),
            DaemonResponse::Error(e) if e.code == ErrorCode::PolicyDenied
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bridge_rejects_traversal_id_oversized_and_replay() {
        let dir = std::env::temp_dir().join(format!("wp_bridge_sec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("ipc");
        std::fs::create_dir_all(&sub).unwrap();
        let tok = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let mut replay = BridgeReplayFilter::default();

        // 1. Traversal frame id must never write outside ipc dir.
        let evil = SignedBridgeFrame {
            id: "../escaped".into(),
            payload_json: r#"{"method":"desktop_list"}"#.into(),
            hmac_sha256: "0".repeat(64),
        };
        std::fs::write(
            sub.join("req_evil.json"),
            serde_json::to_vec(&evil).unwrap(),
        )
        .unwrap();
        poll_bridge_once_with_replay(&sub, tok, &mut replay, |_| {
            DaemonResponse::DesktopList(vec![])
        });
        assert!(!dir.join("resp_escaped.json").exists());
        assert!(!sub.join("resp_..").exists());
        assert!(!sub.join("req_evil.json").exists());

        // 2. Oversized frame is dropped without invoking handler.
        let big = vec![b'a'; (MAX_BRIDGE_FRAME_BYTES as usize) + 16];
        std::fs::write(sub.join("req_big.json"), big).unwrap();
        let mut calls = 0usize;
        poll_bridge_once_with_replay(&sub, tok, &mut replay, |_| {
            calls += 1;
            DaemonResponse::DesktopList(vec![])
        });
        assert_eq!(calls, 0);
        assert!(!sub.join("req_big.json").exists());

        // 3. Replaying same signed frame id is rejected with PolicyDenied.
        let good = sign_frame("once_1", r#"{"method":"desktop_list"}"#, tok);
        std::fs::write(
            sub.join("req_once_1.json"),
            serde_json::to_vec(&good).unwrap(),
        )
        .unwrap();
        poll_bridge_once_with_replay(&sub, tok, &mut replay, |_| {
            calls += 1;
            DaemonResponse::DesktopList(vec![])
        });
        assert_eq!(calls, 1);

        std::fs::write(
            sub.join("req_once_1.json"),
            serde_json::to_vec(&good).unwrap(),
        )
        .unwrap();
        poll_bridge_once_with_replay(&sub, tok, &mut replay, |_| {
            calls += 1;
            DaemonResponse::DesktopList(vec![])
        });
        assert_eq!(calls, 1);
        let rep: SignedBridgeFrame =
            serde_json::from_slice(&std::fs::read(sub.join("resp_once_1.json")).unwrap()).unwrap();
        assert!(matches!(
            serde_json::from_str::<DaemonResponse>(&rep.payload_json).unwrap(),
            DaemonResponse::Error(e) if e.code == ErrorCode::PolicyDenied
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
