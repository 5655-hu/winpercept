//! Phase 0 feasibility spike probe for WinPercept.
//!
//! Validates the core technical assumptions before building v0.1:
//! 1. UIA3 `IUIAutomationCacheRequest` bounded walk + P50/P95 latency
//! 2. Wrapper folding, quality scoring, and hard UTF-8 byte + node packing
//! 3. Per-Monitor DPI v2 5-point hit-test (`WindowFromPoint` + `ElementFromPoint` + `DPI-Unaware` drift)
//! 4. GDI window capture + `WinRT OcrEngine` (`zh-Hans-CN` / user profile) latency & text output
//! 5. `Raw Input` (`WM_INPUT` + `RIDEV_INPUTSINK` + `hDevice != 0`) vs `SendInput` differentiation

mod ocr;
mod pack;
mod raw_input;
mod uia;

use pack::{
    compute_uia_quality_score, count_raw_nodes, fold_wrappers, pack_compact, PruneConfig,
};
use std::env;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn init_process() -> Result<ComGuard, String> {
    unsafe {
        if let Err(e) = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
            eprintln!("[warn] SetProcessDpiAwarenessContext(PMv2) failed: {e:?}");
        }
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(format!("CoInitializeEx(COINIT_MULTITHREADED) failed: {hr:?}"));
        }
    }
    Ok(ComGuard)
}

fn print_help() {
    println!(
        "\
winpercept-spike — Phase 0 feasibility probe

USAGE:
  winpercept-spike --list
      List visible top-level windows with HWND, PID, DPI, awareness, and title.

  winpercept-spike --probe <TARGET> [--rounds N] [--max-bytes N] [--max-nodes N]
      Run UIA3 CacheRequest walk (P50/P95), folding, packing, 5-pt DPI hit-test, and WinRT OCR
      against a window matching <TARGET> (hex/decimal HWND or case-insensitive title/class substring).

  winpercept-spike --bench-all [--rounds N]
      Probe up to 8 matching desktop targets (Settings, Edge, VS Code, Excel, Weixin, Fixtures, etc.).

  winpercept-spike --raw-input [--seconds N] [--inject]
      Listen for Raw Input (mouse + keyboard) for N seconds (default 5), distinguishing physical
      hardware (hDevice != 0) from injected input (SendInput, hDevice == 0) and testing SlidingMouseWindow.
"
    );
}

fn parse_u64_flag(args: &[String], flag: &str) -> Option<u64> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .and_then(|w| w[1].parse::<u64>().ok())
}

fn parse_usize_flag(args: &[String], flag: &str) -> Option<usize> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .and_then(|w| w[1].parse::<usize>().ok())
}

fn parse_target_hwnd(target: &str) -> Result<uia::WindowInfo, String> {
    let windows = uia::list_visible_windows()?;
    if let Some(hex) = target.strip_prefix("0x").or_else(|| target.strip_prefix("0X")) {
        if let Ok(val) = usize::from_str_radix(hex, 16) {
            if let Some(w) = windows.iter().find(|w| w.hwnd.0 as usize == val) {
                return Ok(w.clone());
            }
            return uia::inspect_hwnd(HWND(val as *mut _));
        }
    }
    if let Ok(val) = target.parse::<usize>() {
        if let Some(w) = windows.iter().find(|w| w.hwnd.0 as usize == val) {
            return Ok(w.clone());
        }
    }
    let needle = target.to_lowercase();
    windows
        .into_iter()
        .find(|w| {
            w.title.to_lowercase().contains(&needle)
                || w.class_name.to_lowercase().contains(&needle)
        })
        .ok_or_else(|| format!("No visible window matched target: {target}"))
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn probe_window(
    info: &uia::WindowInfo,
    rounds: usize,
    cfg: &PruneConfig,
) -> Result<(), String> {
    println!("============================================================");
    println!(
        "TARGET: \"{}\" | class={} | hwnd=0x{:X} | pid={}",
        info.title, info.class_name, info.hwnd.0 as usize, info.pid
    );
    println!(
        "DPI: {} ({}%) | awareness={} | rect=({}, {}, {}x{})",
        info.dpi,
        (info.dpi * 100) / 96,
        info.awareness,
        info.rect.left,
        info.rect.top,
        info.rect.width(),
        info.rect.height()
    );

    let mut latencies_ms = Vec::with_capacity(rounds);
    let mut last_walk = None;

    for _ in 0..rounds.max(1) {
        let walk = uia::walk_uia_cached(info.hwnd, cfg)?;
        latencies_ms.push(walk.elapsed_ms);
        last_walk = Some(walk);
    }

    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = percentile_ms(&latencies_ms, 0.50);
    let p95 = percentile_ms(&latencies_ms, 0.95);
    let walk = last_walk.expect("at least 1 round");

    let raw_count = count_raw_nodes(&walk.root);
    let flat = fold_wrappers(&walk.root);
    let quality = compute_uia_quality_score(info.rect, &flat, walk.timed_out);
    let escalate_ocr = quality < cfg.quality_threshold;
    let header = format!(
        "win: \"{}\" [hwnd=0x{:X} root_cls={} dpi={}({}) quality={:.2} escalate_ocr={} timed_out={}]",
        info.title,
        info.hwnd.0 as usize,
        walk.root.class_name,
        info.dpi,
        info.awareness,
        quality,
        escalate_ocr,
        walk.timed_out
    );
    let packed = pack_compact(&header, &flat, cfg);

    println!(
        "UIA3 CacheRequest ({} rounds): p50={:.2}ms | p95={:.2}ms | visited={} | timed_out={}",
        rounds, p50, p95, walk.visited, walk.timed_out
    );
    println!(
        "Folding & Packing: raw={} -> folded={} | emitted={} | truncated={} | bytes={}/{} | quality={:.2} (escalate_ocr={})",
        raw_count,
        flat.len(),
        packed.nodes_emitted,
        packed.nodes_truncated,
        packed.bytes_used,
        cfg.max_bytes,
        quality,
        escalate_ocr
    );

    if let Some(hit) = uia::run_five_point_hittest(info.hwnd, &flat)? {
        println!(
            "5-pt Hit-Test on [{} \"{}\"] rect=({},{},{}x{}):",
            hit.target_role,
            hit.target_name,
            hit.target_rect.left,
            hit.target_rect.top,
            hit.target_rect.width(),
            hit.target_rect.height()
        );
        println!(
            "  WindowFromPoint match={}/5 | UIA ElementFromPoint match={}/5 | max_dpi_drift_px=({},{})",
            hit.hwnd_matches, hit.uia_matches, hit.max_drift_x, hit.max_drift_y
        );
    } else {
        println!("5-pt Hit-Test: skipped (no visible non-zero interactive element found)");
    }

    match ocr::run_window_ocr(info.hwnd) {
        Ok(res) => {
            let preview: String = res.full_text.chars().take(120).collect();
            println!(
                "WinRT OCR ({}): capture={:.2}ms | ocr={:.2}ms | {}x{} | lines={} | chars={} | preview={:?}",
                res.language_tag,
                res.capture_ms,
                res.ocr_ms,
                res.width,
                res.height,
                res.line_count,
                res.full_text.chars().count(),
                preview
            );
        }
        Err(e) => {
            println!("WinRT OCR: failed ({e})");
        }
    }

    println!("--- Packed Snapshot Preview ---");
    print!("{}", packed.text);
    Ok(())
}

fn main() {
    let _com = match init_process() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[fatal] {e}");
            std::process::exit(1);
        }
    };

    let args: Vec<String> = env::args().collect();
    if args.len() <= 1 || args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return;
    }

    let mut cfg = PruneConfig::default();
    if let Some(mb) = parse_usize_flag(&args, "--max-bytes") {
        cfg.max_bytes = mb;
    }
    if let Some(mn) = parse_usize_flag(&args, "--max-nodes") {
        cfg.max_nodes = mn;
    }
    let rounds = parse_usize_flag(&args, "--rounds").unwrap_or(5);

    if args.iter().any(|a| a == "--list") {
        match uia::list_visible_windows() {
            Ok(list) => {
                for w in list {
                    println!(
                        "0x{:08X} | pid={:<6} | dpi={:<3} ({:<11}) | {:<28} | {}",
                        w.hwnd.0 as usize,
                        w.pid,
                        w.dpi,
                        w.awareness,
                        w.class_name.chars().take(28).collect::<String>(),
                        w.title
                    );
                }
            }
            Err(e) => {
                eprintln!("[error] {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--raw-input") {
        let secs = parse_u64_flag(&args, "--seconds").unwrap_or(5);
        let inject = args.iter().any(|a| a == "--inject");
        if let Err(e) = raw_input::run_raw_input_probe(secs, inject) {
            eprintln!("[error] {e}");
            std::process::exit(1);
        }
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--probe") {
        let Some(target) = args.get(pos + 1) else {
            eprintln!("[error] --probe requires a target HWND or title substring");
            std::process::exit(2);
        };
        match parse_target_hwnd(target).and_then(|w| probe_window(&w, rounds, &cfg)) {
            Ok(()) => {}
            Err(e) => {
                eprintln!("[error] {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--bench-all") {
        let patterns = [
            "设置",
            "settings",
            "edge",
            "visual studio code",
            "excel",
            "微信",
            "weixin",
            "winpercept",
            "fixture",
            "canvas",
            "notepad",
            "记事本",
        ];
        let windows = match uia::list_visible_windows() {
            Ok(w) => w,
            Err(e) => {
                eprintln!("[error] {e}");
                std::process::exit(1);
            }
        };
        let mut matched: Vec<uia::WindowInfo> = Vec::new();
        for w in &windows {
            let title_l = w.title.to_lowercase();
            let class_l = w.class_name.to_lowercase();
            if patterns
                .iter()
                .any(|p| title_l.contains(p) || class_l.contains(p))
            {
                matched.push(w.clone());
            }
        }
        if matched.is_empty() {
            println!("No known bench targets open; probing top 5 visible windows instead.");
            matched = windows.into_iter().take(5).collect();
        }
        for w in matched.into_iter().take(8) {
            if let Err(e) = probe_window(&w, rounds, &cfg) {
                eprintln!("[warn] probe failed for {}: {e}", w.title);
            }
        }
        return;
    }

    print_help();
}
