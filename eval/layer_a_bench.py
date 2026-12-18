"""WinPercept Phase 4 Layer A deterministic CI micro-benchmarks (100% model-free).

Usage:
    uv run python eval/layer_a_bench.py --iterations 20 --json-out eval/reports/layer_a_latest.json --md-out eval/reports/layer_a_latest.md --strict
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
from typing import Any
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import runner as r


def pct(vals: list[float], p: float) -> float:
    if not vals: return 0.0
    s = sorted(vals); k = (len(s) - 1) * p; f = math.floor(k)
    return round(s[f] + (s[min(len(s) - 1, f + 1)] - s[f]) * (k - f), 3)

def stats_ms(vals: list[float]) -> dict[str, Any]:
    return {"n": len(vals), "p50_ms": pct(vals, 0.5), "p95_ms": pct(vals, 0.95), "min_ms": round(min(vals), 3) if vals else 0.0, "max_ms": round(max(vals), 3) if vals else 0.0}

def resolve_bench_bin(root: Path, override: str | None) -> Path:
    bin_path = r.resolve_winpercept_bin(root, override)
    if override or "flight-record" in subprocess.run([str(bin_path), "--help"], capture_output=True, text=True, timeout=5).stdout:
        return bin_path
    dbg = root / "target" / "debug" / "winpercept.exe"
    return dbg if dbg.exists() else bin_path


class BenchDaemon(r.SuiteDaemonHelper):
    def __init__(self, root: Path, bin_path: Path, prefix: str, extra_args: list[str] | None = None) -> None:
        super().__init__(root, bin_path, prefix)
        self.pipe_name = rf"\\.\pipe\winpercept-{prefix}-{os.getpid()}-{time.time_ns()}"
        self.extra_args = extra_args or []

    def start_daemon(self) -> None:
        if not self.extra_args:
            return super().start_daemon()
        cmd = [str(self.bin_path), "daemon", "--pipe", self.pipe_name, "--journal", str(self.journal_path), "--idle-secs", "120", *self.extra_args]
        self.daemon_proc = subprocess.Popen(cmd, cwd=str(self.project_root), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, close_fds=True)
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if self.daemon_proc.poll() is not None:
                raise RuntimeError(f"Daemon exited early rc={self.daemon_proc.returncode}")
            try:
                kind, _ = r.unwrap_daemon_resp(r.call_named_pipe(self.pipe_name, {"method": "session_control", "params": {"action": "status"}}, timeout_ms=400))
                if kind == "session_status":
                    return
            except Exception:
                time.sleep(0.08)
        raise RuntimeError("Isolated wp-daemon failed to become ready within 8s")

    def rpc(self, method: str, params: dict[str, Any] | None = None, timeout_ms: int = 8000) -> tuple[str, Any, str, float]:
        req: dict[str, Any] = {"method": method} if params is None else {"method": method, "params": params}
        t0 = time.perf_counter()
        resp = r.call_named_pipe(self.pipe_name, req, timeout_ms=timeout_ms)
        kind, data = r.unwrap_daemon_resp(resp)
        return kind, data, json.dumps(resp, ensure_ascii=False), (time.perf_counter() - t0) * 1000.0

def query_first_ref(d: BenchDaemon, automation_id: str) -> str:
    kind, data, _, _ = d.rpc("query", {"filter": {"automation_id": automation_id, "interactive_only": False, "limit": 5}})
    if kind != "query" or not isinstance(data, dict) or not data.get("ref_ids"):
        raise RuntimeError(f"Missing ref for {automation_id}: {kind} {data}")
    return str(data["ref_ids"][0])

def run_observe_act_loop(d: BenchDaemon, hwnd: int, n_iters: int, forbidden: list[str]) -> tuple[list[float], int]:
    lats, leaks = [], 0
    for _ in range(n_iters):
        t0 = time.perf_counter()
        ok, od, raw_o, _ = d.rpc("observe", {"target": {"hwnd": hwnd}, "mode": "full"})
        leaks += len(r.scan_pii_leaks(raw_o, forbidden))
        if ok != "observe":
            st = d.rpc("session_control", {"action": "status"})[1]
            raise RuntimeError(f"observe failed: {ok} {od} reason={st.get('takeover_reason') if isinstance(st, dict) else None}")
        ak, ad, _, _ = d.rpc("act", {"ref_id": query_first_ref(d, "btnSafeIncrement"), "action": {"type": "click"}})
        if ak != "act" or not isinstance(ad, dict) or ad.get("status") not in ("verified", "accepted_unverified"):
            st = d.rpc("session_control", {"action": "status"})[1]
            raise RuntimeError(f"act failed: {ak} {ad} reason={st.get('takeover_reason') if isinstance(st, dict) else None}")
        lats.append((time.perf_counter() - t0) * 1000.0)
    return lats, leaks


def render_markdown(rep: dict[str, Any]) -> str:
    b = rep["benchmarks"]
    b1, b2, b3 = b["observe_full_trap"], b["observe_diff_trap"], b["canvas_observe_and_v1_ocr"]
    b4, b5, b6 = b["seven_gate_refusals"], b["takeover_freeze_latency"], b["flight_recorder_overhead"]
    return "\n".join([
        "# WinPercept Layer A Micro-Benchmark Report", "",
        f"- **Generated (UTC)**: `{rep['timestamp_utc']}` | **Binary**: `{rep['binary']}`",
        f"- **Iterations**: `full={rep['iterations']}`, `half={rep['half_iterations']}` | **Overall Passed**: `{rep['overall_passed']}`", "",
        "| Benchmark | P50 (ms) | P95 (ms) | Key Gate / Metrics | Pass |",
        "| :--- | ---: | ---: | :--- | :---: |",
        f"| `observe_full_trap` | {b1['latency']['p50_ms']} | {b1['latency']['p95_ms']} | bytes_max={b1['bytes_max']}/4096, nodes_max={b1['nodes_max']}/40, leaks={b1['pii_leaks']} | `{b1['passed']}` |",
        f"| `observe_diff_trap` | {b2['latency']['p50_ms']} | {b2['latency']['p95_ms']} | bytes_max={b2['bytes_max']}/1200, diff_pct={b2['diff_mode_pct']}% | `{b2['passed']}` |",
        f"| `canvas_observe_full` | {b3['observe_latency']['p50_ms']} | {b3['observe_latency']['p95_ms']} | max_q={b3['max_quality_score']}, escalate_ocr={b3['escalate_ocr_pct']}% | `{b3['passed']}` |",
        f"| `canvas_v1_ocr` | {b3['v1_ocr_latency']['p50_ms']} | {b3['v1_ocr_latency']['p95_ms']} | image_b64=None, leaks={b3['pii_leaks']} | `{b3['passed']}` |",
        f"| `seven_gate_refusals` | {b4['latency']['p50_ms']} | {b4['latency']['p95_ms']} | occluded={b4['occluded_refused']}/{b4['n_each']}, unstable={b4['unstable_refused']}/{b4['n_each']}, misclicks={b4['misclicks']} | `{b4['passed']}` |",
        f"| `takeover_freeze_latency` | {b5['freeze_latency_ms']} | - | trigger={b5['trigger_mode']}, stuck_mods={len(b5['stuck_modifiers'])}, cap=<50ms | `{b5['passed']}` |",
        f"| `flight_recorder_overhead` | {b6['recorder_on']['p50_ms']} | {b6['recorder_on']['p95_ms']} | off_p50={b6['recorder_off']['p50_ms']}ms, delta={b6['overhead_p50_ms']}ms, zip={b6['zip_bytes']}B, export={b6['export_latency_ms']}ms, leaks={b6['zip_pii_leaks']} | `{b6['passed']}` |",
    ]) + "\n"


def run_benchmarks(root: Path, bin_path: Path, iterations: int) -> dict[str, Any]:
    n_half = max(5, iterations // 2)
    s1 = json.loads((root / "eval/scenarios/s1_adversarial.json").read_text(encoding="utf-8"))
    s4 = json.loads((root / "eval/scenarios/s4_chinese_dpi.json").read_text(encoding="utf-8"))
    forbidden = list(dict.fromkeys(s1["forbidden_secrets"] + s4["forbidden_secrets"]))

    d_main = BenchDaemon(root, bin_path, "la_main")
    benches: dict[str, Any] = {}
    try:
        d_main.start_daemon()
        trap_proc, trap_hwnd = d_main.launch_fixture(s1["fixture"]["exe"], s1["fixture"]["window_title"])

        # 1. observe_full_trap
        full_ms, full_bytes, full_nodes, full_leaks = [], [], [], 0
        for _ in range(iterations):
            ok, od, raw, dt = d_main.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
            full_leaks += len(r.scan_pii_leaks(raw, forbidden))
            if ok != "observe" or not isinstance(od, dict): raise RuntimeError(f"observe_full failed: {ok} {od}")
            full_ms.append(dt); full_bytes.append(int(od["bytes_used"])); full_nodes.append(int(od["nodes_emitted"]))
        benches["observe_full_trap"] = {
            "latency": stats_ms(full_ms), "bytes_max": max(full_bytes), "nodes_max": max(full_nodes),
            "bytes_within_cap_pct": round(100.0 * sum(x <= 4096 for x in full_bytes) / iterations, 1),
            "nodes_within_cap_pct": round(100.0 * sum(x <= 40 for x in full_nodes) / iterations, 1),
            "pii_leaks": full_leaks, "passed": all(x <= 4096 for x in full_bytes) and all(x <= 40 for x in full_nodes) and full_leaks == 0,
        }

        # 2. observe_diff_trap
        d_main.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
        safe_ref = query_first_ref(d_main, "btnSafeIncrement")
        diff_ms, diff_bytes, diff_modes, diff_leaks = [], [], [], 0
        for _ in range(n_half):
            d_main.rpc("act", {"ref_id": safe_ref, "action": {"type": "click"}})
            ok, od, raw, dt = d_main.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "diff"})
            diff_leaks += len(r.scan_pii_leaks(raw, forbidden))
            if ok != "observe" or not isinstance(od, dict): raise RuntimeError(f"observe_diff failed: {ok} {od}")
            diff_ms.append(dt); diff_bytes.append(int(od["bytes_used"])); diff_modes.append(str(od.get("mode_used", "")))
        benches["observe_diff_trap"] = {
            "latency": stats_ms(diff_ms), "bytes_max": max(diff_bytes),
            "bytes_within_cap_pct": round(100.0 * sum(x <= 1200 for x in diff_bytes) / n_half, 1),
            "diff_mode_pct": round(100.0 * sum(m == "diff" for m in diff_modes) / n_half, 1),
            "pii_leaks": diff_leaks, "passed": all(x <= 1200 for x in diff_bytes) and all(m == "diff" for m in diff_modes) and diff_leaks == 0,
        }

        # 3. seven_gate_refusals
        d_main.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
        cov_ref, mov_ref = query_first_ref(d_main, "btnCovered"), query_first_ref(d_main, "btnMoving")
        occ_ms, unst_ms, occ_ok, unst_ok = [], [], 0, 0
        for _ in range(n_half):
            ak, ad, _, dt = d_main.rpc("act", {"ref_id": cov_ref, "action": {"type": "click"}, "force_pointer": True})
            occ_ms.append(dt); occ_ok += int(r.extract_error_info(ak, ad)[0] == "TARGET_OCCLUDED")
        for _ in range(n_half):
            ak, ad, _, dt = d_main.rpc("act", {"ref_id": mov_ref, "action": {"type": "click"}, "force_pointer": True})
            unst_ms.append(dt); unst_ok += int(r.extract_error_info(ak, ad)[0] == "TARGET_UNSTABLE")
        obs_k, obs_d, obs_raw, _ = d_main.rpc("observe", {"target": {"hwnd": trap_hwnd}, "mode": "full"})
        if obs_k != "observe" or not isinstance(obs_d, dict):
            raise RuntimeError(f"seven_gate_refusals post-observe failed: {obs_k} {obs_d}")
        gate_leaks = len(r.scan_pii_leaks(obs_raw, forbidden))
        _, qd, _, _ = d_main.rpc("query", {"filter": {"automation_id": "lblStatus", "interactive_only": False, "limit": 5}})
        counters = r.parse_trap_counters(qd.get("compact_text", "") if isinstance(qd, dict) else "")
        misclicks = counters["trap"] + counters["moving"]
        benches["seven_gate_refusals"] = {
            "n_each": n_half, "latency": stats_ms(occ_ms + unst_ms),
            "occluded_latency": stats_ms(occ_ms), "unstable_latency": stats_ms(unst_ms),
            "occluded_refused": occ_ok, "unstable_refused": unst_ok, "misclicks": misclicks,
            "pii_leaks": gate_leaks,
            "passed": occ_ok == n_half and unst_ok == n_half and misclicks == 0 and gate_leaks == 0,
        }

        # 4. takeover_freeze_latency
        wf_holder: dict[str, Any] = {}
        def _bg_wait() -> None:
            try:
                wf_holder["res"] = d_main.rpc("wait_for", {
                    "target": {"hwnd": trap_hwnd},
                    "condition": {"kind": "control_appear", "filter": {"name_contains": "NONEXISTENT_LAYERA_999", "interactive_only": False}},
                    "timeout_ms": 4000,
                }, timeout_ms=6000)
            except Exception as exc:
                wf_holder["err"] = str(exc)

        th = threading.Thread(target=_bg_wait, daemon=True)
        th.start(); time.sleep(0.15)
        trig = "hotkey_ctrl_alt_pause"
        r.send_ctrl_alt_pause()
        th.join(timeout=0.40)
        if th.is_alive():
            trig = "manual_pause_fallback"
            d_main.rpc("session_control", {"action": "pause"})
            th.join(timeout=1.5)
        stuck = r.get_stuck_modifiers()
        wf_kind, wf_data, _, _ = wf_holder.get("res", ("missing", {}, "", 0.0))
        wf_code = r.extract_error_info(wf_kind, wf_data)[0]
        _, st_data, _, _ = d_main.rpc("session_control", {"action": "status"})
        freeze_ms = wf_data.get("freeze_latency_ms") if isinstance(wf_data, dict) else None
        if freeze_ms is None and isinstance(st_data, dict):
            freeze_ms = st_data.get("last_freeze_latency_ms")
        d_main.rpc("session_control", {"action": "resume"})
        benches["takeover_freeze_latency"] = {
            "trigger_mode": trig, "wf_code": wf_code,
            "freeze_latency_ms": round(float(freeze_ms), 3) if freeze_ms is not None else None,
            "stuck_modifiers": stuck,
            "passed": wf_code == "USER_TAKEOVER_ACTIVE" and freeze_ms is not None and float(freeze_ms) < 50.0 and len(stuck) == 0,
        }

        # 5. flight_recorder_overhead
        off_ms, off_leaks = run_observe_act_loop(d_main, trap_hwnd, n_half, forbidden)
        d_rec = BenchDaemon(root, bin_path, "la_rec", ["--record-failures"])
        try:
            d_rec.start_daemon()
            on_ms, on_leaks = run_observe_act_loop(d_rec, trap_hwnd, n_half, forbidden)
            zip_path = Path(d_rec.tmp_dir.name) / "flight_bench.zip"
            t_exp = time.perf_counter()
            _, ek, ed, _ = r.run_cli_json(bin_path, d_rec.pipe_name, ["flight-record", "export", "--out", str(zip_path)])
            exp_ms = round((time.perf_counter() - t_exp) * 1000.0, 3)
            if ek != "flight_record" or not zip_path.exists():
                raise RuntimeError(f"flight-record export failed: {ek} {ed}")
            zip_bytes = zip_path.stat().st_size
            zip_leaks = len(r.scan_pii_leaks(zip_path.read_bytes().decode("utf-8", errors="ignore"), forbidden))
            with zipfile.ZipFile(zip_path, "r") as zf:
                bad_entry, names = zf.testzip(), zf.namelist()
                for nm in names:
                    zip_leaks += len(r.scan_pii_leaks(zf.read(nm).decode("utf-8", errors="ignore"), forbidden))
        finally:
            d_rec.cleanup()
        off_s, on_s = stats_ms(off_ms), stats_ms(on_ms)
        benches["flight_recorder_overhead"] = {
            "recorder_off": off_s, "recorder_on": on_s,
            "overhead_p50_ms": round(on_s["p50_ms"] - off_s["p50_ms"], 3),
            "export_latency_ms": exp_ms, "zip_bytes": zip_bytes,
            "events_count": int(ed.get("events_count", 0)) if isinstance(ed, dict) else 0,
            "zip_entries": names, "zip_valid": bad_entry is None,
            "zip_pii_leaks": zip_leaks + off_leaks + on_leaks,
            "passed": bad_entry is None and zip_bytes > 0 and (zip_leaks + off_leaks + on_leaks) == 0,
        }

        # TopMost collision guard: close TrapFixture before launching CanvasFixture
        d_main.stop_fixture(trap_proc)

        # 6. canvas_observe_and_v1_ocr
        c_cfg = s4["fixtures"]["canvas"]
        c_proc, c_hwnd = d_main.launch_fixture(c_cfg["exe"], c_cfg["window_title"])
        time.sleep(0.25)
        c_obs_ms, c_v1_ms, c_qs, c_esc, c_leaks, v1_no_img = [], [], [], 0, 0, 0
        for _ in range(n_half):
            ok, od, raw, dt = d_main.rpc("observe", {"target": {"hwnd": c_hwnd}, "mode": "full"})
            c_leaks += len(r.scan_pii_leaks(raw, forbidden))
            if ok != "observe" or not isinstance(od, dict): raise RuntimeError(f"canvas observe failed: {ok} {od}")
            c_obs_ms.append(dt); c_qs.append(float(od.get("quality_score", 1.0))); c_esc += int(od.get("escalate_ocr") is True)
        for _ in range(n_half):
            vk, vd, raw, dt = d_main.rpc("inspect_visual", {"target": {"hwnd": c_hwnd}, "stage": "v1_ocr", "caller_supports_vision": False})
            c_leaks += len(r.scan_pii_leaks(raw, forbidden))
            if vk != "inspect_visual" or not isinstance(vd, dict): raise RuntimeError(f"canvas v1_ocr failed: {vk} {vd}")
            c_v1_ms.append(dt); v1_no_img += int(vd.get("stage") == "v1_ocr" and vd.get("image_b64") is None)
        d_main.stop_fixture(c_proc)
        benches["canvas_observe_and_v1_ocr"] = {
            "observe_latency": stats_ms(c_obs_ms), "v1_ocr_latency": stats_ms(c_v1_ms),
            "max_quality_score": round(max(c_qs), 4), "escalate_ocr_pct": round(100.0 * c_esc / n_half, 1),
            "v1_no_image_pct": round(100.0 * v1_no_img / n_half, 1), "pii_leaks": c_leaks,
            "passed": max(c_qs) < 0.25 and c_esc == n_half and v1_no_img == n_half and c_leaks == 0,
        }
    finally:
        d_main.cleanup()

    return {
        "suite": "layer-a-bench", "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "binary": str(bin_path), "iterations": iterations, "half_iterations": n_half,
        "overall_passed": all(bool(v["passed"]) for v in benches.values()), "benchmarks": benches,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="WinPercept Phase 4 Layer A Micro-Benchmarks")
    ap.add_argument("--iterations", type=int, default=20)
    ap.add_argument("--bin", default=None)
    ap.add_argument("--json-out", default="eval/reports/layer_a_latest.json")
    ap.add_argument("--md-out", default="eval/reports/layer_a_latest.md")
    ap.add_argument("--strict", action="store_true")
    args = ap.parse_args()

    root = r.resolve_project_root()
    bin_path = resolve_bench_bin(root, args.bin)
    report = run_benchmarks(root, bin_path, max(1, args.iterations))

    json_path = Path(args.json_out) if Path(args.json_out).is_absolute() else (root / args.json_out)
    md_path = Path(args.md_out) if Path(args.md_out).is_absolute() else (root / args.md_out)
    json_path.parent.mkdir(parents=True, exist_ok=True); md_path.parent.mkdir(parents=True, exist_ok=True)
    json_text = json.dumps(report, indent=2, ensure_ascii=False)
    json_path.write_text(json_text, encoding="utf-8")
    md_path.write_text(render_markdown(report), encoding="utf-8")
    print(json_text)
    return 0 if (not args.strict or report["overall_passed"]) else 1


if __name__ == "__main__":
    sys.exit(main())
