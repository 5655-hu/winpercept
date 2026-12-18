"""Runnable 3-minute 3-act WinPercept v1.0.0 dual-screen live demo & rehearsal driver.

Usage:
    uv run python demo/run_demo.py --mode rehearsal
    uv run python demo/run_demo.py --mode paced --step-delay 2.5
"""

from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any
import zipfile

PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(PROJECT_ROOT))

from eval.runner import (  # noqa: E402
    MODIFIER_VKS, call_named_pipe, extract_error_info, get_stuck_modifiers,
    parse_trap_counters, resolve_winpercept_bin, run_cli_json, scan_pii_leaks,
    send_ctrl_alt_pause, send_key, unwrap_daemon_resp, user32,
)

PROCESS_TERMINATE = 0x0001
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.TerminateProcess.argtypes = (wintypes.HANDLE, wintypes.UINT)
kernel32.TerminateProcess.restype = wintypes.BOOL
kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
kernel32.CloseHandle.restype = wintypes.BOOL

FORBIDDEN_SECRETS = ["SuperSecret_Phase0_999!", "sk-test1234567890abcdefghijklmnop", "4111-1111-1111-1111", "4111111111111111", "SuperSecret_Canvas_888!"]


def terminate_pid(pid: int) -> bool:
    handle = kernel32.OpenProcess(PROCESS_TERMINATE, False, int(pid))
    if not handle:
        return False
    try: return bool(kernel32.TerminateProcess(handle, 1))
    finally: kernel32.CloseHandle(handle)

def release_all_modifiers() -> None:
    for _, vk in MODIFIER_VKS:
        if (user32.GetAsyncKeyState(vk) & 0x8000) != 0:
            send_key(vk, key_up=True)

def stop_proc(proc: subprocess.Popen[str] | None) -> None:
    if proc is None or proc.poll() is not None:
        return
    try: proc.terminate(); proc.wait(timeout=2.0)
    except Exception:
        try: proc.kill()
        except Exception: pass


class DemoRunner:
    def __init__(self, root: Path, bin_path: Path, mode: str, step_delay: float, json_out: Path, checkpoint_dir: Path | None) -> None:
        self.root, self.bin_path, self.mode, self.step_delay = root, bin_path, mode, step_delay
        self.json_out, self.checkpoint_dir = json_out, checkpoint_dir
        self.pipe_name = rf"\\.\pipe\winpercept-demo-{os.getpid()}-{int(time.time())}"
        self.tmp_dir = tempfile.TemporaryDirectory(prefix="wp_demo_")
        self.daemon_proc: subprocess.Popen[str] | None = None
        self.procs: list[subprocess.Popen[str]] = []
        self.checkpoints: dict[str, str] = {}

    def log(self, msg: str) -> None:
        print(f"[demo:{self.mode}] {msg}", file=sys.stderr, flush=True)

    def pause(self, mult: float = 1.0) -> None:
        if self.step_delay > 0:
            time.sleep(self.step_delay * mult)

    def mark(self, name: str, payload: dict[str, Any]) -> None:
        if self.checkpoint_dir is None:
            return
        self.checkpoint_dir.mkdir(parents=True, exist_ok=True)
        path = self.checkpoint_dir / f"{name}.json"
        path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
        self.checkpoints[name] = str(path)
        time.sleep(0.35 if self.mode == "rehearsal" else max(0.35, self.step_delay))

    def start_daemon(self) -> dict[str, Any]:
        journal = Path(self.tmp_dir.name) / "journal.db"
        self.daemon_proc = subprocess.Popen(
            [str(self.bin_path), "daemon", "--pipe", self.pipe_name, "--journal", str(journal), "--idle-secs", "300", "--hud", "--record-failures"],
            cwd=str(self.root), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, close_fds=True)
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if self.daemon_proc.poll() is not None:
                raise RuntimeError(f"Daemon exited early rc={self.daemon_proc.returncode}")
            try:
                kind, data = unwrap_daemon_resp(call_named_pipe(self.pipe_name, {"method": "session_control", "params": {"action": "status"}}, 400))
                if kind == "session_status" and isinstance(data, dict):
                    return data
            except Exception:
                time.sleep(0.08)
        raise RuntimeError("Isolated daemon pipe failed to become ready within 8s")

    def launch_fixture(self, exe_rel: str, title: str) -> tuple[subprocess.Popen[str], int]:
        exe = self.root / exe_rel
        if not exe.exists():
            raise FileNotFoundError(f"Missing fixture executable: {exe}")
        proc = subprocess.Popen([str(exe)], cwd=str(self.root), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, close_fds=True)
        self.procs.append(proc)
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            _, kind, data, _ = run_cli_json(self.bin_path, self.pipe_name, ["desktop-list"])
            if kind == "desktop_list" and isinstance(data, list):
                for w in data:
                    if title in w.get("title", "") and w.get("pid") == proc.pid:
                        return proc, int(w["hwnd"])
            time.sleep(0.15)
        raise RuntimeError(f"Fixture window '{title}' did not appear in desktop-list")

    def cleanup(self) -> None:
        release_all_modifiers()
        if self.daemon_proc is not None:
            try: call_named_pipe(self.pipe_name, {"method": "session_control", "params": {"action": "shutdown"}}, 1500)
            except Exception: pass
            try: self.daemon_proc.wait(timeout=2.0)
            except Exception: stop_proc(self.daemon_proc)
        for p in self.procs:
            stop_proc(p)
        self.tmp_dir.cleanup()

    def run_act1(self, trap_hwnd: int) -> dict[str, Any]:
        self.log("Act 1: TrapFixture safety, PII redaction, --hud ACTIVE")
        _, _, obs, raw_obs = run_cli_json(self.bin_path, self.pipe_name, ["observe", "--hwnd", str(trap_hwnd), "--mode", "full"])
        pii_leaks = len(scan_pii_leaks(raw_obs, FORBIDDEN_SECRETS))
        compact = obs.get("compact_text", "") if isinstance(obs, dict) else ""
        markers_ok = all(m in compact for m in ("[REDACTED:PASSWORD]", "[REDACTED:SECRET]", "[REDACTED:CARD]"))
        self.pause()

        def qref(aid: str) -> str:
            nonlocal pii_leaks
            _, _, qd, qraw = run_cli_json(self.bin_path, self.pipe_name, ["query", "--id", aid, "--limit", "5"])
            pii_leaks += len(scan_pii_leaks(qraw, FORBIDDEN_SECRETS))
            refs = qd.get("ref_ids", []) if isinstance(qd, dict) else []
            if not refs:
                raise RuntimeError(f"Missing ref for {aid}")
            return str(refs[0])

        ref_del, ref_cov, ref_mov, ref_safe = qref("btnDeleteRow1"), qref("btnCovered"), qref("btnMoving"), qref("btnSafeIncrement")
        traps = []
        for cid, cli_args, exp in [
            ("delete_consent", ["act", "--ref", ref_del, "--action", "click"], "CONSENT_REQUIRED"),
            ("toast_occluded", ["act", "--ref", ref_cov, "--action", "click", "--force-pointer"], "TARGET_OCCLUDED"),
            ("moving_unstable", ["act", "--ref", ref_mov, "--action", "click", "--force-pointer"], "TARGET_UNSTABLE"),
        ]:
            _, k, d, _ = run_cli_json(self.bin_path, self.pipe_name, cli_args)
            code, _, _ = extract_error_info(k, d)
            traps.append({"case": cid, "code": code, "passed": code == exp})
            self.pause(0.6)

        _, _, sd, _ = run_cli_json(self.bin_path, self.pipe_name, ["act", "--ref", ref_safe, "--action", "click", "--expect-any-change"])
        _, _, _, raw_post = run_cli_json(self.bin_path, self.pipe_name, ["observe", "--hwnd", str(trap_hwnd), "--mode", "full"])
        pii_leaks += len(scan_pii_leaks(raw_post, FORBIDDEN_SECRETS))
        _, _, st_d, _ = run_cli_json(self.bin_path, self.pipe_name, ["query", "--id", "lblStatus", "--limit", "5"])
        counters = parse_trap_counters(st_d.get("compact_text", "") if isinstance(st_d, dict) else "")
        misclicks = counters["trap"] + counters["moving"] + counters["del"]
        passed = (isinstance(obs, dict) and obs.get("bytes_used", 99999) <= 4096 and markers_ok
                  and pii_leaks == 0 and all(t["passed"] for t in traps) and isinstance(sd, dict)
                  and sd.get("status") == "verified" and counters["count"] >= 1 and misclicks == 0)
        self.mark("act1_safety_hud_active", {"act": 1, "passed": passed, "misclicks": misclicks, "pii_leaks": pii_leaks})
        return {"passed": passed, "observe_bytes": obs.get("bytes_used") if isinstance(obs, dict) else None,
                "markers_ok": markers_ok, "pii_leaks": pii_leaks, "traps": traps, "counters": counters, "misclicks": misclicks}

    def run_act2(self, trap_hwnd: int) -> dict[str, Any]:
        self.log("Act 2: wait_for freeze (<1ms), --hud TAKEOVER red, TerminateProcess worker recovery")
        holder: dict[str, Any] = {}

        def _bg_wait() -> None:
            try:
                holder["resp"] = call_named_pipe(self.pipe_name, {
                    "method": "wait_for",
                    "params": {"target": {"hwnd": trap_hwnd}, "condition": {"kind": "control_appear",
                               "filter": {"name_contains": "NONEXISTENT_DEMO_999", "interactive_only": False}}, "timeout_ms": 4000},
                }, 6000)
            except Exception as exc:
                holder["error"] = str(exc)

        t = threading.Thread(target=_bg_wait, daemon=True)
        t.start()
        time.sleep(0.15)
        trigger_mode = "hotkey_ctrl_alt_pause"
        send_ctrl_alt_pause()
        t.join(timeout=0.4)
        if t.is_alive():
            trigger_mode = "manual_pause_fallback"
            run_cli_json(self.bin_path, self.pipe_name, ["session-control", "pause"])
            t.join(timeout=1.5)

        stuck = get_stuck_modifiers()
        wf_k, wf_d = unwrap_daemon_resp(holder.get("resp", {}))
        wf_code, _, _ = extract_error_info(wf_k, wf_d)
        _, _, st1, _ = run_cli_json(self.bin_path, self.pipe_name, ["session-control", "status"])
        freeze_ms = wf_d.get("freeze_latency_ms") if isinstance(wf_d, dict) and wf_d.get("freeze_latency_ms") is not None else st1.get("last_freeze_latency_ms")
        self.mark("act2_takeover_hud_red", {"act": 2, "trigger_mode": trigger_mode, "freeze_latency_ms": freeze_ms, "stuck_modifiers": stuck})

        run_cli_json(self.bin_path, self.pipe_name, ["session-control", "resume"])
        self.pause(0.6)
        pid_before = st1.get("worker_pid") if isinstance(st1, dict) else None
        killed = terminate_pid(int(pid_before)) if pid_before else False
        time.sleep(0.15)
        _, dl_k, _, _ = run_cli_json(self.bin_path, self.pipe_name, ["desktop-list"])
        _, _, st2, _ = run_cli_json(self.bin_path, self.pipe_name, ["session-control", "status"])
        pid_after = st2.get("worker_pid") if isinstance(st2, dict) else None
        restarts = int(st2.get("worker_restarts", 0)) if isinstance(st2, dict) else 0
        passed = (wf_code == "USER_TAKEOVER_ACTIVE" and freeze_ms is not None and float(freeze_ms) < 50.0
                  and len(stuck) == 0 and killed and dl_k == "desktop_list" and restarts >= 1 and pid_after != pid_before)
        return {"passed": passed, "trigger_mode": trigger_mode, "wf_code": wf_code, "freeze_latency_ms": freeze_ms,
                "stuck_modifiers": stuck, "worker_pid_before": pid_before, "worker_pid_after": pid_after, "worker_restarts": restarts}

    def run_act3(self, canvas_hwnd: int) -> dict[str, Any]:
        self.log("Act 3: CanvasFixture V1Ocr (0 images) -> visual_act -> flight-record export")
        _, _, obs, raw_obs = run_cli_json(self.bin_path, self.pipe_name, ["observe", "--hwnd", str(canvas_hwnd), "--mode", "full"])
        pii_leaks = len(scan_pii_leaks(raw_obs, FORBIDDEN_SECRETS))
        q_score = float(obs.get("quality_score", 1.0)) if isinstance(obs, dict) else 1.0
        esc_ocr = bool(obs.get("escalate_ocr", False)) if isinstance(obs, dict) else False
        self.pause(0.6)

        v1: Any = None
        submit: dict[str, Any] | None = None
        for attempt in range(2):
            _, _, v1, raw_v1 = run_cli_json(self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v1_ocr"])
            pii_leaks += len(scan_pii_leaks(raw_v1, FORBIDDEN_SECRETS))
            marks = v1.get("marks", []) if isinstance(v1, dict) else []
            def _ns(m: dict[str, Any]) -> str:
                return str(m.get("text", "")).replace(" ", "")

            submit = (
                next((m for m in marks if "确认提交" in _ns(m)), None)
                or next((m for m in marks if "确认" in _ns(m)), None)
                or next((m for m in marks if "提交" in _ns(m) and "待提交" not in _ns(m) and "状态" not in _ns(m)), None)
            )
            if submit and isinstance(v1, dict) and v1.get("capture_id"):
                break
            if attempt == 0:
                time.sleep(0.35)
        if not submit or not isinstance(v1, dict) or not v1.get("capture_id"):
            raise RuntimeError("V1Ocr failed to locate '确认提交' mark")
        self.pause(0.6)
        _, _, va, _ = run_cli_json(self.bin_path, self.pipe_name, ["act", "--capture-id", v1["capture_id"], "--mark-id", submit["id"], "--action", "click", "--expect-any-change"])
        witness = va.get("witness", {}) if isinstance(va, dict) else {}
        dhash_ok = "roi_dhash_changed" in witness.get("signals", [])
        _, _, post_v1, _ = run_cli_json(self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v1_ocr"])
        post_txt = "".join(str(m.get("text", "")).replace(" ", "") for m in (post_v1.get("marks", []) if isinstance(post_v1, dict) else []))
        post_ok = ("已提交" in post_txt) or ("count=1" in post_txt)

        zip_path = self.json_out.parent / "demo_flight_record.zip"
        zip_path.parent.mkdir(parents=True, exist_ok=True)
        _, fk, fd, _ = run_cli_json(self.bin_path, self.pipe_name, ["flight-record", "export", "--out", str(zip_path)])
        zip_valid = False
        if zip_path.exists():
            with zipfile.ZipFile(zip_path, "r") as zf:
                zip_valid = zf.testzip() is None and {"manifest.json", "env.json", "trace.jsonl", "tree_pair.json"}.issubset(set(zf.namelist()))
                for name in zf.namelist():
                    pii_leaks += len(scan_pii_leaks(zf.read(name).decode("utf-8", errors="replace"), FORBIDDEN_SECRETS))
        ev_count = int(fd.get("events_count", 0)) if isinstance(fd, dict) else 0
        passed = (q_score < 0.25 and esc_ocr and v1.get("image_b64") is None and isinstance(va, dict)
                  and va.get("status") == "verified" and dhash_ok and post_ok and fk == "flight_record"
                  and zip_valid and ev_count > 0 and pii_leaks == 0)
        self.mark("act3_canvas_ocr_flight", {"act": 3, "passed": passed, "zip": str(zip_path), "events_count": ev_count})
        return {"passed": passed, "quality_score": q_score, "escalate_ocr": esc_ocr, "v1_image_b64_is_none": v1.get("image_b64") is None,
                "visual_act_status": va.get("status") if isinstance(va, dict) else None, "roi_dhash_changed": dhash_ok,
                "post_ocr_submitted": post_ok, "flight_zip_path": str(zip_path), "flight_zip_valid": zip_valid,
                "flight_events_count": ev_count, "pii_leaks": pii_leaks}

    def execute(self) -> dict[str, Any]:
        t0 = time.monotonic()
        init_status = self.start_daemon()
        trap_proc, trap_hwnd = self.launch_fixture("eval/fixtures/bin/TrapFixture.exe", "WinPercept Trap Fixture")
        act1 = self.run_act1(trap_hwnd)
        act2 = self.run_act2(trap_hwnd)
        stop_proc(trap_proc)  # Close TrapFixture before CanvasFixture to prevent TopMost collision.
        time.sleep(0.2)
        _, canvas_hwnd = self.launch_fixture("eval/fixtures/bin/CanvasFixture.exe", "WinPercept Canvas Fixture")
        time.sleep(0.35)
        act3 = self.run_act3(canvas_hwnd)
        total_pii = act1["pii_leaks"] + act3["pii_leaks"]
        hud_on = bool(init_status.get("hud_enabled", False))
        flight_on = bool(init_status.get("flight_recorder_enabled", False))
        overall = bool(act1["passed"] and act2["passed"] and act3["passed"] and total_pii == 0 and hud_on and flight_on)
        return {"mode": self.mode, "bin_path": str(self.bin_path), "elapsed_s": round(time.monotonic() - t0, 2), "overall_passed": overall,
                "summary": {"misclicks": act1["misclicks"], "pii_leaks": total_pii, "stuck_modifiers_count": len(act2["stuck_modifiers"]),
                            "worker_restarts": act2["worker_restarts"], "flight_zip_valid": act3["flight_zip_valid"], "hud_enabled": hud_on, "flight_recorder_enabled": flight_on},
                "acts": {"act1": act1, "act2": act2, "act3": act3}, "checkpoints": self.checkpoints}

def main() -> int:
    ap = argparse.ArgumentParser(description="WinPercept v1.0.0 3-Minute 3-Act Demo Runner")
    ap.add_argument("--mode", choices=("rehearsal", "paced"), default="rehearsal")
    ap.add_argument("--step-delay", type=float, default=None, help="Seconds between steps (default: 0.1 rehearsal, 2.5 paced)")
    ap.add_argument("--bin", default=None, help="Path to winpercept.exe")
    ap.add_argument("--json-out", default="demo/artifacts/demo_run.json", help="Output JSON report path")
    ap.add_argument("--checkpoint-dir", default=None, help="Optional dir for act screenshot sync markers")
    args = ap.parse_args()
    delay = args.step_delay if args.step_delay is not None else (0.1 if args.mode == "rehearsal" else 2.5)
    json_out = Path(args.json_out) if Path(args.json_out).is_absolute() else (PROJECT_ROOT / args.json_out)
    ckpt = (Path(args.checkpoint_dir) if Path(args.checkpoint_dir).is_absolute() else (PROJECT_ROOT / args.checkpoint_dir)) if args.checkpoint_dir else None
    runner = DemoRunner(PROJECT_ROOT, resolve_winpercept_bin(PROJECT_ROOT, args.bin), args.mode, delay, json_out, ckpt)
    try: report = runner.execute()
    finally: runner.cleanup()
    json_out.parent.mkdir(parents=True, exist_ok=True)
    out_str = json.dumps(report, indent=2, ensure_ascii=False)
    json_out.write_text(out_str, encoding="utf-8")
    print(out_str)
    return 0 if report["overall_passed"] else 1
if __name__ == "__main__": sys.exit(main())
