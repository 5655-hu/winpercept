//! `ch-cdp`: Chromium / Microsoft Edge DevTools Protocol adapter over WebSocket
//! (`tokio-tungstenite`) targeting local loopback `--remote-debugging-port` endpoints.

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;
use wp_core::error::{ErrorCode, WpError};
use wp_core::pack::truncate_utf8;
use wp_core::policy::PolicyEngine;
use wp_core::protocol::{CdpInputMode, CdpOp, CdpPageGuard, ChannelKind, ChannelResponse};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

const DEFAULT_CDP_PORT: u16 = 9222;
const CDP_CONNECT_TIMEOUT_MS: u64 = 1500;
const CDP_READ_TIMEOUT_MS: u64 = 2000;
const CDP_CALL_TIMEOUT_MS: u64 = 3500;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdpTargetInfo {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub web_socket_debugger_url: Option<String>,
}

pub struct CdpClient {
    rt: OnceLock<Result<tokio::runtime::Runtime, String>>,
}

impl Default for CdpClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Live target page identity probed before CDP mutating consent evaluation (`WP-047`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdpPageContext {
    pub target_id: String,
    pub url: String,
    pub origin: String,
    pub loader_id: String,
    pub dom_fingerprint: String,
}

/// Probe `(target_id, url, origin, loader_id, dom_fingerprint)` via `Page.getFrameTree`
/// plus a read-only `Runtime.evaluate` reading `location.href` and target element metadata.
/// Fails closed if `Page.getFrameTree` errors, `loaderId` is missing/`"none"`, or the
/// selector matches no element.
#[allow(dead_code)]
pub fn probe_cdp_page_context(
    port: u16,
    target_id: &str,
    selector: &str,
    include_text: bool,
) -> Result<CdpPageContext, WpError> {
    if selector.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "CDP mutating op requires a non-empty 'selector'",
        ));
    }
    let target = resolve_target_info(port, target_id)?;
    let ws_url = extract_loopback_ws_url(&target)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("tokio runtime init failed: {e}"),
            )
        })?;
    let (url, origin, loader_id, dom_fingerprint) = rt.block_on(cdp_probe_page_context(
        &ws_url,
        &target.url,
        selector,
        include_text,
    ))?;
    Ok(CdpPageContext {
        target_id: target.id,
        url,
        origin,
        loader_id,
        dom_fingerprint,
    })
}

/// Probe `(target_id, url, origin, loader_id, dom_fingerprint)` in the specified frame
/// (`"top"` when `frame_id` is omitted or blank) via `Page.getFrameTree`, optional
/// `Page.createIsolatedWorld`, and read-only `Runtime.evaluate`. Fails closed if the
/// frame is missing, `loaderId` is missing/`"none"`, or the selector matches no element.
pub fn probe_cdp_page_context_in_frame(
    port: u16,
    target_id: &str,
    frame_id: Option<&str>,
    selector: &str,
    include_text: bool,
) -> Result<CdpPageContext, WpError> {
    if selector.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "CDP mutating op requires a non-empty 'selector'",
        ));
    }
    let norm_frame = PolicyEngine::normalize_cdp_frame_id(frame_id);
    let target = resolve_target_info(port, target_id)?;
    let ws_url = extract_loopback_ws_url(&target)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("tokio runtime init failed: {e}"),
            )
        })?;
    let (url, origin, loader_id, dom_fingerprint) = rt.block_on(
        cdp_probe_page_context_in_frame(&ws_url, &target.url, &norm_frame, selector, include_text),
    )?;
    Ok(CdpPageContext {
        target_id: target.id,
        url,
        origin,
        loader_id,
        dom_fingerprint,
    })
}

/// Verify a live CDP frame `(url, loader_id)` still matches an approved `CdpPageGuard`.
/// Strictly fail-closed: empty or `"none"` `loader_id` or empty `origin` is always rejected.
pub fn verify_cdp_frame_guard(
    live_url: &str,
    live_loader_id: &str,
    guard: &CdpPageGuard,
) -> Result<(), WpError> {
    let live_origin = PolicyEngine::normalize_cdp_origin(live_url);
    let expected_origin = PolicyEngine::normalize_cdp_origin(&guard.origin);
    let origin_ok =
        !expected_origin.is_empty() && !live_origin.is_empty() && live_origin == expected_origin;
    let expected_loader = guard.loader_id.trim();
    let live_loader = live_loader_id.trim();
    let loader_ok = PolicyEngine::is_valid_cdp_loader_id(expected_loader)
        && PolicyEngine::is_valid_cdp_loader_id(live_loader)
        && live_loader == expected_loader;
    if !origin_ok || !loader_ok {
        return Err(WpError::new(
            ErrorCode::ConsentRequired,
            "CDP page origin or navigation generation missing/changed before execution; re-observe target and request fresh consent",
        )
        .with_details(format!(
            "cdp_page_changed=true expected_origin={expected_origin} live_origin={live_origin} expected_nav={expected_loader} live_nav={live_loader}"
        )));
    }
    Ok(())
}

impl CdpClient {
    pub fn new() -> Self {
        Self {
            rt: OnceLock::new(),
        }
    }

    fn runtime(&self) -> Result<&tokio::runtime::Runtime, WpError> {
        let res = self.rt.get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("tokio runtime init failed: {e}"))
        });
        match res {
            Ok(rt) => Ok(rt),
            Err(msg) => Err(WpError::new(ErrorCode::InternalError, msg.clone())),
        }
    }

    #[allow(dead_code)]
    pub fn execute(&self, op: CdpOp) -> Result<ChannelResponse, WpError> {
        self.execute_guarded(op, None)
    }

    pub fn execute_guarded(
        &self,
        op: CdpOp,
        cdp_guard: Option<CdpPageGuard>,
    ) -> Result<ChannelResponse, WpError> {
        let t0 = Instant::now();
        match op {
            CdpOp::ListTargets { port } => {
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let mut targets = fetch_cdp_targets(p)?;
                for t in &mut targets {
                    t.title = scrub_secrets(&strip_invisible_chars(&t.title));
                    t.url = scrub_secrets(&strip_invisible_chars(&t.url));
                }
                let count = targets.len();
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!("listed {count} CDP targets on 127.0.0.1:{p}"),
                    data: json!({
                        "port": p,
                        "count": count,
                        "targets": targets,
                    }),
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            CdpOp::ListFrames { port, target_id } => {
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let ws_url = resolve_target_ws_url(p, &target_id)?;
                let rt = self.runtime()?;
                let frames = rt.block_on(cdp_list_frames(&ws_url))?;
                let count = frames.len();
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!("listed {count} frame(s) in CDP target {target_id}"),
                    data: json!({
                        "port": p,
                        "target_id": target_id,
                        "count": count,
                        "frames": frames,
                    }),
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            CdpOp::ObserveDom {
                port,
                target_id,
                frame_id,
                max_bytes,
            } => {
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let norm_frame = PolicyEngine::normalize_cdp_frame_id(frame_id.as_deref());
                let ws_url = resolve_target_ws_url(p, &target_id)?;
                let cap = max_bytes.unwrap_or(4096).clamp(256, 32_768);
                let script = build_observe_dom_js();
                let rt = self.runtime()?;
                let val =
                    rt.block_on(cdp_evaluate_value_in_frame(&ws_url, &norm_frame, &script))?;

                let title = scrub_secrets(&strip_invisible_chars(
                    val.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                ));
                let url = scrub_secrets(&strip_invisible_chars(
                    val.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                ));
                let items = val
                    .get("elements")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();

                let mut text = format!(
                    "cdp target={target_id} frame={norm_frame} title=\"{title}\" url={url}\n"
                );
                let mut clean_items = Vec::with_capacity(items.len());
                for mut item in items {
                    if let Some(obj) = item.as_object_mut() {
                        for k in ["name", "text", "value"] {
                            if let Some(s) = obj.get(k).and_then(|v| v.as_str()) {
                                let clean = scrub_secrets(&strip_invisible_chars(s));
                                obj.insert(k.to_string(), Value::String(clean));
                            }
                        }
                        let tag = obj.get("tag").and_then(|v| v.as_str()).unwrap_or("el");
                        let sel = obj.get("selector").and_then(|v| v.as_str()).unwrap_or("");
                        let label = obj
                            .get("name")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .or_else(|| obj.get("text").and_then(|v| v.as_str()))
                            .unwrap_or("");
                        let disabled = obj
                            .get("disabled")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let line = format!(
                            "- <{tag}> \"{label}\" sel=`{sel}`{}\n",
                            if disabled { " [disabled]" } else { "" }
                        );
                        if text.len() + line.len() <= cap {
                            text.push_str(&line);
                        }
                    }
                    clean_items.push(item);
                }
                let summary = truncate_utf8(&text, cap).to_string();

                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary,
                    data: json!({
                        "port": p,
                        "target_id": target_id,
                        "frame_id": norm_frame,
                        "title": title,
                        "url": url,
                        "elements": clean_items,
                    }),
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            CdpOp::ClickSelector {
                port,
                target_id,
                frame_id,
                selector,
                input_mode,
            } => {
                if selector.trim().is_empty() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "cdp click_selector requires a non-empty 'selector'",
                    ));
                }
                let norm_frame = PolicyEngine::normalize_cdp_frame_id(frame_id.as_deref());
                if let Some(ref g) = cdp_guard {
                    verify_guard_frame_id(&norm_frame, g)?;
                }
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let ws_url = resolve_target_ws_url(p, &target_id)?;
                let rt = self.runtime()?;
                let (mut val, is_trusted, mode_str, mode_label) = match input_mode {
                    CdpInputMode::TrustedInput => (
                        rt.block_on(cdp_trusted_click_in_frame(
                            &ws_url,
                            &norm_frame,
                            &selector,
                            cdp_guard.as_ref(),
                        ))?,
                        true,
                        "trusted_input",
                        "trusted input",
                    ),
                    CdpInputMode::SyntheticDom => {
                        let script = build_click_js(&selector, cdp_guard.as_ref());
                        (
                            rt.block_on(cdp_evaluate_value_in_frame_guarded(
                                &ws_url,
                                &norm_frame,
                                &script,
                                cdp_guard.as_ref(),
                            ))?,
                            false,
                            "synthetic_dom",
                            "synthetic DOM",
                        )
                    }
                };

                let found = val.get("found").and_then(|v| v.as_bool()).unwrap_or(false);
                if !found {
                    return Err(WpError::new(
                        ErrorCode::RefNotFound,
                        format!("CDP selector '{selector}' matched no element"),
                    ));
                }
                let disabled = val
                    .get("disabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if disabled {
                    return Err(WpError::new(
                        ErrorCode::ControlDisabled,
                        format!("CDP element '{selector}' is disabled"),
                    ));
                }
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("is_trusted".to_string(), Value::Bool(is_trusted));
                    obj.insert(
                        "input_mode".to_string(),
                        Value::String(mode_str.to_string()),
                    );
                    obj.insert("frame_id".to_string(), Value::String(norm_frame.clone()));
                    if let Some(ref g) = cdp_guard {
                        obj.insert("origin".to_string(), Value::String(g.origin.clone()));
                        obj.insert("loader_id".to_string(), Value::String(g.loader_id.clone()));
                        if !g.url.is_empty() {
                            obj.insert(
                                "url".to_string(),
                                Value::String(scrub_secrets(&strip_invisible_chars(&g.url))),
                            );
                        }
                    }
                }
                let tag = val.get("tag").and_then(|v| v.as_str()).unwrap_or("element");
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!(
                        "cdp clicked <{tag}> `{selector}` (frame={norm_frame}, {mode_label}, is_trusted={is_trusted})"
                    ),
                    data: val,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            CdpOp::SetValueSelector {
                port,
                target_id,
                frame_id,
                selector,
                value,
                input_mode,
            } => {
                if selector.trim().is_empty() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "cdp set_value_selector requires a non-empty 'selector'",
                    ));
                }
                let norm_frame = PolicyEngine::normalize_cdp_frame_id(frame_id.as_deref());
                if let Some(ref g) = cdp_guard {
                    verify_guard_frame_id(&norm_frame, g)?;
                }
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let ws_url = resolve_target_ws_url(p, &target_id)?;
                let rt = self.runtime()?;
                let (mut val, is_trusted, mode_str, mode_label) = match input_mode {
                    CdpInputMode::TrustedInput => (
                        rt.block_on(cdp_trusted_set_value_in_frame(
                            &ws_url,
                            &norm_frame,
                            &selector,
                            &value,
                            cdp_guard.as_ref(),
                        ))?,
                        true,
                        "trusted_input",
                        "trusted input",
                    ),
                    CdpInputMode::SyntheticDom => {
                        let script = build_set_value_js(&selector, &value, cdp_guard.as_ref());
                        (
                            rt.block_on(cdp_evaluate_value_in_frame_guarded(
                                &ws_url,
                                &norm_frame,
                                &script,
                                cdp_guard.as_ref(),
                            ))?,
                            false,
                            "synthetic_dom",
                            "synthetic DOM",
                        )
                    }
                };

                let found = val.get("found").and_then(|v| v.as_bool()).unwrap_or(false);
                if !found {
                    return Err(WpError::new(
                        ErrorCode::RefNotFound,
                        format!("CDP selector '{selector}' matched no element"),
                    ));
                }
                let disabled = val
                    .get("disabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if disabled {
                    return Err(WpError::new(
                        ErrorCode::ControlDisabled,
                        format!("CDP element '{selector}' is disabled or readonly"),
                    ));
                }
                if let Some(rb) = val
                    .get("readback")
                    .and_then(|v| v.as_str())
                    .map(|s| scrub_secrets(&strip_invisible_chars(s)))
                {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("readback".to_string(), Value::String(rb));
                    }
                }
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("is_trusted".to_string(), Value::Bool(is_trusted));
                    obj.insert(
                        "input_mode".to_string(),
                        Value::String(mode_str.to_string()),
                    );
                    obj.insert("frame_id".to_string(), Value::String(norm_frame.clone()));
                    if let Some(ref g) = cdp_guard {
                        obj.insert("origin".to_string(), Value::String(g.origin.clone()));
                        obj.insert("loader_id".to_string(), Value::String(g.loader_id.clone()));
                        if !g.url.is_empty() {
                            obj.insert(
                                "url".to_string(),
                                Value::String(scrub_secrets(&strip_invisible_chars(&g.url))),
                            );
                        }
                    }
                }
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!(
                        "cdp set_value `{selector}` (frame={norm_frame}, {mode_label}, is_trusted={is_trusted})"
                    ),
                    data: val,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
        }
    }
}

fn fetch_cdp_json_bytes(port: u16, path: &str) -> Result<Vec<u8>, WpError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(CDP_CONNECT_TIMEOUT_MS)).map_err(
            |e| {
                WpError::new(
                    ErrorCode::CdpUnavailable,
                    format!(
                        "Edge/Chrome CDP endpoint unreachable at 127.0.0.1:{port} ({e}); launch browser with --remote-debugging-port={port}"
                    ),
                )
            },
        )?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(CDP_READ_TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(CDP_CONNECT_TIMEOUT_MS)));

    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!("CDP HTTP write failed on 127.0.0.1:{port}: {e}"),
        )
    })?;

    let raw = read_http_response(&mut stream, &format!("127.0.0.1:{port}{path}"))?;
    decode_http_body(&raw)
}

fn fetch_cdp_targets(port: u16) -> Result<Vec<CdpTargetInfo>, WpError> {
    let body = fetch_cdp_json_bytes(port, "/json/list")?;
    serde_json::from_slice::<Vec<CdpTargetInfo>>(&body).map_err(|e| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!("invalid CDP /json/list JSON from 127.0.0.1:{port}: {e}"),
        )
    })
}

fn parse_http_meta(header_bytes: &[u8]) -> (Option<u16>, Option<usize>, bool) {
    let text = String::from_utf8_lossy(header_bytes);
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok());
    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    (status, content_length, chunked)
}

fn chunked_body_complete(rest: &[u8]) -> bool {
    let mut pos = 0usize;
    loop {
        let Some(crlf_rel) = rest[pos..].windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let size_line = String::from_utf8_lossy(&rest[pos..pos + crlf_rel]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            return false;
        };
        pos += crlf_rel + 2;
        if chunk_len == 0 {
            if rest[pos..].starts_with(b"\r\n") {
                return true;
            }
            return rest[pos..].windows(4).any(|w| w == b"\r\n\r\n");
        }
        let Some(next_pos) = pos.checked_add(chunk_len).and_then(|n| n.checked_add(2)) else {
            return false;
        };
        if next_pos > rest.len() {
            return false;
        }
        pos = next_pos;
    }
}

/// Read one HTTP/1.1 response without waiting for EOF when `Content-Length` or
/// `Transfer-Encoding: chunked` completes (fixes keep-alive timeouts on Edge/Chrome).
pub fn read_http_response<R: Read>(reader: &mut R, target: &str) -> Result<Vec<u8>, WpError> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut status_code: Option<u16> = None;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;

    let diag_err = |msg: &str,
                    raw_len: usize,
                    hdr_done: bool,
                    hdr_end: Option<usize>,
                    cl: Option<usize>,
                    is_chunked: bool| {
        let body_bytes = hdr_end.map(|h| raw_len.saturating_sub(h)).unwrap_or(0);
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!(
                "CDP HTTP read failed on {target}: {msg} (headers_complete={hdr_done}, content_length={cl:?}, chunked={is_chunked}, body_bytes={body_bytes}, total_bytes={raw_len})"
            ),
        )
    };

    loop {
        if header_end.is_none() {
            if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let (st, cl, ch) = parse_http_meta(&raw[..split]);
                if cl.map(|n| n > MAX_HTTP_BODY_BYTES).unwrap_or(false) {
                    return Err(diag_err(
                        "Content-Length exceeds max allowed body size",
                        raw.len(),
                        true,
                        Some(split + 4),
                        cl,
                        ch,
                    ));
                }
                header_end = Some(split + 4);
                status_code = st;
                content_length = cl;
                chunked = ch;
            } else if raw.len() > MAX_HTTP_HEADER_BYTES {
                return Err(diag_err(
                    "HTTP headers exceeded maximum size",
                    raw.len(),
                    false,
                    None,
                    None,
                    false,
                ));
            }
        }

        if let Some(hend) = header_end {
            let body = &raw[hend..];
            if matches!(status_code, Some(204 | 304)) {
                raw.truncate(hend);
                return Ok(raw);
            }
            if chunked {
                if chunked_body_complete(body) {
                    return Ok(raw);
                }
            } else if let Some(cl) = content_length {
                if body.len() >= cl {
                    raw.truncate(hend + cl);
                    return Ok(raw);
                }
            }
            if body.len() > MAX_HTTP_BODY_BYTES {
                return Err(diag_err(
                    "HTTP body exceeded maximum size",
                    raw.len(),
                    true,
                    Some(hend),
                    content_length,
                    chunked,
                ));
            }
        }

        match reader.read(&mut buf) {
            Ok(0) => {
                if let Some(hend) = header_end {
                    let body_len = raw.len().saturating_sub(hend);
                    if !chunked {
                        if let Some(cl) = content_length {
                            if body_len < cl {
                                return Err(diag_err(
                                    "unexpected EOF before Content-Length satisfied",
                                    raw.len(),
                                    true,
                                    Some(hend),
                                    content_length,
                                    chunked,
                                ));
                            }
                        }
                    } else if !chunked_body_complete(&raw[hend..]) {
                        return Err(diag_err(
                            "unexpected EOF before chunked body terminated",
                            raw.len(),
                            true,
                            Some(hend),
                            content_length,
                            chunked,
                        ));
                    }
                    return Ok(raw);
                }
                return Err(diag_err(
                    "unexpected EOF before HTTP headers completed",
                    raw.len(),
                    false,
                    None,
                    content_length,
                    chunked,
                ));
            }
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) => {
                return Err(diag_err(
                    &e.to_string(),
                    raw.len(),
                    header_end.is_some(),
                    header_end,
                    content_length,
                    chunked,
                ));
            }
        }
    }
}

pub fn decode_http_body(raw: &[u8]) -> Result<Vec<u8>, WpError> {
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(WpError::new(
            ErrorCode::CdpUnavailable,
            "malformed HTTP response from CDP endpoint",
        ));
    };
    let headers = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let rest = &raw[split + 4..];

    if headers.contains("transfer-encoding: chunked") {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < rest.len() {
            let Some(crlf) = rest[pos..].windows(2).position(|w| w == b"\r\n") else {
                break;
            };
            let size_hex = String::from_utf8_lossy(&rest[pos..pos + crlf]);
            let size_hex = size_hex.split(';').next().unwrap_or("").trim();
            let chunk_len = usize::from_str_radix(size_hex, 16).unwrap_or(0);
            pos += crlf + 2;
            if chunk_len == 0 || pos + chunk_len > rest.len() {
                break;
            }
            out.extend_from_slice(&rest[pos..pos + chunk_len]);
            pos += chunk_len + 2;
        }
        Ok(out)
    } else {
        Ok(rest.to_vec())
    }
}

fn is_loopback_ws_url(ws_url: &str) -> bool {
    ws_url.starts_with("ws://127.0.0.1:")
        || ws_url.starts_with("ws://localhost:")
        || ws_url.starts_with("ws://[::1]:")
}

fn resolve_target_info(port: u16, target_id: &str) -> Result<CdpTargetInfo, WpError> {
    let targets = fetch_cdp_targets(port)?;
    let chosen =
        if target_id.eq_ignore_ascii_case("active") || target_id.eq_ignore_ascii_case("first") {
            targets
                .into_iter()
                .find(|t| t.kind == "page" && t.web_socket_debugger_url.is_some())
        } else {
            targets.into_iter().find(|t| t.id == target_id)
        }
        .ok_or_else(|| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                format!("CDP target '{target_id}' not found on 127.0.0.1:{port}"),
            )
        })?;
    Ok(chosen)
}

fn extract_loopback_ws_url(chosen: &CdpTargetInfo) -> Result<String, WpError> {
    let ws_url = chosen.web_socket_debugger_url.clone().ok_or_else(|| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!(
                "CDP target '{}' has no webSocketDebuggerUrl (already attached?)",
                chosen.id
            ),
        )
    })?;
    if !is_loopback_ws_url(&ws_url) {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!("refusing non-loopback CDP WebSocket URL '{ws_url}'"),
        ));
    }
    Ok(ws_url)
}

fn resolve_target_ws_url(port: u16, target_id: &str) -> Result<String, WpError> {
    let chosen = resolve_target_info(port, target_id)?;
    extract_loopback_ws_url(&chosen)
}

async fn cdp_send_and_recv(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    id: u64,
    payload: Value,
) -> Result<Value, WpError> {
    ws.send(Message::Text(payload.to_string().into()))
        .await
        .map_err(|e| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                format!("CDP WebSocket send failed: {e}"),
            )
        })?;
    while let Some(msg_res) = ws.next().await {
        let msg = msg_res.map_err(|e| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                format!("CDP WebSocket read failed: {e}"),
            )
        })?;
        if let Message::Text(txt) = msg {
            let Ok(v) = serde_json::from_str::<Value>(txt.as_str()) else {
                continue;
            };
            if v.get("id").and_then(|v_id| v_id.as_u64()) != Some(id) {
                continue;
            }
            return Ok(v);
        }
    }
    Err(WpError::new(
        ErrorCode::CdpUnavailable,
        "CDP WebSocket closed before returning response",
    ))
}

fn verify_guard_frame_id(norm_frame: &str, guard: &CdpPageGuard) -> Result<(), WpError> {
    let guard_frame = PolicyEngine::normalize_cdp_frame_id(Some(&guard.frame_id));
    if norm_frame != guard_frame {
        return Err(WpError::new(
            ErrorCode::ConsentRequired,
            "CDP target frame_id does not match approved consent guard",
        )
        .with_details(format!(
            "cdp_page_changed=true expected_frame={guard_frame} live_frame={norm_frame}"
        )));
    }
    Ok(())
}

fn flatten_frame_tree(tree: &Value, parent_id: Option<&str>, out: &mut Vec<Value>) {
    if let Some(frame) = tree.get("frame") {
        let id = frame
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let loader_id = frame
            .get("loaderId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let raw_name = frame.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let raw_url = frame.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let parent = parent_id.map(String::from).or_else(|| {
            frame
                .get("parentId")
                .and_then(|v| v.as_str())
                .map(String::from)
        });
        let is_top = parent.is_none();
        out.push(json!({
            "frame_id": id,
            "parent_frame_id": parent,
            "loader_id": loader_id,
            "name": scrub_secrets(&strip_invisible_chars(raw_name)),
            "url": scrub_secrets(&strip_invisible_chars(raw_url)),
            "origin": PolicyEngine::normalize_cdp_origin(raw_url),
            "is_top": is_top,
        }));
        if let Some(children) = tree.get("childFrames").and_then(|v| v.as_array()) {
            let pid = if id.is_empty() {
                None
            } else {
                Some(id.as_str())
            };
            for child in children {
                flatten_frame_tree(child, pid, out);
            }
        }
    }
}

fn find_frame_node<'a>(tree: &'a Value, norm_frame_id: &str) -> Option<&'a Value> {
    let frame = tree.get("frame")?;
    if norm_frame_id == "top" {
        return Some(frame);
    }
    if frame.get("id").and_then(|v| v.as_str()).map(str::trim) == Some(norm_frame_id) {
        return Some(frame);
    }
    if let Some(children) = tree.get("childFrames").and_then(|v| v.as_array()) {
        for child in children {
            if let Some(found) = find_frame_node(child, norm_frame_id) {
                return Some(found);
            }
        }
    }
    None
}

async fn cdp_resolve_frame_context_id(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    id: u64,
    norm_frame_id: &str,
) -> Result<Option<i64>, WpError> {
    if norm_frame_id == "top" {
        return Ok(None);
    }
    let resp = cdp_send_and_recv(
        ws,
        id,
        json!({
            "id": id,
            "method": "Page.createIsolatedWorld",
            "params": {
                "frameId": norm_frame_id,
                "worldName": "winpercept_guard",
            }
        }),
    )
    .await?;
    if let Some(err) = resp.get("error") {
        return Err(WpError::new(
            ErrorCode::ActionUnsupported,
            format!(
                "CDP frame '{norm_frame_id}' cannot be scripted via isolated world ({err}); cross-origin OOPIF frames must be targeted via their own CDP target or browser_ext"
            ),
        ));
    }
    let ctx_id = resp
        .pointer("/result/executionContextId")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| {
            WpError::new(
                ErrorCode::ActionUnsupported,
                format!("CDP Page.createIsolatedWorld omitted executionContextId for frame '{norm_frame_id}'"),
            )
        })?;
    Ok(Some(ctx_id))
}

async fn cdp_list_frames(ws_url: &str) -> Result<Vec<Value>, WpError> {
    tokio::time::timeout(Duration::from_millis(CDP_CALL_TIMEOUT_MS), async {
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url)
            .await
            .map_err(|e| {
                WpError::new(
                    ErrorCode::CdpUnavailable,
                    format!("CDP WebSocket connect failed ({ws_url}): {e}"),
                )
            })?;
        let resp = cdp_send_and_recv(
            &mut ws,
            1,
            json!({ "id": 1, "method": "Page.getFrameTree", "params": {} }),
        )
        .await?;
        let _ = ws.close(None).await;
        if let Some(err) = resp.get("error") {
            return Err(WpError::new(
                ErrorCode::CdpUnavailable,
                format!("CDP Page.getFrameTree failed: {err}"),
            ));
        }
        let tree = resp.pointer("/result/frameTree").ok_or_else(|| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                "CDP Page.getFrameTree response missing result.frameTree",
            )
        })?;
        let mut frames = Vec::new();
        flatten_frame_tree(tree, None, &mut frames);
        Ok(frames)
    })
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP Page.getFrameTree timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

#[allow(dead_code)]
async fn cdp_probe_page_context(
    ws_url: &str,
    fallback_url: &str,
    selector: &str,
    include_text: bool,
) -> Result<(String, String, String, String), WpError> {
    cdp_probe_page_context_in_frame(ws_url, fallback_url, "top", selector, include_text).await
}

async fn cdp_probe_page_context_in_frame(
    ws_url: &str,
    fallback_url: &str,
    norm_frame: &str,
    selector: &str,
    include_text: bool,
) -> Result<(String, String, String, String), WpError> {
    tokio::time::timeout(Duration::from_millis(CDP_CALL_TIMEOUT_MS), async {
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url)
            .await
            .map_err(|e| {
                WpError::new(
                    ErrorCode::CdpUnavailable,
                    format!("CDP WebSocket connect failed ({ws_url}): {e}"),
                )
            })?;
        let resp = cdp_send_and_recv(
            &mut ws,
            1,
            json!({ "id": 1, "method": "Page.getFrameTree", "params": {} }),
        )
        .await?;
        if resp.get("error").is_some() {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP Page.getFrameTree returned an error; refusing unverified mutation",
            ));
        }
        let tree = resp.pointer("/result/frameTree").ok_or_else(|| {
            WpError::new(
                ErrorCode::ConsentRequired,
                "CDP Page.getFrameTree response missing frameTree; refusing unverified mutation",
            )
        })?;
        let Some(frame) = find_frame_node(tree, norm_frame) else {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::RefNotFound,
                format!("CDP frame '{norm_frame}' not found in Page.getFrameTree"),
            ));
        };
        let frame_url = frame
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(if norm_frame == "top" {
                fallback_url
            } else {
                ""
            })
            .to_string();
        let loader_id = frame
            .get("loaderId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if !PolicyEngine::is_valid_cdp_loader_id(&loader_id) {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP Page.getFrameTree omitted valid frame loaderId; refusing unverified mutation",
            ));
        }

        let ctx_id = match cdp_resolve_frame_context_id(&mut ws, 2, norm_frame).await {
            Ok(id) => id,
            Err(e) => {
                let _ = ws.close(None).await;
                return Err(e);
            }
        };
        let eval_id = if ctx_id.is_some() { 3 } else { 2 };
        let probe_js = build_probe_context_js(selector, include_text);
        let mut eval_params = json!({
            "expression": probe_js,
            "returnByValue": true,
            "awaitPromise": false,
        });
        if let Some(cid) = ctx_id {
            if let Some(obj) = eval_params.as_object_mut() {
                obj.insert("contextId".to_string(), json!(cid));
            }
        }
        let probe_resp = cdp_send_and_recv(
            &mut ws,
            eval_id,
            json!({
                "id": eval_id,
                "method": "Runtime.evaluate",
                "params": eval_params
            }),
        )
        .await?;
        let _ = ws.close(None).await;

        if let Some(err) = probe_resp.get("error") {
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                format!("CDP context probe failed: {err}"),
            ));
        }
        if let Some(exc) = probe_resp.pointer("/result/exceptionDetails") {
            return Err(WpError::new(
                ErrorCode::ActionUnsupported,
                format!("CDP context probe script exception: {exc}"),
            ));
        }
        let val = probe_resp
            .pointer("/result/result/value")
            .cloned()
            .unwrap_or(Value::Null);
        let found = val.get("found").and_then(|v| v.as_bool()).unwrap_or(false);
        if !found {
            return Err(WpError::new(
                ErrorCode::RefNotFound,
                format!("CDP selector '{selector}' matched no element"),
            ));
        }
        let href = val
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(frame_url.as_str());
        if href.trim().is_empty() {
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP document URL unavailable during context probe; refusing unverified mutation",
            ));
        }
        if !frame_url.trim().is_empty() {
            let frame_origin = PolicyEngine::normalize_cdp_origin(&frame_url);
            let href_origin = PolicyEngine::normalize_cdp_origin(href);
            if !frame_origin.is_empty() && !href_origin.is_empty() && frame_origin != href_origin {
                return Err(WpError::new(
                    ErrorCode::ConsentRequired,
                    "CDP frame origin and location.href origin diverged during probe; refusing unverified mutation",
                ));
            }
        }
        let dom_fingerprint = val
            .get("fp")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if dom_fingerprint.is_empty() {
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP target DOM fingerprint unavailable during probe; refusing unverified mutation",
            ));
        }
        let norm_url = PolicyEngine::normalize_cdp_url(href);
        let origin = PolicyEngine::normalize_cdp_origin(&norm_url);
        if origin.is_empty() {
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP document origin unavailable during probe; refusing unverified mutation",
            ));
        }
        Ok((norm_url, origin, loader_id, dom_fingerprint))
    })
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP Page.getFrameTree/context probe timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

async fn cdp_evaluate_value_in_frame(
    ws_url: &str,
    norm_frame: &str,
    expression: &str,
) -> Result<Value, WpError> {
    cdp_evaluate_value_in_frame_guarded(ws_url, norm_frame, expression, None).await
}

#[cfg(test)]
async fn cdp_evaluate_value_guarded(
    ws_url: &str,
    expression: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<Value, WpError> {
    cdp_evaluate_value_in_frame_guarded(ws_url, "top", expression, guard).await
}

async fn cdp_evaluate_value_in_frame_guarded(
    ws_url: &str,
    norm_frame: &str,
    expression: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<Value, WpError> {
    tokio::time::timeout(
        Duration::from_millis(CDP_CALL_TIMEOUT_MS),
        cdp_evaluate_inner_guarded(ws_url, norm_frame, expression, guard),
    )
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP Runtime.evaluate timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

type CdpWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn cdp_connect_and_guard_frame(
    ws_url: &str,
    norm_frame: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<(CdpWs, u64, Option<i64>), WpError> {
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .map_err(|e| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                format!("CDP WebSocket connect failed ({ws_url}): {e}"),
            )
        })?;

    let mut next_id = 1u64;
    if guard.is_some() || norm_frame != "top" {
        let frame_resp = cdp_send_and_recv(
            &mut ws,
            next_id,
            json!({ "id": next_id, "method": "Page.getFrameTree", "params": {} }),
        )
        .await?;
        next_id += 1;
        if frame_resp.get("error").is_some() {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP Page.getFrameTree unavailable during pre-execution guard; refusing unverified mutation",
            ));
        }
        let Some(tree) = frame_resp.pointer("/result/frameTree") else {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP Page.getFrameTree omitted frameTree; refusing unverified execution",
            ));
        };
        let Some(frame) = find_frame_node(tree, norm_frame) else {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::RefNotFound,
                format!("CDP frame '{norm_frame}' not found in Page.getFrameTree"),
            ));
        };
        if let Some(g) = guard {
            if let Err(e) = verify_guard_frame_id(norm_frame, g) {
                let _ = ws.close(None).await;
                return Err(e);
            }
            let live_url = frame.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let live_loader = frame
                .get("loaderId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if live_url.trim().is_empty() || !PolicyEngine::is_valid_cdp_loader_id(live_loader) {
                let _ = ws.close(None).await;
                return Err(WpError::new(
                    ErrorCode::ConsentRequired,
                    "CDP Page.getFrameTree omitted URL or valid frame loaderId during pre-execution guard; refusing unverified mutation",
                ));
            }
            if let Err(e) = verify_cdp_frame_guard(live_url, live_loader, g) {
                let _ = ws.close(None).await;
                return Err(e);
            }
        }
    }

    let ctx_id = match cdp_resolve_frame_context_id(&mut ws, next_id, norm_frame).await {
        Ok(id) => id,
        Err(e) => {
            let _ = ws.close(None).await;
            return Err(e);
        }
    };
    if ctx_id.is_some() {
        next_id += 1;
    }
    Ok((ws, next_id, ctx_id))
}

async fn cdp_eval_in_context(
    ws: &mut CdpWs,
    id: u64,
    ctx_id: Option<i64>,
    expression: &str,
) -> Result<Value, WpError> {
    let mut eval_params = json!({
        "expression": expression,
        "returnByValue": true,
        "awaitPromise": false,
    });
    if let Some(cid) = ctx_id {
        if let Some(obj) = eval_params.as_object_mut() {
            obj.insert("contextId".to_string(), json!(cid));
        }
    }
    let v = cdp_send_and_recv(
        ws,
        id,
        json!({
            "id": id,
            "method": "Runtime.evaluate",
            "params": eval_params
        }),
    )
    .await?;
    if let Some(err) = v.get("error") {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("CDP protocol error: {err}"),
        ));
    }
    if let Some(exc) = v.pointer("/result/exceptionDetails") {
        return Err(WpError::new(
            ErrorCode::ActionUnsupported,
            format!("CDP page script exception: {exc}"),
        ));
    }
    let out = v
        .pointer("/result/result/value")
        .cloned()
        .unwrap_or(Value::Null);
    if out.get("page_changed") == Some(&Value::Bool(true)) {
        let reason = out
            .get("reason")
            .and_then(|r| r.as_str())
            .unwrap_or("url_or_dom_changed");
        return Err(WpError::new(
            ErrorCode::ConsentRequired,
            "CDP page URL or target DOM changed before execution; re-observe target and request fresh consent",
        )
        .with_details(format!("cdp_page_changed=true reason={reason}")));
    }
    Ok(out)
}

async fn cdp_dispatch_checked(
    ws: &mut CdpWs,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, WpError> {
    let resp = cdp_send_and_recv(
        ws,
        id,
        json!({ "id": id, "method": method, "params": params }),
    )
    .await?;
    if let Some(err) = resp.get("error") {
        return Err(WpError::new(
            ErrorCode::ActionUnsupported,
            format!("CDP {method} failed: {err}"),
        ));
    }
    Ok(resp)
}

async fn cdp_trusted_click_in_frame(
    ws_url: &str,
    norm_frame: &str,
    selector: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<Value, WpError> {
    tokio::time::timeout(Duration::from_millis(CDP_CALL_TIMEOUT_MS), async {
        let (mut ws, mut next_id, ctx_id) =
            cdp_connect_and_guard_frame(ws_url, norm_frame, guard).await?;
        let prep_js = build_prepare_trusted_click_js(selector, guard);
        let prep = match cdp_eval_in_context(&mut ws, next_id, ctx_id, &prep_js).await {
            Ok(v) => v,
            Err(e) => {
                let _ = ws.close(None).await;
                return Err(e);
            }
        };
        next_id += 1;
        if prep.get("coord_error").is_some() {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ActionUnsupported,
                "trusted_input click inside iframe could not resolve top-level viewport offset; use input_mode=synthetic_dom or target the frame directly",
            ));
        }
        if prep.get("found").and_then(|v| v.as_bool()) != Some(true)
            || prep.get("disabled").and_then(|v| v.as_bool()) == Some(true)
        {
            let _ = ws.close(None).await;
            return Ok(prep);
        }
        if prep.get("zero_bounds").and_then(|v| v.as_bool()) == Some(true) {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ZeroBounds,
                format!("CDP element '{selector}' has zero/hidden bounds"),
            ));
        }
        let (Some(x), Some(y)) = (
            prep.get("x").and_then(|v| v.as_f64()),
            prep.get("y").and_then(|v| v.as_f64()),
        ) else {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ZeroBounds,
                format!("CDP element '{selector}' returned missing viewport coordinates"),
            ));
        };
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ZeroBounds,
                format!("CDP element '{selector}' is outside the viewport ({x}, {y})"),
            ));
        }

        let steps = [
            json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none" }),
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        ];
        for step in steps {
            if let Err(e) =
                cdp_dispatch_checked(&mut ws, next_id, "Input.dispatchMouseEvent", step).await
            {
                let _ = ws.close(None).await;
                return Err(e);
            }
            next_id += 1;
        }
        let _ = ws.close(None).await;
        let mut out = prep;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("clicked".to_string(), Value::Bool(true));
        }
        Ok(out)
    })
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP trusted click timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

async fn cdp_trusted_set_value_in_frame(
    ws_url: &str,
    norm_frame: &str,
    selector: &str,
    value: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<Value, WpError> {
    tokio::time::timeout(Duration::from_millis(CDP_CALL_TIMEOUT_MS), async {
        let (mut ws, mut next_id, ctx_id) =
            cdp_connect_and_guard_frame(ws_url, norm_frame, guard).await?;
        let prep_js = build_prepare_trusted_set_value_js(selector, guard);
        let prep = match cdp_eval_in_context(&mut ws, next_id, ctx_id, &prep_js).await {
            Ok(v) => v,
            Err(e) => {
                let _ = ws.close(None).await;
                return Err(e);
            }
        };
        next_id += 1;
        if prep.get("found").and_then(|v| v.as_bool()) != Some(true)
            || prep.get("disabled").and_then(|v| v.as_bool()) == Some(true)
        {
            let _ = ws.close(None).await;
            return Ok(prep);
        }
        if prep.get("focused").and_then(|v| v.as_bool()) != Some(true) {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ActionUnsupported,
                format!("CDP element '{selector}' did not accept focus for trusted_input"),
            ));
        }
        if prep.get("has_value").and_then(|v| v.as_bool()) == Some(true) {
            for ev_type in ["rawKeyDown", "keyUp"] {
                let params = json!({
                    "type": ev_type,
                    "key": "Backspace",
                    "code": "Backspace",
                    "windowsVirtualKeyCode": 8,
                    "nativeVirtualKeyCode": 8,
                });
                if let Err(e) =
                    cdp_dispatch_checked(&mut ws, next_id, "Input.dispatchKeyEvent", params).await
                {
                    let _ = ws.close(None).await;
                    return Err(e);
                }
                next_id += 1;
            }
        }
        if !value.is_empty() {
            if let Err(e) = cdp_dispatch_checked(
                &mut ws,
                next_id,
                "Input.insertText",
                json!({ "text": value }),
            )
            .await
            {
                let _ = ws.close(None).await;
                return Err(e);
            }
            next_id += 1;
        }
        let rb_js = build_readback_value_js(selector);
        let rb_val = cdp_eval_in_context(&mut ws, next_id, ctx_id, &rb_js)
            .await
            .unwrap_or(Value::Null);
        let _ = ws.close(None).await;
        let mut out = prep;
        if let Some(obj) = out.as_object_mut() {
            if let Some(rb) = rb_val.get("readback").cloned() {
                obj.insert("readback".to_string(), rb);
            }
        }
        Ok(out)
    })
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP trusted set_value timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

async fn cdp_evaluate_inner_guarded(
    ws_url: &str,
    norm_frame: &str,
    expression: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<Value, WpError> {
    let (mut ws, next_id, ctx_id) = cdp_connect_and_guard_frame(ws_url, norm_frame, guard).await?;
    let res = cdp_eval_in_context(&mut ws, next_id, ctx_id, expression).await;
    let _ = ws.close(None).await;
    res
}

fn build_observe_dom_js() -> String {
    r#"(() => {
  const nodes = Array.from(document.querySelectorAll('button,a,input,select,textarea,[role="button"],[role="textbox"],[role="link"],[role="checkbox"]'));
  const out = [];
  for (let i = 0; i < nodes.length && out.length < 40; i++) {
    const el = nodes[i];
    const r = el.getBoundingClientRect();
    if (r.width <= 0 && r.height <= 0) continue;
    const isPwd = (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password');
    let sel = el.id ? ('#' + CSS.escape(el.id)) : (el.tagName.toLowerCase() + (el.getAttribute('name') ? ('[name="' + el.getAttribute('name').replace(/"/g, '\\"') + '"]') : (':nth-of-type(' + (Array.from(el.parentElement ? el.parentElement.children : []).filter(c => c.tagName === el.tagName).indexOf(el) + 1) + ')')));
    out.push({
      tag: el.tagName.toLowerCase(),
      role: el.getAttribute('role') || el.tagName.toLowerCase(),
      id: el.id || '',
      name: el.getAttribute('aria-label') || el.getAttribute('name') || '',
      text: isPwd ? '[REDACTED:PASSWORD]' : (el.innerText || el.value || '').trim().slice(0, 80),
      value: isPwd ? '[REDACTED:PASSWORD]' : (typeof el.value === 'string' ? el.value.slice(0, 80) : ''),
      disabled: !!el.disabled || el.getAttribute('aria-disabled') === 'true',
      selector: sel,
      rect: { left: Math.round(r.left), top: Math.round(r.top), right: Math.round(r.right), bottom: Math.round(r.bottom) }
    });
  }
  return { title: document.title || '', url: location.href || '', elements: out };
})()"#
        .to_string()
}

const CDP_CONTEXT_HELPER_JS: &str = r#"function __wpNormUrl(raw) {
  const s = String(raw || '').trim();
  const m = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\/([^/?#]*)(.*)$/.exec(s);
  if (!m) return s;
  const scheme = m[1].toLowerCase();
  if (scheme === 'file') return 'file://' + m[3];
  const auth = m[2].toLowerCase().trim();
  let rest = m[3] || '';
  if (rest === '' || rest[0] === '?' || rest[0] === '#') rest = '/' + rest;
  return scheme + '://' + auth + rest;
}
function __wpHashStr(raw) {
  const s = String(raw || '');
  let h1 = 0x811c9dc5;
  let h2 = 0x01000193;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    h1 ^= c;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= (c + (i & 0xff));
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  return s.length + ':' + (h1 >>> 0).toString(16).padStart(8, '0') + (h2 >>> 0).toString(16).padStart(8, '0');
}
function __wpTargetMeta(el, includeText) {
  const tag = (el.tagName || '').toLowerCase();
  const get = (k) => (el.getAttribute ? (el.getAttribute(k) || '') : '');
  const role = get('role');
  const id = el.id || '';
  const ariaLabel = get('aria-label');
  const name = get('name');
  const typeAttr = get('type');
  const placeholder = get('placeholder');
  const href = get('href');
  const formAction = get('formaction') || (el.form && el.form.getAttribute ? (el.form.getAttribute('action') || '') : '');
  const isPwd = (tag === 'input' && typeAttr.toLowerCase() === 'password');
  const isEditable = (tag === 'input' || tag === 'textarea' || tag === 'select' || !!el.isContentEditable);
  const skipValue = isPwd || (isEditable && !includeText);
  const text = (!includeText || isPwd || isEditable) ? '' : String(el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 120);
  const attrs = [];
  const attrCount = el.attributes ? el.attributes.length : 0;
  if (el.attributes) {
    const names = [];
    for (let i = 0; i < el.attributes.length; i++) {
      const a = el.attributes[i];
      if (!a || !a.name) continue;
      const k = String(a.name).toLowerCase();
      if (skipValue && k === 'value') continue;
      names.push(k);
    }
    names.sort();
    for (let i = 0; i < names.length && i < 64; i++) {
      const k = names[i];
      attrs.push([k, __wpHashStr(el.getAttribute(k) || '')]);
    }
  }
  const handlerKeys = ['onclick', 'ondblclick', 'onmousedown', 'onmouseup', 'onpointerdown', 'onpointerup', 'onkeydown', 'onkeyup', 'oninput', 'onchange', 'onsubmit', 'onfocus'];
  const handlers = [];
  for (let i = 0; i < handlerKeys.length; i++) {
    const hk = handlerKeys[i];
    if (typeof el[hk] === 'function') {
      handlers.push([hk, __wpHashStr(Function.prototype.toString.call(el[hk]))]);
    }
  }
  const ancestors = [];
  let p = el.parentElement;
  for (let d = 0; p && d < 6; d++, p = p.parentElement) {
    const pAttrs = [];
    if (p.attributes) {
      const pNames = [];
      for (let i = 0; i < p.attributes.length; i++) {
        const a = p.attributes[i];
        if (!a || !a.name) continue;
        const k = String(a.name).toLowerCase();
        if (k === 'id' || k === 'name' || k === 'role' || k === 'href' || k === 'action' || k === 'formaction' || k === 'target' || k === 'method' || k.startsWith('on')) {
          pNames.push(k);
        }
      }
      pNames.sort();
      for (let i = 0; i < pNames.length && i < 16; i++) {
        const k = pNames[i];
        pAttrs.push([k, __wpHashStr(p.getAttribute(k) || '')]);
      }
    }
    const pOnSubmit = (typeof p.onsubmit === 'function') ? __wpHashStr(Function.prototype.toString.call(p.onsubmit)) : '';
    const pOnClick = (typeof p.onclick === 'function') ? __wpHashStr(Function.prototype.toString.call(p.onclick)) : '';
    ancestors.push({ tag: (p.tagName || '').toLowerCase(), attrs: pAttrs, oc: pOnClick, os: pOnSubmit });
  }
  let subHash = '';
  if (includeText && !isPwd && !isEditable) {
    const hasPwdChild = !!(el.querySelector && el.querySelector('input[type="password"]'));
    subHash = hasPwdChild ? 'pwd_child' : __wpHashStr(el.innerHTML || '');
  }
  return JSON.stringify({
    v: 2,
    tag,
    role,
    id,
    ariaLabel,
    name,
    type: typeAttr,
    placeholder,
    href,
    formAction,
    text,
    disabled: !!el.disabled,
    readOnly: !!el.readOnly,
    hidden: !!el.hidden,
    attrCount,
    attrs,
    handlers,
    ancestors,
    subHash,
  });
}"#;

fn build_probe_context_js(selector: &str, include_text: bool) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let inc = if include_text { "true" } else { "false" };
    format!(
        r#"(() => {{
{CDP_CONTEXT_HELPER_JS}
  const el = document.querySelector({sel_json});
  if (!el) return {{ url: location.href || '', found: false, fp: '' }};
  return {{ url: location.href || '', found: true, fp: __wpTargetMeta(el, {inc}) }};
}})()"#
    )
}

fn build_prepare_trusted_click_js(selector: &str, guard: Option<&CdpPageGuard>) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let guard_block = match guard {
        Some(g) if !g.url.trim().is_empty() || !g.dom_fingerprint.trim().is_empty() => {
            let exp_url = serde_json::to_string(&PolicyEngine::normalize_cdp_url(&g.url))
                .unwrap_or_else(|_| "\"\"".to_string());
            let exp_fp = serde_json::to_string(g.dom_fingerprint.trim())
                .unwrap_or_else(|_| "\"\"".to_string());
            format!(
                r#"{CDP_CONTEXT_HELPER_JS}
  const __wpExpUrl = {exp_url};
  if (__wpExpUrl && __wpNormUrl(location.href || '') !== __wpExpUrl) return {{ page_changed: true, reason: 'url_changed' }};
  const el = document.querySelector({sel_json});
  if (!el) return {{ page_changed: true, reason: 'target_missing' }};
  const __wpExpFp = {exp_fp};
  if (__wpExpFp && __wpTargetMeta(el, true) !== __wpExpFp) return {{ page_changed: true, reason: 'dom_changed' }};"#
            )
        }
        _ => format!(
            r#"const el = document.querySelector({sel_json});
  if (!el) return {{ found: false }};"#
        ),
    };
    format!(
        r#"(() => {{
  {guard_block}
  const disabled = !!el.disabled || el.getAttribute('aria-disabled') === 'true';
  if (disabled) return {{ found: true, disabled: true, tag: el.tagName.toLowerCase() }};
  el.scrollIntoView({{ block: 'center', inline: 'center' }});
  const r = el.getBoundingClientRect();
  if (r.width <= 0 || r.height <= 0) return {{ found: true, disabled: false, zero_bounds: true, tag: el.tagName.toLowerCase() }};
  let cx = r.left + r.width / 2;
  let cy = r.top + r.height / 2;
  let w = window;
  while (w !== w.parent) {{
    let fe = null;
    try {{ fe = w.frameElement; }} catch (_) {{ return {{ coord_error: 'frame_offset_unavailable' }}; }}
    if (!fe) return {{ coord_error: 'frame_offset_unavailable' }};
    const fr = fe.getBoundingClientRect();
    cx += fr.left + (fe.clientLeft || 0);
    cy += fr.top + (fe.clientTop || 0);
    w = w.parent;
  }}
  return {{ found: true, disabled: false, x: Math.round(cx * 100) / 100, y: Math.round(cy * 100) / 100, tag: el.tagName.toLowerCase(), text: (el.innerText || '').trim().slice(0, 80) }};
}})()"#
    )
}

fn build_prepare_trusted_set_value_js(selector: &str, guard: Option<&CdpPageGuard>) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let guard_block = match guard {
        Some(g) if !g.url.trim().is_empty() || !g.dom_fingerprint.trim().is_empty() => {
            let exp_url = serde_json::to_string(&PolicyEngine::normalize_cdp_url(&g.url))
                .unwrap_or_else(|_| "\"\"".to_string());
            let exp_fp = serde_json::to_string(g.dom_fingerprint.trim())
                .unwrap_or_else(|_| "\"\"".to_string());
            format!(
                r#"{CDP_CONTEXT_HELPER_JS}
  const __wpExpUrl = {exp_url};
  if (__wpExpUrl && __wpNormUrl(location.href || '') !== __wpExpUrl) return {{ page_changed: true, reason: 'url_changed' }};
  const el = document.querySelector({sel_json});
  if (!el) return {{ page_changed: true, reason: 'target_missing' }};
  const __wpExpFp = {exp_fp};
  if (__wpExpFp && __wpTargetMeta(el, false) !== __wpExpFp) return {{ page_changed: true, reason: 'dom_changed' }};"#
            )
        }
        _ => format!(
            r#"const el = document.querySelector({sel_json});
  if (!el) return {{ found: false }};"#
        ),
    };
    format!(
        r#"(() => {{
  {guard_block}
  const disabled = !!el.disabled || !!el.readOnly || el.getAttribute('aria-disabled') === 'true';
  if (disabled) return {{ found: true, disabled: true, tag: el.tagName.toLowerCase() }};
  el.scrollIntoView({{ block: 'center', inline: 'center' }});
  el.focus();
  const focused = (document.activeElement === el);
  let hasValue = false;
  if (focused) {{
    if (el.isContentEditable) {{
      hasValue = String(el.textContent || '').length > 0;
      const sel = window.getSelection();
      if (sel) {{
        const range = document.createRange();
        range.selectNodeContents(el);
        sel.removeAllRanges();
        sel.addRange(range);
      }}
    }} else {{
      hasValue = String(el.value || '').length > 0;
      if (typeof el.select === 'function') {{ el.select(); }}
    }}
  }}
  return {{ found: true, disabled: false, focused, has_value: hasValue, tag: el.tagName.toLowerCase() }};
}})()"#
    )
}

fn build_readback_value_js(selector: &str) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) return {{ found: false, readback: '' }};
  const isPwd = (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password');
  const raw = el.isContentEditable ? String(el.textContent || '') : String(el.value || '');
  return {{ found: true, readback: isPwd ? '[REDACTED:PASSWORD]' : raw }};
}})()"#
    )
}

fn build_click_js(selector: &str, guard: Option<&CdpPageGuard>) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let guard_block = match guard {
        Some(g) if !g.url.trim().is_empty() || !g.dom_fingerprint.trim().is_empty() => {
            let exp_url = serde_json::to_string(&PolicyEngine::normalize_cdp_url(&g.url))
                .unwrap_or_else(|_| "\"\"".to_string());
            let exp_fp = serde_json::to_string(g.dom_fingerprint.trim())
                .unwrap_or_else(|_| "\"\"".to_string());
            format!(
                r#"{CDP_CONTEXT_HELPER_JS}
  const __wpExpUrl = {exp_url};
  if (__wpExpUrl && __wpNormUrl(location.href || '') !== __wpExpUrl) return {{ page_changed: true, reason: 'url_changed' }};
  const el = document.querySelector({sel_json});
  if (!el) return {{ page_changed: true, reason: 'target_missing' }};
  const __wpExpFp = {exp_fp};
  if (__wpExpFp && __wpTargetMeta(el, true) !== __wpExpFp) return {{ page_changed: true, reason: 'dom_changed' }};"#
            )
        }
        _ => format!(
            r#"const el = document.querySelector({sel_json});
  if (!el) return {{ found: false }};"#
        ),
    };
    format!(
        r#"(() => {{
  {guard_block}
  const disabled = !!el.disabled || el.getAttribute('aria-disabled') === 'true';
  if (disabled) return {{ found: true, disabled: true, tag: el.tagName.toLowerCase() }};
  el.scrollIntoView({{ block: 'center', inline: 'center' }});
  el.click();
  return {{ found: true, disabled: false, clicked: true, tag: el.tagName.toLowerCase(), text: (el.innerText || '').trim().slice(0, 80) }};
}})()"#
    )
}

fn build_set_value_js(selector: &str, value: &str, guard: Option<&CdpPageGuard>) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let val_json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string());
    let guard_block = match guard {
        Some(g) if !g.url.trim().is_empty() || !g.dom_fingerprint.trim().is_empty() => {
            let exp_url = serde_json::to_string(&PolicyEngine::normalize_cdp_url(&g.url))
                .unwrap_or_else(|_| "\"\"".to_string());
            let exp_fp = serde_json::to_string(g.dom_fingerprint.trim())
                .unwrap_or_else(|_| "\"\"".to_string());
            format!(
                r#"{CDP_CONTEXT_HELPER_JS}
  const __wpExpUrl = {exp_url};
  if (__wpExpUrl && __wpNormUrl(location.href || '') !== __wpExpUrl) return {{ page_changed: true, reason: 'url_changed' }};
  const el = document.querySelector({sel_json});
  if (!el) return {{ page_changed: true, reason: 'target_missing' }};
  const __wpExpFp = {exp_fp};
  if (__wpExpFp && __wpTargetMeta(el, false) !== __wpExpFp) return {{ page_changed: true, reason: 'dom_changed' }};"#
            )
        }
        _ => format!(
            r#"const el = document.querySelector({sel_json});
  if (!el) return {{ found: false }};"#
        ),
    };
    format!(
        r#"(() => {{
  {guard_block}
  const disabled = !!el.disabled || !!el.readOnly || el.getAttribute('aria-disabled') === 'true';
  if (disabled) return {{ found: true, disabled: true, tag: el.tagName.toLowerCase() }};
  el.focus();
  const proto = el.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
  const desc = Object.getOwnPropertyDescriptor(proto, 'value');
  if (desc && desc.set) {{ desc.set.call(el, {val_json}); }} else {{ el.value = {val_json}; }}
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  const isPwd = (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password');
  return {{ found: true, disabled: false, tag: el.tagName.toLowerCase(), readback: isPwd ? '[REDACTED:PASSWORD]' : String(el.value || '') }};
}})()"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdp_http_chunked_and_plain_body_decoding() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]";
        assert_eq!(decode_http_body(plain).unwrap(), b"[]");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n0\r\n\r\n";
        assert_eq!(decode_http_body(chunked).unwrap(), b"[]");

        assert!(is_loopback_ws_url("ws://127.0.0.1:9222/devtools/page/1"));
        assert!(!is_loopback_ws_url("ws://example.com:9222/devtools/page/1"));
    }

    #[test]
    fn cdp_keep_alive_content_length_returns_without_eof() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = r#"[{"id":"T1","type":"page","title":"Demo","url":"http://127.0.0.1/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/T1"}]"#;
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes());
            let _ = sock.flush();
            std::thread::sleep(Duration::from_millis(2600));
        });

        let start = Instant::now();
        let targets = fetch_cdp_targets(port).expect("keep-alive Content-Length should succeed");
        let elapsed = start.elapsed();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "T1");
        assert!(
            elapsed < Duration::from_millis(1200),
            "expected fast return without waiting for EOF, got {elapsed:?}"
        );
        let _ = server.join();
    }

    #[test]
    fn cdp_keep_alive_chunked_returns_without_eof() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = r#"[{"id":"C1","type":"page","title":"Chunked","url":"http://127.0.0.1/","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/page/C1"}]"#;
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes());
            let _ = sock.flush();
            std::thread::sleep(Duration::from_millis(2600));
        });

        let start = Instant::now();
        let targets = fetch_cdp_targets(port).expect("keep-alive chunked should succeed");
        let elapsed = start.elapsed();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "C1");
        assert!(
            elapsed < Duration::from_millis(1200),
            "expected fast return for chunked keep-alive, got {elapsed:?}"
        );
        let _ = server.join();
    }

    #[test]
    fn cdp_http_reader_reports_diagnostics_on_truncated_body() {
        let mut cursor = std::io::Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc");
        let err = read_http_response(&mut cursor, "127.0.0.1:9222/json/list").unwrap_err();
        assert_eq!(err.code, ErrorCode::CdpUnavailable);
        assert!(err.message.contains("headers_complete=true"));
        assert!(err.message.contains("content_length=Some(10)"));
        assert!(err.message.contains("body_bytes=3"));
    }

    #[test]
    fn cdp_frame_guard_blocks_cross_origin_navigation_and_missing_loader() {
        let guard = CdpPageGuard {
            origin: "http://127.0.0.1:56658".into(),
            loader_id: "loader-A".into(),
            url: "http://127.0.0.1:56658/a?marker=1".into(),
            dom_fingerprint: r#"{"tag":"button","text":"Save"}"#.into(),
            frame_id: String::new(),
        };
        assert!(
            verify_cdp_frame_guard("http://127.0.0.1:56658/a?marker=1", "loader-A", &guard).is_ok()
        );

        let cross_origin =
            verify_cdp_frame_guard("http://127.0.0.1:56659/b?marker=1", "loader-A", &guard)
                .unwrap_err();
        assert_eq!(cross_origin.code, ErrorCode::ConsentRequired);
        assert!(cross_origin
            .details
            .as_deref()
            .unwrap_or("")
            .contains("cdp_page_changed=true"));

        let nav_changed =
            verify_cdp_frame_guard("http://127.0.0.1:56658/a?marker=2", "loader-B", &guard)
                .unwrap_err();
        assert_eq!(nav_changed.code, ErrorCode::ConsentRequired);

        // Missing or sentinel "none" loaderId must fail closed (both live and guard sides).
        for bad_loader in ["", "   ", "none", "NONE"] {
            assert_eq!(
                verify_cdp_frame_guard("http://127.0.0.1:56658/a", bad_loader, &guard)
                    .unwrap_err()
                    .code,
                ErrorCode::ConsentRequired
            );
            let bad_guard = CdpPageGuard {
                loader_id: bad_loader.into(),
                ..guard.clone()
            };
            assert_eq!(
                verify_cdp_frame_guard("http://127.0.0.1:56658/a", "loader-A", &bad_guard)
                    .unwrap_err()
                    .code,
                ErrorCode::ConsentRequired
            );
        }

        // Empty origin fails closed too.
        assert_eq!(
            verify_cdp_frame_guard("", "loader-A", &guard)
                .unwrap_err()
                .code,
            ErrorCode::ConsentRequired
        );
    }

    #[test]
    fn cdp_ws_guard_fails_closed_on_missing_loader_and_same_doc_drift() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        async fn spawn_mock_ws(
            frame_reply: Value,
            eval_reply: Value,
        ) -> (String, tokio::task::JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/T1");
            let handle = tokio::spawn(async move {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let Ok(mut ws) = accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let msg: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                    let id = msg.get("id").and_then(|v| v.as_u64()).unwrap_or(1);
                    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let mut reply = if method == "Page.getFrameTree" {
                        frame_reply.clone()
                    } else {
                        eval_reply.clone()
                    };
                    if let Some(obj) = reply.as_object_mut() {
                        obj.insert("id".into(), json!(id));
                    }
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
            (ws_url, handle)
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let guard = CdpPageGuard {
            origin: "http://127.0.0.1:56658".into(),
            loader_id: "loader-1".into(),
            url: "http://127.0.0.1:56658/app#tab1".into(),
            dom_fingerprint: r#"{"tag":"button","text":"Save"}"#.into(),
            frame_id: String::new(),
        };

        // 1. Probe fails closed when Page.getFrameTree returns error.
        rt.block_on(async {
            let (ws_url, h) = spawn_mock_ws(
                json!({ "error": { "code": -32000, "message": "boom" } }),
                json!({}),
            )
            .await;
            let err = cdp_probe_page_context(&ws_url, "http://127.0.0.1:56658/app", "#btn", true)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConsentRequired);
            h.abort();
        });

        // 2. Probe fails closed when Page.getFrameTree omits loaderId.
        rt.block_on(async {
            let (ws_url, h) = spawn_mock_ws(
                json!({ "result": { "frameTree": { "frame": { "url": "http://127.0.0.1:56658/app" } } } }),
                json!({}),
            )
            .await;
            let err = cdp_probe_page_context(&ws_url, "http://127.0.0.1:56658/app", "#btn", true)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConsentRequired);
            h.abort();
        });

        // 3. Guarded exec fails closed when Page.getFrameTree omits loaderId.
        rt.block_on(async {
            let (ws_url, h) = spawn_mock_ws(
                json!({ "result": { "frameTree": { "frame": { "url": "http://127.0.0.1:56658/app" } } } }),
                json!({ "result": { "result": { "value": { "found": true, "clicked": true } } } }),
            )
            .await;
            let err = cdp_evaluate_value_guarded(
                &ws_url,
                &build_click_js("#btn", Some(&guard)),
                Some(&guard),
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConsentRequired);
            h.abort();
        });

        // 4. Guarded exec fails closed when atomic JS reports page_changed (URL/DOM drift).
        rt.block_on(async {
            let (ws_url, h) = spawn_mock_ws(
                json!({ "result": { "frameTree": { "frame": { "url": "http://127.0.0.1:56658/app", "loaderId": "loader-1" } } } }),
                json!({ "result": { "result": { "value": { "page_changed": true, "reason": "dom_changed" } } } }),
            )
            .await;
            let err = cdp_evaluate_value_guarded(
                &ws_url,
                &build_click_js("#btn", Some(&guard)),
                Some(&guard),
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConsentRequired);
            assert!(err.details.as_deref().unwrap_or("").contains("dom_changed"));
            h.abort();
        });

        // 5. Probe captures full URL (incl. hash) and DOM fingerprint when valid.
        rt.block_on(async {
            let (ws_url, h) = spawn_mock_ws(
                json!({ "result": { "frameTree": { "frame": { "url": "http://127.0.0.1:56658/app", "loaderId": "loader-1" } } } }),
                json!({ "result": { "result": { "value": { "url": "HTTP://127.0.0.1:56658/app#tab2", "found": true, "fp": "{\"tag\":\"button\",\"text\":\"Save\"}" } } } }),
            )
            .await;
            let (url, origin, loader, fp) =
                cdp_probe_page_context(&ws_url, "http://127.0.0.1:56658/app", "#btn", true)
                    .await
                    .unwrap();
            assert_eq!(url, "http://127.0.0.1:56658/app#tab2");
            assert_eq!(origin, "http://127.0.0.1:56658");
            assert_eq!(loader, "loader-1");
            assert_eq!(fp, r#"{"tag":"button","text":"Save"}"#);
            h.abort();
        });
    }

    #[test]
    fn cdp_list_frames_and_child_frame_isolated_world() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        let tree = json!({
            "frame": {
                "id": "TOP",
                "loaderId": "ldr-top",
                "name": "",
                "url": "http://127.0.0.1:9000/main"
            },
            "childFrames": [{
                "frame": {
                    "id": "SUB1",
                    "parentId": "TOP",
                    "loaderId": "ldr-sub",
                    "name": "tok=sk-test1234567890abcdefghijklmnop",
                    "url": "http://127.0.0.1:9000/sub"
                }
            }]
        });
        let mut flat = Vec::new();
        flatten_frame_tree(&tree, None, &mut flat);
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0]["frame_id"], "TOP");
        assert_eq!(flat[0]["is_top"], true);
        assert_eq!(flat[1]["frame_id"], "SUB1");
        assert_eq!(flat[1]["parent_frame_id"], "TOP");
        assert_eq!(flat[1]["is_top"], false);
        assert!(!flat[1]["name"].as_str().unwrap().contains("sk-test"));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let tree_for_ws = tree.clone();
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/T1");
            let saw_context_id = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let saw_clone = std::sync::Arc::clone(&saw_context_id);
            let h = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let msg: Value = serde_json::from_str(&txt).unwrap();
                    let id = msg["id"].as_u64().unwrap();
                    let method = msg["method"].as_str().unwrap_or("");
                    let reply = match method {
                        "Page.getFrameTree" => {
                            json!({ "id": id, "result": { "frameTree": tree_for_ws } })
                        }
                        "Page.createIsolatedWorld" => {
                            if msg.pointer("/params/frameId").and_then(|v| v.as_str())
                                == Some("SUB1")
                            {
                                json!({ "id": id, "result": { "executionContextId": 42 } })
                            } else {
                                json!({ "id": id, "error": { "code": -32000, "message": "OOPIF" } })
                            }
                        }
                        "Runtime.evaluate" => {
                            if msg.pointer("/params/contextId").and_then(|v| v.as_i64()) == Some(42)
                            {
                                saw_clone.store(true, std::sync::atomic::Ordering::Release);
                            }
                            json!({
                                "id": id,
                                "result": {
                                    "result": {
                                        "value": {
                                            "url": "http://127.0.0.1:9000/sub",
                                            "found": true,
                                            "fp": "{\"tag\":\"button\",\"text\":\"Ok\"}"
                                        }
                                    }
                                }
                            })
                        }
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });

            let (url, origin, loader, _fp) =
                cdp_probe_page_context_in_frame(&ws_url, "", "SUB1", "#ok", true)
                    .await
                    .unwrap();
            assert_eq!(url, "http://127.0.0.1:9000/sub");
            assert_eq!(origin, "http://127.0.0.1:9000");
            assert_eq!(loader, "ldr-sub");
            assert!(saw_context_id.load(std::sync::atomic::Ordering::Acquire));

            let guard = CdpPageGuard {
                origin,
                loader_id: loader,
                url,
                dom_fingerprint: r#"{"tag":"button","text":"Ok"}"#.into(),
                frame_id: "top".into(),
            };
            assert_eq!(
                verify_guard_frame_id("SUB1", &guard).unwrap_err().code,
                ErrorCode::ConsentRequired
            );
            h.abort();
        });
    }

    #[test]
    fn cdp_trusted_click_and_set_value_dispatch_browser_input_events() {
        use std::sync::{Arc, Mutex};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // 1. Trusted click sends mouseMoved -> mousePressed -> mouseReleased.
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/T1");
            let mouse_types = Arc::new(Mutex::new(Vec::<String>::new()));
            let mt_clone = Arc::clone(&mouse_types);
            let h = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let msg: Value = serde_json::from_str(&txt).unwrap();
                    let id = msg["id"].as_u64().unwrap();
                    let method = msg["method"].as_str().unwrap_or("");
                    let reply = match method {
                        "Runtime.evaluate" => json!({
                            "id": id,
                            "result": { "result": { "value": { "found": true, "disabled": false, "x": 120.5, "y": 48.0, "tag": "button", "text": "Go" } } }
                        }),
                        "Input.dispatchMouseEvent" => {
                            mt_clone
                                .lock()
                                .unwrap()
                                .push(msg["params"]["type"].as_str().unwrap_or("").into());
                            json!({ "id": id, "result": {} })
                        }
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
            let out = cdp_trusted_click_in_frame(&ws_url, "top", "#go", None)
                .await
                .unwrap();
            assert_eq!(out["clicked"], true);
            assert_eq!(
                *mouse_types.lock().unwrap(),
                vec!["mouseMoved", "mousePressed", "mouseReleased"]
            );
            h.abort();
        });

        // 2. Trusted click fails closed when iframe viewport offset cannot be resolved.
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/T2");
            let h = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let msg: Value = serde_json::from_str(&txt).unwrap();
                    let id = msg["id"].as_u64().unwrap();
                    let reply = json!({
                        "id": id,
                        "result": { "result": { "value": { "coord_error": "frame_offset_unavailable" } } }
                    });
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
            let err = cdp_trusted_click_in_frame(&ws_url, "top", "#btn", None)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ActionUnsupported);
            h.abort();
        });

        // 3. Trusted set_value sends Backspace keyUp/rawKeyDown + Input.insertText and keeps readback.
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let ws_url = format!("ws://127.0.0.1:{port}/devtools/page/T3");
            let methods = Arc::new(Mutex::new(Vec::<String>::new()));
            let m_clone = Arc::clone(&methods);
            let h = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = accept_async(stream).await.unwrap();
                let mut eval_count = 0usize;
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let msg: Value = serde_json::from_str(&txt).unwrap();
                    let id = msg["id"].as_u64().unwrap();
                    let method = msg["method"].as_str().unwrap_or("");
                    m_clone.lock().unwrap().push(method.into());
                    let reply = match method {
                        "Runtime.evaluate" => {
                            eval_count += 1;
                            if eval_count == 1 {
                                json!({
                                    "id": id,
                                    "result": { "result": { "value": { "found": true, "disabled": false, "focused": true, "has_value": true, "tag": "input" } } }
                                })
                            } else {
                                json!({
                                    "id": id,
                                    "result": { "result": { "value": { "found": true, "readback": "[REDACTED:PASSWORD]" } } }
                                })
                            }
                        }
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
            let out = cdp_trusted_set_value_in_frame(&ws_url, "top", "#pwd", "secret", None)
                .await
                .unwrap();
            assert_eq!(out["readback"], "[REDACTED:PASSWORD]");
            assert_eq!(
                *methods.lock().unwrap(),
                vec![
                    "Runtime.evaluate",
                    "Input.dispatchKeyEvent",
                    "Input.dispatchKeyEvent",
                    "Input.insertText",
                    "Runtime.evaluate",
                ]
            );
            h.abort();
        });
    }

    #[test]
    fn cdp_target_meta_covers_attrs_handlers_ancestors_and_subtree_wp049() {
        assert!(CDP_CONTEXT_HELPER_JS.contains("__wpHashStr"));
        assert!(CDP_CONTEXT_HELPER_JS.contains("el.attributes"));
        assert!(CDP_CONTEXT_HELPER_JS.contains("onclick"));
        assert!(CDP_CONTEXT_HELPER_JS.contains("ancestors"));
        assert!(CDP_CONTEXT_HELPER_JS.contains("attrCount"));
        assert!(CDP_CONTEXT_HELPER_JS.contains("skipValue"));
        assert!(CDP_CONTEXT_HELPER_JS.contains("hasPwdChild"));
    }
}
