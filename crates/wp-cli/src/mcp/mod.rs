//! MCP stdio JSON-RPC 2.0 server exposing WinPercept's Phase 1 tools:
//! `desktop_list`, `observe`, `query`, `act`, and `session_control`.
//!
//! Strictly writes protocol frames to `stdout` and diagnostics to `stderr`.

use crate::daemon;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use wp_core::error::{ActionStatus, ErrorCode, WpError};
use wp_core::protocol::{
    ActRequest, ActionKind, DaemonRequest, DaemonResponse, QueryFilter, SessionAction, WindowTarget,
};

/// Return the compact MCP `tools/list` definition (5 orthogonal Phase 1 tools).
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "desktop_list",
            "description": "List visible top-level Windows desktop windows with HWND, PID, DPI awareness, and title.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "observe",
            "description": "Observe a window via UIA3 CacheRequest and return a hard-budgeted compact text snapshot with non-recycled ref_ids (0 screenshots).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Exact window HWND (decimal)." },
                    "title_contains": { "type": "string", "description": "Case-insensitive window title or class substring." },
                    "max_bytes": { "type": "integer", "description": "UTF-8 byte ceiling (default 4096)." },
                    "max_nodes": { "type": "integer", "description": "Max emitted nodes (default 40)." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "query",
            "description": "Filter controls inside the active snapshot on demand by role, name, or automation_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "snapshot_id": { "type": "string" },
                    "role": { "type": "string" },
                    "name_contains": { "type": "string" },
                    "automation_id": { "type": "string" },
                    "interactive_only": { "type": "boolean" },
                    "limit": { "type": "integer" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "act",
            "description": "Execute a semantic-first action against a snapshot-bound ref_id with SQLite idempotency and 5-pt occlusion guards.",
            "inputSchema": {
                "type": "object",
                "required": ["ref_id", "action"],
                "properties": {
                    "ref_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["click", "double_click", "focus", "toggle", "set_value"] },
                    "text": { "type": "string", "description": "Required when action='set_value'." },
                    "idempotency_key": { "type": "string", "description": "Optional crash-safe SQLite WAL deduplication key." },
                    "allow_pointer_fallback": { "type": "boolean", "description": "Allow 5-pt verified SendInput fallback if UIA pattern is missing." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "session_control",
            "description": "Inspect or control the persistent local wp-daemon session (status, pause, resume, shutdown).",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["status", "pause", "resume", "shutdown"] }
                },
                "additionalProperties": false
            }
        }
    ])
}

/// Convert an MCP tool call into a `DaemonRequest`.
pub fn parse_tool_call(name: &str, args: &Value) -> Result<DaemonRequest, WpError> {
    match name {
        "desktop_list" => Ok(DaemonRequest::DesktopList),
        "observe" => {
            let target = if let Some(h) = args.get("hwnd").and_then(|v| v.as_u64()) {
                WindowTarget::Hwnd(h)
            } else if let Some(t) = args.get("title_contains").and_then(|v| v.as_str()) {
                WindowTarget::TitleContains(t.to_string())
            } else {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    "observe requires either 'hwnd' or 'title_contains'",
                ));
            };
            Ok(DaemonRequest::Observe {
                target,
                max_bytes: args
                    .get("max_bytes")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize),
                max_nodes: args
                    .get("max_nodes")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize),
            })
        }
        "query" => Ok(DaemonRequest::Query {
            snapshot_id: args
                .get("snapshot_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            filter: QueryFilter {
                role: args
                    .get("role")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                name_contains: args
                    .get("name_contains")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                automation_id: args
                    .get("automation_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                interactive_only: args
                    .get("interactive_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                limit: args
                    .get("limit")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize),
            },
        }),
        "act" => {
            let ref_id = args
                .get("ref_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| WpError::new(ErrorCode::InvalidRequest, "act requires 'ref_id'"))?
                .to_string();
            let action_str = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| WpError::new(ErrorCode::InvalidRequest, "act requires 'action'"))?;
            let action = match action_str {
                "click" => ActionKind::Click,
                "double_click" => ActionKind::DoubleClick,
                "focus" => ActionKind::Focus,
                "toggle" => ActionKind::Toggle,
                "set_value" => {
                    let text = args
                        .get("text")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            WpError::new(
                                ErrorCode::InvalidRequest,
                                "set_value requires 'text'",
                            )
                        })?
                        .to_string();
                    ActionKind::SetValue { text }
                }
                other => {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("unknown action '{other}'"),
                    ))
                }
            };
            Ok(DaemonRequest::Act(ActRequest {
                ref_id,
                action,
                idempotency_key: args
                    .get("idempotency_key")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                allow_pointer_fallback: args
                    .get("allow_pointer_fallback")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            }))
        }
        "session_control" => {
            let act = match args.get("action").and_then(|v| v.as_str()) {
                Some("status") => SessionAction::Status,
                Some("pause") => SessionAction::Pause,
                Some("resume") => SessionAction::Resume,
                Some("shutdown") => SessionAction::Shutdown,
                _ => {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "session_control requires action in [status, pause, resume, shutdown]",
                    ))
                }
            };
            Ok(DaemonRequest::SessionControl { action: act })
        }
        other => Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("unknown MCP tool '{other}'"),
        )),
    }
}

/// Handle a single JSON-RPC 2.0 request using a pluggable executor callback.
pub fn handle_jsonrpc<F>(line: &str, mut exec: F) -> Option<Value>
where
    F: FnMut(DaemonRequest) -> Result<DaemonResponse, WpError>,
{
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Parse error: {e}") }
            }))
        }
    };

    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");

    // JSON-RPC notifications (no `id`) expect no response.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap();

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "winpercept", "version": env!("CARGO_PKG_VERSION") }
            }
        })),
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

            let daemon_req = match parse_tool_call(tool_name, &args) {
                Ok(r) => r,
                Err(e) => return Some(tool_error_response(id, &e)),
            };

            match exec(daemon_req) {
                Ok(DaemonResponse::Error(e)) => Some(tool_error_response(id, &e)),
                Ok(DaemonResponse::Observe(obs)) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": obs.compact_text }],
                        "isError": false
                    }
                })),
                Ok(DaemonResponse::Query(q)) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": q.compact_text }],
                        "isError": false
                    }
                })),
                Ok(DaemonResponse::Act(act)) => {
                    let is_err = act.status == ActionStatus::Refused;
                    let text = serde_json::to_string(&act).unwrap_or_default();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": is_err
                        }
                    }))
                }
                Ok(DaemonResponse::DesktopList(wins)) => {
                    let mut text = String::new();
                    for w in &wins {
                        text.push_str(&format!(
                            "hwnd={} (0x{:X}) pid={} dpi={}({}) cls={} \"{}\"\n",
                            w.hwnd, w.hwnd, w.pid, w.dpi, w.awareness, w.class_name, w.title
                        ));
                    }
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }))
                }
                Ok(DaemonResponse::SessionStatus(st)) => {
                    let text = serde_json::to_string(&st).unwrap_or_default();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }))
                }
                Err(e) => Some(tool_error_response(id, &e)),
            }
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {other}") }
        })),
    }
}

fn tool_error_response(id: Value, err: &WpError) -> Value {
    let text = serde_json::to_string(err).unwrap_or_else(|_| err.to_string());
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{ "type": "text", "text": text }],
            "isError": true
        }
    })
}

/// Run the blocking MCP JSON-RPC 2.0 loop on stdin/stdout, forwarding tool calls to `wp-daemon`.
pub fn run_mcp_stdio(pipe_name: &str) -> Result<(), WpError> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[winpercept-mcp] stdin read error: {e}");
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_jsonrpc(trimmed, |req| daemon::call_or_spawn_daemon(pipe_name, &req)) {
            if let Ok(s) = serde_json::to_string(&resp) {
                let _ = writeln!(stdout, "{s}");
                let _ = stdout.flush();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_and_tools_list_contract() {
        let init = handle_jsonrpc(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "winpercept");

        let list = handle_jsonrpc(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            |_| unreachable!(),
        )
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 5);
        let schema_bytes = serde_json::to_string(&list).unwrap().len();
        assert!(schema_bytes < 3200, "MCP tool schema too bloated: {schema_bytes}B");
    }

    #[test]
    fn mcp_notification_emits_no_response() {
        let out = handle_jsonrpc(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            |_| unreachable!(),
        );
        assert!(out.is_none());
    }

    #[test]
    fn mcp_tool_call_rejects_missing_observe_target() {
        let out = handle_jsonrpc(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"observe","arguments":{}}}"#,
            |_| unreachable!(),
        )
        .unwrap();
        assert_eq!(out["result"]["isError"], true);
        assert!(out["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("INVALID_REQUEST"));
    }
}
