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
use wp_core::protocol::{CdpOp, ChannelKind, ChannelResponse};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

const DEFAULT_CDP_PORT: u16 = 9222;
const CDP_CONNECT_TIMEOUT_MS: u64 = 1500;
const CDP_CALL_TIMEOUT_MS: u64 = 3500;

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

    pub fn execute(&self, op: CdpOp) -> Result<ChannelResponse, WpError> {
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
                let val = rt.block_on(cdp_evaluate_value(&ws_url, &script))?;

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
                let tag = val.get("tag").and_then(|v| v.as_str()).unwrap_or("element");
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!("cdp clicked <{tag}> `{selector}`"),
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
                let mut val = rt.block_on(cdp_evaluate_value(&ws_url, &script))?;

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
                Ok(ChannelResponse {
                    channel: ChannelKind::Cdp,
                    ok: true,
                    summary: format!("cdp set_value `{selector}`"),
                    data: val,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
        }
    }
}

fn fetch_cdp_targets(port: u16) -> Result<Vec<CdpTargetInfo>, WpError> {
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
    let _ = stream.set_read_timeout(Some(Duration::from_millis(CDP_CONNECT_TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(CDP_CONNECT_TIMEOUT_MS)));

    let req =
        format!("GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!("CDP HTTP write failed on 127.0.0.1:{port}: {e}"),
        )
    })?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!("CDP HTTP read failed on 127.0.0.1:{port}: {e}"),
        )
    })?;

    let body = decode_http_body(&raw)?;
    serde_json::from_slice::<Vec<CdpTargetInfo>>(&body).map_err(|e| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!("invalid CDP /json/list JSON from 127.0.0.1:{port}: {e}"),
        )
    })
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

fn resolve_target_ws_url(port: u16, target_id: &str) -> Result<String, WpError> {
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

    let ws_url = chosen.web_socket_debugger_url.ok_or_else(|| {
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

async fn cdp_evaluate_value(ws_url: &str, expression: &str) -> Result<Value, WpError> {
    tokio::time::timeout(
        Duration::from_millis(CDP_CALL_TIMEOUT_MS),
        cdp_evaluate_inner(ws_url, expression),
    )
    .await
    .map_err(|_| {
        WpError::new(
            ErrorCode::WorkerTimeout,
            format!("CDP Runtime.evaluate timed out after {CDP_CALL_TIMEOUT_MS}ms"),
        )
    })?
}

async fn cdp_evaluate_inner(ws_url: &str, expression: &str) -> Result<Value, WpError> {
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .map_err(|e| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                format!("CDP WebSocket connect failed ({ws_url}): {e}"),
            )
        })?;

    let call = json!({
        "id": 1,
        "method": "Runtime.evaluate",
        "params": {
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": false,
        }
    });
    ws.send(Message::Text(call.to_string().into()))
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
            if v.get("id").and_then(|id| id.as_u64()) != Some(1) {
                continue;
            }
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
            let _ = ws.close(None).await;
            return Ok(v
                .pointer("/result/result/value")
                .cloned()
                .unwrap_or(Value::Null));
        }
    }

    Err(WpError::new(
        ErrorCode::CdpUnavailable,
        "CDP WebSocket closed before returning response",
    ))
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
}
