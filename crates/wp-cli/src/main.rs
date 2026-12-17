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

mod daemon;
mod mcp;
mod win;
mod worker;

use serde_json::Value;
use std::env;
use std::io::Read;
use std::path::PathBuf;
use wp_core::error::ActionStatus;
use wp_core::protocol::{
    ActRequest, ActionKind, DaemonRequest, DaemonResponse, ExpectCondition, ObserveMode,
    QueryFilter, SessionAction, WaitCondition, WaitForRequest, WindowTarget,
};

fn print_help() {
    println!(
        "\
winpercept v{} — Fail-closed Windows AI perception runtime (zero screenshots by default)

USAGE:
  winpercept desktop-list [--json]
  winpercept observe (--title <SUBSTR> | --hwnd <HEX|DEC>) [--mode <full|diff>] [--max-bytes N] [--max-nodes N] [--json]
  winpercept query [--role R] [--name S] [--id AID] [--interactive] [--snapshot-id ID] [--limit N] [--json]
  winpercept act --ref <eN> --action <click|double_click|focus|toggle|set_value> [--text T] [--key K] [--allow-pointer-fallback] [--force-pointer] [--settle-ms MS] [--consent-token TOKEN] [--expect-value VAL] [--json]
  winpercept batch (--file <PATH> | --stdin) [--stop-on-error <true|false>] [--max-steps N] [--key K] [--json]
  winpercept wait-for (--condition <JSON> | --kind <window_open|window_closed|control_appear|control_disappear|control_enabled|value_changed|ui_idle>) [--hwnd <HEX|DEC>] [--title <STR>] [--ref-id <REF>] [--role R] [--name S] [--id AID] [--interactive] [--value <STR>] [--quiet-ms MS] [--timeout-ms MS] [--json]
  winpercept session-control <status|pause|resume|shutdown> [--json]
  winpercept daemon [--pipe NAME] [--journal PATH] [--idle-secs N]
  winpercept mcp [--pipe NAME]
  winpercept doctor [--pipe NAME]
",
        env!("CARGO_PKG_VERSION")
    );
}

fn flag_val<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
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

fn parse_optional_window_target(args: &[String]) -> Result<Option<WindowTarget>, String> {
    if let Some(h) = flag_val(args, "--hwnd") {
        Ok(Some(WindowTarget::Hwnd(parse_hwnd(h)?)))
    } else if let Some(t) = flag_val(args, "--title") {
        Ok(Some(WindowTarget::TitleContains(t.to_string())))
    } else {
        Ok(None)
    }
}

fn parse_batch_json_str(raw: &str, rest: &[String]) -> Result<DaemonRequest, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid batch JSON: {e}"))?;
    let wrapped = if val.is_array() {
        serde_json::json!({ "steps": val })
    } else {
        val
    };
    let mut batch_req =
        mcp::parse_batch_request(&wrapped).map_err(|e| e.message)?;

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
        "desktop-list" => Ok(DaemonRequest::DesktopList),
        "observe" => {
            let target = parse_optional_window_target(rest)?.ok_or_else(|| {
                "observe requires --title <SUBSTR> or --hwnd <HEX|DEC>".to_string()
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
        "query" => Ok(DaemonRequest::Query {
            snapshot_id: flag_val(rest, "--snapshot-id").map(|s| s.to_string()),
            filter: QueryFilter {
                role: flag_val(rest, "--role").map(|s| s.to_string()),
                name_contains: flag_val(rest, "--name").map(|s| s.to_string()),
                automation_id: flag_val(rest, "--id").map(|s| s.to_string()),
                interactive_only: has_flag(rest, "--interactive"),
                limit: parse_usize_flag(rest, "--limit")?,
            },
        }),
        "act" => {
            let ref_id = flag_val(rest, "--ref")
                .ok_or_else(|| "act requires --ref <eN>".to_string())?;
            let act_name = flag_val(rest, "--action").ok_or_else(|| {
                "act requires --action <click|double_click|focus|toggle|set_value>".to_string()
            })?;
            let action = match act_name {
                "click" => ActionKind::Click,
                "double_click" => ActionKind::DoubleClick,
                "focus" => ActionKind::Focus,
                "toggle" => ActionKind::Toggle,
                "set_value" => {
                    let t = flag_val(rest, "--text")
                        .ok_or_else(|| "--action set_value requires --text <VALUE>".to_string())?;
                    ActionKind::SetValue {
                        text: t.to_string(),
                    }
                }
                other => return Err(format!("unknown --action '{other}'")),
            };
            let settle_ms = parse_u64_flag(rest, "--settle-ms")?;
            let expect = flag_val(rest, "--expect-value").map(|v| ExpectCondition::ValueEquals {
                expected: v.to_string(),
            });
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
        "batch" => {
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
        "wait-for" => parse_wait_for_args(rest),
        "session-control" => {
            let act_str = rest.first().map(|s| s.as_str()).unwrap_or("status");
            let action = match act_str {
                "status" => SessionAction::Status,
                "pause" => SessionAction::Pause,
                "resume" => SessionAction::Resume,
                "shutdown" => SessionAction::Shutdown,
                other => return Err(format!("unknown session-control action '{other}'")),
            };
            Ok(DaemonRequest::SessionControl { action })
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
                println!(
                    "0x{:08X} | pid={:<6} | dpi={:<3} ({:<11}) | {:<18} | {:<28} | {}",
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
            if w.satisfied { 0 } else { 1 }
        }
        DaemonResponse::SessionStatus(st) => {
            println!(
                "daemon_pid={} paused={} epoch={} snap={:?} live_refs={} tombstoned={} journal={} takeover={} reason={:?} watched={} profile={}",
                st.daemon_pid,
                st.paused,
                st.active_epoch,
                st.active_snapshot_id,
                st.live_refs,
                st.tombstoned_refs,
                st.journal_entries,
                st.takeover_active,
                st.takeover_reason,
                st.watched_hwnds,
                st.policy_profile
            );
            0
        }
        DaemonResponse::Error(e) => {
            eprintln!("[error] {e}");
            1
        }
    }
}

fn main() {
    win::init_process_dpi();

    let args: Vec<String> = env::args().collect();
    if args.len() <= 1 || has_flag(&args, "--help") || has_flag(&args, "-h") {
        print_help();
        return;
    }

    let sub = args[1].as_str();
    let rest = &args[2..];
    let pipe_name = flag_val(rest, "--pipe")
        .map(|s| s.to_string())
        .unwrap_or_else(daemon::default_pipe_name);
    let as_json = has_flag(rest, "--json");

    match sub {
        "daemon" => {
            let journal_path = flag_val(rest, "--journal")
                .map(PathBuf::from)
                .unwrap_or_else(daemon::default_journal_path);
            let idle_secs = flag_val(rest, "--idle-secs")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(300);
            if let Err(e) = daemon::run_daemon_server(&pipe_name, journal_path, idle_secs) {
                eprintln!("[fatal] daemon exited with error: {e}");
                std::process::exit(1);
            }
        }
        "mcp" => {
            if let Err(e) = mcp::run_mcp_stdio(&pipe_name) {
                eprintln!("[fatal] mcp server error: {e}");
                std::process::exit(1);
            }
        }
        "doctor" => {
            println!("winpercept v{}", env!("CARGO_PKG_VERSION"));
            println!("pipe   : {pipe_name}");
            println!("journal: {}", daemon::default_journal_path().display());
            match daemon::call_or_spawn_daemon(
                &pipe_name,
                &DaemonRequest::SessionControl {
                    action: SessionAction::Status,
                },
            ) {
                Ok(resp) => std::process::exit(emit_response(&resp, as_json)),
                Err(e) => {
                    eprintln!("[error] doctor failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        "desktop-list" | "observe" | "query" | "act" | "batch" | "wait-for" | "session-control" => {
            let req = match parse_rpc_subcommand(sub, rest) {
                Ok(r) => r,
                Err(msg) => {
                    eprintln!("[error] {msg}");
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

        let bad_mode = parse_rpc_subcommand(
            "observe",
            &vec_args(&["--hwnd", "0x10", "--mode", "bogus"]),
        );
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
                assert_eq!(w.target, Some(WindowTarget::TitleContains("Notepad".into())));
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
}
