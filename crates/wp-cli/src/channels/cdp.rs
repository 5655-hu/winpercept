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
use wp_core::protocol::{CdpOp, CdpPageGuard, ChannelKind, ChannelResponse};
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
}

/// Probe `(target_id, url, origin, loader_id)` via `Page.getFrameTree` with zero JS side effects.
pub fn probe_cdp_page_context(port: u16, target_id: &str) -> Result<CdpPageContext, WpError> {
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
    let (url, loader_id) = rt.block_on(cdp_get_frame_context(&ws_url, &target.url))?;
    let origin = PolicyEngine::normalize_cdp_origin(&url);
    Ok(CdpPageContext {
        target_id: target.id,
        url,
        origin,
        loader_id,
    })
}

/// Verify a live CDP frame `(url, loader_id)` still matches an approved `CdpPageGuard`.
pub fn verify_cdp_frame_guard(
    live_url: &str,
    live_loader_id: &str,
    guard: &CdpPageGuard,
) -> Result<(), WpError> {
    let live_origin = PolicyEngine::normalize_cdp_origin(live_url);
    let expected_origin = PolicyEngine::normalize_cdp_origin(&guard.origin);
    let origin_ok = live_origin == expected_origin;
    let loader_ok = guard.loader_id.trim().is_empty()
        || guard.loader_id == "none"
        || live_loader_id == guard.loader_id;
    if !origin_ok || !loader_ok {
        return Err(WpError::new(
            ErrorCode::ConsentRequired,
            "CDP page origin or navigation generation changed before execution; re-observe target and request fresh consent",
        )
        .with_details(format!(
            "cdp_page_changed=true expected_origin={expected_origin} live_origin={live_origin} expected_nav={} live_nav={live_loader_id}",
            guard.loader_id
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
            CdpOp::ObserveDom {
                port,
                target_id,
                max_bytes,
            } => {
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let ws_url = resolve_target_ws_url(p, &target_id)?;
                let cap = max_bytes.unwrap_or(4096).clamp(256, 32_768);
                let script = build_observe_dom_js();
                let rt = self.runtime()?;
                let val = rt.block_on(cdp_evaluate_value(&ws_url, &script))?;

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

                let mut text = format!("cdp target={target_id} title=\"{title}\" url={url}\n");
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
                selector,
            } => {
                if selector.trim().is_empty() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "cdp click_selector requires a non-empty 'selector'",
                    ));
                }
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let ws_url = resolve_target_ws_url(p, &target_id)?;
                let script = build_click_js(&selector);
                let rt = self.runtime()?;
                let mut val = rt.block_on(cdp_evaluate_value_guarded(
                    &ws_url,
                    &script,
                    cdp_guard.as_ref(),
                ))?;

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
                    obj.insert("is_trusted".to_string(), Value::Bool(false));
                    if let Some(ref g) = cdp_guard {
                        obj.insert("origin".to_string(), Value::String(g.origin.clone()));
                        obj.insert("loader_id".to_string(), Value::String(g.loader_id.clone()));
                    }
                }
                let tag = val.get("tag").and_then(|v| v.as_str()).unwrap_or("element");
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!(
                        "cdp clicked <{tag}> `{selector}` (synthetic DOM, is_trusted=false)"
                    ),
                    data: val,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            CdpOp::SetValueSelector {
                port,
                target_id,
                selector,
                value,
            } => {
                if selector.trim().is_empty() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "cdp set_value_selector requires a non-empty 'selector'",
                    ));
                }
                let p = port.unwrap_or(DEFAULT_CDP_PORT);
                let ws_url = resolve_target_ws_url(p, &target_id)?;
                let script = build_set_value_js(&selector, &value);
                let rt = self.runtime()?;
                let mut val = rt.block_on(cdp_evaluate_value_guarded(
                    &ws_url,
                    &script,
                    cdp_guard.as_ref(),
                ))?;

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
                    obj.insert("is_trusted".to_string(), Value::Bool(false));
                    if let Some(ref g) = cdp_guard {
                        obj.insert("origin".to_string(), Value::String(g.origin.clone()));
                        obj.insert("loader_id".to_string(), Value::String(g.loader_id.clone()));
                    }
                }
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!(
                        "cdp set_value `{selector}` (synthetic DOM, is_trusted=false)"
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

async fn cdp_get_frame_context(
    ws_url: &str,
    fallback_url: &str,
) -> Result<(String, String), WpError> {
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
        if resp.get("error").is_some() {
            return Ok((fallback_url.to_string(), "none".to_string()));
        }
        let url = resp
            .pointer("/result/frameTree/frame/url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_url)
            .to_string();
        let loader_id = resp
            .pointer("/result/frameTree/frame/loaderId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("none")
            .to_string();
        Ok((url, loader_id))
    })
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP Page.getFrameTree timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

async fn cdp_evaluate_value(ws_url: &str, expression: &str) -> Result<Value, WpError> {
    cdp_evaluate_value_guarded(ws_url, expression, None).await
}

async fn cdp_evaluate_value_guarded(
    ws_url: &str,
    expression: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<Value, WpError> {
    tokio::time::timeout(
        Duration::from_millis(CDP_CALL_TIMEOUT_MS),
        cdp_evaluate_inner_guarded(ws_url, expression, guard),
    )
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP Runtime.evaluate timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

async fn cdp_evaluate_inner_guarded(
    ws_url: &str,
    expression: &str,
    guard: Option<&CdpPageGuard>,
) -> Result<Value, WpError> {
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .map_err(|e| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                format!("CDP WebSocket connect failed ({ws_url}): {e}"),
            )
        })?;

    if let Some(g) = guard {
        let frame_resp = cdp_send_and_recv(
            &mut ws,
            1,
            json!({ "id": 1, "method": "Page.getFrameTree", "params": {} }),
        )
        .await?;
        if frame_resp.get("error").is_some() {
            let _ = ws.close(None).await;
            return Err(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP Page.getFrameTree unavailable during pre-execution guard; refusing unverified mutation",
            ));
        }
        let live_url = frame_resp
            .pointer("/result/frameTree/frame/url")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let live_loader = frame_resp
            .pointer("/result/frameTree/frame/loaderId")
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        if let Err(e) = verify_cdp_frame_guard(live_url, live_loader, g) {
            let _ = ws.close(None).await;
            return Err(e);
        }
    }

    let v = cdp_send_and_recv(
        &mut ws,
        2,
        json!({
            "id": 2,
            "method": "Runtime.evaluate",
            "params": {
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": false,
            }
        }),
    )
    .await?;
    if let Some(err) = v.get("error") {
        let _ = ws.close(None).await;
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("CDP protocol error: {err}"),
        ));
    }
    if let Some(exc) = v.pointer("/result/exceptionDetails") {
        let _ = ws.close(None).await;
        return Err(WpError::new(
            ErrorCode::ActionUnsupported,
            format!("CDP page script exception: {exc}"),
        ));
    }
    let _ = ws.close(None).await;
    Ok(v.pointer("/result/result/value")
        .cloned()
        .unwrap_or(Value::Null))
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

fn build_click_js(selector: &str) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) return {{ found: false }};
  const disabled = !!el.disabled || el.getAttribute('aria-disabled') === 'true';
  if (disabled) return {{ found: true, disabled: true, tag: el.tagName.toLowerCase() }};
  el.scrollIntoView({{ block: 'center', inline: 'center' }});
  el.click();
  return {{ found: true, disabled: false, clicked: true, tag: el.tagName.toLowerCase(), text: (el.innerText || '').trim().slice(0, 80) }};
}})()"#
    )
}

fn build_set_value_js(selector: &str, value: &str) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let val_json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) return {{ found: false }};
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
    fn cdp_frame_guard_blocks_cross_origin_and_navigation_change() {
        let guard = CdpPageGuard {
            origin: "http://127.0.0.1:56658".into(),
            loader_id: "loader-A".into(),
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
    }
}
