//! `browser_ext` channel adapter communicating with the attached MV3 WebExtension over a
//! per-user DACL-locked Named Pipe (strictly opt-in via `[channels.browser_ext].enabled = true`).

use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::time::Instant;
use wp_core::error::{ErrorCode, WpError};
use wp_core::pack::truncate_utf8;
use wp_core::protocol::{BrowserExtOp, ChannelKind, ChannelResponse};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

/// Send one JSON request to the local MV3 extension bridge pipe and return the parsed JSON reply.
fn call_ext_pipe(pipe_name: &str, op: &str, params: Value) -> Result<Value, WpError> {
    let mut pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_name)
        .map_err(|e| {
            WpError::new(
                ErrorCode::CdpUnavailable,
                format!(
                    "browser_ext bridge pipe unavailable ({pipe_name}): {e}; ensure the MV3 extension is loaded and you clicked its toolbar icon on the target tab"
                ),
            )
        })?;
    let id = format!(
        "ext_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let mut payload = serde_json::to_string(&json!({ "id": id, "op": op, "params": params }))
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("browser_ext request encode failed: {e}"),
            )
        })?;
    payload.push('\n');
    pipe.write_all(payload.as_bytes()).map_err(|e| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!("browser_ext pipe write failed: {e}"),
        )
    })?;
    let _ = pipe.flush();
    let mut line = String::new();
    let mut reader = BufReader::new(pipe);
    reader.read_line(&mut line).map_err(|e| {
        WpError::new(
            ErrorCode::CdpUnavailable,
            format!("browser_ext pipe read failed: {e}"),
        )
    })?;
    let reply: Value = serde_json::from_str(line.trim()).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("invalid browser_ext JSON reply: {e}"),
        )
    })?;
    if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let msg = reply
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("browser_ext request failed");
        return Err(WpError::new(ErrorCode::InvalidRequest, msg));
    }
    Ok(reply.get("data").cloned().unwrap_or(Value::Null))
}

/// Probe `(origin, url, dom_fingerprint)` for a target element via the MV3 extension bridge.
/// Fails closed if the tab is not attached, selector misses, or metadata is incomplete.
pub fn probe_browser_ext_context(
    pipe_name: &str,
    tab_id: i64,
    frame_id: u32,
    selector: &str,
    include_text: bool,
) -> Result<(String, String, String), WpError> {
    if selector.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "browser_ext mutating op requires a non-empty 'selector'",
        ));
    }
    let val = call_ext_pipe(
        pipe_name,
        "probe_context",
        json!({
            "tab_id": tab_id,
            "frame_id": frame_id,
            "selector": selector,
            "include_text": include_text,
        }),
    )?;
    if val.get("found").and_then(|v| v.as_bool()) != Some(true) {
        return Err(WpError::new(
            ErrorCode::RefNotFound,
            format!("browser_ext selector '{selector}' matched no element on tab={tab_id}"),
        ));
    }
    let origin = val
        .get("origin")
        .and_then(|v| v.as_str())
        .map(wp_core::policy::PolicyEngine::normalize_cdp_origin)
        .unwrap_or_default();
    let url = val
        .get("url")
        .and_then(|v| v.as_str())
        .map(wp_core::policy::PolicyEngine::normalize_cdp_url)
        .unwrap_or_default();
    let fp = val
        .get("fp")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if origin.is_empty() || url.is_empty() || fp.is_empty() {
        return Err(WpError::new(
            ErrorCode::ConsentRequired,
            "browser_ext context probe returned incomplete origin, URL, or DOM fingerprint",
        ));
    }
    Ok((origin, url, fp))
}

pub fn execute_browser_ext(
    op: BrowserExtOp,
    pipe_name: &str,
    expected_url: Option<&str>,
    expected_fp: Option<&str>,
) -> Result<ChannelResponse, WpError> {
    let t0 = Instant::now();
    match op {
        BrowserExtOp::ListApprovedTabs => {
            let data = call_ext_pipe(pipe_name, "list_approved_tabs", json!({}))?;
            let count = data
                .get("tabs")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Ok(ChannelResponse {
                channel: ChannelKind::BrowserExt,
                ok: true,
                summary: format!("listed {count} attached browser_ext tab(s)"),
                data,
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
        BrowserExtOp::ObserveDom {
            tab_id,
            frame_id,
            max_bytes,
        } => {
            let data = call_ext_pipe(
                pipe_name,
                "observe_dom",
                json!({ "tab_id": tab_id, "frame_id": frame_id.unwrap_or(0) }),
            )?;
            let title = scrub_secrets(&strip_invisible_chars(
                data.get("title").and_then(|v| v.as_str()).unwrap_or(""),
            ));
            let url = scrub_secrets(&strip_invisible_chars(
                data.get("url").and_then(|v| v.as_str()).unwrap_or(""),
            ));
            let cap = max_bytes.unwrap_or(4096).clamp(256, 32_768);
            let mut text = format!("browser_ext tab={tab_id} title=\"{title}\" url={url}\n");
            if let Some(items) = data.get("elements").and_then(|v| v.as_array()) {
                for el in items {
                    let tag = el.get("tag").and_then(|v| v.as_str()).unwrap_or("el");
                    let sel = el.get("selector").and_then(|v| v.as_str()).unwrap_or("");
                    let label = scrub_secrets(&strip_invisible_chars(
                        el.get("name")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .or_else(|| el.get("text").and_then(|v| v.as_str()))
                            .unwrap_or(""),
                    ));
                    let line = format!("- <{tag}> \"{label}\" sel=`{sel}`\n");
                    if text.len() + line.len() <= cap {
                        text.push_str(&line);
                    }
                }
            }
            Ok(ChannelResponse {
                channel: ChannelKind::BrowserExt,
                ok: true,
                summary: truncate_utf8(&text, cap).to_string(),
                data,
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
        BrowserExtOp::ClickSelector {
            tab_id,
            frame_id,
            selector,
        } => {
            let val = call_ext_pipe(
                pipe_name,
                "click_selector",
                json!({
                    "tab_id": tab_id,
                    "frame_id": frame_id.unwrap_or(0),
                    "selector": selector,
                    "expected_url": expected_url.unwrap_or(""),
                    "expected_fp": expected_fp.unwrap_or(""),
                }),
            )?;
            if val.get("page_changed") == Some(&Value::Bool(true)) {
                let reason = val
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("url_or_dom_changed");
                return Err(WpError::new(
                    ErrorCode::ConsentRequired,
                    "browser_ext page URL or target DOM changed before execution; request fresh consent",
                )
                .with_details(format!("cdp_page_changed=true reason={reason}")));
            }
            Ok(ChannelResponse {
                channel: ChannelKind::BrowserExt,
                ok: true,
                summary: format!("browser_ext clicked `{selector}` on tab={tab_id}"),
                data: val,
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
        BrowserExtOp::SetValueSelector {
            tab_id,
            frame_id,
            selector,
            value,
        } => {
            let mut val = call_ext_pipe(
                pipe_name,
                "set_value_selector",
                json!({
                    "tab_id": tab_id,
                    "frame_id": frame_id.unwrap_or(0),
                    "selector": selector,
                    "value": value,
                    "expected_url": expected_url.unwrap_or(""),
                    "expected_fp": expected_fp.unwrap_or(""),
                }),
            )?;
            if val.get("page_changed") == Some(&Value::Bool(true)) {
                let reason = val
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("url_or_dom_changed");
                return Err(WpError::new(
                    ErrorCode::ConsentRequired,
                    "browser_ext page URL or target DOM changed before execution; request fresh consent",
                )
                .with_details(format!("cdp_page_changed=true reason={reason}")));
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
                channel: ChannelKind::BrowserExt,
                ok: true,
                summary: format!("browser_ext set_value `{selector}` on tab={tab_id}"),
                data: val,
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
    }
}
