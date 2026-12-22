//! Stage 4 optional out-of-process `ONNX` detector sidecar client (local Named Pipe).
//!
//! Zero bundled ML weights or ONNX Runtime DLLs. Sends post-redaction BGRA8 pixels over a
//! strictly local Windows Named Pipe (`\\.\pipe\<name>`), validates returned detections,
//! scrubs labels, drops password-overlapping boxes, and gracefully degrades on any error.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;
use std::time::Duration;
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::Rect;
use wp_core::redact::{scrub_secrets, strip_invisible_chars};
use wp_core::visual::CandidateBox;

const MAX_ONNX_REPLY_BYTES: usize = 512 * 1024;
const MAX_ONNX_BUFFER_BYTES: usize = 16 * 1024 * 1024;

/// Reject remote UNC pipes, traversal, or blank names — local `\\.\pipe\<name>` only.
pub fn validate_local_pipe_name(raw: &str) -> Result<String, WpError> {
    let trimmed = raw.trim();
    let Some(suffix) = trimmed.strip_prefix(r"\\.\pipe\") else {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            "onnx_sidecar_pipe must be a local Windows Named Pipe (\\\\.\\pipe\\<name>)",
        ));
    };
    if suffix.is_empty() || suffix.contains('\\') || suffix.contains('/') || suffix.contains("..") {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            "onnx_sidecar_pipe contains invalid path separators or traversal",
        ));
    }
    Ok(trimmed.to_string())
}

/// Parse, scrub, and clamp sidecar detection JSON into `CandidateBox` entries.
pub fn parse_onnx_detections(
    reply_line: &str,
    roi_w: u32,
    roi_h: u32,
    max_marks: usize,
) -> Result<Vec<CandidateBox>, WpError> {
    if reply_line.len() > MAX_ONNX_REPLY_BYTES {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "onnx sidecar reply exceeded size limit",
        ));
    }
    let val: Value = serde_json::from_str(reply_line.trim()).map_err(|e| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("invalid onnx sidecar JSON: {e}"),
        )
    })?;
    if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let msg = val
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("onnx sidecar returned ok=false");
        return Err(WpError::new(ErrorCode::InternalError, msg));
    }
    let Some(items) = val.get("detections").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let cap = max_marks.clamp(1, 100);
    let mut out = Vec::with_capacity(items.len().min(cap));
    for item in items.iter().take(cap) {
        let Some(r) = item.get("rect") else {
            continue;
        };
        let (Some(l), Some(t), Some(rt), Some(b)) = (
            r.get("left").and_then(|v| v.as_i64()),
            r.get("top").and_then(|v| v.as_i64()),
            r.get("right").and_then(|v| v.as_i64()),
            r.get("bottom").and_then(|v| v.as_i64()),
        ) else {
            continue;
        };
        let left = l.clamp(0, roi_w as i64) as i32;
        let top = t.clamp(0, roi_h as i64) as i32;
        let right = rt.clamp(0, roi_w as i64) as i32;
        let bottom = b.clamp(0, roi_h as i64) as i32;
        if right <= left + 1 || bottom <= top + 1 {
            continue;
        }
        let score = item
            .get("score")
            .and_then(|v| v.as_f64())
            .map(|f| f as f32)
            .filter(|f| f.is_finite())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);
        let raw_label = item.get("label").and_then(|v| v.as_str()).unwrap_or("icon");
        let text = scrub_secrets(&strip_invisible_chars(raw_label.trim()));
        out.push(CandidateBox {
            rect: Rect {
                left,
                top,
                right,
                bottom,
            },
            text,
            source: "onnx".to_string(),
            score,
        });
    }
    Ok(out)
}

/// Query an optional local `ONNX` detector sidecar pipe with a strict timeout.
/// Callers MUST pass `roi_bgra` **after** password black-boxing.
pub fn query_onnx_sidecar(
    pipe_name: &str,
    roi_bgra: &[u8],
    roi_w: u32,
    roi_h: u32,
    max_marks: usize,
    timeout_ms: u64,
) -> Result<Vec<CandidateBox>, WpError> {
    let pipe_path = validate_local_pipe_name(pipe_name)?;
    if roi_w == 0 || roi_h == 0 || roi_bgra.is_empty() || roi_bgra.len() > MAX_ONNX_BUFFER_BYTES {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "onnx sidecar buffer empty or exceeds 16 MiB cap",
        ));
    }
    let timeout = Duration::from_millis(timeout_ms.clamp(100, 10_000));
    let payload = json!({
        "version": 1,
        "width": roi_w,
        "height": roi_h,
        "encoding": "bgra8_b64",
        "image_b64": B64.encode(roi_bgra),
        "max_detections": max_marks.clamp(1, 100),
    });
    let mut line_out = serde_json::to_string(&payload).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("onnx request encode failed: {e}"),
        )
    })?;
    line_out.push('\n');

    let (tx, rx) = mpsc::channel::<Result<String, WpError>>();
    std::thread::Builder::new()
        .name("wp-onnx-rpc".into())
        .spawn(move || {
            let res = (|| -> Result<String, WpError> {
                let mut pipe = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&pipe_path)
                    .map_err(|e| {
                        WpError::new(
                            ErrorCode::InternalError,
                            format!("onnx sidecar pipe unavailable ({pipe_path}): {e}"),
                        )
                    })?;
                pipe.write_all(line_out.as_bytes()).map_err(|e| {
                    WpError::new(
                        ErrorCode::InternalError,
                        format!("onnx sidecar write failed: {e}"),
                    )
                })?;
                let _ = pipe.flush();
                let mut buf = String::new();
                let mut reader = BufReader::new(pipe);
                reader.read_line(&mut buf).map_err(|e| {
                    WpError::new(
                        ErrorCode::InternalError,
                        format!("onnx sidecar read failed: {e}"),
                    )
                })?;
                Ok(buf)
            })();
            let _ = tx.send(res);
        })
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to spawn onnx sidecar client thread: {e}"),
            )
        })?;

    match rx.recv_timeout(timeout) {
        Ok(Ok(reply)) => parse_onnx_detections(&reply, roi_w, roi_h, max_marks),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(WpError::new(
            ErrorCode::WorkerTimeout,
            format!("onnx sidecar timed out after {}ms", timeout.as_millis()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::ipc::{create_dacl_pipe, read_pipe_line, write_pipe_all};
    use std::ffi::c_void;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::FlushFileBuffers;
    use windows::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};

    #[test]
    fn onnx_pipe_validation_and_detection_clamping() {
        assert!(validate_local_pipe_name(r"\\.\pipe\wp-onnx-test").is_ok());
        assert!(validate_local_pipe_name(r"\\remote\pipe\wp-onnx").is_err());
        assert!(validate_local_pipe_name(r"\\.\pipe\..\evil").is_err());
        assert!(validate_local_pipe_name("").is_err());

        let reply = r#"{"ok":true,"detections":[
            {"label":"tok=sk-test1234567890abcdefghijklmnop","score":0.95,"rect":{"left":-10,"top":5,"right":999,"bottom":40}},
            {"label":"tiny","score":0.8,"rect":{"left":10,"top":10,"right":11,"bottom":11}}
        ]}"#;
        let dets = parse_onnx_detections(reply, 200, 100, 10).unwrap();
        assert_eq!(dets.len(), 1);
        assert_eq!(dets[0].source, "onnx");
        assert_eq!(dets[0].text, "tok=[REDACTED:SECRET]");
        assert_eq!(
            dets[0].rect,
            Rect {
                left: 0,
                top: 5,
                right: 200,
                bottom: 40
            }
        );
    }

    #[test]
    fn onnx_sidecar_roundtrips_over_local_dacl_pipe() {
        let pipe_name = format!(r"\\.\pipe\wp-onnx-unit-{}", std::process::id());
        let srv_pipe = pipe_name.clone();
        let h = std::thread::spawn(move || unsafe {
            let pipe = create_dacl_pipe(&srv_pipe).unwrap();
            let _ = ConnectNamedPipe(pipe, None);
            let line = read_pipe_line(pipe).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["width"], 4);
            assert_eq!(req["height"], 4);
            assert_eq!(req["encoding"], "bgra8_b64");
            let reply = r#"{"ok":true,"detections":[{"label":"Search","score":0.91,"rect":{"left":0,"top":0,"right":4,"bottom":4}}]}"#.to_string() + "\n";
            let _ = write_pipe_all(HANDLE(pipe.0 as *mut c_void), reply.as_bytes());
            let _ = FlushFileBuffers(pipe);
            let _ = DisconnectNamedPipe(pipe);
            let _ = CloseHandle(pipe);
        });
        std::thread::sleep(Duration::from_millis(60));
        let buf = vec![0u8; 4 * 4 * 4];
        let dets = query_onnx_sidecar(&pipe_name, &buf, 4, 4, 5, 2000).unwrap();
        assert_eq!(dets.len(), 1);
        assert_eq!(dets[0].text, "Search");
        assert_eq!(dets[0].source, "onnx");
        let _ = h.join();
    }
}
