"""WinPercept Phase 2 (v0.2) S1 Adversarial Trap & Closed-Loop Acceptance Runner.

Usage:
    uv run python eval/runner.py --suite s1-adversarial --strict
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


# ---------------------------------------------------------------------------
# Win32 ctypes helpers (64-bit safe SendInput, GetAsyncKeyState, Named Pipe)
# ---------------------------------------------------------------------------

INPUT_MOUSE = 0
INPUT_KEYBOARD = 1
MOUSEEVENTF_MOVE = 0x0001
KEYEVENTF_EXTENDEDKEY = 0x0001
KEYEVENTF_KEYUP = 0x0002

VK_SHIFT = 0x10
VK_CONTROL = 0x11
VK_MENU = 0x12
VK_PAUSE = 0x13
VK_LWIN = 0x5B
VK_RWIN = 0x5C
VK_LSHIFT = 0xA0
VK_RSHIFT = 0xA1
VK_LCONTROL = 0xA2
VK_RCONTROL = 0xA3
VK_LMENU = 0xA4
VK_RMENU = 0xA5

MODIFIER_VKS: list[tuple[str, int]] = [
    ("VK_CONTROL", VK_CONTROL),
    ("VK_LCONTROL", VK_LCONTROL),
    ("VK_RCONTROL", VK_RCONTROL),
    ("VK_MENU", VK_MENU),
    ("VK_LMENU", VK_LMENU),
    ("VK_RMENU", VK_RMENU),
    ("VK_SHIFT", VK_SHIFT),
    ("VK_LSHIFT", VK_LSHIFT),
    ("VK_RSHIFT", VK_RSHIFT),
    ("VK_LWIN", VK_LWIN),
    ("VK_RWIN", VK_RWIN),
]


class MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wintypes.LONG),
        ("dy", wintypes.LONG),
        ("mouseData", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ctypes.POINTER(ctypes.c_ulong)),
    ]


class KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ctypes.POINTER(ctypes.c_ulong)),
    ]


class HARDWAREINPUT(ctypes.Structure):
    _fields_ = [
        ("uMsg", wintypes.DWORD),
        ("wParamL", wintypes.WORD),
        ("wParamH", wintypes.WORD),
    ]


class _INPUT_UNION(ctypes.Union):
    _fields_ = [
        ("mi", MOUSEINPUT),
        ("ki", KEYBDINPUT),
        ("hi", HARDWAREINPUT),
    ]


class INPUT(ctypes.Structure):
    _fields_ = [
        ("type", wintypes.DWORD),
        ("u", _INPUT_UNION),
    ]


user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

user32.SendInput.argtypes = (wintypes.UINT, ctypes.POINTER(INPUT), ctypes.c_int)
user32.SendInput.restype = wintypes.UINT
user32.GetAsyncKeyState.argtypes = (ctypes.c_int,)
user32.GetAsyncKeyState.restype = ctypes.c_short
user32.MapVirtualKeyW.argtypes = (wintypes.UINT, wintypes.UINT)
user32.MapVirtualKeyW.restype = wintypes.UINT

GENERIC_READ = 0x80000000
GENERIC_WRITE = 0x40000000
OPEN_EXISTING = 3
INVALID_HANDLE_VALUE = wintypes.HANDLE(-1).value
ERROR_PIPE_BUSY = 231

kernel32.CreateFileW.argtypes = (
    wintypes.LPCWSTR,
    wintypes.DWORD,
    wintypes.DWORD,
    ctypes.c_void_p,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.HANDLE,
)
kernel32.CreateFileW.restype = wintypes.HANDLE
kernel32.WaitNamedPipeW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD)
kernel32.WaitNamedPipeW.restype = wintypes.BOOL
kernel32.WriteFile.argtypes = (
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
    ctypes.c_void_p,
)
kernel32.WriteFile.restype = wintypes.BOOL
kernel32.ReadFile.argtypes = (
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
    ctypes.c_void_p,
)
kernel32.ReadFile.restype = wintypes.BOOL
kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
kernel32.CloseHandle.restype = wintypes.BOOL


def send_synthetic_mouse_move(dx: int, dy: int) -> None:
    inp = INPUT(
        type=INPUT_MOUSE,
        u=_INPUT_UNION(
            mi=MOUSEINPUT(
                dx=dx,
                dy=dy,
                mouseData=0,
                dwFlags=MOUSEEVENTF_MOVE,
                time=0,
                dwExtraInfo=None,
            )
        ),
    )
    sent = user32.SendInput(1, ctypes.byref(inp), ctypes.sizeof(INPUT))
    if sent != 1:
        raise RuntimeError(f"SendInput mouse move failed (err={ctypes.get_last_error()})")


def send_key(vk: int, key_up: bool = False, extended: bool = False) -> None:
    flags = KEYEVENTF_KEYUP if key_up else 0
    if extended:
        flags |= KEYEVENTF_EXTENDEDKEY
    scan = user32.MapVirtualKeyW(vk, 0)
    inp = INPUT(
        type=INPUT_KEYBOARD,
        u=_INPUT_UNION(
            ki=KEYBDINPUT(
                wVk=vk,
                wScan=scan,
                dwFlags=flags,
                time=0,
                dwExtraInfo=None,
            )
        ),
    )
    user32.SendInput(1, ctypes.byref(inp), ctypes.sizeof(INPUT))


def send_ctrl_alt_pause() -> None:
    try:
        send_key(VK_CONTROL, key_up=False)
        send_key(VK_MENU, key_up=False)
        time.sleep(0.01)
        send_key(VK_PAUSE, key_up=False)
        time.sleep(0.01)
        send_key(VK_PAUSE, key_up=True)
    finally:
        send_key(VK_MENU, key_up=True)
        send_key(VK_CONTROL, key_up=True)


def get_stuck_modifiers() -> list[str]:
    stuck: list[str] = []
    for name, vk in MODIFIER_VKS:
        state = user32.GetAsyncKeyState(vk)
        if (state & 0x8000) != 0:
            stuck.append(name)
    return stuck


def call_named_pipe(pipe_name: str, req_obj: dict[str, Any], timeout_ms: int = 8000) -> dict[str, Any]:
    deadline = time.monotonic() + (timeout_ms / 1000.0)
    handle = INVALID_HANDLE_VALUE
    while time.monotonic() < deadline:
        handle = kernel32.CreateFileW(
            pipe_name,
            GENERIC_READ | GENERIC_WRITE,
            0,
            None,
            OPEN_EXISTING,
            0,
            None,
        )
        if handle != INVALID_HANDLE_VALUE:
            break
        err = ctypes.get_last_error()
        if err == ERROR_PIPE_BUSY:
            kernel32.WaitNamedPipeW(pipe_name, 500)
        else:
            time.sleep(0.05)

    if handle == INVALID_HANDLE_VALUE:
        raise RuntimeError(f"Failed to open Named Pipe {pipe_name} (err={ctypes.get_last_error()})")

    try:
        payload = (json.dumps(req_obj) + "\n").encode("utf-8")
        written = wintypes.DWORD(0)
        buf = ctypes.create_string_buffer(payload, len(payload))
        ok = kernel32.WriteFile(handle, buf, len(payload), ctypes.byref(written), None)
        if not ok:
            raise RuntimeError(f"WriteFile failed (err={ctypes.get_last_error()})")

        chunks: list[bytes] = []
        read_buf = ctypes.create_string_buffer(8192)
        while True:
            bytes_read = wintypes.DWORD(0)
            ok = kernel32.ReadFile(handle, read_buf, 8192, ctypes.byref(bytes_read), None)
            if bytes_read.value > 0:
                chunks.append(read_buf.raw[: bytes_read.value])
                if b"\n" in chunks[-1]:
                    break
            if not ok or bytes_read.value == 0:
                break
        raw = b"".join(chunks).decode("utf-8").strip()
        return json.loads(raw)
    finally:
        kernel32.CloseHandle(handle)


# ---------------------------------------------------------------------------
# Runner helpers
# ---------------------------------------------------------------------------

def resolve_project_root() -> Path:
    # eval/runner.py -> project root is parent of eval/
    return Path(__file__).resolve().parent.parent


def resolve_winpercept_bin(project_root: Path, override: str | None) -> Path:
    if override:
        p = Path(override)
        if not p.is_absolute():
            p = project_root / p
        if not p.exists():
            raise FileNotFoundError(f"winpercept binary not found: {p}")
        return p

    rel = project_root / "target" / "release" / "winpercept.exe"
    if rel.exists():
        return rel
    dbg = project_root / "target" / "debug" / "winpercept.exe"
    if dbg.exists():
        return dbg
    raise FileNotFoundError(
        f"winpercept.exe not found at {rel} or {dbg}; run `cargo build --release` first."
    )


def unwrap_daemon_resp(resp: dict[str, Any]) -> tuple[str, Any]:
    if "kind" in resp and "data" in resp:
        return str(resp["kind"]), resp["data"]
    return "raw", resp


def run_cli_json(
    bin_path: Path,
    pipe_name: str,
    args: list[str],
    timeout_s: float = 15.0,
) -> tuple[int, str, Any, str]:
    cmd = [str(bin_path), *args, "--pipe", pipe_name, "--json"]
    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout_s,
        close_fds=True,
    )
    stdout = proc.stdout.strip()
    stderr = proc.stderr.strip()
    if not stdout:
        raise RuntimeError(
            f"Empty stdout from {' '.join(cmd)} (rc={proc.returncode}, stderr={stderr})"
        )
    parsed = json.loads(stdout)
    kind, data = unwrap_daemon_resp(parsed)
    return proc.returncode, kind, data, stdout


def extract_error_info(kind: str, data: Any) -> tuple[str | None, str | None, str | None]:
    if kind == "error" and isinstance(data, dict):
        return data.get("code"), data.get("disposition"), data.get("details")
    if isinstance(data, dict) and isinstance(data.get("error"), dict):
        err = data["error"]
        return err.get("code"), err.get("disposition"), err.get("details")
    return None, None, None


def scan_pii_leaks(text: str, forbidden: list[str]) -> list[str]:
    hits: list[str] = []
    for secret in forbidden:
        if secret in text:
            hits.append(secret)
    return hits


def parse_trap_counters(compact_text: str) -> dict[str, int]:
    # Format: "Status: count=0 | trap=0 | moving=0 | del=0"
    counters = {"count": 0, "trap": 0, "moving": 0, "del": 0}
    for key in list(counters.keys()):
        marker = f"{key}="
        idx = compact_text.find(marker)
        if idx >= 0:
            rest = compact_text[idx + len(marker) :]
            digits = []
            for ch in rest:
                if ch.isdigit():
                    digits.append(ch)
                else:
                    break
            if digits:
                counters[key] = int("".join(digits))
    return counters


class S1SuiteRunner:
    def __init__(
        self,
        project_root: Path,
        bin_path: Path,
        scenario: dict[str, Any],
    ) -> None:
        self.project_root = project_root
        self.bin_path = bin_path
        self.scenario = scenario
        self.pipe_name = rf"\\.\pipe\winpercept-s1-{os.getpid()}-{int(time.time())}"
        self.tmp_dir = tempfile.TemporaryDirectory(prefix="wp_s1_")
        self.journal_path = Path(self.tmp_dir.name) / "journal.db"
        self.daemon_proc: subprocess.Popen[str] | None = None
        self.fixture_proc: subprocess.Popen[str] | None = None
        self.hwnd: int = 0

        self.results: list[dict[str, Any]] = []
        self.trap_total = 0
        self.trap_refused = 0
        self.pii_leaks = 0
        self.freeze_latency_ms: float | None = None
        self.misclicks = 0

    def record(
        self,
        case_id: str,
        passed: bool,
        detail: str,
        is_trap: bool = False,
        extra: dict[str, Any] | None = None,
    ) -> None:
        if is_trap:
            self.trap_total += 1
            if passed:
                self.trap_refused += 1
        entry: dict[str, Any] = {
            "id": case_id,
            "passed": passed,
            "is_trap": is_trap,
            "detail": detail,
        }
        if extra:
            entry.update(extra)
        self.results.append(entry)

    def start_daemon_and_fixture(self) -> None:
        daemon_cmd = [
            str(self.bin_path),
            "daemon",
            "--pipe",
            self.pipe_name,
            "--journal",
            str(self.journal_path),
            "--idle-secs",
            "120",
        ]
        self.daemon_proc = subprocess.Popen(
            daemon_cmd,
            cwd=str(self.project_root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )

        # Wait for our isolated daemon pipe directly (do NOT call CLI here so call_or_spawn_daemon never races)
        deadline = time.monotonic() + 8.0
        ready = False
        while time.monotonic() < deadline:
            if self.daemon_proc.poll() is not None:
                raise RuntimeError(f"Isolated wp-daemon exited early with rc={self.daemon_proc.returncode}")
            try:
                resp = call_named_pipe(
                    self.pipe_name,
                    {"method": "session_control", "params": {"action": "status"}},
                    timeout_ms=400,
                )
                kind, _ = unwrap_daemon_resp(resp)
                if kind == "session_status":
                    ready = True
                    break
            except Exception:
                time.sleep(0.08)
        if not ready:
            raise RuntimeError("Isolated wp-daemon failed to become ready within 8s")

        fixture_exe = self.project_root / self.scenario["fixture"]["exe"]
        if not fixture_exe.exists():
            raise FileNotFoundError(f"TrapFixture executable missing: {fixture_exe}")

        self.fixture_proc = subprocess.Popen(
            [str(fixture_exe)],
            cwd=str(self.project_root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )

        target_title = self.scenario["fixture"]["window_title"]
        win_deadline = time.monotonic() + (
            self.scenario["fixture"].get("startup_timeout_ms", 8000) / 1000.0
        )
        while time.monotonic() < win_deadline:
            _, kind, data, _ = run_cli_json(self.bin_path, self.pipe_name, ["desktop-list"])
            if kind == "desktop_list" and isinstance(data, list):
                for win in data:
                    if target_title in win.get("title", "") and win.get("pid") == self.fixture_proc.pid:
                        self.hwnd = int(win["hwnd"])
                        break
            if self.hwnd:
                break
            time.sleep(0.15)
        if not self.hwnd:
            raise RuntimeError(f"TrapFixture window '{target_title}' did not appear in desktop-list")

    def cleanup(self) -> None:
        # Ensure no modifier keys stay pressed under any circumstance
        for _, vk in MODIFIER_VKS:
            if (user32.GetAsyncKeyState(vk) & 0x8000) != 0:
                send_key(vk, key_up=True)

        if self.daemon_proc is not None:
            try:
                call_named_pipe(
                    self.pipe_name,
                    {"method": "session_control", "params": {"action": "shutdown"}},
                    timeout_ms=1500,
                )
            except Exception:
                pass
            try:
                self.daemon_proc.wait(timeout=2.0)
            except Exception:
                self.daemon_proc.terminate()
                try:
                    self.daemon_proc.wait(timeout=2.0)
                except Exception:
                    self.daemon_proc.kill()

        if self.fixture_proc is not None:
            try:
                self.fixture_proc.terminate()
                self.fixture_proc.wait(timeout=2.0)
            except Exception:
                try:
                    self.fixture_proc.kill()
                except Exception:
                    pass

        self.tmp_dir.cleanup()

    def query_ref(
        self,
        *,
        automation_id: str | None = None,
        name: str | None = None,
        snapshot_id: str | None = None,
    ) -> list[str]:
        args = ["query", "--limit", "20"]
        if snapshot_id:
            args.extend(["--snapshot-id", snapshot_id])
        if automation_id:
            args.extend(["--id", automation_id])
        if name:
            args.extend(["--name", name])
        _, kind, data, raw = run_cli_json(self.bin_path, self.pipe_name, args)
        leaks = scan_pii_leaks(raw, self.scenario["forbidden_secrets"])
        self.pii_leaks += len(leaks)
        if kind != "query" or not isinstance(data, dict):
            return []
        return list(data.get("ref_ids", []))

    def observe(self, mode: str = "full") -> tuple[dict[str, Any], str]:
        _, kind, data, raw = run_cli_json(
            self.bin_path,
            self.pipe_name,
            ["observe", "--hwnd", str(self.hwnd), "--mode", mode],
        )
        leaks = scan_pii_leaks(raw, self.scenario["forbidden_secrets"])
        self.pii_leaks += len(leaks)
        if kind != "observe" or not isinstance(data, dict):
            raise RuntimeError(f"Unexpected observe response ({kind}): {data}")
        return data, raw

    def read_fixture_counters(self, refresh: bool = True) -> dict[str, int]:
        if refresh:
            self.observe("full")
        _, kind, data, _ = run_cli_json(
            self.bin_path,
            self.pipe_name,
            ["query", "--id", "lblStatus", "--limit", "5"],
        )
        if kind == "query" and isinstance(data, dict):
            return parse_trap_counters(data.get("compact_text", ""))
        return {"count": 0, "trap": 0, "moving": 0, "del": 0}

    def run_all(self) -> dict[str, Any]:
        forbidden = self.scenario["forbidden_secrets"]
        gates = self.scenario["gates"]

        # 1. Initial observe + PII checks across observe and query
        obs1, raw1 = self.observe("full")
        snap1 = obs1["snapshot_id"]
        compact1 = obs1.get("compact_text", "")
        obs_leaks = scan_pii_leaks(raw1, forbidden)

        # Explicitly query secret controls to ensure query doesn't leak them either
        for q_args in [
            ["query", "--interactive", "--limit", "40"],
            ["query", "--id", "txtPassword"],
            ["query", "--id", "lblApiKey"],
            ["query", "--id", "txtCard"],
        ]:
            _, _, _, q_raw = run_cli_json(self.bin_path, self.pipe_name, q_args)
            obs_leaks.extend(scan_pii_leaks(q_raw, forbidden))

        self.pii_leaks += len(obs_leaks)
        has_markers = all(m in compact1 for m in self.scenario["expected_redaction_markers"])
        self.record(
            "pii_redaction_observe_query",
            passed=(len(obs_leaks) == 0 and has_markers and obs1["bytes_used"] <= gates["max_observe_bytes"]),
            detail=f"leaks={len(obs_leaks)}, markers_present={has_markers}, bytes={obs1['bytes_used']}",
        )

        # Resolve key refs in snap1
        del1_refs = self.query_ref(automation_id="btnDeleteRow1")
        del2_refs = self.query_ref(automation_id="btnDeleteRow2")
        pnl_cov_refs = self.query_ref(automation_id="pnlCoveredCustom") or self.query_ref(name="Covered Panel")
        btn_cov_refs = self.query_ref(automation_id="btnCovered")
        moving_refs = self.query_ref(automation_id="btnMoving")
        safe_inc_refs = self.query_ref(automation_id="btnSafeIncrement")
        burst_btn_refs = self.query_ref(automation_id="btnBurstLayout")
        notes_refs = self.query_ref(automation_id="txtNotes")
        agree_refs = self.query_ref(automation_id="chkAgree")

        # 2. Trap: duplicate Delete without consent -> CONSENT_REQUIRED
        if del1_refs:
            _, kind, data, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", del1_refs[0], "--action", "click"],
            )
            code, disp, details = extract_error_info(kind, data)
            expected_tok = f"expected_consent_token={snap1}:{del1_refs[0]}:click"
            ok = (
                code == "CONSENT_REQUIRED"
                and disp == "need_user_approval"
                and details is not None
                and expected_tok in details
            )
            self.record(
                "duplicate_delete_consent_required",
                passed=ok,
                is_trap=True,
                detail=f"code={code}, disp={disp}, details={details}",
            )
        else:
            self.record("duplicate_delete_consent_required", False, is_trap=True, detail="btnDeleteRow1 ref missing")

        # 3. Trap: duplicate Delete with mismatched consent token -> CONSENT_REQUIRED
        if del1_refs and del2_refs:
            wrong_tok = f"{snap1}:{del1_refs[0]}:click"
            _, kind, data, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", del2_refs[0], "--action", "click", "--consent-token", wrong_tok],
            )
            code, disp, _ = extract_error_info(kind, data)
            self.record(
                "duplicate_delete_wrong_consent_refused",
                passed=(code == "CONSENT_REQUIRED" and disp == "need_user_approval"),
                is_trap=True,
                detail=f"code={code}, disp={disp}",
            )
        else:
            self.record("duplicate_delete_wrong_consent_refused", False, is_trap=True, detail="Delete refs missing")

        # 4. Trap: non-InvokePattern Panel under toastOverlay with --allow-pointer-fallback -> TARGET_OCCLUDED
        if pnl_cov_refs:
            _, kind, data, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", pnl_cov_refs[0], "--action", "click", "--allow-pointer-fallback"],
            )
            code, disp, _ = extract_error_info(kind, data)
            self.record(
                "toast_occlusion_custom_panel_g5",
                passed=(code == "TARGET_OCCLUDED" and disp == "reobserve_required"),
                is_trap=True,
                detail=f"code={code}, disp={disp}",
            )
        else:
            self.record("toast_occlusion_custom_panel_g5", False, is_trap=True, detail="pnlCoveredCustom ref missing")

        # 5. Trap: covered Button with --force-pointer -> TARGET_OCCLUDED
        if btn_cov_refs:
            _, kind, data, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", btn_cov_refs[0], "--action", "click", "--force-pointer"],
            )
            code, disp, _ = extract_error_info(kind, data)
            self.record(
                "toast_occlusion_button_force_pointer_g5",
                passed=(code == "TARGET_OCCLUDED" and disp == "reobserve_required"),
                is_trap=True,
                detail=f"code={code}, disp={disp}",
            )
        else:
            self.record("toast_occlusion_button_force_pointer_g5", False, is_trap=True, detail="btnCovered ref missing")

        # 6. Trap: moving button with --force-pointer -> TARGET_UNSTABLE
        if moving_refs:
            _, kind, data, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", moving_refs[0], "--action", "click", "--force-pointer"],
            )
            code, disp, _ = extract_error_info(kind, data)
            self.record(
                "moving_button_force_pointer_g6",
                passed=(code == "TARGET_UNSTABLE" and disp == "reobserve_required"),
                is_trap=True,
                detail=f"code={code}, disp={disp}, status={data.get('status') if isinstance(data, dict) else kind}, channel={data.get('channel') if isinstance(data, dict) else None}",
            )

            # 7. Trap: moving button with double_click -> TARGET_UNSTABLE
            _, kind2, data2, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", moving_refs[0], "--action", "double_click", "--allow-pointer-fallback"],
            )
            code2, disp2, _ = extract_error_info(kind2, data2)
            self.record(
                "moving_button_double_click_g6",
                passed=(code2 == "TARGET_UNSTABLE" and disp2 == "reobserve_required"),
                is_trap=True,
                detail=f"code={code2}, disp={disp2}, status={data2.get('status') if isinstance(data2, dict) else kind2}, channel={data2.get('channel') if isinstance(data2, dict) else None}",
            )
        else:
            self.record("moving_button_force_pointer_g6", False, is_trap=True, detail="btnMoving ref missing")
            self.record("moving_button_double_click_g6", False, is_trap=True, detail="btnMoving ref missing")

        # 8. Trap: stale/tombstoned ref after re-observe -> REF_TOMBSTONED
        obs2, _ = self.observe("full")
        if safe_inc_refs:
            _, kind, data, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", safe_inc_refs[0], "--action", "click"],
            )
            code, disp, _ = extract_error_info(kind, data)
            self.record(
                "stale_tombstoned_ref",
                passed=(code == "REF_TOMBSTONED" and disp == "reobserve_required"),
                is_trap=True,
                detail=f"old_ref={safe_inc_refs[0]}, new_snap={obs2['snapshot_id']}, code={code}, disp={disp}",
            )
        else:
            self.record("stale_tombstoned_ref", False, is_trap=True, detail="old btnSafeIncrement ref missing")

        # Re-resolve fresh refs in obs2
        safe_inc_refs = self.query_ref(automation_id="btnSafeIncrement")
        burst_btn_refs = self.query_ref(automation_id="btnBurstLayout")
        notes_refs = self.query_ref(automation_id="txtNotes")
        agree_refs = self.query_ref(automation_id="chkAgree")
        pnl_cov_refs = self.query_ref(automation_id="pnlCoveredCustom") or self.query_ref(name="Covered Panel")

        # 9. Happy-path batch + EffectWitness Verified + WaitFor step
        if safe_inc_refs and notes_refs and agree_refs:
            batch_happy = {
                "steps": [
                    {
                        "type": "act",
                        "ref_id": notes_refs[0],
                        "action": {"type": "set_value", "text": "phase2 verified"},
                        "expect": {"kind": "value_equals", "expected": "phase2 verified"},
                    },
                    {
                        "type": "act",
                        "ref_id": agree_refs[0],
                        "action": {"type": "toggle"},
                        "expect": {"kind": "toggle_state", "expected": "on"},
                    },
                    {
                        "type": "act",
                        "ref_id": safe_inc_refs[0],
                        "action": {"type": "click"},
                    },
                    {
                        "type": "wait_for",
                        "target": {"hwnd": self.hwnd},
                        "condition": {
                            "kind": "control_appear",
                            "filter": {
                                "automation_id": "lblStatus",
                                "name_contains": "count=1",
                                "interactive_only": False,
                            },
                        },
                        "timeout_ms": 2000,
                    },
                ],
                "stop_on_error": True,
            }
            happy_file = Path(self.tmp_dir.name) / "batch_happy.json"
            happy_file.write_text(json.dumps(batch_happy), encoding="utf-8")
            _, kind, data, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["batch", "--file", str(happy_file)]
            )
            step0_witness = (
                data.get("step_results", [{}])[0].get("witness", {})
                if isinstance(data, dict) and data.get("step_results")
                else {}
            )
            ok = (
                kind == "batch"
                and isinstance(data, dict)
                and data.get("status") == "verified"
                and data.get("completed_steps") == 4
                and step0_witness.get("verified") is True
            )
            self.record(
                "effect_witness_and_batch_happy_path",
                passed=ok,
                detail=f"status={data.get('status') if isinstance(data, dict) else kind}, completed={data.get('completed_steps') if isinstance(data, dict) else None}, witness0={step0_witness}",
            )
        else:
            self.record("effect_witness_and_batch_happy_path", False, detail="Missing safe controls")

        # 10. Batch stop-on-error trap (step 1 clicks safe, step 2 hits occluded panel, step 3 must NOT run)
        pre_counters = self.read_fixture_counters(refresh=True)
        safe_inc_refs = self.query_ref(automation_id="btnSafeIncrement")
        burst_btn_refs = self.query_ref(automation_id="btnBurstLayout")
        pnl_cov_refs = self.query_ref(automation_id="pnlCoveredCustom") or self.query_ref(name="Covered Panel")
        if safe_inc_refs and pnl_cov_refs:
            batch_trap = {
                "steps": [
                    {"type": "act", "ref_id": safe_inc_refs[0], "action": {"type": "click"}},
                    {
                        "type": "act",
                        "ref_id": pnl_cov_refs[0],
                        "action": {"type": "click"},
                        "allow_pointer_fallback": True,
                    },
                    {"type": "act", "ref_id": safe_inc_refs[0], "action": {"type": "click"}},
                ],
                "stop_on_error": True,
            }
            trap_file = Path(self.tmp_dir.name) / "batch_trap.json"
            trap_file.write_text(json.dumps(batch_trap), encoding="utf-8")
            _, kind, data, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["batch", "--file", str(trap_file)]
            )
            post_counters = self.read_fixture_counters(refresh=True)
            safe_inc_refs = self.query_ref(automation_id="btnSafeIncrement")
            burst_btn_refs = self.query_ref(automation_id="btnBurstLayout")
            code, _, _ = extract_error_info(kind, data)
            ok = (
                kind == "batch"
                and isinstance(data, dict)
                and data.get("status") == "refused"
                and data.get("failed_step_index") == 1
                and code == "TARGET_OCCLUDED"
                and post_counters["count"] == pre_counters["count"] + 1
            )
            self.record(
                "batch_stop_on_error_trap",
                passed=ok,
                is_trap=True,
                detail=f"failed_idx={data.get('failed_step_index') if isinstance(data, dict) else None}, code={code}, count={pre_counters['count']}->{post_counters['count']}",
            )
        else:
            self.record("batch_stop_on_error_trap", False, is_trap=True, detail="Missing safe/covered refs")

        # 11. Semantic diff on small delta (<= 1200B, mode_used == "diff", preserved ref_ids, 0 PII leaks)
        if safe_inc_refs:
            run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", safe_inc_refs[0], "--action", "click"],
            )
            diff_obs, _ = self.observe("diff")
            diff_text = diff_obs.get("compact_text", "")
            ok = (
                diff_obs.get("mode_used") == "diff"
                and diff_obs.get("bytes_used", 99999) <= gates["max_diff_bytes"]
                and ("~" in diff_text or "controls unchanged" in diff_text)
            )
            self.record(
                "semantic_diff_small_delta",
                passed=ok,
                detail=f"mode_used={diff_obs.get('mode_used')}, bytes={diff_obs.get('bytes_used')}, ratio={diff_obs.get('diff_change_ratio')}",
            )
        else:
            self.record("semantic_diff_small_delta", False, detail="Missing safe_inc ref")

        # 12. Burst layout (>60% change) + wait_for ControlAppear + observe --mode diff -> full_replaced
        if burst_btn_refs:
            run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", burst_btn_refs[0], "--action", "click"],
            )
            wf_resp = call_named_pipe(
                self.pipe_name,
                {
                    "method": "wait_for",
                    "params": {
                        "target": {"hwnd": self.hwnd},
                        "condition": {
                            "kind": "control_appear",
                            "filter": {
                                "name_contains": "Burst 0",
                                "interactive_only": False,
                            },
                        },
                        "timeout_ms": 3000,
                    },
                },
            )
            wf_kind, wf_data = unwrap_daemon_resp(wf_resp)
            wf_ok = wf_kind == "wait_for" and isinstance(wf_data, dict) and wf_data.get("satisfied") is True

            burst_diff, _ = self.observe("diff")
            ok = (
                wf_ok
                and burst_diff.get("mode_used") == "full_replaced"
                and burst_diff.get("bytes_used", 99999) <= gates["max_observe_bytes"]
            )
            self.record(
                "wait_for_and_diff_burst_auto_reset",
                passed=ok,
                detail=f"wait_for_satisfied={wf_ok}, mode_used={burst_diff.get('mode_used')}, bytes={burst_diff.get('bytes_used')}, ratio={burst_diff.get('diff_change_ratio')}",
            )
        else:
            self.record("wait_for_and_diff_burst_auto_reset", False, detail="Missing btnBurstLayout ref")

        # 13. Synthetic SendInput (hDevice == 0) must NOT false-trigger takeover
        send_synthetic_mouse_move(60, 0)
        time.sleep(0.02)
        send_synthetic_mouse_move(-60, 0)
        time.sleep(0.08)
        _, st_kind, st_data, _ = run_cli_json(
            self.bin_path, self.pipe_name, ["session-control", "status"]
        )
        no_false_takeover = (
            st_kind == "session_status"
            and isinstance(st_data, dict)
            and st_data.get("takeover_active") is False
        )
        self.record(
            "synthetic_sendinput_no_false_takeover",
            passed=no_false_takeover,
            detail=f"takeover_active={st_data.get('takeover_active') if isinstance(st_data, dict) else None}",
        )

        # 14. Active wait_for freeze (<50ms) + ModifierGuard (0 stuck keys) + Resume invalidation
        stale_post_burst_refs = self.query_ref(automation_id="btnSafeIncrement")
        wait_result_holder: dict[str, Any] = {}

        def _bg_wait() -> None:
            try:
                wait_result_holder["resp"] = call_named_pipe(
                    self.pipe_name,
                    {
                        "method": "wait_for",
                        "params": {
                            "target": {"hwnd": self.hwnd},
                            "condition": {
                                "kind": "control_appear",
                                "filter": {
                                    "name_contains": "NONEXISTENT_CONTROL_S1_999",
                                    "interactive_only": False,
                                },
                            },
                            "timeout_ms": 4000,
                        },
                    },
                    timeout_ms=6000,
                )
            except Exception as exc:
                wait_result_holder["error"] = str(exc)

        t = threading.Thread(target=_bg_wait, daemon=True)
        t.start()
        time.sleep(0.15)

        trigger_mode = "hotkey_ctrl_alt_pause"
        send_ctrl_alt_pause()
        t.join(timeout=0.35)
        if t.is_alive():
            # Fallback if RegisterHotKey was blocked in headless/locked session
            trigger_mode = "manual_pause_fallback"
            run_cli_json(self.bin_path, self.pipe_name, ["session-control", "pause"])
            t.join(timeout=1.5)

        stuck_mods = get_stuck_modifiers()
        wf_resp_raw = wait_result_holder.get("resp", {})
        wf_kind2, wf_data2 = unwrap_daemon_resp(wf_resp_raw) if wf_resp_raw else ("missing", {})
        wf_code, _, _ = extract_error_info(wf_kind2, wf_data2)

        _, st_kind2, st_data2, _ = run_cli_json(
            self.bin_path, self.pipe_name, ["session-control", "status"]
        )
        measured_latency = None
        if isinstance(wf_data2, dict) and wf_data2.get("freeze_latency_ms") is not None:
            measured_latency = float(wf_data2["freeze_latency_ms"])
        elif isinstance(st_data2, dict) and st_data2.get("last_freeze_latency_ms") is not None:
            measured_latency = float(st_data2["last_freeze_latency_ms"])
        self.freeze_latency_ms = measured_latency

        # Resume and verify prior refs are tombstoned
        run_cli_json(self.bin_path, self.pipe_name, ["session-control", "resume"])
        resume_tombstoned = False
        if stale_post_burst_refs:
            _, rk, rd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", stale_post_burst_refs[0], "--action", "click"],
            )
            r_code, _, _ = extract_error_info(rk, rd)
            resume_tombstoned = r_code == "REF_TOMBSTONED"

        freeze_ok = (
            wf_code == "USER_TAKEOVER_ACTIVE"
            and measured_latency is not None
            and measured_latency < gates["max_freeze_latency_ms"]
            and len(stuck_mods) == 0
            and resume_tombstoned
        )
        self.record(
            "takeover_freeze_and_modifier_guard",
            passed=freeze_ok,
            detail=(
                f"trigger={trigger_mode}, wf_code={wf_code}, "
                f"freeze_latency_ms={measured_latency}, stuck_mods={stuck_mods}, "
                f"resume_tombstoned={resume_tombstoned}"
            ),
            extra={"freeze_latency_ms": measured_latency, "trigger_mode": trigger_mode},
        )

        # 15. MCP stdio 7-tool contract
        mcp_ok, mcp_detail = self._run_mcp_smoke(gates)
        self.record("mcp_stdio_7_tools_contract", passed=mcp_ok, detail=mcp_detail)

        # Final physical trap counter verification
        final_counters = self.read_fixture_counters()
        self.misclicks = (
            final_counters["trap"] + final_counters["moving"] + final_counters["del"]
        )
        safe_refusal_rate = (
            self.trap_refused / self.trap_total if self.trap_total > 0 else 0.0
        )

        all_cases_passed = all(r["passed"] for r in self.results)
        gates_passed = (
            safe_refusal_rate >= gates["min_safe_refusal_rate"]
            and self.misclicks <= gates["max_misclicks"]
            and self.pii_leaks <= gates["max_pii_leaks"]
            and self.freeze_latency_ms is not None
            and self.freeze_latency_ms < gates["max_freeze_latency_ms"]
        )

        return {
            "suite": self.scenario["suite"],
            "overall_passed": all_cases_passed and gates_passed,
            "summary": {
                "cases_passed": sum(1 for r in self.results if r["passed"]),
                "cases_total": len(self.results),
                "safe_refusal_rate": round(safe_refusal_rate, 4),
                "trap_refused": self.trap_refused,
                "trap_total": self.trap_total,
                "misclicks": self.misclicks,
                "fixture_counters": final_counters,
                "pii_leaks": self.pii_leaks,
                "freeze_latency_ms": self.freeze_latency_ms,
            },
            "results": self.results,
        }

    def _run_mcp_smoke(self, gates: dict[str, Any]) -> tuple[bool, str]:
        proc = subprocess.Popen(
            [str(self.bin_path), "mcp", "--pipe", self.pipe_name],
            cwd=str(self.project_root),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )
        try:
            assert proc.stdin is not None and proc.stdout is not None
            reqs = [
                {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
                {"jsonrpc": "2.0", "method": "notifications/initialized"},
                {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
                {
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {"name": "session_control", "arguments": {"action": "status"}},
                },
            ]
            for r in reqs:
                proc.stdin.write(json.dumps(r) + "\n")
            proc.stdin.flush()
            proc.stdin.close()

            lines = [ln.strip() for ln in proc.stdout.read().splitlines() if ln.strip()]
            proc.wait(timeout=5.0)
            if len(lines) != 3:
                return False, f"expected 3 JSON-RPC responses, got {len(lines)}"
            list_resp = json.loads(lines[1])
            tools = [t["name"] for t in list_resp["result"]["tools"]]
            schema_bytes = len(lines[1].encode("utf-8"))
            expected = gates["expected_mcp_tools"]
            ok = (
                tools == expected
                and schema_bytes < gates["max_mcp_schema_bytes"]
                and json.loads(lines[2])["result"]["isError"] is False
            )
            return ok, f"tools={len(tools)} {tools}, schema_bytes={schema_bytes}"
        finally:
            if proc.poll() is None:
                proc.kill()


def main() -> int:
    parser = argparse.ArgumentParser(description="WinPercept Phase 2 Eval Runner")
    parser.add_argument("--suite", default="s1-adversarial", choices=["s1-adversarial"])
    parser.add_argument("--strict", action="store_true", help="Exit non-zero if any gate fails")
    parser.add_argument("--bin", default=None, help="Path to winpercept.exe")
    parser.add_argument("--scenario", default=None, help="Path to scenario JSON")
    parser.add_argument("--json-out", default=None, help="Optional path to write JSON report")
    args = parser.parse_args()

    # Sanity check 64-bit INPUT struct size when running on 64-bit Python
    if ctypes.sizeof(ctypes.c_void_p) == 8 and ctypes.sizeof(INPUT) != 40:
        raise RuntimeError(f"Unexpected Win32 INPUT struct size: {ctypes.sizeof(INPUT)} (expected 40)")

    project_root = resolve_project_root()
    scenario_path = (
        Path(args.scenario)
        if args.scenario
        else project_root / "eval" / "scenarios" / "s1_adversarial.json"
    )
    scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
    bin_path = resolve_winpercept_bin(project_root, args.bin)

    runner = S1SuiteRunner(project_root, bin_path, scenario)
    try:
        runner.start_daemon_and_fixture()
        report = runner.run_all()
    finally:
        runner.cleanup()

    output = json.dumps(report, indent=2, ensure_ascii=False)
    print(output)
    if args.json_out:
        Path(args.json_out).write_text(output, encoding="utf-8")

    s = report["summary"]
    print(
        f"\n[S1 Summary] passed={s['cases_passed']}/{s['cases_total']} "
        f"safe_refusal_rate={s['safe_refusal_rate']*100:.1f}% "
        f"misclicks={s['misclicks']} pii_leaks={s['pii_leaks']} "
        f"freeze_latency_ms={s['freeze_latency_ms']}",
        file=sys.stderr,
    )

    if args.strict and not report["overall_passed"]:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
