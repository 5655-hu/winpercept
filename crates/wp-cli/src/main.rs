//! `winpercept` — Single-binary Windows AI perception runtime (`v0.2` Closed-Loop Safety).
//!
//! Subcommands:
//! - `desktop-list`    : List visible top-level windows
//! - `observe`         : UIA3 CacheRequest compact snapshot or semantic diff
//! - `query`           : Filter controls inside active snapshot
//! - `act`             : Execute semantic-first action with 7-gate checks, witness, & consent
//! - `batch`           : Execute sequential act/wait_for steps (stop-on-error default)
//! - `wait-for`        : Wait on WinEvent/UIA cache for window, control, value, or ui_idle
//! - `session-control` : Inspect / pause / resume / shutdown `wp-daemon`
//! - `daemon`          : Run persistent DACL-locked Named Pipe daemon
//! - `mcp`             : Run MCP stdio JSON-RPC 2.0 server
//! - `doctor`          : Print runtime environment & daemon health

#![recursion_limit = "256"]

mod channels;
mod daemon;
mod mcp;
mod native_host;
mod win;
mod worker;

use serde_json::Value;
use std::env;
use std::io::Read;
use std::path::PathBuf;
use wp_core::error::ActionStatus;
use wp_core::protocol::{
    ActRequest, ActionKind, BrowserExtOp, CdpInputMode, CdpOp, ChannelOpRequest, ChannelRequest,
    DaemonRequest, DaemonResponse, ExcelOp, ExpectCondition, FlightRecordAction,
    InspectVisualRequest, MouseButton, ObserveMode, OfficeAppKind, OfficeOp, Point, QueryFilter,
    Rect, RelativePoint, SessionAction, SysOp, VisualActRequest, WaitCondition, WaitForRequest,
    WindowActionKind, WindowActionRequest, WindowTarget,
};
use wp_core::visual::VisualStage;

fn print_help() {
    println!(
        "\
winpercept v{} — Fail-closed Windows AI perception runtime (zero screenshots by default)

USAGE:
  winpercept desktop-list [--json]
  winpercept observe (--title <SUBSTR> | --hwnd <HEX|DEC> | --foreground) [--mode <full|diff>] [--max-bytes N] [--max-nodes N] [--json]
  winpercept query [--role R] [--name S] [--id AID] [--interactive] [--snapshot-id ID] [--limit N] [--json]
  winpercept inspect-visual (--hwnd <HEX|DEC> | --title <SUBSTR> | --foreground) [--stage <v1_ocr|v2_som|v4_raw>] [--roi L,T,R,B] [--vision] [--max-bytes N] [--json]
  winpercept act (--ref <eN> | --capture-id <CAP_ID> (--mark-id <MARK_ID> | --rel-x <0..1> --rel-y <0..1> [--patch-px N]) | --hwnd <HEX|DEC> | --title <SUBSTR> | --foreground) --action <click|double_click|right_click|middle_click|focus|toggle|scroll|set_value|type_text|hotkey|drag|window_close|close_tab> [--dx N] [--dy N] [--text T] [--clear-first] [--hotkey CHORD] [--points X1,Y1;X2,Y2 | --from X,Y --to X,Y] [--button <left|right|middle>] [--step-ms MS] [--hold-ms MS] [--focus-first] [--wait-closed-ms MS] [--key K] [--allow-pointer-fallback] [--force-pointer] [--settle-ms MS] [--consent-token TOKEN] [--expect-value VAL] [--expect-any-change] [--json]
  winpercept batch (--file <PATH> | --stdin) [--stop-on-error <true|false>] [--max-steps N] [--skip-delta] [--key K] [--json]
  winpercept wait-for (--condition <JSON> | --kind <window_open|window_closed|control_appear|control_disappear|control_enabled|value_changed|ui_idle>) [--hwnd <HEX|DEC>] [--title <STR>] [--foreground] [--ref-id <REF>] [--role R] [--name S] [--id AID] [--interactive] [--value <STR>] [--quiet-ms MS] [--timeout-ms MS] [--json]
  winpercept channel <sys|excel|office|cdp|browser-ext> <op> [--path P] [--src P] [--dst P] [--content T] [--create-if-missing] [--overwrite] [--max-entries N] [--text T] [--app <auto|word|powerpoint|wps_writer|wps_presentation>] [--document PATH] [--find S] [--replace S] [--match-case] [--slide N] [--shape N] [--workbook W] [--sheet S] [--range R] [--cell C] [--value V] [--values-json JSON] [--port N] [--target ID] [--tab-id N] [--frame-id ID] [--input-mode <trusted_input|synthetic_dom>] [--selector CSS] [--max-bytes N] [--consent-token TOKEN] [--json]
  winpercept native-host [--pipe NAME]
  winpercept browser-ext <install|uninstall> --browser <edge|chrome> [--extension-id ID] [--json]
  winpercept session-control <status|pause|resume|shutdown> [--json]
  winpercept flight-record <status|enable|disable|export|clear> [--out <PATH>] [--json]
  winpercept daemon [--pipe NAME] [--journal PATH] [--idle-secs N] [--record-failures] [--flight-dir DIR] [--hud | --no-hud] [--allow-read-root DIR] [--allow-write-root DIR] [--allow-clipboard-read] [--profile <standard|readonly|vm_sandbox>] [--native-consent] [--bridge-dir DIR]
  winpercept mcp [--pipe NAME]
  winpercept doctor [--pipe NAME] [--journal PATH] [--quarantine-journal [--yes]] [--json]
  winpercept --version | -V
Global: --pipe <NAME> (or --pipe=<NAME>) may be placed before or after the subcommand; value flags accept --flag=VALUE.
",
        env!("CARGO_PKG_VERSION")
    );
}

fn parse_cli_visual_target(
    mark_opt: Option<&str>,
    rel_x_opt: Option<&str>,
    rel_y_opt: Option<&str>,
    patch_opt: Option<&str>,
) -> Result<(Option<String>, Option<RelativePoint>), String> {
    match (mark_opt, rel_x_opt, rel_y_opt) {
        (Some(mark), None, None) => {
            if patch_opt.is_some() {
                return Err("--patch-px is only valid with --rel-x and --rel-y".to_string());
            }
            Ok((Some(mark.to_string()), None))
        }
        (None, Some(rx_s), Some(ry_s)) => {
            let x_norm = rx_s
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                .ok_or_else(|| format!("invalid --rel-x '{rx_s}' (expected 0.0..=1.0)"))?;
            let y_norm = ry_s
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                .ok_or_else(|| format!("invalid --rel-y '{ry_s}' (expected 0.0..=1.0)"))?;
            let patch_px = match patch_opt {
                Some(p) => {
                    let v = p
                        .parse::<u32>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| format!("invalid --patch-px '{p}' (expected > 0)"))?;
                    Some(v)
                }
                None => None,
            };
            Ok((
                None,
                Some(RelativePoint {
                    x_norm,
                    y_norm,
                    patch_px,
                }),
            ))
        }
        (Some(_), _, _) => {
            Err("visual act accepts either --mark-id or (--rel-x --rel-y), not both".to_string())
        }
        (None, Some(_), None) | (None, None, Some(_)) => {
            Err("visual act requires both --rel-x and --rel-y together".to_string())
        }
        (None, None, None) => {
            Err("visual act requires --mark-id <MARK_ID> or (--rel-x <X> --rel-y <Y>)".to_string())
        }
    }
}

fn split_eq_flag(arg: &str) -> Option<(&str, &str)> {
    let (k, v) = arg.split_once('=')?;
    if k.starts_with("--") {
        Some((k, v))
    } else {
        None
    }
}

fn flag_val<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let mut i = 0usize;
    while i < args.len() {
        let cur = args[i].as_str();
        if let Some((k, v)) = split_eq_flag(cur) {
            if k == name {
                return Some(v);
            }
            i += 1;
            continue;
        }
        if cur == name {
            return args
                .get(i + 1)
                .map(|s| s.as_str())
                .filter(|v| !v.starts_with("--"));
        }
        i += 1;
    }
    None
}

fn flag_vals(args: &[String], name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let cur = args[i].as_str();
        if let Some((k, v)) = split_eq_flag(cur) {
            if k == name {
                out.push(v.to_string());
            }
            i += 1;
            continue;
        }
        if cur == name {
            if let Some(v) = args.get(i + 1).filter(|s| !s.starts_with("--")) {
                out.push(v.clone());
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn validate_flags(
    args: &[String],
    value_flags: &[&str],
    bool_flags: &[&str],
    max_positionals: usize,
) -> Result<(), String> {
    let mut i = 0usize;
    let mut positionals = 0usize;
    while i < args.len() {
        let cur = args[i].as_str();
        if let Some((k, v)) = split_eq_flag(cur) {
            if value_flags.contains(&k) {
                if v.is_empty() {
                    return Err(format!("missing value for {k}"));
                }
                i += 1;
                continue;
            }
            if bool_flags.contains(&k) {
                return Err(format!("flag '{k}' does not accept a value"));
            }
            return Err(format!("unknown flag '{k}'"));
        }
        if value_flags.contains(&cur) {
            let next = args
                .get(i + 1)
                .ok_or_else(|| format!("missing value after {cur}"))?;
            if next.starts_with("--") {
                return Err(format!("missing value after {cur} (got flag '{next}')"));
            }
            i += 2;
            continue;
        }
        if bool_flags.contains(&cur) {
            i += 1;
            continue;
        }
        if cur.starts_with('-') {
            return Err(format!("unknown flag '{cur}'"));
        }
        positionals += 1;
        if positionals > max_positionals {
            return Err(format!("unexpected argument '{cur}'"));
        }
        i += 1;
    }
    Ok(())
}

fn parse_hwnd(raw: &str) -> Result<u64, String> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|e| format!("invalid hex hwnd '{raw}': {e}"))
    } else {
        raw.parse::<u64>()
            .map_err(|e| format!("invalid decimal hwnd '{raw}': {e}"))
    }
}

fn parse_u64_flag(args: &[String], name: &str) -> Result<Option<u64>, String> {
    match flag_val(args, name) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<u64>()
            .map(Some)
            .map_err(|e| format!("invalid integer for {name} '{raw}': {e}")),
    }
}

fn parse_usize_flag(args: &[String], name: &str) -> Result<Option<usize>, String> {
    match flag_val(args, name) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<usize>()
            .map(Some)
            .map_err(|e| format!("invalid integer for {name} '{raw}': {e}")),
    }
}

fn parse_u16_flag(args: &[String], name: &str) -> Result<Option<u16>, String> {
    match flag_val(args, name) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<u16>()
            .map(Some)
            .map_err(|e| format!("invalid u16 for {name} '{raw}': {e}")),
    }
}

fn parse_i64_flag(args: &[String], name: &str) -> Result<Option<i64>, String> {
    match flag_val(args, name) {
        None => Ok(None),
        Some(raw) => raw
            .parse::<i64>()
            .map(Some)
            .map_err(|e| format!("invalid integer for {name} '{raw}': {e}")),
    }
}

fn parse_non_neg_frame_i64_flag(args: &[String], name: &str) -> Result<Option<i64>, String> {
    let Some(v) = parse_i64_flag(args, name)? else {
        return Ok(None);
    };
    if v < 0 || v > u32::MAX as i64 {
        return Err(format!(
            "invalid {name} '{v}' (expected non-negative 32-bit integer)"
        ));
    }
    Ok(Some(v))
}

fn parse_cdp_input_mode_flag(args: &[String]) -> Result<CdpInputMode, String> {
    match flag_val(args, "--input-mode") {
        None => Ok(CdpInputMode::TrustedInput),
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "trusted_input" | "trusted" => Ok(CdpInputMode::TrustedInput),
            "synthetic_dom" | "synthetic" => Ok(CdpInputMode::SyntheticDom),
            other => Err(format!(
                "invalid --input-mode '{other}' (expected trusted_input|synthetic_dom)"
            )),
        },
    }
}

fn is_native_host_origin_arg(arg: &str) -> bool {
    arg.starts_with("chrome-extension://") || arg.starts_with("extension://")
}

fn parse_office_app_flag(args: &[String]) -> Result<OfficeAppKind, String> {
    match flag_val(args, "--app") {
        None => Ok(OfficeAppKind::Auto),
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(OfficeAppKind::Auto),
            "word" => Ok(OfficeAppKind::Word),
            "powerpoint" | "ppt" => Ok(OfficeAppKind::PowerPoint),
            "wps_writer" | "wps" => Ok(OfficeAppKind::WpsWriter),
            "wps_presentation" | "wpp" => Ok(OfficeAppKind::WpsPresentation),
            other => Err(format!(
                "invalid --app '{other}' (expected auto|word|powerpoint|wps_writer|wps_presentation)"
            )),
        },
    }
}

fn parse_channel_args(rest: &[String]) -> Result<DaemonRequest, String> {
    let ch = rest
        .first()
        .map(|s| s.as_str())
        .ok_or_else(|| "channel requires <sys|excel|office|cdp|browser-ext>".to_string())?;
    let op = rest
        .get(1)
        .map(|s| s.as_str())
        .ok_or_else(|| format!("channel {ch} requires an operation name"))?;
    let flags = &rest[2..];

    let req = match ch {
        "sys" => match op {
            "processes" => {
                validate_flags(flags, &["--pipe"], &["--json"], 0)?;
                ChannelRequest::Sys(SysOp::ListProcesses)
            }
            "stat" => {
                validate_flags(flags, &["--pipe", "--path"], &["--json"], 0)?;
                let path = flag_val(flags, "--path")
                    .ok_or_else(|| "channel sys stat requires --path <PATH>".to_string())?;
                ChannelRequest::Sys(SysOp::FileStat {
                    path: path.to_string(),
                })
            }
            "tail" => {
                validate_flags(flags, &["--pipe", "--path", "--max-bytes"], &["--json"], 0)?;
                let path = flag_val(flags, "--path")
                    .ok_or_else(|| "channel sys tail requires --path <PATH>".to_string())?;
                ChannelRequest::Sys(SysOp::ReadFileTail {
                    path: path.to_string(),
                    max_bytes: parse_usize_flag(flags, "--max-bytes")?,
                })
            }
            "list-dir" => {
                validate_flags(
                    flags,
                    &["--pipe", "--path", "--max-entries"],
                    &["--json"],
                    0,
                )?;
                let path = flag_val(flags, "--path")
                    .ok_or_else(|| "channel sys list-dir requires --path <DIR>".to_string())?;
                ChannelRequest::Sys(SysOp::ListDir {
                    path: path.to_string(),
                    max_entries: parse_usize_flag(flags, "--max-entries")?,
                })
            }
            "write-file" => {
                validate_flags(
                    flags,
                    &["--pipe", "--path", "--content", "--consent-token"],
                    &["--json", "--create-if-missing"],
                    0,
                )?;
                let path = flag_val(flags, "--path")
                    .ok_or_else(|| "channel sys write-file requires --path <PATH>".to_string())?;
                let content = flag_val(flags, "--content").ok_or_else(|| {
                    "channel sys write-file requires --content <TEXT>".to_string()
                })?;
                ChannelRequest::Sys(SysOp::WriteFileText {
                    path: path.to_string(),
                    content: content.to_string(),
                    create_if_missing: has_flag(flags, "--create-if-missing"),
                })
            }
            "copy-file" => {
                validate_flags(
                    flags,
                    &["--pipe", "--src", "--dst", "--consent-token"],
                    &["--json", "--overwrite"],
                    0,
                )?;
                let src = flag_val(flags, "--src")
                    .ok_or_else(|| "channel sys copy-file requires --src <PATH>".to_string())?;
                let dst = flag_val(flags, "--dst")
                    .ok_or_else(|| "channel sys copy-file requires --dst <PATH>".to_string())?;
                ChannelRequest::Sys(SysOp::CopyFile {
                    src: src.to_string(),
                    dst: dst.to_string(),
                    overwrite: has_flag(flags, "--overwrite"),
                })
            }
            "move-file" => {
                validate_flags(
                    flags,
                    &["--pipe", "--src", "--dst", "--consent-token"],
                    &["--json", "--overwrite"],
                    0,
                )?;
                let src = flag_val(flags, "--src")
                    .ok_or_else(|| "channel sys move-file requires --src <PATH>".to_string())?;
                let dst = flag_val(flags, "--dst")
                    .ok_or_else(|| "channel sys move-file requires --dst <PATH>".to_string())?;
                ChannelRequest::Sys(SysOp::MoveFile {
                    src: src.to_string(),
                    dst: dst.to_string(),
                    overwrite: has_flag(flags, "--overwrite"),
                })
            }
            "clipboard-get" => {
                validate_flags(flags, &["--pipe"], &["--json"], 0)?;
                ChannelRequest::Sys(SysOp::GetClipboardText)
            }
            "clipboard-set" => {
                validate_flags(
                    flags,
                    &["--pipe", "--text", "--consent-token"],
                    &["--json"],
                    0,
                )?;
                let text = flag_val(flags, "--text")
                    .ok_or_else(|| "channel sys clipboard-set requires --text <T>".to_string())?;
                ChannelRequest::Sys(SysOp::SetClipboardText {
                    text: text.to_string(),
                })
            }
            other => return Err(format!("unknown channel sys op '{other}'")),
        },
        "excel" | "excel_com" => match op {
            "status" => {
                validate_flags(flags, &["--pipe"], &["--json"], 0)?;
                ChannelRequest::Excel(ExcelOp::GetWorkbookStatus)
            }
            "read" => {
                validate_flags(
                    flags,
                    &["--pipe", "--workbook", "--sheet", "--range"],
                    &["--json"],
                    0,
                )?;
                let range = flag_val(flags, "--range")
                    .ok_or_else(|| "channel excel read requires --range <A1:C10>".to_string())?;
                ChannelRequest::Excel(ExcelOp::ReadRange {
                    workbook: flag_val(flags, "--workbook").map(|s| s.to_string()),
                    sheet: flag_val(flags, "--sheet").map(|s| s.to_string()),
                    range: range.to_string(),
                })
            }
            "write-cell" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--workbook",
                        "--sheet",
                        "--cell",
                        "--value",
                        "--consent-token",
                    ],
                    &["--json"],
                    0,
                )?;
                let cell = flag_val(flags, "--cell")
                    .ok_or_else(|| "channel excel write-cell requires --cell <A1>".to_string())?;
                let value = flag_val(flags, "--value")
                    .ok_or_else(|| "channel excel write-cell requires --value <V>".to_string())?;
                ChannelRequest::Excel(ExcelOp::WriteCell {
                    workbook: flag_val(flags, "--workbook").map(|s| s.to_string()),
                    sheet: flag_val(flags, "--sheet").map(|s| s.to_string()),
                    cell: cell.to_string(),
                    value: value.to_string(),
                })
            }
            "write-range" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--workbook",
                        "--sheet",
                        "--range",
                        "--values-json",
                        "--consent-token",
                    ],
                    &["--json"],
                    0,
                )?;
                let range = flag_val(flags, "--range").ok_or_else(|| {
                    "channel excel write-range requires --range <A1:C3>".to_string()
                })?;
                let raw_values = flag_val(flags, "--values-json").ok_or_else(|| {
                    "channel excel write-range requires --values-json '<2d-string-array>'"
                        .to_string()
                })?;
                let values: Vec<Vec<String>> = serde_json::from_str(raw_values).map_err(|e| {
                    format!("invalid --values-json (expected 2D string array): {e}")
                })?;
                ChannelRequest::Excel(ExcelOp::WriteRange {
                    workbook: flag_val(flags, "--workbook").map(|s| s.to_string()),
                    sheet: flag_val(flags, "--sheet").map(|s| s.to_string()),
                    range: range.to_string(),
                    values,
                })
            }
            other => return Err(format!("unknown channel excel op '{other}'")),
        },
        "office" | "office_com" => match op {
            "status" => {
                validate_flags(flags, &["--pipe", "--app"], &["--json"], 0)?;
                ChannelRequest::Office(OfficeOp::GetDocumentStatus {
                    app: parse_office_app_flag(flags)?,
                })
            }
            "read" => {
                validate_flags(
                    flags,
                    &["--pipe", "--app", "--document", "--slide", "--max-bytes"],
                    &["--json"],
                    0,
                )?;
                let slide_index = parse_u64_flag(flags, "--slide")?.map(|v| v as u32);
                ChannelRequest::Office(OfficeOp::ReadDocumentText {
                    app: parse_office_app_flag(flags)?,
                    document: flag_val(flags, "--document").map(|s| s.to_string()),
                    slide_index,
                    max_bytes: parse_usize_flag(flags, "--max-bytes")?,
                })
            }
            "replace-text" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--app",
                        "--document",
                        "--find",
                        "--replace",
                        "--consent-token",
                    ],
                    &["--json", "--match-case"],
                    0,
                )?;
                let find = flag_val(flags, "--find")
                    .ok_or_else(|| "channel office replace-text requires --find <S>".to_string())?;
                let replace = flag_val(flags, "--replace").ok_or_else(|| {
                    "channel office replace-text requires --replace <S>".to_string()
                })?;
                ChannelRequest::Office(OfficeOp::ReplaceText {
                    app: parse_office_app_flag(flags)?,
                    document: flag_val(flags, "--document").map(|s| s.to_string()),
                    find: find.to_string(),
                    replace: replace.to_string(),
                    match_case: has_flag(flags, "--match-case"),
                })
            }
            "set-slide-text" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--app",
                        "--document",
                        "--slide",
                        "--shape",
                        "--text",
                        "--consent-token",
                    ],
                    &["--json"],
                    0,
                )?;
                let slide_index = parse_u64_flag(flags, "--slide")?.ok_or_else(|| {
                    "channel office set-slide-text requires --slide <N>".to_string()
                })? as u32;
                let shape_index = parse_u64_flag(flags, "--shape")?.ok_or_else(|| {
                    "channel office set-slide-text requires --shape <N>".to_string()
                })? as u32;
                let text = flag_val(flags, "--text").ok_or_else(|| {
                    "channel office set-slide-text requires --text <T>".to_string()
                })?;
                ChannelRequest::Office(OfficeOp::SetSlideText {
                    app: parse_office_app_flag(flags)?,
                    document: flag_val(flags, "--document").map(|s| s.to_string()),
                    slide_index,
                    shape_index,
                    text: text.to_string(),
                })
            }
            other => return Err(format!("unknown channel office op '{other}'")),
        },
        "cdp" => match op {
            "targets" => {
                validate_flags(flags, &["--pipe", "--port"], &["--json"], 0)?;
                ChannelRequest::Cdp(CdpOp::ListTargets {
                    port: parse_u16_flag(flags, "--port")?,
                })
            }
            "list-frames" | "frames" => {
                validate_flags(flags, &["--pipe", "--port", "--target"], &["--json"], 0)?;
                let target_id = flag_val(flags, "--target").unwrap_or("first").to_string();
                ChannelRequest::Cdp(CdpOp::ListFrames {
                    port: parse_u16_flag(flags, "--port")?,
                    target_id,
                })
            }
            "observe" => {
                validate_flags(
                    flags,
                    &["--pipe", "--port", "--target", "--frame-id", "--max-bytes"],
                    &["--json"],
                    0,
                )?;
                let target_id = flag_val(flags, "--target").unwrap_or("first").to_string();
                ChannelRequest::Cdp(CdpOp::ObserveDom {
                    port: parse_u16_flag(flags, "--port")?,
                    target_id,
                    frame_id: flag_val(flags, "--frame-id").map(|s| s.to_string()),
                    max_bytes: parse_usize_flag(flags, "--max-bytes")?,
                })
            }
            "click" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--port",
                        "--target",
                        "--frame-id",
                        "--input-mode",
                        "--selector",
                        "--consent-token",
                    ],
                    &["--json"],
                    0,
                )?;
                let target_id = flag_val(flags, "--target").unwrap_or("first").to_string();
                let selector = flag_val(flags, "--selector")
                    .ok_or_else(|| "channel cdp click requires --selector <CSS>".to_string())?;
                ChannelRequest::Cdp(CdpOp::ClickSelector {
                    port: parse_u16_flag(flags, "--port")?,
                    target_id,
                    frame_id: flag_val(flags, "--frame-id").map(|s| s.to_string()),
                    selector: selector.to_string(),
                    input_mode: parse_cdp_input_mode_flag(flags)?,
                })
            }
            "set-value" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--port",
                        "--target",
                        "--frame-id",
                        "--input-mode",
                        "--selector",
                        "--value",
                        "--consent-token",
                    ],
                    &["--json"],
                    0,
                )?;
                let target_id = flag_val(flags, "--target").unwrap_or("first").to_string();
                let selector = flag_val(flags, "--selector")
                    .ok_or_else(|| "channel cdp set-value requires --selector <CSS>".to_string())?;
                let value = flag_val(flags, "--value")
                    .ok_or_else(|| "channel cdp set-value requires --value <V>".to_string())?;
                ChannelRequest::Cdp(CdpOp::SetValueSelector {
                    port: parse_u16_flag(flags, "--port")?,
                    target_id,
                    frame_id: flag_val(flags, "--frame-id").map(|s| s.to_string()),
                    selector: selector.to_string(),
                    value: value.to_string(),
                    input_mode: parse_cdp_input_mode_flag(flags)?,
                })
            }
            other => return Err(format!("unknown channel cdp op '{other}'")),
        },
        "browser-ext" | "browser_ext" => match op {
            "tabs" => {
                validate_flags(flags, &["--pipe"], &["--json"], 0)?;
                ChannelRequest::BrowserExt(BrowserExtOp::ListApprovedTabs)
            }
            "observe" => {
                validate_flags(
                    flags,
                    &["--pipe", "--tab-id", "--frame-id", "--max-bytes"],
                    &["--json"],
                    0,
                )?;
                let tab_id = parse_i64_flag(flags, "--tab-id")?.ok_or_else(|| {
                    "channel browser-ext observe requires --tab-id <N>".to_string()
                })?;
                ChannelRequest::BrowserExt(BrowserExtOp::ObserveDom {
                    tab_id,
                    frame_id: parse_non_neg_frame_i64_flag(flags, "--frame-id")?,
                    max_bytes: parse_usize_flag(flags, "--max-bytes")?,
                })
            }
            "click" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--tab-id",
                        "--frame-id",
                        "--selector",
                        "--consent-token",
                    ],
                    &["--json"],
                    0,
                )?;
                let tab_id = parse_i64_flag(flags, "--tab-id")?
                    .ok_or_else(|| "channel browser-ext click requires --tab-id <N>".to_string())?;
                let selector = flag_val(flags, "--selector").ok_or_else(|| {
                    "channel browser-ext click requires --selector <CSS>".to_string()
                })?;
                ChannelRequest::BrowserExt(BrowserExtOp::ClickSelector {
                    tab_id,
                    frame_id: parse_non_neg_frame_i64_flag(flags, "--frame-id")?,
                    selector: selector.to_string(),
                })
            }
            "set-value" => {
                validate_flags(
                    flags,
                    &[
                        "--pipe",
                        "--tab-id",
                        "--frame-id",
                        "--selector",
                        "--value",
                        "--consent-token",
                    ],
                    &["--json"],
                    0,
                )?;
                let tab_id = parse_i64_flag(flags, "--tab-id")?.ok_or_else(|| {
                    "channel browser-ext set-value requires --tab-id <N>".to_string()
                })?;
                let selector = flag_val(flags, "--selector").ok_or_else(|| {
                    "channel browser-ext set-value requires --selector <CSS>".to_string()
                })?;
                let value = flag_val(flags, "--value").ok_or_else(|| {
                    "channel browser-ext set-value requires --value <V>".to_string()
                })?;
                ChannelRequest::BrowserExt(BrowserExtOp::SetValueSelector {
                    tab_id,
                    frame_id: parse_non_neg_frame_i64_flag(flags, "--frame-id")?,
                    selector: selector.to_string(),
                    value: value.to_string(),
                })
            }
            other => return Err(format!("unknown channel browser-ext op '{other}'")),
        },
        other => {
            return Err(format!(
                "unknown channel '{other}' (expected sys|excel|office|cdp|browser-ext)"
            ))
        }
    };
    let consent_token = flag_val(flags, "--consent-token").map(|s| s.to_string());
    Ok(DaemonRequest::ChannelOp(ChannelOpRequest {
        request: req,
        consent_token,
    }))
}

fn parse_optional_window_target(args: &[String]) -> Result<Option<WindowTarget>, String> {
    if let Some(h) = flag_val(args, "--hwnd") {
        Ok(Some(WindowTarget::Hwnd(parse_hwnd(h)?)))
    } else if let Some(t) = flag_val(args, "--title") {
        Ok(Some(WindowTarget::TitleContains(t.to_string())))
    } else if has_flag(args, "--foreground") {
        Ok(Some(WindowTarget::Foreground))
    } else {
        Ok(None)
    }
}

fn parse_roi_flag(args: &[String]) -> Result<Option<Rect>, String> {
    let Some(raw) = flag_val(args, "--roi") else {
        return Ok(None);
    };
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 4 {
        return Err(format!("invalid --roi '{raw}' (expected L,T,R,B)"));
    }
    let left = parts[0]
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("invalid --roi left '{}': {e}", parts[0]))?;
    let top = parts[1]
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("invalid --roi top '{}': {e}", parts[1]))?;
    let right = parts[2]
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("invalid --roi right '{}': {e}", parts[2]))?;
    let bottom = parts[3]
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("invalid --roi bottom '{}': {e}", parts[3]))?;
    if right <= left || bottom <= top {
        return Err(format!(
            "invalid --roi '{raw}' (right must exceed left and bottom must exceed top)"
        ));
    }
    Ok(Some(Rect {
        left,
        top,
        right,
        bottom,
    }))
}

fn parse_point_pair(raw: &str, flag: &str) -> Result<Point, String> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 2 {
        return Err(format!("invalid {flag} '{raw}' (expected X,Y)"));
    }
    let x = parts[0]
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("invalid {flag} x '{}': {e}", parts[0]))?;
    let y = parts[1]
        .trim()
        .parse::<i32>()
        .map_err(|e| format!("invalid {flag} y '{}': {e}", parts[1]))?;
    Ok(Point { x, y })
}

fn parse_points_flag(rest: &[String]) -> Result<Vec<Point>, String> {
    if let Some(raw) = flag_val(rest, "--points") {
        let mut pts = Vec::new();
        for seg in raw.split(';') {
            let trimmed = seg.trim();
            if trimmed.is_empty() {
                continue;
            }
            pts.push(parse_point_pair(trimmed, "--points")?);
        }
        if pts.len() < 2 || pts.len() > 256 {
            return Err(format!(
                "--points requires 2..=256 coordinate pairs (got {})",
                pts.len()
            ));
        }
        return Ok(pts);
    }
    if let (Some(f), Some(t)) = (flag_val(rest, "--from"), flag_val(rest, "--to")) {
        return Ok(vec![
            parse_point_pair(f, "--from")?,
            parse_point_pair(t, "--to")?,
        ]);
    }
    Err("--action drag requires --points \"X1,Y1;X2,Y2\" or both --from X,Y --to X,Y".to_string())
}

fn parse_cli_action_kind(rest: &[String]) -> Result<ActionKind, String> {
    let act_name = flag_val(rest, "--action").ok_or_else(|| {
        "act requires --action <click|double_click|right_click|middle_click|focus|toggle|scroll|set_value|type_text|hotkey|drag|window_close|close_tab>"
            .to_string()
    })?;
    match act_name {
        "click" => Ok(ActionKind::Click),
        "double_click" => Ok(ActionKind::DoubleClick),
        "right_click" => Ok(ActionKind::RightClick),
        "middle_click" => Ok(ActionKind::MiddleClick),
        "focus" => Ok(ActionKind::Focus),
        "toggle" => Ok(ActionKind::Toggle),
        "scroll" => {
            let dx = parse_i64_flag(rest, "--dx")?.unwrap_or(0);
            let dy = parse_i64_flag(rest, "--dy")?.unwrap_or(0);
            let dx_i = i32::try_from(dx).map_err(|_| "--dx out of i32 range".to_string())?;
            let dy_i = i32::try_from(dy).map_err(|_| "--dy out of i32 range".to_string())?;
            if dx_i == 0 && dy_i == 0 {
                return Err(
                    "--action scroll requires non-zero --dx or --dy (120 units = 1 wheel notch)"
                        .to_string(),
                );
            }
            if dx_i.abs() > 2400 || dy_i.abs() > 2400 {
                return Err(format!(
                    "--dx/--dy out of bounds (-2400..=2400): dx={dx_i}, dy={dy_i}"
                ));
            }
            Ok(ActionKind::Scroll { dx: dx_i, dy: dy_i })
        }
        "set_value" => {
            let t = flag_val(rest, "--text")
                .ok_or_else(|| "--action set_value requires --text <VALUE>".to_string())?;
            Ok(ActionKind::SetValue {
                text: t.to_string(),
            })
        }
        "type_text" => {
            let t = flag_val(rest, "--text")
                .ok_or_else(|| "--action type_text requires --text <VALUE>".to_string())?;
            Ok(ActionKind::TypeText {
                text: t.to_string(),
                clear_first: has_flag(rest, "--clear-first"),
            })
        }
        "hotkey" => {
            let chord = flag_val(rest, "--hotkey").ok_or_else(|| {
                "--action hotkey requires --hotkey <CHORD> (note: --key is idempotency_key)"
                    .to_string()
            })?;
            wp_core::hotkey::parse_hotkey(chord).map_err(|e| e.message)?;
            Ok(ActionKind::Hotkey {
                hotkey: chord.to_string(),
            })
        }
        "drag" => {
            let points = parse_points_flag(rest)?;
            let button = match flag_val(rest, "--button") {
                None | Some("left") => MouseButton::Left,
                Some("right") => MouseButton::Right,
                Some("middle") => MouseButton::Middle,
                Some(other) => {
                    return Err(format!(
                        "invalid --button '{other}' (expected left|right|middle)"
                    ))
                }
            };
            Ok(ActionKind::Drag {
                points,
                button,
                step_ms: parse_u64_flag(rest, "--step-ms")?,
                hold_ms: parse_u64_flag(rest, "--hold-ms")?,
                focus_first: has_flag(rest, "--focus-first"),
            })
        }
        other => Err(format!("unknown --action '{other}'")),
    }
}

fn parse_cli_expect(rest: &[String]) -> Option<ExpectCondition> {
    if has_flag(rest, "--expect-any-change") {
        Some(ExpectCondition::AnyUiChange)
    } else {
        flag_val(rest, "--expect-value").map(|v| ExpectCondition::ValueEquals {
            expected: v.to_string(),
        })
    }
}

fn parse_batch_json_str(raw: &str, rest: &[String]) -> Result<DaemonRequest, String> {
    let val: Value = serde_json::from_str(raw).map_err(|e| format!("invalid batch JSON: {e}"))?;
    let wrapped = if val.is_array() {
        serde_json::json!({ "steps": val })
    } else {
        val
    };
    let mut batch_req = mcp::parse_batch_request(&wrapped).map_err(|e| e.message)?;

    if let Some(raw_stop) = flag_val(rest, "--stop-on-error") {
        batch_req.stop_on_error = match raw_stop {
            "true" | "1" => true,
            "false" | "0" => false,
            other => {
                return Err(format!(
                    "invalid --stop-on-error '{other}' (expected true|false)"
                ))
            }
        };
    }
    if let Some(ms) = parse_usize_flag(rest, "--max-steps")? {
        batch_req.max_steps = Some(ms);
    }
    if has_flag(rest, "--skip-delta") {
        batch_req.skip_delta = true;
    }
    if let Some(k) = flag_val(rest, "--key") {
        batch_req.idempotency_key = Some(k.to_string());
    }
    Ok(DaemonRequest::Batch(batch_req))
}

fn parse_wait_for_args(rest: &[String]) -> Result<DaemonRequest, String> {
    let target = parse_optional_window_target(rest)?;
    let timeout_ms = parse_u64_flag(rest, "--timeout-ms")?;

    let condition = if let Some(cond_json) = flag_val(rest, "--condition") {
        let cond_val: Value = serde_json::from_str(cond_json)
            .map_err(|e| format!("invalid --condition JSON: {e}"))?;
        mcp::parse_wait_condition(&cond_val, target.as_ref()).map_err(|e| e.message)?
    } else if let Some(kind) = flag_val(rest, "--kind") {
        let ref_id = flag_val(rest, "--ref-id")
            .or_else(|| flag_val(rest, "--ref"))
            .map(|s| s.to_string());
        let role = flag_val(rest, "--role").map(|s| s.to_string());
        let name_contains = flag_val(rest, "--name").map(|s| s.to_string());
        let automation_id = flag_val(rest, "--id").map(|s| s.to_string());
        let interactive_only = has_flag(rest, "--interactive");
        let has_filter = role.is_some()
            || name_contains.is_some()
            || automation_id.is_some()
            || interactive_only;

        match kind {
            "window_open" => {
                let t = target.clone().ok_or_else(|| {
                    "wait-for --kind window_open requires --hwnd or --title".to_string()
                })?;
                WaitCondition::WindowOpen { target: t }
            }
            "window_closed" => {
                let t = target.clone().ok_or_else(|| {
                    "wait-for --kind window_closed requires --hwnd or --title".to_string()
                })?;
                WaitCondition::WindowClosed { target: t }
            }
            "control_appear" => {
                if !has_filter {
                    return Err(
                        "wait-for --kind control_appear requires at least one of --role, --name, --id, --interactive"
                            .to_string(),
                    );
                }
                WaitCondition::ControlAppear {
                    filter: QueryFilter {
                        role,
                        name_contains,
                        automation_id,
                        interactive_only,
                        limit: None,
                    },
                }
            }
            "control_disappear" => {
                if ref_id.is_none() && !has_filter {
                    return Err(
                        "wait-for --kind control_disappear requires --ref-id or filter flags (--role/--name/--id)"
                            .to_string(),
                    );
                }
                let filter = if has_filter {
                    Some(QueryFilter {
                        role,
                        name_contains,
                        automation_id,
                        interactive_only,
                        limit: None,
                    })
                } else {
                    None
                };
                WaitCondition::ControlDisappear { ref_id, filter }
            }
            "control_enabled" => {
                let r = ref_id.ok_or_else(|| {
                    "wait-for --kind control_enabled requires --ref-id <REF>".to_string()
                })?;
                WaitCondition::ControlEnabled { ref_id: r }
            }
            "value_changed" => {
                let r = ref_id.ok_or_else(|| {
                    "wait-for --kind value_changed requires --ref-id <REF>".to_string()
                })?;
                WaitCondition::ValueChanged {
                    ref_id: r,
                    expected: flag_val(rest, "--value").map(|s| s.to_string()),
                }
            }
            "ui_idle" => {
                let quiet_ms = parse_u64_flag(rest, "--quiet-ms")?.unwrap_or(200);
                WaitCondition::UiIdle { quiet_ms }
            }
            other => {
                return Err(format!(
                    "unknown --kind '{other}' (expected window_open|window_closed|control_appear|control_disappear|control_enabled|value_changed|ui_idle)"
                ))
            }
        }
    } else {
        return Err(
            "wait-for requires either --condition <JSON> or --kind <CONDITION_KIND>".to_string(),
        );
    };

    Ok(DaemonRequest::WaitFor(WaitForRequest {
        target,
        condition,
        timeout_ms,
    }))
}

fn parse_rpc_subcommand(sub: &str, rest: &[String]) -> Result<DaemonRequest, String> {
    match sub {
        "desktop-list" => {
            validate_flags(rest, &["--pipe"], &["--json"], 0)?;
            Ok(DaemonRequest::DesktopList)
        }
        "observe" => {
            validate_flags(
                rest,
                &[
                    "--pipe",
                    "--hwnd",
                    "--title",
                    "--mode",
                    "--max-bytes",
                    "--max-nodes",
                ],
                &["--foreground", "--json"],
                0,
            )?;
            let target = parse_optional_window_target(rest)?.ok_or_else(|| {
                "observe requires --title <SUBSTR>, --hwnd <HEX|DEC>, or --foreground".to_string()
            })?;
            let mode = match flag_val(rest, "--mode") {
                None | Some("full") => ObserveMode::Full,
                Some("diff") => ObserveMode::Diff,
                Some(other) => {
                    return Err(format!("unknown --mode '{other}' (expected full|diff)"))
                }
            };
            Ok(DaemonRequest::Observe {
                target,
                max_bytes: parse_usize_flag(rest, "--max-bytes")?,
                max_nodes: parse_usize_flag(rest, "--max-nodes")?,
                mode,
            })
        }
        "query" => {
            validate_flags(
                rest,
                &[
                    "--pipe",
                    "--snapshot-id",
                    "--role",
                    "--name",
                    "--id",
                    "--limit",
                ],
                &["--interactive", "--json"],
                0,
            )?;
            Ok(DaemonRequest::Query {
                snapshot_id: flag_val(rest, "--snapshot-id").map(|s| s.to_string()),
                filter: QueryFilter {
                    role: flag_val(rest, "--role").map(|s| s.to_string()),
                    name_contains: flag_val(rest, "--name").map(|s| s.to_string()),
                    automation_id: flag_val(rest, "--id").map(|s| s.to_string()),
                    interactive_only: has_flag(rest, "--interactive"),
                    limit: parse_usize_flag(rest, "--limit")?,
                },
            })
        }
        "inspect-visual" => {
            validate_flags(
                rest,
                &[
                    "--pipe",
                    "--hwnd",
                    "--title",
                    "--stage",
                    "--roi",
                    "--max-bytes",
                ],
                &[
                    "--foreground",
                    "--vision",
                    "--caller-supports-vision",
                    "--json",
                ],
                0,
            )?;
            let target = parse_optional_window_target(rest)?.ok_or_else(|| {
                "inspect-visual requires --hwnd <HEX|DEC>, --title <SUBSTR>, or --foreground"
                    .to_string()
            })?;
            let stage = match flag_val(rest, "--stage") {
                None | Some("v1_ocr") => VisualStage::V1Ocr,
                Some("v2_som") => VisualStage::V2Som,
                Some("v4_raw") => VisualStage::V4Raw,
                Some(other) => {
                    return Err(format!(
                        "unknown --stage '{other}' (expected v1_ocr|v2_som|v4_raw)"
                    ))
                }
            };
            let roi = parse_roi_flag(rest)?;
            let caller_supports_vision =
                has_flag(rest, "--vision") || has_flag(rest, "--caller-supports-vision");
            Ok(DaemonRequest::InspectVisual(InspectVisualRequest {
                target,
                stage,
                roi,
                caller_supports_vision,
                max_bytes: parse_usize_flag(rest, "--max-bytes")?,
            }))
        }
        "act" => {
            validate_flags(
                rest,
                &[
                    "--pipe",
                    "--ref",
                    "--hwnd",
                    "--title",
                    "--capture-id",
                    "--mark-id",
                    "--rel-x",
                    "--rel-y",
                    "--patch-px",
                    "--action",
                    "--dx",
                    "--dy",
                    "--text",
                    "--hotkey",
                    "--points",
                    "--from",
                    "--to",
                    "--button",
                    "--step-ms",
                    "--hold-ms",
                    "--wait-closed-ms",
                    "--key",
                    "--settle-ms",
                    "--consent-token",
                    "--expect-value",
                ],
                &[
                    "--foreground",
                    "--clear-first",
                    "--focus-first",
                    "--allow-pointer-fallback",
                    "--force-pointer",
                    "--expect-any-change",
                    "--json",
                ],
                0,
            )?;
            let settle_ms = parse_u64_flag(rest, "--settle-ms")?;
            let wait_closed_ms = parse_u64_flag(rest, "--wait-closed-ms")?;
            let cap_opt = flag_val(rest, "--capture-id");
            let mark_opt = flag_val(rest, "--mark-id");
            let rel_x_opt = flag_val(rest, "--rel-x");
            let rel_y_opt = flag_val(rest, "--rel-y");
            let patch_opt = flag_val(rest, "--patch-px");
            let has_visual = cap_opt.is_some()
                || mark_opt.is_some()
                || rel_x_opt.is_some()
                || rel_y_opt.is_some()
                || patch_opt.is_some();
            if let Some(win_act @ ("window_close" | "close_window" | "close_tab")) =
                flag_val(rest, "--action")
            {
                if has_visual {
                    return Err(format!(
                        "--action {win_act} does not accept --capture-id/--mark-id/--rel-x/--rel-y"
                    ));
                }
                let kind = if win_act == "close_tab" {
                    WindowActionKind::CloseTab
                } else {
                    WindowActionKind::Close
                };
                let target = parse_optional_window_target(rest)?;
                let ref_id = flag_val(rest, "--ref").map(|s| s.to_string());
                if target.is_none() && ref_id.is_none() {
                    return Err(format!(
                        "--action {win_act} requires --hwnd, --title, --foreground, or --ref"
                    ));
                }
                return Ok(DaemonRequest::WindowAction(WindowActionRequest {
                    target,
                    ref_id,
                    action: kind,
                    idempotency_key: flag_val(rest, "--key").map(|s| s.to_string()),
                    consent_token: flag_val(rest, "--consent-token").map(|s| s.to_string()),
                    settle_ms,
                    wait_closed_ms,
                }));
            }
            let action = parse_cli_action_kind(rest)?;
            let expect = parse_cli_expect(rest);
            if has_visual {
                let capture_id = cap_opt
                    .ok_or_else(|| "visual act requires --capture-id <CAP_ID>".to_string())?
                    .to_string();
                let (mark_id, rel_point) =
                    parse_cli_visual_target(mark_opt, rel_x_opt, rel_y_opt, patch_opt)?;
                Ok(DaemonRequest::VisualAct(VisualActRequest {
                    capture_id,
                    mark_id,
                    rel_point,
                    action,
                    idempotency_key: flag_val(rest, "--key").map(|s| s.to_string()),
                    settle_ms,
                    expect,
                    consent_token: flag_val(rest, "--consent-token").map(|s| s.to_string()),
                }))
            } else {
                let ref_id = flag_val(rest, "--ref").ok_or_else(|| {
                    "act requires --ref <eN> or (--capture-id & (--mark-id | --rel-x --rel-y))"
                        .to_string()
                })?;
                Ok(DaemonRequest::Act(ActRequest {
                    ref_id: ref_id.to_string(),
                    action,
                    idempotency_key: flag_val(rest, "--key").map(|s| s.to_string()),
                    allow_pointer_fallback: has_flag(rest, "--allow-pointer-fallback"),
                    expect,
                    settle_ms,
                    consent_token: flag_val(rest, "--consent-token").map(|s| s.to_string()),
                    force_pointer: has_flag(rest, "--force-pointer"),
                }))
            }
        }
        "visual-act" => {
            validate_flags(
                rest,
                &[
                    "--pipe",
                    "--capture-id",
                    "--mark-id",
                    "--rel-x",
                    "--rel-y",
                    "--patch-px",
                    "--action",
                    "--dx",
                    "--dy",
                    "--text",
                    "--hotkey",
                    "--points",
                    "--from",
                    "--to",
                    "--button",
                    "--step-ms",
                    "--hold-ms",
                    "--key",
                    "--settle-ms",
                    "--consent-token",
                    "--expect-value",
                ],
                &[
                    "--clear-first",
                    "--focus-first",
                    "--expect-any-change",
                    "--json",
                ],
                0,
            )?;
            let capture_id = flag_val(rest, "--capture-id")
                .ok_or_else(|| "visual-act requires --capture-id <CAP_ID>".to_string())?
                .to_string();
            let (mark_id, rel_point) = parse_cli_visual_target(
                flag_val(rest, "--mark-id"),
                flag_val(rest, "--rel-x"),
                flag_val(rest, "--rel-y"),
                flag_val(rest, "--patch-px"),
            )?;
            let action = parse_cli_action_kind(rest)?;
            Ok(DaemonRequest::VisualAct(VisualActRequest {
                capture_id,
                mark_id,
                rel_point,
                action,
                idempotency_key: flag_val(rest, "--key").map(|s| s.to_string()),
                settle_ms: parse_u64_flag(rest, "--settle-ms")?,
                expect: parse_cli_expect(rest),
                consent_token: flag_val(rest, "--consent-token").map(|s| s.to_string()),
            }))
        }
        "batch" => {
            validate_flags(
                rest,
                &[
                    "--pipe",
                    "--file",
                    "--stop-on-error",
                    "--max-steps",
                    "--key",
                ],
                &["--stdin", "--skip-delta", "--json"],
                0,
            )?;
            let raw = if let Some(path) = flag_val(rest, "--file") {
                std::fs::read_to_string(path)
                    .map_err(|e| format!("failed to read batch file '{path}': {e}"))?
            } else if has_flag(rest, "--stdin") {
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|e| format!("failed to read batch from stdin: {e}"))?;
                buf
            } else {
                return Err("batch requires --file <PATH> or --stdin".to_string());
            };
            parse_batch_json_str(&raw, rest)
        }
        "wait-for" => {
            validate_flags(
                rest,
                &[
                    "--pipe",
                    "--hwnd",
                    "--title",
                    "--condition",
                    "--kind",
                    "--ref-id",
                    "--ref",
                    "--role",
                    "--name",
                    "--id",
                    "--value",
                    "--quiet-ms",
                    "--timeout-ms",
                ],
                &["--foreground", "--interactive", "--json"],
                0,
            )?;
            parse_wait_for_args(rest)
        }
        "channel" => parse_channel_args(rest),
        "session-control" => {
            validate_flags(rest, &["--pipe"], &["--json"], 1)?;
            let act_str = rest
                .first()
                .filter(|s| !s.starts_with("--"))
                .map(|s| s.as_str())
                .unwrap_or("status");
            let action = match act_str {
                "status" => SessionAction::Status,
                "pause" => SessionAction::Pause,
                "resume" => SessionAction::Resume,
                "shutdown" => SessionAction::Shutdown,
                other => return Err(format!("unknown session-control action '{other}'")),
            };
            Ok(DaemonRequest::SessionControl { action })
        }
        "flight-record" => {
            validate_flags(rest, &["--pipe", "--out"], &["--json"], 1)?;
            let act_str = rest
                .first()
                .filter(|s| !s.starts_with("--"))
                .map(|s| s.as_str())
                .unwrap_or("status");
            let action = match act_str {
                "status" => FlightRecordAction::Status,
                "enable" => FlightRecordAction::Enable,
                "disable" => FlightRecordAction::Disable,
                "export" => FlightRecordAction::Export,
                "clear" => FlightRecordAction::Clear,
                other => return Err(format!("unknown flight-record action '{other}'")),
            };
            let out_path = flag_val(rest, "--out").map(|s| s.to_string());
            Ok(DaemonRequest::FlightRecord { action, out_path })
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn emit_response(resp: &DaemonResponse, as_json: bool) -> i32 {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(resp).unwrap_or_else(|_| "{}".into())
        );
        return match resp {
            DaemonResponse::Error(_) => 1,
            DaemonResponse::Act(r)
                if matches!(
                    r.status,
                    ActionStatus::Refused | ActionStatus::NeedsHuman | ActionStatus::Unknown
                ) =>
            {
                1
            }
            DaemonResponse::Batch(b)
                if matches!(
                    b.status,
                    ActionStatus::Refused | ActionStatus::NeedsHuman | ActionStatus::Unknown
                ) =>
            {
                1
            }
            DaemonResponse::WaitFor(w) if !w.satisfied => 1,
            _ => 0,
        };
    }

    match resp {
        DaemonResponse::DesktopList(wins) => {
            for w in wins {
                let proc_name = if w.process_name.is_empty() {
                    "-"
                } else {
                    w.process_name.as_str()
                };
                let fg_mark = if w.is_foreground { "*" } else { " " };
                println!(
                    "{fg_mark} 0x{:08X} | pid={:<6} | dpi={:<3} ({:<11}) | {:<18} | {:<28} | {}",
                    w.hwnd,
                    w.pid,
                    w.dpi,
                    w.awareness,
                    proc_name.chars().take(18).collect::<String>(),
                    w.class_name.chars().take(28).collect::<String>(),
                    w.title
                );
            }
            0
        }
        DaemonResponse::Observe(obs) => {
            print!("{}", obs.compact_text);
            0
        }
        DaemonResponse::Query(q) => {
            print!("{}", q.compact_text);
            0
        }
        DaemonResponse::Act(r) => {
            println!(
                "status={:?} ref={} epoch={} channel={} detail={}",
                r.status, r.ref_id, r.epoch, r.channel, r.detail
            );
            if let Some(ref w) = r.witness {
                println!(
                    "witness verified={} confidence={:?} settle_ms={} signals={:?}",
                    w.verified, w.confidence, w.settle_elapsed_ms, w.signals
                );
            }
            if let Some(ref delta) = r.delta_compact {
                print!("{delta}");
            }
            if let Some(ref e) = r.error {
                eprintln!("[refused] {e}");
                return 1;
            }
            if matches!(
                r.status,
                ActionStatus::Refused | ActionStatus::NeedsHuman | ActionStatus::Unknown
            ) {
                return 1;
            }
            0
        }
        DaemonResponse::Batch(b) => {
            println!(
                "batch status={:?} completed={}/{} failed_step={:?}",
                b.status, b.completed_steps, b.total_steps, b.failed_step_index
            );
            if let Some(lat) = b.freeze_latency_ms {
                println!("freeze_latency_ms={lat:.2}");
            }
            if let Some(ref delta) = b.delta_compact {
                print!("{delta}");
            }
            if let Some(ref e) = b.error {
                eprintln!("[error] {e}");
                return 1;
            }
            if matches!(
                b.status,
                ActionStatus::Refused | ActionStatus::NeedsHuman | ActionStatus::Unknown
            ) {
                return 1;
            }
            0
        }
        DaemonResponse::WaitFor(w) => {
            println!(
                "wait_for satisfied={} elapsed_ms={} condition={} matched_ref={:?}",
                w.satisfied, w.elapsed_ms, w.condition, w.matched_ref_id
            );
            if let Some(lat) = w.freeze_latency_ms {
                println!("freeze_latency_ms={lat:.2}");
            }
            if let Some(ref e) = w.error {
                eprintln!("[error] {e}");
                return 1;
            }
            if w.satisfied {
                0
            } else {
                1
            }
        }
        DaemonResponse::SessionStatus(st) => {
            println!(
                "daemon_pid={} worker_pid={:?} worker_restarts={} worker_exhausted={} paused={} epoch={} snap={:?} live_refs={} tombstoned={} journal={} takeover={} reason={:?} watched={} profile={} hud={}",
                st.daemon_pid,
                st.worker_pid,
                st.worker_restarts,
                st.worker_exhausted,
                st.paused,
                st.active_epoch,
                st.active_snapshot_id,
                st.live_refs,
                st.tombstoned_refs,
                st.journal_entries,
                st.takeover_active,
                st.takeover_reason,
                st.watched_hwnds,
                st.policy_profile,
                st.hud_enabled
            );
            if let Some(ref mt) = st.takeover_mouse_telemetry {
                if mt.total_samples > 0 {
                    println!(
                        "mouse_telemetry samples={} rel={} abs={} total_manhattan={} max_step={} net=({},{}) flips=({},{}) devs={} window={}ms threshold={}",
                        mt.total_samples,
                        mt.rel_samples,
                        mt.abs_samples,
                        mt.total_manhattan,
                        mt.max_step_manhattan,
                        mt.net_dx,
                        mt.net_dy,
                        mt.sign_flips_x,
                        mt.sign_flips_y,
                        mt.distinct_devices,
                        mt.window_ms,
                        mt.threshold_units
                    );
                }
            }
            0
        }
        DaemonResponse::InspectVisual(v) => {
            println!("{}", v.compact_text);
            0
        }
        DaemonResponse::ChannelOp(c) => {
            println!("{}", c.summary);
            if !c.data.is_null() {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&c.data).unwrap_or_default()
                );
            }
            if c.ok {
                0
            } else {
                1
            }
        }
        DaemonResponse::FlightRecord(fr) => {
            println!(
                "enabled={} events={} taxonomy={:?} exported_path={:?} bytes_written={}",
                fr.enabled, fr.events_count, fr.taxonomy_counts, fr.exported_path, fr.bytes_written
            );
            0
        }
        DaemonResponse::Error(e) => {
            eprintln!("[error] {e}");
            1
        }
    }
}

fn parse_cli_entry<'a>(
    args: &'a [String],
) -> Result<(Option<&'a str>, &'a str, &'a [String]), String> {
    let mut i = 1usize;
    let mut leading_pipe: Option<&'a str> = None;
    while i < args.len() {
        let cur = args[i].as_str();
        if cur == "--pipe" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| "missing value after --pipe".to_string())?;
            if val.starts_with("--") {
                return Err(format!("missing value after --pipe (got flag '{val}')"));
            }
            leading_pipe = Some(val.as_str());
            i += 2;
        } else if let Some(val) = cur.strip_prefix("--pipe=") {
            if val.is_empty() {
                return Err("missing value for --pipe".to_string());
            }
            leading_pipe = Some(val);
            i += 1;
        } else {
            break;
        }
    }
    let sub = args
        .get(i)
        .ok_or_else(|| "missing subcommand after global options".to_string())?;
    Ok((leading_pipe, sub.as_str(), &args[i + 1..]))
}

fn query_free_disk_bytes(path: &std::path::Path) -> Option<u64> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut target = if path.is_dir() {
        path
    } else {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
    };
    while !target.exists() {
        match target.parent() {
            Some(p) if !p.as_os_str().is_empty() => target = p,
            _ => return None,
        }
    }
    let wide = HSTRING::from(target.as_os_str());
    let mut free_avail = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(&wide, Some(&mut free_avail), None, None).ok()?;
    }
    Some(free_avail)
}

fn same_win_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    wp_core::journal::same_path(a, b)
}

fn run_doctor(pipe_name: &str, rest: &[String], as_json: bool) -> i32 {
    use wp_core::journal::{
        describe_journal_files, diagnose_journal, quarantine_journal, DiagnosticCheck,
    };

    if let Err(msg) = validate_flags(
        rest,
        &["--pipe", "--journal"],
        &["--quarantine-journal", "--yes", "--json"],
        0,
    ) {
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": false,
                    "code": "INVALID_REQUEST",
                    "error": msg,
                }))
                .unwrap_or_default()
            );
        } else {
            eprintln!("[error] {msg}");
        }
        return 2;
    }

    let journal_path = flag_val(rest, "--journal")
        .map(PathBuf::from)
        .unwrap_or_else(daemon::default_journal_path);
    let wants_quarantine = has_flag(rest, "--quarantine-journal");
    let confirmed = has_flag(rest, "--yes");

    if wants_quarantine {
        if !confirmed {
            let files: Vec<_> = describe_journal_files(&journal_path)
                .into_iter()
                .filter(|f| f.exists)
                .map(|f| f.path)
                .collect();
            let payload = serde_json::json!({
                "ok": false,
                "quarantine_required_confirmation": true,
                "journal": journal_path.display().to_string(),
                "files_to_move": files,
                "message": "refusing to quarantine journal without --yes; old idempotency_key replay history will be preserved in backup dir and will NOT migrate",
                "command": format!("winpercept doctor --quarantine-journal --journal \"{}\" --yes", journal_path.display()),
            });
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                );
            } else {
                eprintln!("[refused] pass --yes to back up and quarantine journal files:");
                for f in &files {
                    eprintln!("  - {f}");
                }
                eprintln!(
                    "note: old idempotency_key replay history will NOT migrate to the new journal."
                );
                eprintln!(
                    "run: winpercept doctor --quarantine-journal --journal \"{}\" --yes",
                    journal_path.display()
                );
            }
            return 2;
        }
        if let Ok(st) = daemon::probe_daemon_status(pipe_name) {
            let is_match = match st.journal_path.as_deref() {
                Some(active_jp) => same_win_path(&journal_path, std::path::Path::new(active_jp)),
                None => same_win_path(&journal_path, &daemon::default_journal_path()),
            };
            if is_match {
                let msg = format!(
                    "daemon PID {} on {pipe_name} is using journal '{}'; stop it first with 'winpercept session-control shutdown --pipe \"{pipe_name}\"' before quarantining",
                    st.daemon_pid,
                    journal_path.display()
                );
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": false,
                            "code": "JOURNAL_IN_USE",
                            "disposition": "inspect_before_retry",
                            "error": msg,
                            "shutdown_command": format!("winpercept session-control shutdown --pipe \"{pipe_name}\""),
                        }))
                        .unwrap_or_default()
                    );
                } else {
                    eprintln!("[error] JOURNAL_IN_USE: {msg}");
                }
                return 1;
            }
        }
        return match quarantine_journal(&journal_path) {
            Ok(report) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).unwrap_or_default()
                    );
                } else {
                    println!("quarantine ok={}", report.ok);
                    if let Some(dir) = report.backup_dir {
                        println!("backup_dir: {dir}");
                    }
                    for m in report.moved_files {
                        println!("  moved: {m}");
                    }
                    println!("note: {}", report.note);
                }
                0
            }
            Err(e) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&e).unwrap_or_default());
                } else {
                    eprintln!("[error] {e}");
                    if let Some(d) = e.details {
                        eprintln!("[details] {d}");
                    }
                }
                1
            }
        };
    }

    let jdiag = diagnose_journal(&journal_path, true);
    let mut checks = Vec::new();
    let exe_str = env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".into());
    checks.push(DiagnosticCheck::ok(
        "binary",
        format!("winpercept v{} ({exe_str})", env!("CARGO_PKG_VERSION")),
    ));
    checks.extend(jdiag.checks.clone());

    if let Some(free_bytes) = query_free_disk_bytes(&journal_path) {
        let free_mb = free_bytes / (1024 * 1024);
        if free_bytes < 5 * 1024 * 1024 {
            checks.push(DiagnosticCheck::fail(
                "disk_space",
                format!("critically low free disk space: {free_mb} MiB"),
                "free disk space or move journal via --journal <PATH>",
            ));
        } else if free_bytes < 50 * 1024 * 1024 {
            checks.push(DiagnosticCheck::warn(
                "disk_space",
                format!("low free disk space: {free_mb} MiB"),
                "consider freeing space for SQLite WAL growth",
            ));
        } else {
            checks.push(DiagnosticCheck::ok(
                "disk_space",
                format!("{free_mb} MiB free"),
            ));
        }
    }

    let daemon_status = match daemon::probe_daemon_status(pipe_name) {
        Ok(st) => {
            checks.push(DiagnosticCheck::ok(
                "daemon_pipe",
                format!(
                    "connected to {pipe_name} (daemon_pid={} worker_pid={:?} profile={})",
                    st.daemon_pid, st.worker_pid, st.policy_profile
                ),
            ));
            Some(st)
        }
        Err(e) => {
            checks.push(DiagnosticCheck::warn(
                "daemon_pipe",
                format!("no active daemon at {pipe_name} ({})", e.message),
                "normal if idle; next command or 'winpercept daemon' will start it",
            ));
            None
        }
    };

    let failed_checks: Vec<String> = checks
        .iter()
        .filter(|c| c.status == "fail")
        .map(|c| c.name.clone())
        .collect();
    let ok = failed_checks.is_empty();
    let report = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "pipe": pipe_name,
        "journal": jdiag.path,
        "ok": ok,
        "start_blocked_by_failed_checks": failed_checks,
        "files": jdiag.files,
        "checks": checks,
        "daemon_status": daemon_status,
    });

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        println!("winpercept v{}", env!("CARGO_PKG_VERSION"));
        println!("pipe   : {pipe_name}");
        println!("journal: {}", jdiag.path);
        for c in &checks {
            let tag = match c.status.as_str() {
                "ok" => "OK",
                "warn" => "WARN",
                _ => "FAIL",
            };
            println!("[{tag}] {}: {}", c.name, c.message);
            if let Some(ref h) = c.hint {
                println!("      hint: {h}");
            }
        }
    }

    if ok {
        0
    } else {
        1
    }
}

fn main() {
    win::init_process_dpi();

    let args: Vec<String> = env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--worker-mode") {
        if let Err(e) = worker::run_worker_stdio() {
            eprintln!("[wp-worker-mode] fatal: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args
        .get(1)
        .is_some_and(|s| is_native_host_origin_arg(s.as_str()))
    {
        let pipe = native_host::default_ext_pipe_name();
        if let Err(e) = native_host::run_native_host(&pipe) {
            eprintln!("[wp-native-host] fatal: {e}");
            std::process::exit(1);
        }
        return;
    }

    if args.len() <= 1 || has_flag(&args, "--help") || has_flag(&args, "-h") {
        print_help();
        return;
    }
    if args.get(1).map(|s| s.as_str()) == Some("--version")
        || args.get(1).map(|s| s.as_str()) == Some("-V")
    {
        println!("winpercept v{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let (leading_pipe, sub, rest) = match parse_cli_entry(&args) {
        Ok(parsed) => parsed,
        Err(msg) => {
            eprintln!("[error] {msg}");
            print_help();
            std::process::exit(2);
        }
    };
    let pipe_name = flag_val(rest, "--pipe")
        .or(leading_pipe)
        .map(|s| s.to_string())
        .unwrap_or_else(daemon::default_pipe_name);
    let as_json = has_flag(rest, "--json");

    match sub {
        "daemon" => {
            if let Err(msg) = validate_flags(
                rest,
                &[
                    "--pipe",
                    "--journal",
                    "--idle-secs",
                    "--flight-dir",
                    "--allow-read-root",
                    "--allow-write-root",
                    "--profile",
                    "--bridge-dir",
                ],
                &[
                    "--record-failures",
                    "--hud",
                    "--no-hud",
                    "--allow-clipboard-read",
                    "--native-consent",
                ],
                0,
            ) {
                eprintln!("[error] {msg}");
                std::process::exit(2);
            }
            let journal_path = flag_val(rest, "--journal")
                .map(PathBuf::from)
                .unwrap_or_else(daemon::default_journal_path);
            let idle_secs = flag_val(rest, "--idle-secs")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(300);
            let opts = daemon::DaemonRunOptions {
                record_failures: has_flag(rest, "--record-failures"),
                flight_dir: flag_val(rest, "--flight-dir").map(PathBuf::from),
                hud: has_flag(rest, "--hud"),
                no_hud: has_flag(rest, "--no-hud"),
                allow_read_roots: flag_vals(rest, "--allow-read-root"),
                allow_write_roots: flag_vals(rest, "--allow-write-root"),
                allow_clipboard_read: has_flag(rest, "--allow-clipboard-read"),
                profile: flag_val(rest, "--profile").map(|s| s.to_string()),
                native_consent: has_flag(rest, "--native-consent"),
                bridge_dir: flag_val(rest, "--bridge-dir").map(PathBuf::from),
            };
            if let Err(e) =
                daemon::run_daemon_server_with_options(&pipe_name, journal_path, idle_secs, opts)
            {
                eprintln!("[fatal] daemon exited with error: {e}");
                if let Some(ref d) = e.details {
                    eprintln!("[fatal] details: {d}");
                }
                std::process::exit(1);
            }
        }
        "mcp" => {
            if let Err(e) = mcp::run_mcp_stdio(&pipe_name) {
                eprintln!("[fatal] mcp server error: {e}");
                std::process::exit(1);
            }
        }
        "native-host" => {
            if let Err(msg) = validate_flags(rest, &["--pipe"], &[], 0) {
                eprintln!("[error] {msg}");
                std::process::exit(2);
            }
            let ext_pipe = flag_val(rest, "--pipe")
                .or(leading_pipe)
                .map(|s| s.to_string())
                .unwrap_or_else(native_host::default_ext_pipe_name);
            if let Err(e) = native_host::run_native_host(&ext_pipe) {
                eprintln!("[fatal] native-host error: {e}");
                std::process::exit(1);
            }
        }
        "browser-ext" => {
            let action = match rest.first().map(|s| s.as_str()) {
                Some(a) => a,
                None => {
                    eprintln!("[error] browser-ext requires <install|uninstall>");
                    std::process::exit(2);
                }
            };
            let flags = &rest[1..];
            match action {
                "install" => {
                    if let Err(msg) =
                        validate_flags(flags, &["--browser", "--extension-id"], &["--json"], 0)
                    {
                        eprintln!("[error] {msg}");
                        std::process::exit(2);
                    }
                    let browser = match flag_val(flags, "--browser") {
                        Some(b) => b,
                        None => {
                            eprintln!(
                                "[error] browser-ext install requires --browser <edge|chrome>"
                            );
                            std::process::exit(2);
                        }
                    };
                    let ext_id = match flag_val(flags, "--extension-id") {
                        Some(id) => id,
                        None => {
                            eprintln!(
                                "[error] browser-ext install requires --extension-id <32-char-id>"
                            );
                            std::process::exit(2);
                        }
                    };
                    match native_host::install_native_host(browser, ext_id) {
                        Ok(manifest) => {
                            if as_json {
                                println!(
                                    "{}",
                                    serde_json::to_string_pretty(&serde_json::json!({
                                        "ok": true,
                                        "action": "install",
                                        "host": native_host::NATIVE_HOST_NAME,
                                        "browser": browser,
                                        "manifest": manifest.display().to_string(),
                                    }))
                                    .unwrap_or_default()
                                );
                            } else {
                                println!(
                                    "installed {} for {browser}: {}",
                                    native_host::NATIVE_HOST_NAME,
                                    manifest.display()
                                );
                            }
                        }
                        Err(e) => {
                            eprintln!("[error] {e}");
                            std::process::exit(1);
                        }
                    }
                }
                "uninstall" => {
                    if let Err(msg) = validate_flags(flags, &["--browser"], &["--json"], 0) {
                        eprintln!("[error] {msg}");
                        std::process::exit(2);
                    }
                    let browser = match flag_val(flags, "--browser") {
                        Some(b) => b,
                        None => {
                            eprintln!(
                                "[error] browser-ext uninstall requires --browser <edge|chrome>"
                            );
                            std::process::exit(2);
                        }
                    };
                    match native_host::uninstall_native_host(browser) {
                        Ok(()) => {
                            if as_json {
                                println!(
                                    "{}",
                                    serde_json::to_string_pretty(&serde_json::json!({
                                        "ok": true,
                                        "action": "uninstall",
                                        "host": native_host::NATIVE_HOST_NAME,
                                        "browser": browser,
                                    }))
                                    .unwrap_or_default()
                                );
                            } else {
                                println!(
                                    "uninstalled {} for {browser}",
                                    native_host::NATIVE_HOST_NAME
                                );
                            }
                        }
                        Err(e) => {
                            eprintln!("[error] {e}");
                            std::process::exit(1);
                        }
                    }
                }
                other => {
                    eprintln!(
                        "[error] unknown browser-ext action '{other}' (expected install|uninstall)"
                    );
                    std::process::exit(2);
                }
            }
        }
        "doctor" => {
            std::process::exit(run_doctor(&pipe_name, rest, as_json));
        }
        "desktop-list" | "observe" | "query" | "inspect-visual" | "act" | "visual-act"
        | "batch" | "wait-for" | "channel" | "session-control" | "flight-record" => {
            let req = match parse_rpc_subcommand(sub, rest) {
                Ok(r) => r,
                Err(msg) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "ok": false,
                                "code": "INVALID_ARGUMENT",
                                "error": msg,
                            }))
                            .unwrap_or_default()
                        );
                    } else {
                        eprintln!("[error] {msg}");
                    }
                    std::process::exit(2);
                }
            };
            match daemon::call_or_spawn_daemon(&pipe_name, &req) {
                Ok(r) => std::process::exit(emit_response(&r, as_json)),
                Err(e) => {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
        }
        other => {
            eprintln!("[error] unknown subcommand '{other}'");
            print_help();
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cli_observe_mode_and_act_phase2_flags() {
        let obs = parse_rpc_subcommand(
            "observe",
            &vec_args(&["--title", "Trap", "--mode", "diff", "--max-bytes", "1200"]),
        )
        .unwrap();
        assert!(matches!(
            obs,
            DaemonRequest::Observe {
                mode: ObserveMode::Diff,
                max_bytes: Some(1200),
                ..
            }
        ));

        let bad_mode =
            parse_rpc_subcommand("observe", &vec_args(&["--hwnd", "0x10", "--mode", "bogus"]));
        assert!(bad_mode.is_err());

        let act = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--ref",
                "e4",
                "--action",
                "set_value",
                "--text",
                "abc",
                "--consent-token",
                "snap_1:e4:set_value",
                "--force-pointer",
                "--settle-ms",
                "450",
                "--expect-value",
                "abc",
            ]),
        )
        .unwrap();
        match act {
            DaemonRequest::Act(r) => {
                assert_eq!(r.ref_id, "e4");
                assert_eq!(r.consent_token.as_deref(), Some("snap_1:e4:set_value"));
                assert!(r.force_pointer);
                assert_eq!(r.settle_ms, Some(450));
                assert_eq!(
                    r.expect,
                    Some(ExpectCondition::ValueEquals {
                        expected: "abc".into()
                    })
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn cli_wait_for_kind_and_condition_parsing() {
        let wf1 = parse_rpc_subcommand(
            "wait-for",
            &vec_args(&[
                "--kind",
                "value_changed",
                "--ref-id",
                "e9",
                "--value",
                "Ready",
                "--hwnd",
                "0x2A",
                "--timeout-ms",
                "2500",
            ]),
        )
        .unwrap();
        match wf1 {
            DaemonRequest::WaitFor(w) => {
                assert_eq!(w.target, Some(WindowTarget::Hwnd(42)));
                assert_eq!(w.timeout_ms, Some(2500));
                assert_eq!(
                    w.condition,
                    WaitCondition::ValueChanged {
                        ref_id: "e9".into(),
                        expected: Some("Ready".into())
                    }
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        let wf2 = parse_rpc_subcommand(
            "wait-for",
            &vec_args(&[
                "--kind",
                "control_appear",
                "--role",
                "button",
                "--name",
                "Save",
            ]),
        )
        .unwrap();
        assert!(matches!(
            wf2,
            DaemonRequest::WaitFor(WaitForRequest {
                condition: WaitCondition::ControlAppear { .. },
                ..
            })
        ));

        let wf3 = parse_rpc_subcommand(
            "wait-for",
            &vec_args(&[
                "--condition",
                r#"{"kind":"ui_idle","quiet_ms":180}"#,
                "--title",
                "Notepad",
            ]),
        )
        .unwrap();
        match wf3 {
            DaemonRequest::WaitFor(w) => {
                assert_eq!(
                    w.target,
                    Some(WindowTarget::TitleContains("Notepad".into()))
                );
                assert_eq!(w.condition, WaitCondition::UiIdle { quiet_ms: 180 });
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn cli_batch_json_parsing_with_overrides() {
        let req = parse_batch_json_str(
            r#"[{"type":"act","ref_id":"e1","action":"click"},{"type":"wait_for","condition":{"kind":"ui_idle"}}]"#,
            &vec_args(&["--stop-on-error", "false", "--max-steps", "8", "--key", "b-1"]),
        )
        .unwrap();
        match req {
            DaemonRequest::Batch(b) => {
                assert_eq!(b.steps.len(), 2);
                assert!(!b.stop_on_error);
                assert_eq!(b.max_steps, Some(8));
                assert_eq!(b.idempotency_key.as_deref(), Some("b-1"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn cli_channel_subcommand_parsing() {
        let sys_req = parse_rpc_subcommand(
            "channel",
            &vec_args(&["sys", "tail", "--path", "app.log", "--max-bytes", "512"]),
        )
        .unwrap();
        assert!(matches!(
            sys_req,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Sys(SysOp::ReadFileTail { .. }),
                consent_token: None,
            })
        ));

        let xl_req = parse_rpc_subcommand(
            "channel",
            &vec_args(&[
                "excel",
                "write-cell",
                "--sheet",
                "S1",
                "--cell",
                "B2",
                "--value",
                "42",
                "--consent-token",
                "channel:excel:write_cell:S1:B2",
            ]),
        )
        .unwrap();
        assert!(matches!(
            xl_req,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Excel(ExcelOp::WriteCell { .. }),
                consent_token: Some(ref tok),
            }) if tok == "channel:excel:write_cell:S1:B2"
        ));

        let cdp_req = parse_rpc_subcommand(
            "channel",
            &vec_args(&[
                "cdp",
                "click",
                "--port",
                "9222",
                "--target",
                "first",
                "--selector",
                "#btn",
                "--consent-token",
                "channel:cdp:click_selector:9222:first:#btn",
            ]),
        )
        .unwrap();
        assert!(matches!(
            cdp_req,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Cdp(CdpOp::ClickSelector { .. }),
                consent_token: Some(ref tok),
            }) if tok == "channel:cdp:click_selector:9222:first:#btn"
        ));

        let daemon_args = vec_args(&[
            "--allow-read-root",
            r"C:\safe\one",
            "--allow-read-root",
            r"C:\safe\two",
            "--allow-clipboard-read",
        ]);
        assert_eq!(
            flag_vals(&daemon_args, "--allow-read-root"),
            vec![r"C:\safe\one".to_string(), r"C:\safe\two".to_string()]
        );
        assert!(has_flag(&daemon_args, "--allow-clipboard-read"));
    }

    #[test]
    fn cli_inspect_visual_and_visual_act_parsing() {
        let vis = parse_rpc_subcommand(
            "inspect-visual",
            &vec_args(&[
                "--hwnd",
                "0x100",
                "--stage",
                "v2_som",
                "--roi",
                "10,20,310,220",
                "--vision",
                "--max-bytes",
                "1500",
            ]),
        )
        .unwrap();
        match vis {
            DaemonRequest::InspectVisual(r) => {
                assert_eq!(r.target, WindowTarget::Hwnd(0x100));
                assert_eq!(r.stage, VisualStage::V2Som);
                assert_eq!(
                    r.roi,
                    Some(Rect {
                        left: 10,
                        top: 20,
                        right: 310,
                        bottom: 220
                    })
                );
                assert!(r.caller_supports_vision);
                assert_eq!(r.max_bytes, Some(1500));
            }
            other => panic!("unexpected: {other:?}"),
        }

        let va = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--capture-id",
                "cap_1_100",
                "--mark-id",
                "v3",
                "--action",
                "click",
                "--expect-any-change",
                "--consent-token",
                "cap_1_100:v3:click",
            ]),
        )
        .unwrap();
        match va {
            DaemonRequest::VisualAct(r) => {
                assert_eq!(r.capture_id, "cap_1_100");
                assert_eq!(r.mark_id.as_deref(), Some("v3"));
                assert_eq!(r.action, ActionKind::Click);
                assert_eq!(r.expect, Some(ExpectCondition::AnyUiChange));
                assert_eq!(r.consent_token.as_deref(), Some("cap_1_100:v3:click"));
            }
            other => panic!("unexpected: {other:?}"),
        }

        let va2 = parse_rpc_subcommand(
            "visual-act",
            &vec_args(&[
                "--capture-id",
                "cap_2_100",
                "--mark-id",
                "v1",
                "--action",
                "toggle",
            ]),
        )
        .unwrap();
        assert!(matches!(
            va2,
            DaemonRequest::VisualAct(VisualActRequest {
                action: ActionKind::Toggle,
                ..
            })
        ));
    }

    #[test]
    fn cli_flight_record_subcommand_parsing() {
        let st = parse_rpc_subcommand("flight-record", &vec_args(&["status"])).unwrap();
        assert!(matches!(
            st,
            DaemonRequest::FlightRecord {
                action: FlightRecordAction::Status,
                out_path: None
            }
        ));

        let ex = parse_rpc_subcommand(
            "flight-record",
            &vec_args(&["export", "--out", "flight.zip", "--json"]),
        )
        .unwrap();
        assert!(matches!(
            ex,
            DaemonRequest::FlightRecord {
                action: FlightRecordAction::Export,
                out_path: Some(ref p)
            } if p == "flight.zip"
        ));
    }

    #[test]
    fn cli_foreground_flag_parsing() {
        let obs = parse_rpc_subcommand("observe", &vec_args(&["--foreground"])).unwrap();
        assert!(matches!(
            obs,
            DaemonRequest::Observe {
                target: WindowTarget::Foreground,
                ..
            }
        ));
        let vis = parse_rpc_subcommand("inspect-visual", &vec_args(&["--foreground"])).unwrap();
        assert!(matches!(
            vis,
            DaemonRequest::InspectVisual(InspectVisualRequest {
                target: WindowTarget::Foreground,
                ..
            })
        ));
    }

    #[test]
    fn cli_accepts_global_pipe_before_subcommand() {
        let args = vec_args(&[
            "winpercept.exe",
            "--pipe",
            r"\\.\pipe\wp-a",
            "observe",
            "--foreground",
        ]);
        let (lead, sub, rest) = parse_cli_entry(&args).unwrap();
        assert_eq!(lead, Some(r"\\.\pipe\wp-a"));
        assert_eq!(sub, "observe");
        assert_eq!(rest, &vec_args(&["--foreground"])[..]);

        let eq_args = vec_args(&[
            "winpercept.exe",
            r"--pipe=\\.\pipe\wp-eq",
            "doctor",
            "--json",
        ]);
        let (lead2, sub2, rest2) = parse_cli_entry(&eq_args).unwrap();
        assert_eq!(lead2, Some(r"\\.\pipe\wp-eq"));
        assert_eq!(sub2, "doctor");
        assert_eq!(rest2, &vec_args(&["--json"])[..]);

        let bad = vec_args(&["winpercept.exe", "--pipe"]);
        assert!(parse_cli_entry(&bad).is_err());
        let bad2 = vec_args(&["winpercept.exe", "--pipe", "--json"]);
        assert!(parse_cli_entry(&bad2).is_err());
        let bad3 = vec_args(&["winpercept.exe", "--pipe=", "doctor"]);
        assert!(parse_cli_entry(&bad3).is_err());
    }

    #[test]
    fn cli_flag_validation_and_equals_form() {
        assert_eq!(flag_val(&vec_args(&["--text=a=b"]), "--text"), Some("a=b"));
        assert_eq!(
            flag_val(&vec_args(&["--journal", "--json"]), "--journal"),
            None
        );

        let vflags = ["--pipe", "--journal"];
        let bflags = ["--quarantine-journal", "--yes", "--json"];
        assert!(validate_flags(
            &vec_args(&[r"--journal=C:\x\j.db", "--json"]),
            &vflags,
            &bflags,
            0
        )
        .is_ok());
        assert!(validate_flags(&vec_args(&["--journal", "--json"]), &vflags, &bflags, 0).is_err());
        assert!(validate_flags(
            &vec_args(&["--definitely-unknown", "--json"]),
            &vflags,
            &bflags,
            0
        )
        .is_err());
        assert!(validate_flags(&vec_args(&["--json=true"]), &vflags, &bflags, 0).is_err());
        assert!(validate_flags(&vec_args(&["--journal="]), &vflags, &bflags, 0).is_err());
        assert!(validate_flags(&vec_args(&["extra-pos"]), &vflags, &bflags, 0).is_err());
    }

    #[test]
    fn cli_rpc_strict_flags_and_excel_write_range() {
        assert!(parse_rpc_subcommand("desktop-list", &vec_args(&["--unknown"])).is_err());
        assert!(parse_rpc_subcommand("observe", &vec_args(&["--forground"])).is_err());
        assert!(parse_rpc_subcommand(
            "act",
            &vec_args(&["--ref", "e1", "--action", "click", "--bogus"])
        )
        .is_err());
        assert!(parse_rpc_subcommand("batch", &vec_args(&["--stdin", "--bogus"])).is_err());
        assert!(
            parse_rpc_subcommand("session-control", &vec_args(&["status", "--bogus"])).is_err()
        );
        assert!(parse_rpc_subcommand(
            "channel",
            &vec_args(&["sys", "stat", "--path", "a", "--bogus"])
        )
        .is_err());

        let wr = parse_rpc_subcommand(
            "channel",
            &vec_args(&[
                "excel",
                "write-range",
                "--workbook",
                r"C:\Temp\demo.xlsx",
                "--sheet",
                "WPTest",
                "--range",
                "A1:B2",
                "--values-json",
                r#"[["a","1"],["b","2"]]"#,
                "--consent-token",
                "tok",
            ]),
        )
        .unwrap();
        assert!(matches!(
            wr,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Excel(ExcelOp::WriteRange {
                    workbook: Some(ref wb),
                    sheet: Some(ref sh),
                    range: ref rng,
                    ref values,
                }),
                consent_token: Some(ref tok),
            }) if wb == r"C:\Temp\demo.xlsx"
                && sh == "WPTest"
                && rng == "A1:B2"
                && values.len() == 2
                && tok == "tok"
        ));

        assert!(parse_rpc_subcommand(
            "channel",
            &vec_args(&[
                "excel",
                "write-range",
                "--range",
                "A1:B1",
                "--values-json",
                "not-json"
            ])
        )
        .is_err());
    }

    #[test]
    fn cli_parse_type_text_hotkey_drag_and_window_actions() {
        let tt = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--ref",
                "e1",
                "--action",
                "type_text",
                "--text",
                "abc",
                "--clear-first",
            ]),
        )
        .unwrap();
        assert!(matches!(
            tt,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::TypeText { ref text, clear_first: true },
                ..
            }) if text == "abc"
        ));

        let hk = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--ref",
                "e2",
                "--action",
                "hotkey",
                "--hotkey",
                "Shift+Delete",
                "--key",
                "idem-hk-1",
            ]),
        )
        .unwrap();
        assert!(matches!(
            hk,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::Hotkey { ref hotkey },
                idempotency_key: Some(ref k),
                ..
            }) if hotkey == "Shift+Delete" && k == "idem-hk-1"
        ));

        let dr = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--ref",
                "e3",
                "--action",
                "drag",
                "--points",
                "10,20;50,40;90,80",
                "--button",
                "left",
                "--step-ms",
                "10",
                "--hold-ms",
                "15",
                "--focus-first",
                "--allow-pointer-fallback",
            ]),
        )
        .unwrap();
        assert!(matches!(
            dr,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::Drag { ref points, step_ms: Some(10), hold_ms: Some(15), focus_first: true, .. },
                ..
            }) if points.len() == 3
        ));

        let dr_ft = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--ref",
                "e3",
                "--action",
                "drag",
                "--from",
                "1,2",
                "--to",
                "30,40",
                "--allow-pointer-fallback",
            ]),
        )
        .unwrap();
        assert!(matches!(
            dr_ft,
            DaemonRequest::Act(ActRequest {
                action: ActionKind::Drag { ref points, .. },
                ..
            }) if points.len() == 2
        ));

        let wc = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--hwnd",
                "0x100",
                "--action",
                "window_close",
                "--wait-closed-ms",
                "700",
            ]),
        )
        .unwrap();
        assert!(matches!(
            wc,
            DaemonRequest::WindowAction(WindowActionRequest {
                target: Some(WindowTarget::Hwnd(0x100)),
                action: WindowActionKind::Close,
                wait_closed_ms: Some(700),
                ..
            })
        ));

        let ct = parse_rpc_subcommand("act", &vec_args(&["--foreground", "--action", "close_tab"]))
            .unwrap();
        assert!(matches!(
            ct,
            DaemonRequest::WindowAction(WindowActionRequest {
                target: Some(WindowTarget::Foreground),
                action: WindowActionKind::CloseTab,
                ..
            })
        ));

        assert!(parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--ref",
                "e1",
                "--action",
                "hotkey",
                "--hotkey",
                "unknownkey"
            ])
        )
        .is_err());
        assert!(parse_rpc_subcommand(
            "act",
            &vec_args(&["--ref", "e1", "--action", "drag", "--points", "10,20"])
        )
        .is_err());
        assert!(parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--capture-id",
                "c1",
                "--mark-id",
                "m1",
                "--action",
                "window_close"
            ])
        )
        .is_err());
    }

    #[test]
    fn cli_stage3_cdp_and_browser_ext_args() {
        assert!(is_native_host_origin_arg(
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/"
        ));
        assert!(!is_native_host_origin_arg("observe"));

        let lf = parse_channel_args(&vec_args(&[
            "cdp",
            "list-frames",
            "--port",
            "9333",
            "--target",
            "T1",
        ]))
        .unwrap();
        assert!(matches!(
            lf,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Cdp(CdpOp::ListFrames {
                    port: Some(9333),
                    ref target_id
                }),
                ..
            }) if target_id == "T1"
        ));

        let clk = parse_channel_args(&vec_args(&[
            "cdp",
            "click",
            "--target",
            "T1",
            "--frame-id",
            "F1",
            "--input-mode",
            "synthetic_dom",
            "--selector",
            "#go",
        ]))
        .unwrap();
        assert!(matches!(
            clk,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Cdp(CdpOp::ClickSelector {
                    ref frame_id,
                    input_mode: CdpInputMode::SyntheticDom,
                    ..
                }),
                ..
            }) if frame_id.as_deref() == Some("F1")
        ));

        let sv = parse_channel_args(&vec_args(&[
            "cdp",
            "set-value",
            "--target",
            "T1",
            "--selector",
            "#q",
            "--value",
            "hi",
        ]))
        .unwrap();
        assert!(matches!(
            sv,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Cdp(CdpOp::SetValueSelector {
                    input_mode: CdpInputMode::TrustedInput,
                    ..
                }),
                ..
            })
        ));
        assert!(parse_channel_args(&vec_args(&[
            "cdp",
            "click",
            "--target",
            "T1",
            "--input-mode",
            "bogus",
            "--selector",
            "#go",
        ]))
        .is_err());

        let tabs = parse_channel_args(&vec_args(&["browser-ext", "tabs"])).unwrap();
        assert!(matches!(
            tabs,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::BrowserExt(BrowserExtOp::ListApprovedTabs),
                ..
            })
        ));
        let obs = parse_channel_args(&vec_args(&[
            "browser-ext",
            "observe",
            "--tab-id",
            "7",
            "--frame-id",
            "2",
            "--max-bytes",
            "1024",
        ]))
        .unwrap();
        assert!(matches!(
            obs,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::BrowserExt(BrowserExtOp::ObserveDom {
                    tab_id: 7,
                    frame_id: Some(2),
                    max_bytes: Some(1024),
                }),
                ..
            })
        ));
        assert!(parse_channel_args(&vec_args(&[
            "browser-ext",
            "click",
            "--tab-id",
            "7",
            "--frame-id=-1",
            "--selector",
            "#ok",
        ]))
        .is_err());

        let wf = parse_channel_args(&vec_args(&[
            "sys",
            "write-file",
            "--path",
            r"C:\work\note.txt",
            "--content",
            "abc",
            "--create-if-missing",
        ]))
        .unwrap();
        assert!(matches!(
            wf,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Sys(SysOp::WriteFileText {
                    create_if_missing: true,
                    ..
                }),
                ..
            })
        ));
        let off = parse_channel_args(&vec_args(&[
            "office",
            "set-slide-text",
            "--app",
            "wps_presentation",
            "--document",
            r"C:\work\deck.pptx",
            "--slide",
            "2",
            "--shape",
            "1",
            "--text",
            "Title",
        ]))
        .unwrap();
        assert!(matches!(
            off,
            DaemonRequest::ChannelOp(ChannelOpRequest {
                request: ChannelRequest::Office(OfficeOp::SetSlideText {
                    app: OfficeAppKind::WpsPresentation,
                    slide_index: 2,
                    shape_index: 1,
                    ..
                }),
                ..
            })
        ));
        let rel = parse_rpc_subcommand(
            "act",
            &vec_args(&[
                "--capture-id",
                "cap_1_2",
                "--rel-x",
                "0.25",
                "--rel-y",
                "0.75",
                "--patch-px",
                "32",
                "--action",
                "click",
            ]),
        )
        .unwrap();
        assert!(matches!(
            rel,
            DaemonRequest::VisualAct(VisualActRequest {
                mark_id: None,
                rel_point: Some(RelativePoint {
                    x_norm,
                    y_norm,
                    patch_px: Some(32),
                }),
                ..
            }) if (x_norm - 0.25).abs() < 1e-6 && (y_norm - 0.75).abs() < 1e-6
        ));
        assert!(parse_rpc_subcommand(
            "visual-act",
            &vec_args(&[
                "--capture-id",
                "cap_1_2",
                "--mark-id",
                "v1",
                "--rel-x",
                "0.5",
                "--rel-y",
                "0.5",
                "--action",
                "click",
            ]),
        )
        .is_err());
        assert!(parse_rpc_subcommand(
            "visual-act",
            &vec_args(&[
                "--capture-id",
                "cap_1_2",
                "--rel-x",
                "1.5",
                "--rel-y",
                "0.5",
                "--action",
                "click",
            ]),
        )
        .is_err());
    }
}
