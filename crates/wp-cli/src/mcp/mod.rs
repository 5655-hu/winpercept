//! MCP stdio JSON-RPC 2.0 server exposing WinPercept's 8 Phase 3 tools:
//! `desktop_list`, `observe`, `query`, `act`, `batch`, `wait_for`, `inspect_visual`, and `session_control`.
//!
//! Strictly writes protocol frames to `stdout` and diagnostics to `stderr`.

use crate::daemon;
use serde_json::{json, Map, Value};
use std::io::{self, BufRead, Write};
use wp_core::error::{ActionStatus, ErrorCode, WpError};
use wp_core::protocol::{
    ActRequest, ActionKind, BatchRequest, BatchStep, BrowserExtOp, CdpOp, ChannelOpRequest,
    ChannelRequest, DaemonRequest, DaemonResponse, ExcelOp, ExpectCondition, InspectVisualRequest,
    MouseButton, ObserveMode, OfficeOp, Point, QueryFilter, Rect, RelativePoint, SessionAction,
    SysOp, VisualActRequest, WaitCondition, WaitForRequest, WindowActionKind, WindowActionRequest,
    WindowTarget,
};
use wp_core::visual::VisualStage;

/// Return the compact MCP `tools/list` definition (8 orthogonal tools, < 5800B).
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "desktop_list",
            "description": "List visible top-level windows (HWND, PID, process, DPI, fg=1 active, title).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "observe",
            "description": "Observe a window via UIA3 (or sys/excel_com/office_com/cdp/browser_ext channel).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Exact window HWND (decimal)." },
                    "title_contains": { "type": "string", "description": "Window title or class substring." },
                    "foreground": { "type": "boolean", "description": "Target the active foreground window." },
                    "max_bytes": { "type": "integer" },
                    "max_nodes": { "type": "integer" },
                    "mode": { "type": "string", "enum": ["full", "diff"] },
                    "channel": { "type": "string", "enum": ["auto", "uia", "sys", "excel_com", "office_com", "cdp", "browser_ext"] },
                    "channel_op": { "type": "object", "description": "Channel op payload when channel != uia." }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "query",
            "description": "Filter active snapshot controls; use name_contains if role misses Electron/custom inputs.",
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
            "description": "Execute UIA/input/visual/window or sys/excel_com/office_com/cdp/browser_ext action.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ref_id": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "title_contains": { "type": "string" },
                    "foreground": { "type": "boolean" },
                    "capture_id": { "type": "string" },
                    "mark_id": { "type": "string" },
                    "rel_x": { "type": "number" },
                    "rel_y": { "type": "number" },
                    "patch_px": { "type": "integer" },
                    "action": { "type": "string", "enum": ["click", "double_click", "right_click", "middle_click", "focus", "toggle", "scroll", "set_value", "type_text", "hotkey", "drag", "window_close", "close_tab"] },
                    "dx": { "type": "integer" },
                    "dy": { "type": "integer" },
                    "text": { "type": "string" },
                    "clear_first": { "type": "boolean" },
                    "hotkey": { "type": "string" },
                    "points": { "type": "array", "items": { "type": "object" } },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "step_ms": { "type": "integer" },
                    "hold_ms": { "type": "integer" },
                    "focus_first": { "type": "boolean" },
                    "wait_closed_ms": { "type": "integer" },
                    "idempotency_key": { "type": "string" },
                    "allow_pointer_fallback": { "type": "boolean" },
                    "expect": { "type": "object" },
                    "settle_ms": { "type": "integer" },
                    "consent_token": { "type": "string" },
                    "force_pointer": { "type": "boolean" },
                    "channel": { "type": "string", "enum": ["auto", "uia", "sys", "excel_com", "office_com", "cdp", "browser_ext"] },
                    "channel_op": { "type": "object" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "batch",
            "description": "Run sequential act/wait_for steps (stop-on-error default) with idempotency.",
            "inputSchema": {
                "type": "object",
                "required": ["steps"],
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": { "type": "object", "description": "{type:'act'|'wait_for',...} or {act|wait_for}." }
                    },
                    "stop_on_error": { "type": "boolean" },
                    "max_steps": { "type": "integer" },
                    "skip_delta": { "type": "boolean" },
                    "idempotency_key": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "wait_for",
            "description": "Wait via WinEvent/UIA cache for window, control, value, or ui_idle condition.",
            "inputSchema": {
                "type": "object",
                "required": ["condition"],
                "properties": {
                    "condition": { "type": "object", "description": "WaitCondition {kind,...}." },
                    "hwnd": { "type": "integer" },
                    "title_contains": { "type": "string" },
                    "foreground": { "type": "boolean" },
                    "snapshot_id": { "type": "string" },
                    "timeout_ms": { "type": "integer" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "inspect_visual",
            "description": "Visual OCR/SoM fallback for UIA-blind windows with password black-boxing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer" },
                    "title_contains": { "type": "string" },
                    "foreground": { "type": "boolean" },
                    "stage": { "type": "string", "enum": ["v1_ocr", "v2_som", "v4_raw"] },
                    "roi": { "type": "object", "description": "{left,top,right,bottom}" },
                    "caller_supports_vision": { "type": "boolean" },
                    "max_bytes": { "type": "integer" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "session_control",
            "description": "Control wp-daemon session (status, pause, resume, shutdown).",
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

fn parse_optional_target(args: &Value) -> Result<Option<WindowTarget>, WpError> {
    if let Some(h_val) = args.get("hwnd").filter(|v| !v.is_null()) {
        let h = h_val.as_u64().ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                "'hwnd' must be an unsigned integer",
            )
        })?;
        return Ok(Some(WindowTarget::Hwnd(h)));
    }
    if let Some(t_val) = args.get("title_contains").filter(|v| !v.is_null()) {
        let t = t_val.as_str().ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                "'title_contains' must be a string",
            )
        })?;
        return Ok(Some(WindowTarget::TitleContains(t.to_string())));
    }
    if let Some(f_val) = args.get("foreground").filter(|v| !v.is_null()) {
        let fg = f_val.as_bool().ok_or_else(|| {
            WpError::new(ErrorCode::InvalidRequest, "'foreground' must be a boolean")
        })?;
        if fg {
            return Ok(Some(WindowTarget::Foreground));
        }
    }
    if let Some(target_val) = args.get("target").filter(|v| !v.is_null()) {
        let parsed: WindowTarget = serde_json::from_value(target_val.clone()).map_err(|e| {
            WpError::new(ErrorCode::InvalidRequest, format!("invalid 'target': {e}"))
        })?;
        return Ok(Some(parsed));
    }
    Ok(None)
}

fn parse_optional_usize(args: &Value, key: &str) -> Result<Option<usize>, WpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(|n| Some(n as usize)).ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("'{key}' must be an integer"),
            )
        }),
    }
}

fn parse_optional_u64(args: &Value, key: &str) -> Result<Option<u64>, WpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("'{key}' must be an integer"),
            )
        }),
    }
}

fn parse_action_and_expect(
    args: &Value,
) -> Result<(ActionKind, Option<ExpectCondition>, Option<u64>), WpError> {
    let action_val = args
        .get("action")
        .ok_or_else(|| WpError::new(ErrorCode::InvalidRequest, "act requires 'action'"))?;

    let action = if let Some(action_str) = action_val.as_str() {
        match action_str {
            "click" => ActionKind::Click,
            "double_click" => ActionKind::DoubleClick,
            "right_click" => ActionKind::RightClick,
            "middle_click" => ActionKind::MiddleClick,
            "focus" => ActionKind::Focus,
            "toggle" => ActionKind::Toggle,
            "scroll" => {
                let dx = args.get("dx").and_then(|v| v.as_i64()).unwrap_or(0);
                let dy = args.get("dy").and_then(|v| v.as_i64()).unwrap_or(0);
                let dx_i = i32::try_from(dx).map_err(|_| {
                    WpError::new(ErrorCode::InvalidRequest, "scroll 'dx' out of i32 range")
                })?;
                let dy_i = i32::try_from(dy).map_err(|_| {
                    WpError::new(ErrorCode::InvalidRequest, "scroll 'dy' out of i32 range")
                })?;
                if dx_i == 0 && dy_i == 0 {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "scroll requires non-zero 'dx' or 'dy' (120 units = 1 wheel notch)",
                    ));
                }
                if dx_i.abs() > 2400 || dy_i.abs() > 2400 {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("scroll delta out of bounds (-2400..=2400): dx={dx_i}, dy={dy_i}"),
                    ));
                }
                ActionKind::Scroll { dx: dx_i, dy: dy_i }
            }
            "set_value" => {
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        WpError::new(ErrorCode::InvalidRequest, "set_value requires 'text'")
                    })?
                    .to_string();
                ActionKind::SetValue { text }
            }
            "type_text" => {
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        WpError::new(ErrorCode::InvalidRequest, "type_text requires 'text'")
                    })?
                    .to_string();
                let clear_first = args
                    .get("clear_first")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                ActionKind::TypeText { text, clear_first }
            }
            "hotkey" => {
                let hotkey = args
                    .get("hotkey")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        WpError::new(ErrorCode::InvalidRequest, "hotkey requires 'hotkey'")
                    })?
                    .to_string();
                wp_core::hotkey::parse_hotkey(&hotkey)?;
                ActionKind::Hotkey { hotkey }
            }
            "drag" => {
                let pts_arr = args
                    .get("points")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| {
                        WpError::new(
                            ErrorCode::InvalidRequest,
                            "drag requires 'points' array of {x,y}",
                        )
                    })?;
                if pts_arr.len() < 2 || pts_arr.len() > 256 {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("drag requires 2..=256 points (got {})", pts_arr.len()),
                    ));
                }
                let mut points = Vec::with_capacity(pts_arr.len());
                for p in pts_arr {
                    points.push(serde_json::from_value::<Point>(p.clone()).map_err(|e| {
                        WpError::new(
                            ErrorCode::InvalidRequest,
                            format!("invalid drag point: {e}"),
                        )
                    })?);
                }
                let button = match args.get("button") {
                    None | Some(Value::Null) => MouseButton::Left,
                    Some(v) => match v.as_str() {
                        Some("left") => MouseButton::Left,
                        Some("right") => MouseButton::Right,
                        Some("middle") => MouseButton::Middle,
                        _ => {
                            return Err(WpError::new(
                                ErrorCode::InvalidRequest,
                                "drag 'button' must be 'left', 'right', or 'middle'",
                            ))
                        }
                    },
                };
                ActionKind::Drag {
                    points,
                    button,
                    step_ms: parse_optional_u64(args, "step_ms")?,
                    hold_ms: parse_optional_u64(args, "hold_ms")?,
                    focus_first: args
                        .get("focus_first")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                }
            }
            other => {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("unknown action '{other}'"),
                ))
            }
        }
    } else if action_val.is_object() {
        serde_json::from_value::<ActionKind>(action_val.clone()).map_err(|e| {
            WpError::new(ErrorCode::InvalidRequest, format!("invalid 'action': {e}"))
        })?
    } else {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "act 'action' must be a string or ActionKind object",
        ));
    };

    let expect = match args.get("expect") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value::<ExpectCondition>(v.clone()).map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid act 'expect' condition: {e}"),
                )
            })?,
        ),
    };

    let settle_ms = parse_optional_u64(args, "settle_ms")?;
    Ok((action, expect, settle_ms))
}

/// Parse an `ActRequest` from MCP tool arguments or a batch step object.
pub fn parse_act_request(args: &Value) -> Result<ActRequest, WpError> {
    let ref_id = args
        .get("ref_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| WpError::new(ErrorCode::InvalidRequest, "act requires 'ref_id'"))?
        .to_string();

    let (action, expect, settle_ms) = parse_action_and_expect(args)?;

    Ok(ActRequest {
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
        expect,
        settle_ms,
        consent_token: args
            .get("consent_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        force_pointer: args
            .get("force_pointer")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

/// Parse a `VisualActRequest` from MCP tool arguments (`capture_id` + (`mark_id` XOR `rel_x`/`rel_y`)).
pub fn parse_visual_act_request(args: &Value) -> Result<VisualActRequest, WpError> {
    let capture_id = args
        .get("capture_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                "visual act requires non-empty 'capture_id'",
            )
        })?
        .to_string();
    let mark_id = args
        .get("mark_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let rel_x = args.get("rel_x").and_then(|v| v.as_f64());
    let rel_y = args.get("rel_y").and_then(|v| v.as_f64());
    let rel_point = match (rel_x, rel_y) {
        (Some(x), Some(y)) => Some(RelativePoint {
            x_norm: x as f32,
            y_norm: y as f32,
            patch_px: args
                .get("patch_px")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
        }),
        (None, None) => None,
        _ => {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "visual act requires both 'rel_x' and 'rel_y' together",
            ));
        }
    };
    if mark_id.is_some() == rel_point.is_some() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "visual act requires exactly one of 'mark_id' or ('rel_x', 'rel_y')",
        ));
    }

    let (action, expect, settle_ms) = parse_action_and_expect(args)?;
    Ok(VisualActRequest {
        capture_id,
        mark_id,
        rel_point,
        action,
        idempotency_key: args
            .get("idempotency_key")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        settle_ms,
        expect,
        consent_token: args
            .get("consent_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    })
}

fn ensure_filter_defaults(filter_val: &mut Value) {
    if let Value::Object(map) = filter_val {
        if !map.contains_key("interactive_only") {
            map.insert("interactive_only".to_string(), Value::Bool(false));
        }
    }
}

/// Normalize and deserialize a `WaitCondition` from JSON, filling `QueryFilter.interactive_only`
/// defaults and optional outer `WindowTarget` fallback for `window_open`/`window_closed`.
pub fn parse_wait_condition(
    cond_val: &Value,
    outer_target: Option<&WindowTarget>,
) -> Result<WaitCondition, WpError> {
    let mut normalized = cond_val.clone();
    if let Value::Object(ref mut map) = normalized {
        if let Some(f) = map.get_mut("filter") {
            ensure_filter_defaults(f);
        }
        let kind = map
            .get("kind")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if matches!(kind.as_deref(), Some("window_open") | Some("window_closed"))
            && !map.contains_key("target")
        {
            if let Some(t) = parse_optional_target(cond_val)? {
                map.insert(
                    "target".to_string(),
                    serde_json::to_value(t).unwrap_or(Value::Null),
                );
            } else if let Some(t) = outer_target {
                map.insert(
                    "target".to_string(),
                    serde_json::to_value(t).unwrap_or(Value::Null),
                );
            }
        }
        if kind.as_deref() == Some("control_appear") && !map.contains_key("filter") {
            let mut filter_map = Map::new();
            for k in [
                "role",
                "name_contains",
                "automation_id",
                "interactive_only",
                "limit",
            ] {
                if let Some(v) = map.get(k) {
                    filter_map.insert(k.to_string(), v.clone());
                }
            }
            if !filter_map.is_empty() {
                if !filter_map.contains_key("interactive_only") {
                    filter_map.insert("interactive_only".to_string(), Value::Bool(false));
                }
                map.insert("filter".to_string(), Value::Object(filter_map));
            }
        }
    }

    serde_json::from_value::<WaitCondition>(normalized).map_err(|e| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("invalid wait_for 'condition': {e}"),
        )
    })
}

/// Parse a `WaitForRequest` from MCP tool arguments or a batch step object.
pub fn parse_wait_for_request(args: &Value) -> Result<WaitForRequest, WpError> {
    if let Some(s) = args.get("snapshot_id").filter(|v| !v.is_null()) {
        if !s.is_string() {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "wait_for 'snapshot_id' must be a string",
            ));
        }
    }
    let target = parse_optional_target(args)?;
    let cond_val = args
        .get("condition")
        .ok_or_else(|| WpError::new(ErrorCode::InvalidRequest, "wait_for requires 'condition'"))?;
    let condition = parse_wait_condition(cond_val, target.as_ref())?;
    let timeout_ms = parse_optional_u64(args, "timeout_ms")?;

    Ok(WaitForRequest {
        target,
        condition,
        timeout_ms,
    })
}

/// Parse a single `BatchStep` supporting `{type: "act"|"wait_for", ...}` and `{act: ...}` / `{wait_for: ...}`.
pub fn parse_batch_step(step: &Value, index: usize) -> Result<BatchStep, WpError> {
    let obj = step.as_object().ok_or_else(|| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("batch step[{index}] must be an object"),
        )
    })?;

    if let Some(act_val) = obj.get("act") {
        return parse_act_request(act_val).map(BatchStep::Act).map_err(|e| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("batch step[{index}] act error: {}", e.message),
            )
        });
    }
    if let Some(wait_val) = obj.get("wait_for") {
        return parse_wait_for_request(wait_val)
            .map(BatchStep::WaitFor)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("batch step[{index}] wait_for error: {}", e.message),
                )
            });
    }
    match obj.get("type").and_then(|v| v.as_str()) {
        Some("act") => parse_act_request(step).map(BatchStep::Act).map_err(|e| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("batch step[{index}] act error: {}", e.message),
            )
        }),
        Some("wait_for") => parse_wait_for_request(step)
            .map(BatchStep::WaitFor)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("batch step[{index}] wait_for error: {}", e.message),
                )
            }),
        Some(other) => Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("batch step[{index}] has unknown type '{other}'"),
        )),
        None => Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!(
                "batch step[{index}] requires 'type' ('act'|'wait_for') or 'act'/'wait_for' object"
            ),
        )),
    }
}

/// Parse a `BatchRequest` from MCP tool arguments or JSON payload.
pub fn parse_batch_request(args: &Value) -> Result<BatchRequest, WpError> {
    let steps_arr = args
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| WpError::new(ErrorCode::InvalidRequest, "batch requires 'steps' array"))?;

    let mut steps = Vec::with_capacity(steps_arr.len());
    for (idx, step) in steps_arr.iter().enumerate() {
        steps.push(parse_batch_step(step, idx)?);
    }

    let stop_on_error = match args.get("stop_on_error") {
        None | Some(Value::Null) => true,
        Some(v) => v.as_bool().ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                "batch 'stop_on_error' must be a boolean",
            )
        })?,
    };
    let max_steps = parse_optional_usize(args, "max_steps")?;
    let skip_delta = match args.get("skip_delta") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| {
            WpError::new(
                ErrorCode::InvalidRequest,
                "batch 'skip_delta' must be a boolean",
            )
        })?,
    };
    let idempotency_key = args
        .get("idempotency_key")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    Ok(BatchRequest {
        steps,
        stop_on_error,
        idempotency_key,
        max_steps,
        skip_delta,
    })
}

fn parse_channel_tool_op(channel: &str, args: &Value) -> Result<ChannelRequest, WpError> {
    let payload = args.get("channel_op").ok_or_else(|| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("channel '{channel}' requires 'channel_op' object"),
        )
    })?;
    match channel {
        "sys" => serde_json::from_value::<SysOp>(payload.clone())
            .map(ChannelRequest::Sys)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid sys channel_op: {e}"),
                )
            }),
        "excel_com" | "excel" => serde_json::from_value::<ExcelOp>(payload.clone())
            .map(ChannelRequest::Excel)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid excel_com channel_op: {e}"),
                )
            }),
        "office_com" | "office" => serde_json::from_value::<OfficeOp>(payload.clone())
            .map(ChannelRequest::Office)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid office_com channel_op: {e}"),
                )
            }),
        "cdp" => serde_json::from_value::<CdpOp>(payload.clone())
            .map(ChannelRequest::Cdp)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid cdp channel_op: {e}"),
                )
            }),
        "browser_ext" => serde_json::from_value::<BrowserExtOp>(payload.clone())
            .map(ChannelRequest::BrowserExt)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid browser_ext channel_op: {e}"),
                )
            }),
        other => Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("unknown channel '{other}'"),
        )),
    }
}

/// Convert an MCP tool call into a `DaemonRequest`.
pub fn parse_tool_call(name: &str, args: &Value) -> Result<DaemonRequest, WpError> {
    match name {
        "desktop_list" => Ok(DaemonRequest::DesktopList),
        "observe" => {
            if let Some(ch) = args.get("channel").and_then(|v| v.as_str()) {
                if matches!(
                    ch,
                    "sys" | "excel_com" | "excel" | "office_com" | "office" | "cdp" | "browser_ext"
                ) {
                    let request = parse_channel_tool_op(ch, args)?;
                    let consent_token = args
                        .get("consent_token")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    return Ok(DaemonRequest::ChannelOp(ChannelOpRequest {
                        request,
                        consent_token,
                    }));
                }
            }
            let target = parse_optional_target(args)?.ok_or_else(|| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    "observe requires 'hwnd', 'title_contains', or 'foreground': true",
                )
            })?;
            let mode = match args.get("mode") {
                None | Some(Value::Null) => ObserveMode::Full,
                Some(v) => match v.as_str() {
                    Some("full") => ObserveMode::Full,
                    Some("diff") => ObserveMode::Diff,
                    Some(other) => {
                        return Err(WpError::new(
                            ErrorCode::InvalidRequest,
                            format!("unknown observe mode '{other}'"),
                        ))
                    }
                    None => {
                        return Err(WpError::new(
                            ErrorCode::InvalidRequest,
                            "observe 'mode' must be 'full' or 'diff'",
                        ))
                    }
                },
            };
            Ok(DaemonRequest::Observe {
                target,
                max_bytes: parse_optional_usize(args, "max_bytes")?,
                max_nodes: parse_optional_usize(args, "max_nodes")?,
                mode,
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
                limit: parse_optional_usize(args, "limit")?,
            },
        }),
        "act" => {
            if let Some(ch) = args.get("channel").and_then(|v| v.as_str()) {
                if matches!(
                    ch,
                    "sys" | "excel_com" | "excel" | "office_com" | "office" | "cdp" | "browser_ext"
                ) {
                    let request = parse_channel_tool_op(ch, args)?;
                    let consent_token = args
                        .get("consent_token")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    return Ok(DaemonRequest::ChannelOp(ChannelOpRequest {
                        request,
                        consent_token,
                    }));
                }
            }
            if let Some(win_act) = args.get("action").and_then(|v| v.as_str()) {
                let kind = match win_act {
                    "window_close" | "close_window" => Some(WindowActionKind::Close),
                    "close_tab" => Some(WindowActionKind::CloseTab),
                    _ => None,
                };
                if let Some(action) = kind {
                    let target = parse_optional_target(args)?;
                    let ref_id = args
                        .get("ref_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    if target.is_none() && ref_id.is_none() {
                        return Err(WpError::new(
                            ErrorCode::InvalidRequest,
                            format!("{win_act} requires 'hwnd', 'title_contains', 'foreground': true, or 'ref_id'"),
                        ));
                    }
                    return Ok(DaemonRequest::WindowAction(WindowActionRequest {
                        target,
                        ref_id,
                        action,
                        idempotency_key: args
                            .get("idempotency_key")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        consent_token: args
                            .get("consent_token")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        settle_ms: parse_optional_u64(args, "settle_ms")?,
                        wait_closed_ms: parse_optional_u64(args, "wait_closed_ms")?,
                    }));
                }
            }
            let has_visual_ids = args.get("capture_id").is_some_and(|v| !v.is_null())
                || args.get("mark_id").is_some_and(|v| !v.is_null());
            if has_visual_ids {
                parse_visual_act_request(args).map(DaemonRequest::VisualAct)
            } else {
                parse_act_request(args).map(DaemonRequest::Act)
            }
        }
        "visual_act" => parse_visual_act_request(args).map(DaemonRequest::VisualAct),
        "inspect_visual" => {
            let target = parse_optional_target(args)?.ok_or_else(|| {
                WpError::new(
                    ErrorCode::InvalidRequest,
                    "inspect_visual requires 'hwnd', 'title_contains', or 'foreground': true",
                )
            })?;
            let stage = match args.get("stage") {
                None | Some(Value::Null) => VisualStage::V1Ocr,
                Some(v) => match v.as_str() {
                    Some("v1_ocr") => VisualStage::V1Ocr,
                    Some("v2_som") => VisualStage::V2Som,
                    Some("v4_raw") => VisualStage::V4Raw,
                    Some(other) => {
                        return Err(WpError::new(
                            ErrorCode::InvalidRequest,
                            format!("unknown inspect_visual stage '{other}'"),
                        ))
                    }
                    None => {
                        return Err(WpError::new(
                            ErrorCode::InvalidRequest,
                            "inspect_visual 'stage' must be 'v1_ocr', 'v2_som', or 'v4_raw'",
                        ))
                    }
                },
            };
            let roi = match args.get("roi") {
                None | Some(Value::Null) => None,
                Some(v) => Some(serde_json::from_value::<Rect>(v.clone()).map_err(|e| {
                    WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("invalid inspect_visual 'roi': {e}"),
                    )
                })?),
            };
            let caller_supports_vision = match args.get("caller_supports_vision") {
                None | Some(Value::Null) => false,
                Some(v) => v.as_bool().ok_or_else(|| {
                    WpError::new(
                        ErrorCode::InvalidRequest,
                        "inspect_visual 'caller_supports_vision' must be a boolean",
                    )
                })?,
            };
            Ok(DaemonRequest::InspectVisual(InspectVisualRequest {
                target,
                stage,
                roi,
                caller_supports_vision,
                max_bytes: parse_optional_usize(args, "max_bytes")?,
            }))
        }
        "batch" => parse_batch_request(args).map(DaemonRequest::Batch),
        "wait_for" => parse_wait_for_request(args).map(DaemonRequest::WaitFor),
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
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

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
                    let is_err = matches!(
                        act.status,
                        ActionStatus::Refused | ActionStatus::NeedsHuman | ActionStatus::Unknown
                    );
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
                Ok(DaemonResponse::Batch(batch)) => {
                    let is_err = matches!(
                        batch.status,
                        ActionStatus::Refused | ActionStatus::NeedsHuman | ActionStatus::Unknown
                    );
                    let text = serde_json::to_string(&batch).unwrap_or_default();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": is_err
                        }
                    }))
                }
                Ok(DaemonResponse::WaitFor(wf)) => {
                    let is_err = !wf.satisfied || wf.error.is_some();
                    let text = serde_json::to_string(&wf).unwrap_or_default();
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
                        let proc_label = if w.process_name.is_empty() {
                            "-"
                        } else {
                            w.process_name.as_str()
                        };
                        let fg_tag = if w.is_foreground { " fg=1" } else { "" };
                        text.push_str(&format!(
                            "hwnd={} (0x{:X}) pid={} proc={} dpi={}({}){} cls={} \"{}\"\n",
                            w.hwnd,
                            w.hwnd,
                            w.pid,
                            proc_label,
                            w.dpi,
                            w.awareness,
                            fg_tag,
                            w.class_name,
                            w.title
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
                Ok(DaemonResponse::InspectVisual(vis)) => {
                    let text = serde_json::to_string(&vis).unwrap_or_default();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }))
                }
                Ok(DaemonResponse::ChannelOp(ch)) => {
                    let text = serde_json::to_string(&ch).unwrap_or_default();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": !ch.ok
                        }
                    }))
                }
                Ok(DaemonResponse::FlightRecord(fr)) => {
                    let text = serde_json::to_string(&fr).unwrap_or_default();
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
        if let Some(resp) =
            handle_jsonrpc(trimmed, |req| daemon::call_or_spawn_daemon(pipe_name, &req))
        {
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
    use wp_core::protocol::{BatchReceipt, BatchStepResult, WaitForReceipt};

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
        assert_eq!(tools.len(), 8);
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            vec![
                "desktop_list",
                "observe",
                "query",
                "act",
                "batch",
                "wait_for",
                "inspect_visual",
                "session_control"
            ]
        );
        let schema_bytes = serde_json::to_string(&list).unwrap().len();
        assert!(
            schema_bytes < 5800,
            "MCP tool schema too bloated: {schema_bytes}B"
        );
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

    #[test]
    fn mcp_parse_observe_diff_and_act_phase2_fields() {
        let obs = parse_tool_call(
            "observe",
            &json!({ "title_contains": "Trap", "mode": "diff", "max_bytes": 1200 }),
        )
        .unwrap();
        match obs {
            DaemonRequest::Observe {
                target,
                max_bytes,
                mode,
                ..
            } => {
                assert_eq!(target, WindowTarget::TitleContains("Trap".into()));
                assert_eq!(max_bytes, Some(1200));
                assert_eq!(mode, ObserveMode::Diff);
            }
            other => panic!("unexpected req: {other:?}"),
        }

        let act = parse_tool_call(
            "act",
            &json!({
                "ref_id": "e7",
                "action": "set_value",
                "text": "hello",
                "settle_ms": 500,
                "consent_token": "snap_1_1:e7:set_value",
                "force_pointer": true,
                "expect": { "kind": "value_equals", "expected": "hello" }
            }),
        )
        .unwrap();
        match act {
            DaemonRequest::Act(r) => {
                assert_eq!(r.ref_id, "e7");
                assert_eq!(
                    r.action,
                    ActionKind::SetValue {
                        text: "hello".into()
                    }
                );
                assert_eq!(r.settle_ms, Some(500));
                assert_eq!(r.consent_token.as_deref(), Some("snap_1_1:e7:set_value"));
                assert!(r.force_pointer);
                assert_eq!(
                    r.expect,
                    Some(ExpectCondition::ValueEquals {
                        expected: "hello".into()
                    })
                );
            }
            other => panic!("unexpected req: {other:?}"),
        }
    }

    #[test]
    fn mcp_parse_batch_supports_both_step_shapes() {
        let req = parse_tool_call(
            "batch",
            &json!({
                "idempotency_key": "batch-1",
                "stop_on_error": false,
                "max_steps": 5,
                "steps": [
                    {
                        "type": "act",
                        "ref_id": "e2",
                        "action": "click",
                        "consent_token": "snap_1:e2:click"
                    },
                    {
                        "act": {
                            "ref_id": "e3",
                            "action": "set_value",
                            "text": "abc"
                        }
                    },
                    {
                        "wait_for": {
                            "hwnd": 42,
                            "timeout_ms": 1500,
                            "condition": {
                                "kind": "control_appear",
                                "filter": { "role": "button", "name_contains": "Done" }
                            }
                        }
                    }
                ]
            }),
        )
        .unwrap();

        match req {
            DaemonRequest::Batch(b) => {
                assert_eq!(b.idempotency_key.as_deref(), Some("batch-1"));
                assert!(!b.stop_on_error);
                assert_eq!(b.max_steps, Some(5));
                assert_eq!(b.steps.len(), 3);
                assert!(matches!(b.steps[0], BatchStep::Act(ref a) if a.ref_id == "e2"));
                assert!(matches!(b.steps[1], BatchStep::Act(ref a) if a.ref_id == "e3"));
                assert!(matches!(
                    b.steps[2],
                    BatchStep::WaitFor(ref w)
                        if w.target == Some(WindowTarget::Hwnd(42)) && w.timeout_ms == Some(1500)
                ));
            }
            other => panic!("unexpected req: {other:?}"),
        }

        let err = parse_tool_call("batch", &json!({ "steps": [ { "foo": 1 } ] })).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }

    #[test]
    fn mcp_parse_wait_for_and_handle_jsonrpc_responses() {
        let wf = parse_tool_call(
            "wait_for",
            &json!({
                "title_contains": "TrapFixture",
                "snapshot_id": "snap_1",
                "timeout_ms": 2000,
                "condition": { "kind": "ui_idle", "quiet_ms": 250 }
            }),
        )
        .unwrap();
        match wf {
            DaemonRequest::WaitFor(w) => {
                assert_eq!(
                    w.target,
                    Some(WindowTarget::TitleContains("TrapFixture".into()))
                );
                assert_eq!(w.timeout_ms, Some(2000));
                assert_eq!(w.condition, WaitCondition::UiIdle { quiet_ms: 250 });
            }
            other => panic!("unexpected req: {other:?}"),
        }

        // ControlAppear without explicit interactive_only should default false cleanly
        let wf2 = parse_tool_call(
            "wait_for",
            &json!({
                "condition": {
                    "kind": "control_appear",
                    "filter": { "role": "dialog", "name_contains": "Confirm" }
                }
            }),
        )
        .unwrap();
        assert!(matches!(
            wf2,
            DaemonRequest::WaitFor(WaitForRequest {
                condition: WaitCondition::ControlAppear { .. },
                ..
            })
        ));

        let batch_rpc = handle_jsonrpc(
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"batch","arguments":{"steps":[{"type":"act","ref_id":"e1","action":"click"}]}}}"#,
            |_| {
                Ok(DaemonResponse::Batch(BatchReceipt {
                    status: ActionStatus::Verified,
                    total_steps: 1,
                    completed_steps: 1,
                    failed_step_index: None,
                    step_results: vec![BatchStepResult::Act(wp_core::protocol::ActionReceipt {
                        status: ActionStatus::Verified,
                        ref_id: "e1".into(),
                        epoch: 1,
                        channel: "uia_invoke".into(),
                        detail: "ok".into(),
                        error: None,
                        witness: None,
                        delta_compact: None,
                    })],
                    error: None,
                    freeze_latency_ms: None,
                    delta_compact: None,
                }))
            },
        )
        .unwrap();
        assert_eq!(batch_rpc["result"]["isError"], false);

        let wf_rpc = handle_jsonrpc(
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"wait_for","arguments":{"condition":{"kind":"ui_idle"}}}}"#,
            |_| {
                Ok(DaemonResponse::WaitFor(WaitForReceipt {
                    satisfied: false,
                    elapsed_ms: 3000,
                    condition: "ui_idle".into(),
                    matched_ref_id: None,
                    freeze_latency_ms: None,
                    error: None,
                }))
            },
        )
        .unwrap();
        assert_eq!(wf_rpc["result"]["isError"], true);
    }

    #[test]
    fn mcp_routes_sys_excel_cdp_channel_ops() {
        let sys_call = parse_tool_call(
            "observe",
            &json!({
                "channel": "sys",
                "channel_op": { "op": "list_processes" }
            }),
        )
        .unwrap();
        assert!(matches!(
            sys_call,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Sys(SysOp::ListProcesses),
                consent_token: None,
            })
        ));

        let xl_call = parse_tool_call(
            "act",
            &json!({
                "channel": "excel_com",
                "channel_op": { "op": "write_cell", "cell": "A1", "value": "99" },
                "consent_token": "channel:excel:write_cell:active:A1"
            }),
        )
        .unwrap();
        assert!(matches!(
            xl_call,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Excel(ExcelOp::WriteCell { .. }),
                consent_token: Some(ref tok),
            }) if tok == "channel:excel:write_cell:active:A1"
        ));

        let cdp_call = parse_tool_call(
            "observe",
            &json!({
                "channel": "cdp",
                "channel_op": { "op": "list_targets", "port": 9222 }
            }),
        )
        .unwrap();
        assert!(matches!(
            cdp_call,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Cdp(CdpOp::ListTargets { port: Some(9222) }),
                consent_token: None,
            })
        ));

        let cdp_act = parse_tool_call(
            "act",
            &json!({
                "channel": "cdp",
                "channel_op": { "op": "click_selector", "port": 9222, "target_id": "t1", "selector": "#go" },
                "consent_token": "channel:cdp:click_selector:9222:t1:#go"
            }),
        )
        .unwrap();
        assert!(matches!(
            cdp_act,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Cdp(CdpOp::ClickSelector { .. }),
                consent_token: Some(ref tok),
            }) if tok == "channel:cdp:click_selector:9222:t1:#go"
        ));
    }

    #[test]
    fn mcp_parse_inspect_visual_and_visual_act() {
        let vis = parse_tool_call(
            "inspect_visual",
            &json!({
                "hwnd": 4096,
                "stage": "v2_som",
                "roi": { "left": 10, "top": 20, "right": 300, "bottom": 220 },
                "caller_supports_vision": true,
                "max_bytes": 2048
            }),
        )
        .unwrap();
        match vis {
            DaemonRequest::InspectVisual(r) => {
                assert_eq!(r.target, WindowTarget::Hwnd(4096));
                assert_eq!(r.stage, VisualStage::V2Som);
                assert_eq!(
                    r.roi,
                    Some(Rect {
                        left: 10,
                        top: 20,
                        right: 300,
                        bottom: 220
                    })
                );
                assert!(r.caller_supports_vision);
                assert_eq!(r.max_bytes, Some(2048));
            }
            other => panic!("unexpected req: {other:?}"),
        }

        let va = parse_tool_call(
            "act",
            &json!({
                "capture_id": "cap_1_100",
                "mark_id": "v2",
                "action": "click",
                "idempotency_key": "va-1",
                "expect": { "kind": "any_ui_change" },
                "consent_token": "cap_1_100:v2:click"
            }),
        )
        .unwrap();
        match va {
            DaemonRequest::VisualAct(r) => {
                assert_eq!(r.capture_id, "cap_1_100");
                assert_eq!(r.mark_id.as_deref(), Some("v2"));
                assert_eq!(r.action, ActionKind::Click);
                assert_eq!(r.idempotency_key.as_deref(), Some("va-1"));
                assert_eq!(r.expect, Some(ExpectCondition::AnyUiChange));
                assert_eq!(r.consent_token.as_deref(), Some("cap_1_100:v2:click"));
            }
            other => panic!("unexpected req: {other:?}"),
        }

        let va_alias = parse_tool_call(
            "visual_act",
            &json!({
                "capture_id": "cap_2_100",
                "mark_id": "v1",
                "action": "set_value",
                "text": "ok"
            }),
        )
        .unwrap();
        assert!(matches!(
            va_alias,
            DaemonRequest::VisualAct(VisualActRequest {
                action: ActionKind::SetValue { .. },
                ..
            })
        ));
    }

    #[test]
    fn mcp_supports_foreground_target_and_desktop_list_marker() {
        let obs = parse_tool_call("observe", &json!({ "foreground": true })).unwrap();
        assert!(matches!(
            obs,
            DaemonRequest::Observe {
                target: WindowTarget::Foreground,
                ..
            }
        ));
        let vis = parse_tool_call("inspect_visual", &json!({ "foreground": true })).unwrap();
        assert!(matches!(
            vis,
            DaemonRequest::InspectVisual(InspectVisualRequest {
                target: WindowTarget::Foreground,
                ..
            })
        ));
        let wf = parse_tool_call(
            "wait_for",
            &json!({ "foreground": true, "condition": { "kind": "ui_idle" } }),
        )
        .unwrap();
        assert!(matches!(
            wf,
            DaemonRequest::WaitFor(WaitForRequest {
                target: Some(WindowTarget::Foreground),
                ..
            })
        ));
        assert_eq!(
            parse_tool_call("observe", &json!({ "foreground": "yes" }))
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            parse_tool_call("observe", &json!({ "foreground": false }))
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );

        let dl = handle_jsonrpc(
            r#"{"jsonrpc":"2.0","id":77,"method":"tools/call","params":{"name":"desktop_list","arguments":{}}}"#,
            |_| {
                Ok(DaemonResponse::DesktopList(vec![
                    wp_core::protocol::WindowSummary {
                        hwnd: 100,
                        pid: 1,
                        process_name: "bg.exe".into(),
                        title: "Bg".into(),
                        class_name: "Win".into(),
                        dpi: 96,
                        awareness: "PM_AWARE".into(),
                        rect: Rect::default(),
                        is_foreground: false,
                    },
                    wp_core::protocol::WindowSummary {
                        hwnd: 200,
                        pid: 2,
                        process_name: "fg.exe".into(),
                        title: "Active".into(),
                        class_name: "Win".into(),
                        dpi: 144,
                        awareness: "PM_AWARE".into(),
                        rect: Rect::default(),
                        is_foreground: true,
                    },
                ]))
            },
        )
        .unwrap();
        let text = dl["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("proc=bg.exe dpi=96(PM_AWARE) cls="));
        assert!(text.contains("proc=fg.exe dpi=144(PM_AWARE) fg=1 cls="));
    }

    #[test]
    fn mcp_parse_type_text_hotkey_drag_and_window_actions() {
        let tt = parse_tool_call(
            "act",
            &json!({ "ref_id": "e1", "action": "type_text", "text": "hi", "clear_first": true }),
        )
        .unwrap();
        assert!(matches!(
            tt,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::TypeText { ref text, clear_first: true },
                ..
            }) if text == "hi"
        ));

        let hk = parse_tool_call(
            "act",
            &json!({ "ref_id": "e2", "action": "hotkey", "hotkey": "Ctrl+W" }),
        )
        .unwrap();
        assert!(matches!(
            hk,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::Hotkey { ref hotkey },
                ..
            }) if hotkey == "Ctrl+W"
        ));
        assert!(parse_tool_call(
            "act",
            &json!({ "ref_id": "e2", "action": "hotkey", "hotkey": "bad+bogus" })
        )
        .is_err());

        let dr = parse_tool_call(
            "act",
            &json!({
                "ref_id": "e3",
                "action": "drag",
                "points": [{ "x": 10, "y": 20 }, { "x": 90, "y": 80 }],
                "button": "right",
                "step_ms": 8,
                "hold_ms": 20,
                "focus_first": true,
                "allow_pointer_fallback": true
            }),
        )
        .unwrap();
        assert!(matches!(
            dr,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::Drag { ref points, button: MouseButton::Right, step_ms: Some(8), hold_ms: Some(20), focus_first: true },
                allow_pointer_fallback: true,
                ..
            }) if points.len() == 2
        ));
        assert!(parse_tool_call(
            "act",
            &json!({ "ref_id": "e3", "action": "drag", "points": [{ "x": 1, "y": 2 }] })
        )
        .is_err());

        let wc = parse_tool_call(
            "act",
            &json!({ "hwnd": 256, "action": "window_close", "wait_closed_ms": 600 }),
        )
        .unwrap();
        assert!(matches!(
            wc,
            DaemonRequest::WindowAction(WindowActionRequest {
                target: Some(WindowTarget::Hwnd(256)),
                action: WindowActionKind::Close,
                wait_closed_ms: Some(600),
                ..
            })
        ));

        let ct =
            parse_tool_call("act", &json!({ "foreground": true, "action": "close_tab" })).unwrap();
        assert!(matches!(
            ct,
            DaemonRequest::WindowAction(WindowActionRequest {
                target: Some(WindowTarget::Foreground),
                action: WindowActionKind::CloseTab,
                ..
            })
        ));
    }

    #[test]
    fn mcp_parse_right_middle_click_scroll_and_schema_cap() {
        let rc =
            parse_tool_call("act", &json!({ "ref_id": "e1", "action": "right_click" })).unwrap();
        assert!(matches!(
            rc,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::RightClick,
                ..
            })
        ));
        let mc =
            parse_tool_call("act", &json!({ "ref_id": "e1", "action": "middle_click" })).unwrap();
        assert!(matches!(
            mc,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::MiddleClick,
                ..
            })
        ));
        let sc = parse_tool_call(
            "act",
            &json!({ "ref_id": "e1", "action": "scroll", "dx": 120, "dy": -240 }),
        )
        .unwrap();
        assert!(matches!(
            sc,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::Scroll { dx: 120, dy: -240 },
                ..
            })
        ));
        assert!(parse_tool_call("act", &json!({ "ref_id": "e1", "action": "scroll" })).is_err());
        assert!(parse_tool_call(
            "act",
            &json!({ "ref_id": "e1", "action": "scroll", "dy": 2401 })
        )
        .is_err());
        let schema_bytes = serde_json::to_string(&tool_definitions()).unwrap().len();
        assert!(
            schema_bytes < 5200,
            "MCP tool schema exceeded 5200B cap: {schema_bytes}B"
        );

        let b_default = parse_batch_request(&json!({
            "steps": [{ "type": "act", "ref_id": "e1", "action": "click" }]
        }))
        .unwrap();
        assert!(!b_default.skip_delta);
        let b_skip = parse_batch_request(&json!({
            "steps": [{ "type": "act", "ref_id": "e1", "action": "click" }],
            "skip_delta": true
        }))
        .unwrap();
        assert!(b_skip.skip_delta);
        assert!(parse_batch_request(&json!({
            "steps": [{ "type": "act", "ref_id": "e1", "action": "click" }],
            "skip_delta": "yes"
        }))
        .is_err());
    }
}
