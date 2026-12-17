//! `winpercept` — Single-binary Windows AI perception runtime (`v0.1` Thin Safe Core).
//!
//! Subcommands:
//! - `desktop-list`    : List visible top-level windows
//! - `observe`         : UIA3 CacheRequest compact snapshot (hard UTF-8 byte + node cap)
//! - `query`           : Filter controls inside active snapshot
//! - `act`             : Execute semantic-first action with SQLite WAL idempotency & 5-pt guard
//! - `session-control` : Inspect / pause / resume / shutdown `wp-daemon`
//! - `daemon`          : Run persistent DACL-locked Named Pipe daemon
//! - `mcp`             : Run MCP stdio JSON-RPC 2.0 server
//! - `doctor`          : Print runtime environment & daemon health

mod daemon;
mod mcp;
mod win;
mod worker;

use std::env;
use std::path::PathBuf;
use wp_core::error::ActionStatus;
use wp_core::protocol::{
    ActRequest, ActionKind, DaemonRequest, DaemonResponse, QueryFilter, SessionAction, WindowTarget,
};

fn print_help() {
    println!(
        "\
winpercept v{} — Fail-closed Windows AI perception runtime (zero screenshots by default)

USAGE:
  winpercept desktop-list [--json]
  winpercept observe (--title <SUBSTR> | --hwnd <HEX|DEC>) [--max-bytes N] [--max-nodes N] [--json]
  winpercept query [--role R] [--name S] [--id AID] [--interactive] [--snapshot-id ID] [--limit N] [--json]
  winpercept act --ref <eN> --action <click|double_click|focus|toggle|set_value> [--text T] [--key K] [--allow-pointer-fallback] [--json]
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

fn emit_response(resp: &DaemonResponse, as_json: bool) -> i32 {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(resp).unwrap_or_else(|_| "{}".into())
        );
        return match resp {
            DaemonResponse::Error(_) => 1,
            DaemonResponse::Act(r) if r.status == ActionStatus::Refused => 1,
            _ => 0,
        };
    }

    match resp {
        DaemonResponse::DesktopList(wins) => {
            for w in wins {
                println!(
                    "0x{:08X} | pid={:<6} | dpi={:<3} ({:<11}) | {:<28} | {}",
                    w.hwnd,
                    w.pid,
                    w.dpi,
                    w.awareness,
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
            if let Some(ref e) = r.error {
                eprintln!("[refused] {e}");
                return 1;
            }
            0
        }
        DaemonResponse::SessionStatus(st) => {
            println!(
                "daemon_pid={} paused={} epoch={} snap={:?} live_refs={} tombstoned={} journal={}",
                st.daemon_pid,
                st.paused,
                st.active_epoch,
                st.active_snapshot_id,
                st.live_refs,
                st.tombstoned_refs,
                st.journal_entries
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
        "desktop-list" => {
            let resp = daemon::call_or_spawn_daemon(&pipe_name, &DaemonRequest::DesktopList);
            match resp {
                Ok(r) => std::process::exit(emit_response(&r, as_json)),
                Err(e) => {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
        }
        "observe" => {
            let target = if let Some(h) = flag_val(rest, "--hwnd") {
                match parse_hwnd(h) {
                    Ok(v) => WindowTarget::Hwnd(v),
                    Err(e) => {
                        eprintln!("[error] {e}");
                        std::process::exit(2);
                    }
                }
            } else if let Some(t) = flag_val(rest, "--title") {
                WindowTarget::TitleContains(t.to_string())
            } else {
                eprintln!("[error] observe requires --title <SUBSTR> or --hwnd <HEX|DEC>");
                std::process::exit(2);
            };
            let req = DaemonRequest::Observe {
                target,
                max_bytes: flag_val(rest, "--max-bytes").and_then(|s| s.parse().ok()),
                max_nodes: flag_val(rest, "--max-nodes").and_then(|s| s.parse().ok()),
            };
            match daemon::call_or_spawn_daemon(&pipe_name, &req) {
                Ok(r) => std::process::exit(emit_response(&r, as_json)),
                Err(e) => {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
        }
        "query" => {
            let req = DaemonRequest::Query {
                snapshot_id: flag_val(rest, "--snapshot-id").map(|s| s.to_string()),
                filter: QueryFilter {
                    role: flag_val(rest, "--role").map(|s| s.to_string()),
                    name_contains: flag_val(rest, "--name").map(|s| s.to_string()),
                    automation_id: flag_val(rest, "--id").map(|s| s.to_string()),
                    interactive_only: has_flag(rest, "--interactive"),
                    limit: flag_val(rest, "--limit").and_then(|s| s.parse().ok()),
                },
            };
            match daemon::call_or_spawn_daemon(&pipe_name, &req) {
                Ok(r) => std::process::exit(emit_response(&r, as_json)),
                Err(e) => {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
        }
        "act" => {
            let Some(ref_id) = flag_val(rest, "--ref") else {
                eprintln!("[error] act requires --ref <eN>");
                std::process::exit(2);
            };
            let Some(act_name) = flag_val(rest, "--action") else {
                eprintln!("[error] act requires --action <click|double_click|focus|toggle|set_value>");
                std::process::exit(2);
            };
            let action = match act_name {
                "click" => ActionKind::Click,
                "double_click" => ActionKind::DoubleClick,
                "focus" => ActionKind::Focus,
                "toggle" => ActionKind::Toggle,
                "set_value" => {
                    let Some(t) = flag_val(rest, "--text") else {
                        eprintln!("[error] --action set_value requires --text <VALUE>");
                        std::process::exit(2);
                    };
                    ActionKind::SetValue {
                        text: t.to_string(),
                    }
                }
                other => {
                    eprintln!("[error] unknown --action '{other}'");
                    std::process::exit(2);
                }
            };
            let req = DaemonRequest::Act(ActRequest {
                ref_id: ref_id.to_string(),
                action,
                idempotency_key: flag_val(rest, "--key").map(|s| s.to_string()),
                allow_pointer_fallback: has_flag(rest, "--allow-pointer-fallback"),
            });
            match daemon::call_or_spawn_daemon(&pipe_name, &req) {
                Ok(r) => std::process::exit(emit_response(&r, as_json)),
                Err(e) => {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
        }
        "session-control" => {
            let act_str = rest.first().map(|s| s.as_str()).unwrap_or("status");
            let action = match act_str {
                "status" => SessionAction::Status,
                "pause" => SessionAction::Pause,
                "resume" => SessionAction::Resume,
                "shutdown" => SessionAction::Shutdown,
                other => {
                    eprintln!("[error] unknown session-control action '{other}'");
                    std::process::exit(2);
                }
            };
            let req = DaemonRequest::SessionControl { action };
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
