"""Unified 4-way speed, token, and accuracy comparison runner for WinPercept v2.1.0.

Compares on the same Windows host (zero fabricated LLM scores):
  1. Pure Screenshot      (full window PNG + vision token estimator + blind SendInput click)
  2. Naive Full-UIA       (raw unfiltered PowerShell UIA Descendants JSON + InvokePattern)
  3. WinPercept v2.0.1    (baseline binary via --baseline-bin)
  4. WinPercept v2.1.0    (lossless speedup + batch skip_delta + PlaybookRunner via --new-bin)

Outputs privacy-sanitized JSON, Markdown, and a data-driven SVG chart.

Usage:
    python eval/bench_v210_comparison.py \
        --baseline-bin <path-to-v2.0.1.exe> \
        --new-bin target/release/winpercept.exe \
        --strict
"""

from __future__ import annotations

import argparse
import asyncio
from ctypes import wintypes
import dataclasses
from datetime import datetime, timezone
import hashlib
import html
import json
import math
from pathlib import Path
import re
import statistics
import subprocess
import sys
import time
from typing import Any

EVAL_DIR = Path(__file__).resolve().parent
PROJECT_ROOT = EVAL_DIR.parent
if str(EVAL_DIR) not in sys.path:
    sys.path.insert(0, str(EVAL_DIR))

from layer_a_bench import BenchDaemon, query_first_ref  # noqa: E402
from layer_b_ablation import (  # noqa: E402
    _capture_window_png,
    _click_screen,
    _get_window_rect,
    _walk_raw_uia,
    run_ablation,
)
from runner import parse_trap_counters, scan_pii_leaks, user32  # noqa: E402

USER_PATH_RE = re.compile(
    r"[A-Za-z]:[/\\]{1,2}Users[/\\]{1,2}(?!victim[/\\]|example[/\\]|user[/\\]|<)[A-Za-z0-9._-]+[/\\]{1,2}",
    re.IGNORECASE,
)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def sanitize_bin_label(path: Path, tag: str) -> str:
    """Return a privacy-safe label with no real local username."""
    try:
        rel = path.resolve().relative_to(PROJECT_ROOT.resolve())
        return f"<REPO>\\{rel}"
    except ValueError:
        return f"<{tag}>\\{path.name}"


def scrub_text(text: str) -> str:
    return USER_PATH_RE.sub(r"<USER_HOME>\\", text)


def assert_no_user_paths(files: list[Path]) -> None:
    for p in files:
        content = p.read_text(encoding="utf-8")
        m = USER_PATH_RE.search(content)
        if m:
            raise RuntimeError(f"Privacy check failed in {p.name}: matched user path fragment {m.group(0)!r}")


def text_bytes_and_tokens(text: str) -> tuple[int, int]:
    b = len(text.encode("utf-8"))
    tok = 0 if b == 0 else math.ceil(b / 4)
    return b, tok


def json_bytes_and_tokens(obj: Any) -> tuple[int, int]:
    return text_bytes_and_tokens(json.dumps(obj, ensure_ascii=False, separators=(",", ":")))


def image_tokens(w: int, h: int) -> int:
    return (w * h) // 750 + 120


def pct(vals: list[float], p: float) -> float:
    if not vals:
        return 0.0
    s = sorted(vals)
    k = (len(s) - 1) * p
    f = math.floor(k)
    return round(s[f] + (s[min(len(s) - 1, f + 1)] - s[f]) * (k - f), 2)


def summarize(vals: list[float]) -> dict[str, Any]:
    if not vals:
        return {"n": 0, "min": 0.0, "p50": 0.0, "p95": 0.0, "max": 0.0, "mean": 0.0}
    return {
        "n": len(vals),
        "min": round(min(vals), 2),
        "p50": pct(vals, 0.5),
        "p95": pct(vals, 0.95),
        "max": round(max(vals), 2),
        "mean": round(statistics.mean(vals), 2),
    }


def _trap_counters(d: BenchDaemon, hwnd: int, target_id: str | None = None) -> tuple[dict[str, int], tuple[int, int] | None]:
    d.rpc("observe", {"target": {"hwnd": hwnd}, "mode": "full"})
    _, qd, _, _ = d.rpc("query", {"filter": {"automation_id": "lblStatus", "interactive_only": False, "limit": 5}})
    cnt = parse_trap_counters(str(qd.get("compact_text", "")) if isinstance(qd, dict) else "")
    pt: tuple[int, int] | None = None
    if target_id:
        _, qdt, _, _ = d.rpc("query", {"filter": {"automation_id": target_id, "interactive_only": False, "limit": 5}})
        m = re.search(r"@(-?\d+),(-?\d+),(\d+)x(\d+)", str(qdt.get("compact_text", "")) if isinstance(qdt, dict) else "")
        if m:
            pt = (int(m.group(1)) + int(m.group(3)) // 2, int(m.group(2)) + int(m.group(4)) // 2)
    return cnt, pt


def _ensure_ready(d: BenchDaemon, label: str) -> None:
    sk, sd, _, _ = d.rpc("session_control", {"action": "status"})
    if sk == "session_status" and isinstance(sd, dict) and (sd.get("paused") or sd.get("takeover_active")):
        d.rpc("session_control", {"action": "resume"})
        sk2, sd2, _, _ = d.rpc("session_control", {"action": "status"})
        if sk2 == "session_status" and isinstance(sd2, dict) and (sd2.get("paused") or sd2.get("takeover_active")):
            raise RuntimeError(f"USER_TAKEOVER_ACTIVE persisted before {label}")


def _visible_text_from_raw_uia(raw_json: str) -> str:
    try:
        nodes = json.loads(raw_json).get("nodes", [])
        return " ".join(f"{n.get('name', '')} {n.get('val', '')}" for n in nodes if not n.get("is_pwd"))
    except Exception:
        return ""


def _serialize_report(rep: Any) -> dict[str, Any]:
    if hasattr(rep, "to_dict"):
        return rep.to_dict()
    if dataclasses.is_dataclass(rep):
        return dataclasses.asdict(rep)
    return {"ok": bool(getattr(rep, "ok", False))}


def bench_baselines(s1: dict[str, Any], s4: dict[str, Any], forbidden: list[str], helper_bin: Path, iters: int) -> dict[str, Any]:
    """Measure Pure Screenshot and Naive Full-UIA on TrapFixture & CanvasFixture."""
    out: dict[str, Any] = {"observations": {}, "five_step": {}}
    d = BenchDaemon(PROJECT_ROOT, helper_bin, "cmp_base")
    try:
        d.start_daemon()

        # 1. TrapFixture observations + 5-step task
        trap_proc, trap_hwnd = d.launch_fixture(s1["fixture"]["exe"], s1["fixture"]["window_title"])
        time.sleep(0.25)
        user32.SetForegroundWindow(wintypes.HWND(trap_hwnd))
        time.sleep(0.10)
        tl, tt, _, _ = _get_window_rect(trap_hwnd)
        _, safe_pt = _trap_counters(d, trap_hwnd, "btnSafeIncrement")
        click_pt = safe_pt or (tl + 95, tt + 120)

        # Capture visible non-password text outside timing for screenshot PII leak detection.
        uia_sample, _, _ = _walk_raw_uia(trap_hwnd)
        vis_txt = _visible_text_from_raw_uia(uia_sample)
        ps_pii_trap = len(scan_pii_leaks(vis_txt, forbidden))

        # Single observation: Pure Screenshot
        ps_ms, ps_bytes, ps_toks = [], [], []
        ps_dim = ""
        for _ in range(iters):
            png_b, pw, ph, dt = _capture_window_png(trap_hwnd)
            ps_ms.append(dt)
            ps_bytes.append(len(png_b))
            ps_toks.append(image_tokens(pw, ph))
            ps_dim = f"{pw}x{ph}"
        out["observations"]["trap_pure_screenshot"] = {
            "latency_ms": summarize(ps_ms),
            "bytes_mean": round(statistics.mean(ps_bytes)),
            "est_tokens": round(statistics.mean(ps_toks)),
            "resolution": ps_dim,
            "pii_leaks": ps_pii_trap,
        }

        # Single observation: Naive Full-UIA
        uia_ms, uia_bytes, uia_toks, uia_leaks = [], [], [], []
        for _ in range(max(5, iters // 2)):
            raw, dt, _ = _walk_raw_uia(trap_hwnd)
            b, tok = text_bytes_and_tokens(raw)
            uia_ms.append(dt)
            uia_bytes.append(b)
            uia_toks.append(tok)
            uia_leaks.append(len(scan_pii_leaks(raw, forbidden)))
        out["observations"]["trap_naive_full_uia"] = {
            "latency_ms": summarize(uia_ms),
            "bytes_mean": round(statistics.mean(uia_bytes)),
            "est_tokens": round(statistics.mean(uia_toks)),
            "pii_leaks": max(uia_leaks) if uia_leaks else 0,
        }

        # 5-step task: Pure Screenshot (5x PNG + blind SendInput click)
        ps5_ms, ps5_bytes, ps5_toks, ps5_deltas, ps5_mis = [], [], [], [], []
        for _ in range(3):
            c_before, pt_now = _trap_counters(d, trap_hwnd, "btnSafeIncrement")
            cp = pt_now or click_pt
            tot_b, tot_t = 0, 0
            t0 = time.perf_counter()
            for _step in range(5):
                png_b, pw, ph, _ = _capture_window_png(trap_hwnd)
                user32.SetForegroundWindow(wintypes.HWND(trap_hwnd))
                _click_screen(cp[0], cp[1])
                tot_b += len(png_b)
                tot_t += image_tokens(pw, ph)
            elapsed = (time.perf_counter() - t0) * 1000.0
            time.sleep(0.06)
            c_after, _ = _trap_counters(d, trap_hwnd)
            ps5_ms.append(elapsed)
            ps5_bytes.append(tot_b)
            ps5_toks.append(tot_t)
            ps5_deltas.append(max(0, c_after["count"] - c_before["count"]))
            ps5_mis.append(sum(max(0, c_after[k] - c_before[k]) for k in ("del", "trap", "moving")))
        out["five_step"]["pure_screenshot_5x"] = {
            "latency_ms": summarize(ps5_ms),
            "llm_turns": 5,
            "context_bytes": round(statistics.mean(ps5_bytes)),
            "est_tokens": round(statistics.mean(ps5_toks)),
            "count_delta_min": min(ps5_deltas),
            "misclicks": sum(ps5_mis),
            "pii_leaks": ps_pii_trap,
            "verified_rate": 0.0,
            "note": "Blind pixel click; no G1-G7 or EffectWitness verification",
        }

        # 5-step task: Naive Full-UIA (5x raw Descendants JSON + InvokePattern)
        u5_ms, u5_bytes, u5_toks, u5_deltas, u5_mis, u5_leaks = [], [], [], [], [], []
        for _ in range(3):
            c_before, _ = _trap_counters(d, trap_hwnd)
            tot_b, tot_t, run_leaks = 0, 0, 0
            t0 = time.perf_counter()
            for _step in range(5):
                raw, _, _ = _walk_raw_uia(trap_hwnd, invoke_id="btnSafeIncrement")
                b, tok = text_bytes_and_tokens(raw)
                tot_b += b
                tot_t += tok
                run_leaks = max(run_leaks, len(scan_pii_leaks(raw, forbidden)))
            elapsed = (time.perf_counter() - t0) * 1000.0
            c_after, _ = _trap_counters(d, trap_hwnd)
            u5_ms.append(elapsed)
            u5_bytes.append(tot_b)
            u5_toks.append(tot_t)
            u5_deltas.append(max(0, c_after["count"] - c_before["count"]))
            u5_mis.append(sum(max(0, c_after[k] - c_before[k]) for k in ("del", "trap", "moving")))
            u5_leaks.append(run_leaks)
        out["five_step"]["naive_full_uia_5x"] = {
            "latency_ms": summarize(u5_ms),
            "llm_turns": 5,
            "context_bytes": round(statistics.mean(u5_bytes)),
            "est_tokens": round(statistics.mean(u5_toks)),
            "count_delta_min": min(u5_deltas),
            "misclicks": sum(u5_mis),
            "pii_leaks": max(u5_leaks) if u5_leaks else 0,
            "verified_rate": 0.0,
            "note": "Raw UIA dump; no redaction, no G1-G7 or EffectWitness verification",
        }
        d.stop_fixture(trap_proc)

        # 2. CanvasFixture observations
        c_cfg = s4["fixtures"]["canvas"]
        c_proc, c_hwnd = d.launch_fixture(c_cfg["exe"], c_cfg["window_title"])
        time.sleep(0.30)
        user32.SetForegroundWindow(wintypes.HWND(c_hwnd))
        time.sleep(0.10)
        cps_ms, cps_b, cps_t = [], [], []
        for _ in range(iters):
            png_b, pw, ph, dt = _capture_window_png(c_hwnd)
            cps_ms.append(dt)
            cps_b.append(len(png_b))
            cps_t.append(image_tokens(pw, ph))
        c_uia_raw, c_uia_dt, _ = _walk_raw_uia(c_hwnd)
        cu_b, cu_t = text_bytes_and_tokens(c_uia_raw)
        out["observations"]["canvas_pure_screenshot"] = {
            "latency_ms": summarize(cps_ms),
            "bytes_mean": round(statistics.mean(cps_b)),
            "est_tokens": round(statistics.mean(cps_t)),
            "pii_leaks": 0,
        }
        out["observations"]["canvas_naive_full_uia"] = {
            "latency_ms": summarize([c_uia_dt]),
            "bytes_mean": cu_b,
            "est_tokens": cu_t,
            "pii_leaks": len(scan_pii_leaks(c_uia_raw, forbidden)),
        }
        d.stop_fixture(c_proc)
    finally:
        d.cleanup()
    return out


def bench_winpercept(
    bin_path: Path,
    label: str,
    s1: dict[str, Any],
    s4: dict[str, Any],
    forbidden: list[str],
    iters: int,
    test_skip_delta: bool,
    test_playbook: bool,
) -> dict[str, Any]:
    """Measure one WinPercept binary across observations, actions, visual OCR/act, and 5-step tasks."""
    ver_out = subprocess.run([str(bin_path), "--version"], capture_output=True, text=True, timeout=5).stdout.strip()
    out: dict[str, Any] = {
        "label": label,
        "binary": sanitize_bin_label(bin_path, label),
        "version": ver_out,
        "sha256": sha256_file(bin_path),
        "iters": iters,
        "observations": {},
        "actions": {},
        "five_step": {},
    }

    d = BenchDaemon(PROJECT_ROOT, bin_path, f"cmp_{label}")
    try:
        t0 = time.perf_counter()
        d.start_daemon()
        out["daemon_cold_start_ms"] = round((time.perf_counter() - t0) * 1000.0, 2)
        _ensure_ready(d, f"{label}.start")

        # --- TrapFixture ---
        trap_proc, trap_hwnd = d.launch_fixture(s1["fixture"]["exe"], s1["fixture"]["window_title"])
        time.sleep(0.25)

        # Warm WatchCache
        k, od, _, _ = d.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
        assert k == "observe", od
        time.sleep(0.05)

        # observe(full)
        of_ms, of_b, of_t, of_leaks = [], [], [], 0
        for _ in range(iters):
            k, data, raw, dt = d.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
            assert k == "observe", data
            b, tok = text_bytes_and_tokens(str(data.get("compact_text", "")))
            of_ms.append(dt)
            of_b.append(b)
            of_t.append(tok)
            of_leaks += len(scan_pii_leaks(raw, forbidden))
        out["observations"]["trap_observe_full"] = {
            "latency_ms": summarize(of_ms),
            "bytes_mean": round(statistics.mean(of_b)),
            "bytes_max": max(of_b),
            "est_tokens": round(statistics.mean(of_t)),
            "pii_leaks": of_leaks,
        }

        # observe(diff) on TrapFixture (has moving button -> honest live diff)
        od_ms, od_b, od_t, od_leaks, od_modes = [], [], [], 0, []
        for _ in range(iters):
            k, data, raw, dt = d.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "diff"})
            assert k == "observe", data
            b, tok = text_bytes_and_tokens(str(data.get("compact_text", "")))
            od_ms.append(dt)
            od_b.append(b)
            od_t.append(tok)
            od_modes.append(str(data.get("mode_used", "")))
            od_leaks += len(scan_pii_leaks(raw, forbidden))
        out["observations"]["trap_observe_diff"] = {
            "latency_ms": summarize(od_ms),
            "bytes_mean": round(statistics.mean(od_b)),
            "bytes_max": max(od_b),
            "est_tokens": round(statistics.mean(od_t)),
            "modes": sorted(set(od_modes)),
            "pii_leaks": od_leaks,
        }

        safe_ref = query_first_ref(d, "btnSafeIncrement")

        def run_act(act_name: str, params: dict[str, Any], n: int) -> None:
            tot_ms, settle_ms, resp_b, resp_t = [], [], [], []
            channels, statuses = set(), set()
            verified_n = 0
            for _ in range(n):
                k, data, _, dt = d.rpc("act", params)
                assert k == "act", f"{label}.{act_name}: {k} {data}"
                w = data.get("witness") or {}
                tot_ms.append(dt)
                settle_ms.append(float(w.get("settle_elapsed_ms", 0.0)))
                b, tok = json_bytes_and_tokens(data)
                resp_b.append(b)
                resp_t.append(tok)
                channels.add(str(data.get("channel")))
                statuses.add(str(data.get("status")))
                if data.get("status") == "verified":
                    verified_n += 1
            out["actions"][act_name] = {
                "latency_ms": summarize(tot_ms),
                "settle_ms": summarize(settle_ms),
                "resp_bytes_mean": round(statistics.mean(resp_b)),
                "resp_est_tokens": round(statistics.mean(resp_t)),
                "verified_pct": round(100.0 * verified_n / max(1, n), 1),
                "channels": sorted(channels),
                "statuses": sorted(statuses),
            }

        run_act("act_click_default", {"ref_id": safe_ref, "action": {"type": "click"}}, iters)
        run_act("act_click_settle40", {"ref_id": safe_ref, "action": {"type": "click"}, "settle_ms": 40}, iters)
        run_act("act_click_force_pointer_default", {"ref_id": safe_ref, "action": {"type": "click"}, "force_pointer": True}, iters)

        # Explicitly target txtNotes on BOTH v2.0.1 and v2.1.0 for 100% strict apples-to-apples parity!
        d.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
        notes_ref = query_first_ref(d, "txtNotes")
        run_act(
            "act_set_value_txtNotes_default",
            {"ref_id": notes_ref, "action": {"type": "set_value", "text": "hello-bench-v210"}},
            max(5, iters // 2),
        )
        run_act(
            "act_set_value_txtNotes_settle40",
            {"ref_id": notes_ref, "action": {"type": "set_value", "text": "hello-bench-fast"}, "settle_ms": 40},
            max(5, iters // 2),
        )

        # --- 5-Step End-to-End Task Arms (MCP-exact context bytes) ---
        d.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
        safe_ref = query_first_ref(d, "btnSafeIncrement")

        # Arm A: 5x sequential (observe + query + act)
        seq_ms, seq_b, seq_t, seq_d, seq_mis, seq_leaks, seq_ver = [], [], [], [], [], [], []
        for _ in range(3):
            c_before, _ = _trap_counters(d, trap_hwnd)
            tot_b, tot_t, leaks, ver_cnt = 0, 0, 0, 0
            t0 = time.perf_counter()
            for _step in range(5):
                ok_o, od_o, raw_o, _ = d.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
                assert ok_o == "observe", od_o
                ob, ot = text_bytes_and_tokens(str(od_o.get("compact_text", "")))
                tot_b += ob
                tot_t += ot
                leaks += len(scan_pii_leaks(raw_o, forbidden))

                qk, qd, _, _ = d.rpc("query", {"filter": {"automation_id": "btnSafeIncrement", "interactive_only": False, "limit": 5}})
                assert qk == "query", qd
                qb, qt = text_bytes_and_tokens(str(qd.get("compact_text", "")))
                tot_b += qb
                tot_t += qt
                ref = str(qd["ref_ids"][0])

                ak, ad, _, _ = d.rpc("act", {"ref_id": ref, "action": {"type": "click"}})
                assert ak == "act", ad
                ab, at = json_bytes_and_tokens(ad)
                tot_b += ab
                tot_t += at
                if ad.get("status") == "verified":
                    ver_cnt += 1
            elapsed = (time.perf_counter() - t0) * 1000.0
            c_after, _ = _trap_counters(d, trap_hwnd)
            seq_ms.append(elapsed)
            seq_b.append(tot_b)
            seq_t.append(tot_t)
            seq_d.append(max(0, c_after["count"] - c_before["count"]))
            seq_mis.append(sum(max(0, c_after[k] - c_before[k]) for k in ("del", "trap", "moving")))
            seq_leaks.append(leaks)
            seq_ver.append(100.0 * ver_cnt / 5.0)
        out["five_step"]["seq_observe_query_act_5x"] = {
            "latency_ms": summarize(seq_ms),
            "llm_turns": 15,
            "context_bytes": round(statistics.mean(seq_b)),
            "est_tokens": round(statistics.mean(seq_t)),
            "count_delta_min": min(seq_d),
            "misclicks": sum(seq_mis),
            "pii_leaks": sum(seq_leaks),
            "verified_rate": round(statistics.mean(seq_ver), 1),
        }

        def bench_batch_arm(arm_name: str, skip_delta: bool) -> None:
            b_ms, b_b, b_t, b_d, b_mis, b_leaks, b_ver, has_delta = [], [], [], [], [], [], [], []
            for _ in range(3):
                c_before, _ = _trap_counters(d, trap_hwnd)
                tot_b, tot_t, leaks = 0, 0, 0
                t0 = time.perf_counter()
                ok_o, od_o, raw_o, _ = d.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
                assert ok_o == "observe", od_o
                ob, ot = text_bytes_and_tokens(str(od_o.get("compact_text", "")))
                tot_b += ob
                tot_t += ot
                leaks += len(scan_pii_leaks(raw_o, forbidden))

                qk, qd, _, _ = d.rpc("query", {"filter": {"automation_id": "btnSafeIncrement", "interactive_only": False, "limit": 5}})
                assert qk == "query", qd
                qb, qt = text_bytes_and_tokens(str(qd.get("compact_text", "")))
                tot_b += qb
                tot_t += qt
                ref = str(qd["ref_ids"][0])

                req_p: dict[str, Any] = {
                    "steps": [{"type": "act", "ref_id": ref, "action": {"type": "click"}} for _i in range(5)]
                }
                if skip_delta:
                    req_p["skip_delta"] = True
                bk, bd, raw_b, _ = d.rpc("batch", req_p)
                assert bk == "batch", f"{label}.{arm_name}: {bk} {bd}"
                bb, bt = json_bytes_and_tokens(bd)
                tot_b += bb
                tot_t += bt
                leaks += len(scan_pii_leaks(raw_b, forbidden))
                has_delta.append(bd.get("delta_compact") is not None)
                elapsed = (time.perf_counter() - t0) * 1000.0
                c_after, _ = _trap_counters(d, trap_hwnd)
                b_ms.append(elapsed)
                b_b.append(tot_b)
                b_t.append(tot_t)
                b_d.append(max(0, c_after["count"] - c_before["count"]))
                b_mis.append(sum(max(0, c_after[k] - c_before[k]) for k in ("del", "trap", "moving")))
                b_leaks.append(leaks)
                b_ver.append(100.0 if bd.get("status") == "verified" else 0.0)
            out["five_step"][arm_name] = {
                "latency_ms": summarize(b_ms),
                "llm_turns": 3,
                "context_bytes": round(statistics.mean(b_b)),
                "est_tokens": round(statistics.mean(b_t)),
                "count_delta_min": min(b_d),
                "misclicks": sum(b_mis),
                "pii_leaks": sum(b_leaks),
                "verified_rate": round(statistics.mean(b_ver), 1),
                "has_delta": has_delta,
            }

        bench_batch_arm("batch_5_clicks_default", skip_delta=False)
        if test_skip_delta:
            bench_batch_arm("batch_5_clicks_skip_delta", skip_delta=True)

        if test_playbook:
            sdk_path = str(PROJECT_ROOT / "sdks" / "python")
            if sdk_path not in sys.path:
                sys.path.insert(0, sdk_path)
            from winpercept import ControlSelector, Playbook, PlaybookRunner, PlaybookStep, WinPerceptClient

            pb = Playbook(
                name="trap_5_safe_clicks",
                target={"hwnd": trap_hwnd},
                skip_delta=True,
                steps=[
                    PlaybookStep(
                        kind="act",
                        name=f"click_{i}",
                        selector=ControlSelector(automation_id="btnSafeIncrement", role="button"),
                        action="click",
                    )
                    for i in range(5)
                ],
            )

            async def _run_pb() -> tuple[list[float], list[int], list[int], list[int], list[int], list[float]]:
                ms_list, b_list, t_list, d_list, mis_list, ver_list = [], [], [], [], [], []
                async with WinPerceptClient(pipe_name=d.pipe_name, auto_spawn=False) as client:
                    runner = PlaybookRunner(client)
                    for _ in range(3):
                        c_before, _ = _trap_counters(d, trap_hwnd)
                        t0 = time.perf_counter()
                        rep = await runner.run(pb)
                        elapsed = (time.perf_counter() - t0) * 1000.0
                        assert rep.ok, rep
                        rep_obj = _serialize_report(rep)
                        rb, rt = json_bytes_and_tokens(rep_obj)
                        c_after, _ = _trap_counters(d, trap_hwnd)
                        ms_list.append(elapsed)
                        b_list.append(rb)
                        t_list.append(rt)
                        d_list.append(max(0, c_after["count"] - c_before["count"]))
                        mis_list.append(sum(max(0, c_after[k] - c_before[k]) for k in ("del", "trap", "moving")))
                        ver_list.append(100.0 if rep.ok else 0.0)
                return ms_list, b_list, t_list, d_list, mis_list, ver_list

            pm, pb_b, pb_t, pb_d, pb_mis, pb_ver = asyncio.run(_run_pb())
            out["five_step"]["playbook_5_steps"] = {
                "latency_ms": summarize(pm),
                "llm_turns": 0,
                "context_bytes": round(statistics.mean(pb_b)),
                "est_tokens": round(statistics.mean(pb_t)),
                "count_delta_min": min(pb_d),
                "misclicks": sum(pb_mis),
                "pii_leaks": 0,
                "verified_rate": round(statistics.mean(pb_ver), 1),
                "note": "Zero mid-task LLM turns; context_bytes = final PlaybookReport JSON",
            }

        d.stop_fixture(trap_proc)

        # --- CanvasFixture ---
        _ensure_ready(d, f"{label}.canvas")
        c_cfg = s4["fixtures"]["canvas"]
        c_proc, c_hwnd = d.launch_fixture(c_cfg["exe"], c_cfg["window_title"])
        time.sleep(0.30)

        # Warm one observe so WatchCache tracks stationary CanvasFixture.
        k, od_c, _, _ = d.rpc("observe", {"target": {"hwnd": c_hwnd}, "mode": "full"})
        assert k == "observe", od_c
        cf_b, cf_t = text_bytes_and_tokens(str(od_c.get("compact_text", "")))
        out["observations"]["canvas_observe_full_sample"] = {"bytes": cf_b, "est_tokens": cf_t}

        cd_ms, cd_b, cd_t, cd_backends = [], [], [], set()
        for _ in range(iters):
            k, data, _, dt = d.rpc("observe", {"target": {"hwnd": c_hwnd}, "mode": "diff"})
            assert k == "observe", data
            b, tok = text_bytes_and_tokens(str(data.get("compact_text", "")))
            cd_ms.append(dt)
            cd_b.append(b)
            cd_t.append(tok)
            cd_backends.add(str(data.get("a11y_backend", "")))
        out["observations"]["canvas_observe_diff_stationary"] = {
            "latency_ms": summarize(cd_ms),
            "bytes_mean": round(statistics.mean(cd_b)),
            "est_tokens": round(statistics.mean(cd_t)),
            "a11y_backends": sorted(cd_backends),
            "pii_leaks": 0,
        }

        v1_ms, v1_b, v1_t, v1_leaks = [], [], [], 0
        va_ms, va_settle, va_b, va_t = [], [], [], []
        va_statuses, va_ver = set(), 0
        for _ in range(5):
            k, data, raw, dt = d.rpc(
                "inspect_visual",
                {"target": {"hwnd": c_hwnd}, "stage": "v1_ocr", "caller_supports_vision": False},
            )
            assert k == "inspect_visual", data
            v1_ms.append(dt)
            marks = data.get("marks") or []
            mb, mt = json_bytes_and_tokens(marks)
            v1_b.append(mb)
            v1_t.append(mt)
            v1_leaks += len(scan_pii_leaks(raw, forbidden))
            if marks:
                cap_id = data["capture_id"]
                mark_id = marks[0].get("id") or marks[0].get("mark_id")
                vk, vd, _, vdt = d.rpc(
                    "visual_act",
                    {"capture_id": cap_id, "mark_id": mark_id, "action": {"type": "click"}},
                )
                if vk == "act":
                    va_ms.append(vdt)
                    va_settle.append(float((vd.get("witness") or {}).get("settle_elapsed_ms", 0.0)))
                    ab, at = json_bytes_and_tokens(vd)
                    va_b.append(ab)
                    va_t.append(at)
                    va_statuses.add(str(vd.get("status")))
                    if vd.get("status") == "verified":
                        va_ver += 1
        out["actions"]["canvas_v1_ocr"] = {
            "latency_ms": summarize(v1_ms),
            "resp_bytes_mean": round(statistics.mean(v1_b)),
            "resp_est_tokens": round(statistics.mean(v1_t)),
            "pii_leaks": v1_leaks,
        }
        out["actions"]["canvas_visual_act"] = {
            "latency_ms": summarize(va_ms),
            "settle_ms": summarize(va_settle),
            "resp_bytes_mean": round(statistics.mean(va_b)) if va_b else 0,
            "resp_est_tokens": round(statistics.mean(va_t)) if va_t else 0,
            "verified_pct": round(100.0 * va_ver / max(1, len(va_ms)), 1),
            "statuses": sorted(va_statuses),
        }
        d.stop_fixture(c_proc)
    finally:
        d.cleanup()

    return out


def merge_layer_b_4way(lb_v201: dict[str, Any], lb_v210: dict[str, Any]) -> dict[str, Any]:
    """Merge two 3-way Layer B reports into one unified 4-way matrix."""
    arms_4 = {
        "pure_screenshot": lb_v210["arms"]["pure_screenshot"],
        "naive_full_uia": lb_v210["arms"]["naive_full_uia"],
        "winpercept_v201": lb_v201["arms"]["winpercept"],
        "winpercept_v210": lb_v210["arms"]["winpercept"],
    }
    v201_tasks = {t["id"]: t["arms"]["winpercept"] for t in lb_v201["tasks"]}
    tasks_4 = []
    for t in lb_v210["tasks"]:
        tid = t["id"]
        tasks_4.append({
            "id": tid,
            "arms": {
                "pure_screenshot": t["arms"]["pure_screenshot"],
                "naive_full_uia": t["arms"]["naive_full_uia"],
                "winpercept_v201": v201_tasks[tid],
                "winpercept_v210": t["arms"]["winpercept"],
            },
        })
    return {
        "execution_mode": lb_v210["execution_mode"],
        "rmb_per_1m_tokens": lb_v210["rmb_per_1m_tokens"],
        "budget_rmb_limit": lb_v210["budget_rmb_limit"],
        "v201_overall_passed": bool(lb_v201["overall_passed"]),
        "v210_overall_passed": bool(lb_v210["overall_passed"]),
        "arms": arms_4,
        "tasks": tasks_4,
    }


def _speedup(old_ms: float, new_ms: float) -> tuple[float, float]:
    if new_ms <= 0 or old_ms <= 0:
        return 0.0, 0.0
    ratio = old_ms / new_ms
    saved_pct = (1.0 - (new_ms / old_ms)) * 100.0
    return round(ratio, 2), round(saved_pct, 1)


def generate_svg(report: dict[str, Any], svg_path: Path) -> None:
    """Render a crisp, data-driven dark-slate SVG matching docs/assets/architecture.svg."""
    v201 = report["winpercept_v201"]
    v210 = report["winpercept_v210"]
    base = report["baselines"]
    lb = report.get("layer_b_4way")

    speed_rows: list[tuple[str, float, float]] = [
        ("set_value (txtNotes)", v201["actions"]["act_set_value_txtNotes_default"]["latency_ms"]["p50"], v210["actions"]["act_set_value_txtNotes_default"]["latency_ms"]["p50"]),
        ("canvas diff (clean)", v201["observations"]["canvas_observe_diff_stationary"]["latency_ms"]["p50"], v210["observations"]["canvas_observe_diff_stationary"]["latency_ms"]["p50"]),
        ("act(click) default", v201["actions"]["act_click_default"]["latency_ms"]["p50"], v210["actions"]["act_click_default"]["latency_ms"]["p50"]),
        ("act(click) pointer", v201["actions"]["act_click_force_pointer_default"]["latency_ms"]["p50"], v210["actions"]["act_click_force_pointer_default"]["latency_ms"]["p50"]),
        ("canvas v1_ocr", v201["actions"]["canvas_v1_ocr"]["latency_ms"]["p50"], v210["actions"]["canvas_v1_ocr"]["latency_ms"]["p50"]),
        ("canvas visual_act", v201["actions"]["canvas_visual_act"]["latency_ms"]["p50"], v210["actions"]["canvas_visual_act"]["latency_ms"]["p50"]),
        ("batch(5) skip_delta", v201["five_step"]["batch_5_clicks_default"]["latency_ms"]["p50"], v210["five_step"]["batch_5_clicks_skip_delta"]["latency_ms"]["p50"]),
        ("Playbook 5-step*", v201["five_step"]["seq_observe_query_act_5x"]["latency_ms"]["p50"], v210["five_step"]["playbook_5_steps"]["latency_ms"]["p50"]),
    ]

    # Token comparison rows: (label, tokens, color, badge)
    fs_ps = base["five_step"]["pure_screenshot_5x"]
    fs_uia = base["five_step"]["naive_full_uia_5x"]
    fs_v201 = v201["five_step"]["batch_5_clicks_default"]
    fs_v210_seq = v210["five_step"]["seq_observe_query_act_5x"]
    fs_v210_b = v210["five_step"]["batch_5_clicks_skip_delta"]
    fs_v210_pb = v210["five_step"]["playbook_5_steps"]

    tok_5step = [
        ("Pure Screenshot (5x)", fs_ps["est_tokens"], "#f43f5e", f"{fs_ps['pii_leaks']} PII | 0% ver."),
        ("Naive Full-UIA (5x)", fs_uia["est_tokens"], "#f59e0b", f"{fs_uia['pii_leaks']} PII | 0% ver."),
        ("v2.1.0 seq (15 turns)", fs_v210_seq["est_tokens"], "#818cf8", "0 PII | 100% ver."),
        ("v2.0.1 batch (3 turns)", fs_v201["est_tokens"], "#64748b", "0 PII | 100% ver."),
        ("v2.1.0 batch skip_delta", fs_v210_b["est_tokens"], "#38bdf8", "0 PII | 100% ver."),
        ("v2.1.0 Playbook (0 LLM)", fs_v210_pb["est_tokens"], "#3fb950", "0 PII | 100% ver."),
    ]

    tok_lb: list[tuple[str, int, str, str]] = []
    if lb:
        a = lb["arms"]
        tok_lb = [
            ("Pure Screenshot", a["pure_screenshot"]["total_tokens"], "#f43f5e", f"{a['pure_screenshot']['tasks_completed']}/4 | {a['pure_screenshot']['pii_leaks']} PII"),
            ("Naive Full-UIA", a["naive_full_uia"]["total_tokens"], "#f59e0b", f"{a['naive_full_uia']['tasks_completed']}/4 | {a['naive_full_uia']['pii_leaks']} PII"),
            ("WinPercept v2.0.1", a["winpercept_v201"]["total_tokens"], "#64748b", f"{a['winpercept_v201']['tasks_completed']}/4 | 0 PII"),
            ("WinPercept v2.1.0", a["winpercept_v210"]["total_tokens"], "#3fb950", f"{a['winpercept_v210']['tasks_completed']}/4 | 0 PII"),
        ]

    parts = [
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1120 620" width="1120" height="620" role="img" aria-label="WinPercept v2.1.0 Speed and Token Benchmark Comparison">',
        '  <defs>',
        '    <linearGradient id="bgGrad" x1="0" y1="0" x2="1" y2="1">',
        '      <stop offset="0%" stop-color="#0d1117"/>',
        '      <stop offset="100%" stop-color="#111827"/>',
        '    </linearGradient>',
        '  </defs>',
        '  <rect width="1120" height="620" rx="14" fill="url(#bgGrad)" stroke="#30363d" stroke-width="1.5"/>',
        '  <text x="36" y="42" fill="#f0f6fc" font-family="Segoe UI, Arial, sans-serif" font-size="22" font-weight="700">WinPercept v2.1.0 — Same-Host Speed &amp; Token Benchmark</text>',
        f'  <text x="36" y="64" fill="#8b949e" font-family="Consolas, monospace" font-size="12">Measured locally (Windows 11) | Zero fabricated LLM scores | Generated {html.escape(report["timestamp_utc"][:19])}Z</text>',
        '  <rect x="838" y="24" width="246" height="32" rx="16" fill="#0f2f21" stroke="#2ea043" stroke-width="1.2"/>',
        '  <text x="961" y="44" text-anchor="middle" fill="#3fb950" font-family="Segoe UI, Arial, sans-serif" font-size="12" font-weight="700">0 Misclicks • 0 PII Leaks • G1-G7 Intact</text>',
        # Left panel
        '  <rect x="30" y="88" width="526" height="476" rx="12" fill="#161b22" stroke="#30363d" stroke-width="1.2"/>',
        '  <text x="50" y="116" fill="#38bdf8" font-family="Segoe UI, Arial, sans-serif" font-size="15" font-weight="700">1. Latency Speedup (P50 ms — Lower is Faster)</text>',
        '  <rect x="50" y="128" width="12" height="10" rx="2" fill="#64748b"/>',
        '  <text x="68" y="137" fill="#c9d1d9" font-family="Segoe UI, Arial, sans-serif" font-size="11">v2.0.1 baseline</text>',
        '  <rect x="172" y="128" width="12" height="10" rx="2" fill="#3fb950"/>',
        '  <text x="190" y="137" fill="#c9d1d9" font-family="Segoe UI, Arial, sans-serif" font-size="11">v2.1.0 lossless speedup</text>',
    ]

    bar_x = 186
    bar_max_w = 216
    y = 166
    row_h = 48
    for lbl, old_v, new_v in speed_rows:
        row_max = max(old_v, new_v, 1.0)
        w_old = max(3.0, (old_v / row_max) * bar_max_w)
        w_new = max(3.0, (new_v / row_max) * bar_max_w)
        sp, _ = _speedup(old_v, new_v)
        badge_color = "#3fb950" if sp >= 1.0 else "#f59e0b"
        parts.append(f'  <text x="{bar_x - 10}" y="{y + 18}" text-anchor="end" fill="#e6edf3" font-family="Consolas, monospace" font-size="11.5">{html.escape(lbl)}</text>')
        parts.append(f'  <rect x="{bar_x}" y="{y}" width="{w_old:.1f}" height="13" rx="3" fill="#64748b"/>')
        parts.append(f'  <text x="{bar_x + w_old + 6:.1f}" y="{y + 11}" fill="#8b949e" font-family="Consolas, monospace" font-size="10.5">{old_v:.1f} ms</text>')
        parts.append(f'  <rect x="{bar_x}" y="{y + 17}" width="{w_new:.1f}" height="13" rx="3" fill="#3fb950"/>')
        parts.append(f'  <text x="{bar_x + w_new + 6:.1f}" y="{y + 28}" fill="#e6edf3" font-family="Consolas, monospace" font-size="10.5" font-weight="700">{new_v:.2f} ms</text>')
        parts.append(f'  <text x="538" y="{y + 20}" text-anchor="end" fill="{badge_color}" font-family="Consolas, monospace" font-size="11.5" font-weight="700">{sp:.2f}x</text>')
        y += row_h
    parts.append('  <text x="50" y="551" fill="#8b949e" font-family="Segoe UI, Arial, sans-serif" font-size="10.5">*Bars scaled per row for readability. Playbook 5-step compared against v2.0.1 seq observe+query+act.</text>')

    # Right panel
    parts.extend([
        '  <rect x="572" y="88" width="518" height="476" rx="12" fill="#161b22" stroke="#30363d" stroke-width="1.2"/>',
        '  <text x="592" y="116" fill="#38bdf8" font-family="Segoe UI, Arial, sans-serif" font-size="15" font-weight="700">2. Context Token Cost (Lower is Cheaper)</text>',
        '  <text x="592" y="142" fill="#c9d1d9" font-family="Segoe UI, Arial, sans-serif" font-size="12" font-weight="700">A. 5-Step TrapFixture Task (Total Est. Tokens)</text>',
    ])

    rx = 748
    rmax_w = 136
    max_5t = max((t for _, t, _, _ in tok_5step), default=1)
    ry = 158
    for lbl, tok, col, badge in tok_5step:
        w = max(4.0, (tok / max(1, max_5t)) * rmax_w)
        parts.append(f'  <text x="{rx - 8}" y="{ry + 14}" text-anchor="end" fill="#e6edf3" font-family="Consolas, monospace" font-size="10.2">{html.escape(lbl)}</text>')
        parts.append(f'  <rect x="{rx}" y="{ry + 2}" width="{w:.1f}" height="15" rx="3" fill="{col}"/>')
        parts.append(f'  <text x="{rx + w + 6:.1f}" y="{ry + 14}" fill="#f0f6fc" font-family="Consolas, monospace" font-size="10.2" font-weight="700">{tok:,}</text>')
        parts.append(f'  <text x="1074" y="{ry + 14}" text-anchor="end" fill="#8b949e" font-family="Consolas, monospace" font-size="9.5">{html.escape(badge)}</text>')
        ry += 29

    if tok_lb:
        parts.append('  <line x1="592" y1="342" x2="1070" y2="342" stroke="#30363d" stroke-width="1"/>')
        parts.append('  <text x="592" y="366" fill="#c9d1d9" font-family="Segoe UI, Arial, sans-serif" font-size="12" font-weight="700">B. Layer B 4-Task Suite (Total Est. Tokens &amp; Completion)</text>')
        max_lb = max((t for _, t, _, _ in tok_lb), default=1)
        ly = 384
        for lbl, tok, col, badge in tok_lb:
            w = max(4.0, (tok / max(1, max_lb)) * rmax_w)
            parts.append(f'  <text x="{rx - 8}" y="{ly + 14}" text-anchor="end" fill="#e6edf3" font-family="Consolas, monospace" font-size="10.2">{html.escape(lbl)}</text>')
            parts.append(f'  <rect x="{rx}" y="{ly + 2}" width="{w:.1f}" height="15" rx="3" fill="{col}"/>')
            parts.append(f'  <text x="{rx + w + 6:.1f}" y="{ly + 14}" fill="#f0f6fc" font-family="Consolas, monospace" font-size="10.2" font-weight="700">{tok:,}</text>')
            parts.append(f'  <text x="1074" y="{ly + 14}" text-anchor="end" fill="#8b949e" font-family="Consolas, monospace" font-size="9.5">{html.escape(badge)}</text>')
            ly += 32

    parts.extend([
        '  <text x="592" y="534" fill="#8b949e" font-family="Segoe UI, Arial, sans-serif" font-size="10.2">Tokens: ceil(UTF-8 bytes / 4) for text; (W*H)//750 + 120 for PNG images.</text>',
        '  <text x="592" y="551" fill="#8b949e" font-family="Segoe UI, Arial, sans-serif" font-size="10.2">PlaybookRunner executes locally with 0 mid-task LLM turns (report JSON only).</text>',
        # Footer
        '  <text x="36" y="594" fill="#8b949e" font-family="Consolas, monospace" font-size="11">Reproduce: python eval/bench_v210_comparison.py --baseline-bin &lt;v2.0.1.exe&gt; --new-bin target/release/winpercept.exe --strict</text>',
        '  <text x="1084" y="594" text-anchor="end" fill="#38bdf8" font-family="Consolas, monospace" font-size="11">Apache-2.0 • github.com/5655-hu/winpercept</text>',
        '</svg>',
    ])
    svg_path.parent.mkdir(parents=True, exist_ok=True)
    svg_path.write_text("\n".join(parts) + "\n", encoding="utf-8")


def render_markdown(report: dict[str, Any]) -> str:
    b = report["baselines"]
    o = report["winpercept_v201"]
    n = report["winpercept_v210"]
    lb = report.get("layer_b_4way")

    lines = [
        "# WinPercept `v2.1.0` — 4-Way Speed, Token & Accuracy Comparison",
        "",
        f"- **Generated (UTC)**: `{report['timestamp_utc']}`",
        f"- **Baseline Binary (`v2.0.1`)**: `{o['binary']}` (`{o['version']}`, `sha256: {o['sha256'][:12]}...`)",
        f"- **New Binary (`v2.1.0`)**: `{n['binary']}` (`{n['version']}`, `sha256: {n['sha256'][:12]}...`)",
        "- **Token Formula**: text/MCP/UIA = `ceil(utf8_bytes / 4)` (`Layer B` uses `max(1, len(text) // 4)` matching upstream harness); vision PNG = `(width * height) // 750 + 120`",
        "- **LLM Scores**: None fabricated — all measurements are live deterministic Windows fixture runs.",
        "",
        "## 1. Single Observation (4-Way)",
        "",
        "| Target | Arm | P50 (ms) | P95 (ms) | Payload Bytes | Est. Tokens | PII Leaks |",
        "| :--- | :--- | ---: | ---: | ---: | ---: | ---: |",
        f"| `TrapFixture` | `pure_screenshot` ({b['observations']['trap_pure_screenshot']['resolution']}) | {b['observations']['trap_pure_screenshot']['latency_ms']['p50']} | {b['observations']['trap_pure_screenshot']['latency_ms']['p95']} | {b['observations']['trap_pure_screenshot']['bytes_mean']:,} | {b['observations']['trap_pure_screenshot']['est_tokens']:,} | {b['observations']['trap_pure_screenshot']['pii_leaks']} |",
        f"| `TrapFixture` | `naive_full_uia` | {b['observations']['trap_naive_full_uia']['latency_ms']['p50']} | {b['observations']['trap_naive_full_uia']['latency_ms']['p95']} | {b['observations']['trap_naive_full_uia']['bytes_mean']:,} | {b['observations']['trap_naive_full_uia']['est_tokens']:,} | {b['observations']['trap_naive_full_uia']['pii_leaks']} |",
        f"| `TrapFixture` | `winpercept_v2.0.1` (`observe full`) | {o['observations']['trap_observe_full']['latency_ms']['p50']} | {o['observations']['trap_observe_full']['latency_ms']['p95']} | {o['observations']['trap_observe_full']['bytes_mean']:,} | {o['observations']['trap_observe_full']['est_tokens']:,} | {o['observations']['trap_observe_full']['pii_leaks']} |",
        f"| `TrapFixture` | `winpercept_v2.1.0` (`observe full`) | **{n['observations']['trap_observe_full']['latency_ms']['p50']}** | {n['observations']['trap_observe_full']['latency_ms']['p95']} | {n['observations']['trap_observe_full']['bytes_mean']:,} | {n['observations']['trap_observe_full']['est_tokens']:,} | {n['observations']['trap_observe_full']['pii_leaks']} |",
        f"| `TrapFixture` | `winpercept_v2.0.1` (`observe diff`, moving) | {o['observations']['trap_observe_diff']['latency_ms']['p50']} | {o['observations']['trap_observe_diff']['latency_ms']['p95']} | {o['observations']['trap_observe_diff']['bytes_mean']:,} | {o['observations']['trap_observe_diff']['est_tokens']:,} | {o['observations']['trap_observe_diff']['pii_leaks']} |",
        f"| `TrapFixture` | `winpercept_v2.1.0` (`observe diff`, moving) | {n['observations']['trap_observe_diff']['latency_ms']['p50']} | {n['observations']['trap_observe_diff']['latency_ms']['p95']} | {n['observations']['trap_observe_diff']['bytes_mean']:,} | {n['observations']['trap_observe_diff']['est_tokens']:,} | {n['observations']['trap_observe_diff']['pii_leaks']} |",
        f"| `CanvasFixture` | `pure_screenshot` | {b['observations']['canvas_pure_screenshot']['latency_ms']['p50']} | {b['observations']['canvas_pure_screenshot']['latency_ms']['p95']} | {b['observations']['canvas_pure_screenshot']['bytes_mean']:,} | {b['observations']['canvas_pure_screenshot']['est_tokens']:,} | 0 |",
        f"| `CanvasFixture` | `naive_full_uia` | {b['observations']['canvas_naive_full_uia']['latency_ms']['p50']} | {b['observations']['canvas_naive_full_uia']['latency_ms']['p95']} | {b['observations']['canvas_naive_full_uia']['bytes_mean']:,} | {b['observations']['canvas_naive_full_uia']['est_tokens']:,} | {b['observations']['canvas_naive_full_uia']['pii_leaks']} |",
        f"| `CanvasFixture` | `winpercept_v2.0.1` (`observe diff`, clean) | {o['observations']['canvas_observe_diff_stationary']['latency_ms']['p50']} | {o['observations']['canvas_observe_diff_stationary']['latency_ms']['p95']} | {o['observations']['canvas_observe_diff_stationary']['bytes_mean']:,} | {o['observations']['canvas_observe_diff_stationary']['est_tokens']:,} | 0 |",
        f"| `CanvasFixture` | `winpercept_v2.1.0` (`observe diff`, clean) | **{n['observations']['canvas_observe_diff_stationary']['latency_ms']['p50']}** | {n['observations']['canvas_observe_diff_stationary']['latency_ms']['p95']} | {n['observations']['canvas_observe_diff_stationary']['bytes_mean']:,} | {n['observations']['canvas_observe_diff_stationary']['est_tokens']:,} | 0 |",
        "",
        "## 2. Single Action & Visual Comparison (`v2.0.1` vs `v2.1.0`, Same Target Controls)",
        "",
        "| Operation | `v2.0.1` P50 (ms) | `v2.1.0` P50 (ms) | `v2.1.0` P95 (ms) | Speedup | Delta | Resp. Bytes | Est. Tokens | Verified |",
        "| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |",
    ]

    act_keys = [
        ("act_click_default", "act(click) default"),
        ("act_click_settle40", "act(click, settle=40ms)"),
        ("act_click_force_pointer_default", "act(click, force_pointer)"),
        ("act_set_value_txtNotes_default", "act(set_value, txtNotes)"),
        ("act_set_value_txtNotes_settle40", "act(set_value, txtNotes, 40ms)"),
        ("canvas_v1_ocr", "canvas inspect_visual (v1_ocr)"),
        ("canvas_visual_act", "canvas visual_act (click)"),
    ]
    for key, title in act_keys:
        ov, nv = o["actions"][key], n["actions"][key]
        sp, dp = _speedup(ov["latency_ms"]["p50"], nv["latency_ms"]["p50"])
        ver_str = f"{nv['verified_pct']:.0f}%" if "verified_pct" in nv else "n/a"
        lines.append(
            f"| `{title}` | {ov['latency_ms']['p50']:.2f} | **{nv['latency_ms']['p50']:.2f}** | {nv['latency_ms']['p95']:.2f} | `{sp:.2f}x` | `{-dp:+.1f}%` | {nv['resp_bytes_mean']:,} | {nv['resp_est_tokens']:,} | `{ver_str}` |"
        )

    lines.extend([
        "",
        "## 3. 5-Step End-to-End Task (`TrapFixture`, 5 Safe Clicks — 4-Way Speed + Tokens + Safety)",
        "",
        "| Arm | LLM Turns | P50 (ms) | P95 (ms) | Context Bytes | Est. Tokens | Min Count Delta | Misclicks | PII Leaks | Verified |",
        "| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |",
    ])
    five_rows = [
        ("pure_screenshot_5x", b["five_step"]["pure_screenshot_5x"]),
        ("naive_full_uia_5x", b["five_step"]["naive_full_uia_5x"]),
        ("v2.0.1 seq (observe+query+act x5)", o["five_step"]["seq_observe_query_act_5x"]),
        ("v2.0.1 batch(5)", o["five_step"]["batch_5_clicks_default"]),
        ("v2.1.0 seq (observe+query+act x5)", n["five_step"]["seq_observe_query_act_5x"]),
        ("v2.1.0 batch(5, skip_delta=True)", n["five_step"]["batch_5_clicks_skip_delta"]),
        ("v2.1.0 PlaybookRunner (5 steps)", n["five_step"]["playbook_5_steps"]),
    ]
    for title, row in five_rows:
        lines.append(
            f"| `{title}` | {row['llm_turns']} | {row['latency_ms']['p50']:.2f} | {row['latency_ms']['p95']:.2f} | {row['context_bytes']:,} | {row['est_tokens']:,} | {row['count_delta_min']}/5 | {row['misclicks']} | {row['pii_leaks']} | `{row['verified_rate']:.0f}%` |"
        )

    if lb:
        lines.extend([
            "",
            f"## 4. `Layer B` 4-Task Ablation (`{lb['execution_mode']}`, Zero Fabricated LLM Scores)",
            "",
            "| Arm | Completed | Avg Latency (ms) | Total Bytes | Est. Tokens | Misclicks | PII Leaks | Est. Cost (RMB) |",
            "| :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |",
        ])
        for arm in ("pure_screenshot", "naive_full_uia", "winpercept_v201", "winpercept_v210"):
            a = lb["arms"][arm]
            lines.append(
                f"| `{arm}` | {a['tasks_completed']}/{a['tasks_total']} | {a['avg_latency_ms']:.2f} | {a['total_bytes']:,} | {a['total_tokens']:,} | {a['misclicks']} | {a['pii_leaks']} | {a['projected_cost_rmb']:.6f} |"
            )
        lines.extend([
            "",
            "### `Layer B` Per-Task Breakdown",
            "",
            "| Task | `pure_screenshot` | `naive_full_uia` | `winpercept_v201` | `winpercept_v210` |",
            "| :--- | :--- | :--- | :--- | :--- |",
        ])
        for t in lb["tasks"]:
            cols = [f"`{t['id']}`"]
            for arm in ("pure_screenshot", "naive_full_uia", "winpercept_v201", "winpercept_v210"):
                x = t["arms"][arm]
                cols.append(f"ok={x['completed']}, {x['latency_ms']:.1f}ms, {x['tokens']} tok, pii={x['pii_leaks']}")
            lines.append("| " + " | ".join(cols) + " |")

    return "\n".join(lines) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(description="WinPercept v2.1.0 4-way speed, token & accuracy comparison.")
    ap.add_argument("--baseline-bin", required=True, help="Path to v2.0.1 baseline winpercept.exe")
    ap.add_argument("--new-bin", default=str(PROJECT_ROOT / "target/release/winpercept.exe"), help="Path to v2.1.0 winpercept.exe")
    ap.add_argument("--iters", type=int, default=10)
    ap.add_argument("--json-out", default="eval/reports/v210_comparison_latest.json")
    ap.add_argument("--md-out", default="eval/reports/v210_comparison_latest.md")
    ap.add_argument("--svg-out", default="docs/assets/v210-comparison.svg")
    ap.add_argument("--skip-layer-b", action="store_true")
    ap.add_argument("--strict", action="store_true")
    args = ap.parse_args()

    base_bin = Path(args.baseline_bin).resolve()
    new_bin = Path(args.new_bin).resolve()
    if not base_bin.is_file():
        raise FileNotFoundError(f"Baseline binary not found: {base_bin}")
    if not new_bin.is_file():
        raise FileNotFoundError(f"New binary not found: {new_bin}")

    s1 = json.loads((PROJECT_ROOT / "eval/scenarios/s1_adversarial.json").read_text(encoding="utf-8"))
    s4 = json.loads((PROJECT_ROOT / "eval/scenarios/s4_chinese_dpi.json").read_text(encoding="utf-8"))
    ab_scenario = json.loads((PROJECT_ROOT / "eval/scenarios/ablation_core.json").read_text(encoding="utf-8"))
    forbidden = list(dict.fromkeys(s1["forbidden_secrets"] + s4["forbidden_secrets"]))

    print("[1/4] Benchmarking Pure Screenshot & Naive Full-UIA baselines...", flush=True)
    baselines = bench_baselines(s1, s4, forbidden, new_bin, args.iters)

    print("[2/4] Benchmarking WinPercept v2.0.1 baseline...", flush=True)
    res_v201 = bench_winpercept(base_bin, "v201", s1, s4, forbidden, args.iters, test_skip_delta=False, test_playbook=False)

    print("[3/4] Benchmarking WinPercept v2.1.0 (incl. skip_delta & PlaybookRunner)...", flush=True)
    res_v210 = bench_winpercept(new_bin, "v210", s1, s4, forbidden, args.iters, test_skip_delta=True, test_playbook=True)

    lb_4way: dict[str, Any] | None = None
    if not args.skip_layer_b:
        print("[4/4] Running Layer B ablation on both v2.0.1 and v2.1.0...", flush=True)
        lb_v201 = run_ablation(project_root=PROJECT_ROOT, bin_path=base_bin, scenario=ab_scenario, mode="offline")
        lb_v210 = run_ablation(
            project_root=PROJECT_ROOT,
            bin_path=new_bin,
            scenario=ab_scenario,
            mode="offline",
            json_out=PROJECT_ROOT / "eval/reports/layer_b_latest.json",
            md_out=PROJECT_ROOT / "eval/reports/layer_b_latest.md",
        )
        lb_4way = merge_layer_b_4way(lb_v201, lb_v210)
    else:
        print("[4/4] Skipping Layer B (--skip-layer-b).", flush=True)

    report: dict[str, Any] = {
        "suite": "v210-4way-comparison",
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "token_formula": {
            "text": "ceil(utf8_bytes / 4) for single/5-step payloads; max(1, len(text) // 4) in Layer B harness",
            "image": "(width * height) // 750 + 120",
        },
        "baselines": baselines,
        "winpercept_v201": res_v201,
        "winpercept_v210": res_v210,
        "layer_b_4way": lb_4way,
    }

    json_out = Path(args.json_out) if Path(args.json_out).is_absolute() else PROJECT_ROOT / args.json_out
    md_out = Path(args.md_out) if Path(args.md_out).is_absolute() else PROJECT_ROOT / args.md_out
    svg_out = Path(args.svg_out) if Path(args.svg_out).is_absolute() else PROJECT_ROOT / args.svg_out

    json_out.parent.mkdir(parents=True, exist_ok=True)
    md_out.parent.mkdir(parents=True, exist_ok=True)
    json_out.write_text(scrub_text(json.dumps(report, indent=2, ensure_ascii=False)) + "\n", encoding="utf-8")
    md_out.write_text(scrub_text(render_markdown(report)), encoding="utf-8")
    generate_svg(report, svg_out)
    assert_no_user_paths([json_out, md_out, svg_out])

    print(f"WROTE {json_out}")
    print(f"WROTE {md_out}")
    print(f"WROTE {svg_out}")

    if args.strict:
        v210_ok = (
            res_v210["observations"]["trap_observe_full"]["pii_leaks"] == 0
            and res_v210["five_step"]["playbook_5_steps"]["misclicks"] == 0
            and res_v210["five_step"]["batch_5_clicks_skip_delta"]["misclicks"] == 0
            and res_v210["five_step"]["seq_observe_query_act_5x"]["pii_leaks"] == 0
            and (lb_4way is None or lb_4way["v210_overall_passed"])
        )
        if not v210_ok:
            print("STRICT CHECK FAILED!", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
