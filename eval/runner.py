"""WinPercept Phase 2 & 3 (v0.3.0) Multi-Suite Acceptance Runner (S1-S4).

Usage:
    uv run python eval/runner.py --suite s1-adversarial --strict
    uv run python eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict
    uv run python eval/runner.py --suite all --strict
"""

from __future__ import annotations

import argparse
import base64
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any
import urllib.request
import zlib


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


def decode_png_rgb(png_bytes: bytes) -> tuple[int, int, bytes, int]:
    """Minimal stdlib PNG decoder returning (width, height, raw_rgb_or_rgba, bpp)."""
    if not png_bytes.startswith(b"\x89PNG\r\n\x1a\n"):
        raise ValueError("Invalid PNG signature")
    pos = 8
    width = height = 0
    color_type = 6
    idat_parts: list[bytes] = []
    while pos + 8 <= len(png_bytes):
        length, ctype = struct.unpack(">I4s", png_bytes[pos : pos + 8])
        data = png_bytes[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            width, height, bit_depth, color_type, comp, filt, interlace = struct.unpack(">IIBBBBB", data)
            if bit_depth != 8 or comp != 0 or filt != 0 or interlace != 0 or color_type not in (2, 6):
                raise ValueError(f"Unsupported PNG IHDR format: bit={bit_depth}, color={color_type}")
        elif ctype == b"IDAT":
            idat_parts.append(data)
        elif ctype == b"IEND":
            break

    bpp = 4 if color_type == 6 else 3
    stride = width * bpp
    raw = zlib.decompress(b"".join(idat_parts))
    out = bytearray(height * stride)

    def paeth(a: int, b: int, c: int) -> int:
        p = a + b - c
        pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
        if pa <= pb and pa <= pc:
            return a
        return b if pb <= pc else c

    src_pos = 0
    for y in range(height):
        ftype = raw[src_pos]
        src_pos += 1
        row_start = y * stride
        for x in range(stride):
            val = raw[src_pos + x]
            left = out[row_start + x - bpp] if x >= bpp else 0
            up = out[row_start - stride + x] if y > 0 else 0
            up_left = out[row_start - stride + x - bpp] if (y > 0 and x >= bpp) else 0
            if ftype == 0:
                recon = val
            elif ftype == 1:
                recon = (val + left) & 0xFF
            elif ftype == 2:
                recon = (val + up) & 0xFF
            elif ftype == 3:
                recon = (val + ((left + up) >> 1)) & 0xFF
            elif ftype == 4:
                recon = (val + paeth(left, up, up_left)) & 0xFF
            else:
                raise ValueError(f"Unsupported PNG filter {ftype}")
            out[row_start + x] = recon
        src_pos += stride
    return width, height, bytes(out), bpp


class LoopbackMockCdpServer:
    """Pure-stdlib loopback HTTP + RFC 6455 WebSocket mock CDP server for S3."""

    def __init__(self) -> None:
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(16)
        self.sock.settimeout(0.2)
        self.port: int = int(self.sock.getsockname()[1])
        self.target_id = "mock-page-1"
        self.page_url = f"http://127.0.0.1:{self.port}/app"
        self.loader_id = "mock-loader-1"
        self.button_text = "Save"
        self.input_value = "initial"
        self.click_count = 0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        try:
            self.sock.close()
        except Exception:
            pass
        self._thread.join(timeout=2.0)

    def _serve(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            t = threading.Thread(target=self._handle_conn, args=(conn,), daemon=True)
            t.start()

    def _handle_conn(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(3.0)
            buf = b""
            while b"\r\n\r\n" not in buf:
                chunk = conn.recv(4096)
                if not chunk:
                    return
                buf += chunk
            header_text = buf.split(b"\r\n\r\n", 1)[0].decode("latin-1")
            lines = header_text.split("\r\n")
            req_line = lines[0] if lines else ""
            headers: dict[str, str] = {}
            for ln in lines[1:]:
                if ":" in ln:
                    k, v = ln.split(":", 1)
                    headers[k.strip().lower()] = v.strip()

            if "upgrade" in headers and headers["upgrade"].lower() == "websocket":
                ws_key = headers.get("sec-websocket-key", "")
                accept = base64.b64encode(
                    hashlib.sha1((ws_key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()
                ).decode("ascii")
                conn.sendall(
                    (
                        "HTTP/1.1 101 Switching Protocols\r\n"
                        "Upgrade: websocket\r\n"
                        "Connection: Upgrade\r\n"
                        f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
                    ).encode("ascii")
                )
                self._handle_ws(conn)
            elif req_line.startswith("GET /json/list"):
                body = json.dumps(
                    [
                        {
                            "id": self.target_id,
                            "type": "page",
                            "title": "Mock CDP Page",
                            "url": self.page_url,
                            "webSocketDebuggerUrl": f"ws://127.0.0.1:{self.port}/devtools/page/{self.target_id}",
                        }
                    ]
                ).encode("utf-8")
                conn.sendall(
                    (
                        "HTTP/1.1 200 OK\r\n"
                        "Content-Type: application/json\r\n"
                        f"Content-Length: {len(body)}\r\n"
                        "Connection: close\r\n\r\n"
                    ).encode("ascii")
                    + body
                )
            else:
                conn.sendall(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        except Exception:
            pass
        finally:
            try:
                conn.close()
            except Exception:
                pass

    def _recv_exact(self, conn: socket.socket, n: int) -> bytes:
        out = bytearray()
        while len(out) < n:
            chunk = conn.recv(n - len(out))
            if not chunk:
                raise EOFError("ws EOF")
            out.extend(chunk)
        return bytes(out)

    def _send_ws_frame(self, conn: socket.socket, opcode: int, payload: bytes) -> None:
        hdr = bytearray([0x80 | (opcode & 0x0F)])
        ln = len(payload)
        if ln < 126:
            hdr.append(ln)
        elif ln < 65536:
            hdr.append(126)
            hdr.extend(struct.pack(">H", ln))
        else:
            hdr.append(127)
            hdr.extend(struct.pack(">Q", ln))
        conn.sendall(bytes(hdr) + payload)

    def _handle_ws(self, conn: socket.socket) -> None:
        while not self._stop.is_set():
            b1, b2 = self._recv_exact(conn, 2)
            opcode = b1 & 0x0F
            masked = (b2 & 0x80) != 0
            ln = b2 & 0x7F
            if ln == 126:
                ln = struct.unpack(">H", self._recv_exact(conn, 2))[0]
            elif ln == 127:
                ln = struct.unpack(">Q", self._recv_exact(conn, 8))[0]
            mask = self._recv_exact(conn, 4) if masked else b""
            raw = bytearray(self._recv_exact(conn, ln))
            if masked:
                for i in range(ln):
                    raw[i] ^= mask[i % 4]
            if opcode == 0x8:
                self._send_ws_frame(conn, 0x8, b"")
                break
            if opcode == 0x9:
                self._send_ws_frame(conn, 0xA, bytes(raw))
                continue
            if opcode != 0x1:
                continue

            msg = json.loads(bytes(raw).decode("utf-8"))
            req_id = msg.get("id", 1)
            method = msg.get("method", "Runtime.evaluate")
            if method == "Page.getFrameTree":
                reply = json.dumps(
                    {
                        "id": req_id,
                        "result": {
                            "frameTree": {
                                "frame": {
                                    "url": self.page_url,
                                    "loaderId": self.loader_id,
                                }
                            }
                        },
                    }
                ).encode("utf-8")
                self._send_ws_frame(conn, 0x1, reply)
                continue
            expr = msg.get("params", {}).get("expression", "")
            val = self._eval_mock_js(expr)
            reply = json.dumps({"id": req_id, "result": {"result": {"type": "object", "value": val}}}).encode("utf-8")
            self._send_ws_frame(conn, 0x1, reply)

    def _mock_target_fp(self, selector: str, include_text: bool) -> str:
        if selector == "#username":
            meta = {
                "tag": "input",
                "role": "textbox",
                "id": "username",
                "ariaLabel": "Username",
                "name": "username",
                "type": "text",
                "placeholder": "",
                "href": "",
                "formAction": "",
                "text": "",
            }
        else:
            meta = {
                "tag": "button",
                "role": "button",
                "id": "btnSave",
                "ariaLabel": "",
                "name": "",
                "type": "button",
                "placeholder": "",
                "href": "",
                "formAction": "",
                "text": self.button_text if include_text else "",
            }
        return json.dumps(meta, separators=(",", ":"))

    def _check_atomic_guard(self, expr: str, selector: str, include_text: bool) -> dict[str, Any] | None:
        m_url = re.search(r"const __wpExpUrl = (\"(?:\\.|[^\"])*\");", expr)
        if m_url:
            exp_url = json.loads(m_url.group(1))
            if exp_url and self.page_url != exp_url:
                return {"page_changed": True, "reason": "url_changed"}
        m_fp = re.search(r"const __wpExpFp = (\"(?:\\.|[^\"])*\");", expr)
        if m_fp:
            exp_fp = json.loads(m_fp.group(1))
            if exp_fp and self._mock_target_fp(selector, include_text) != exp_fp:
                return {"page_changed": True, "reason": "dom_changed"}
        return None

    def _eval_mock_js(self, expr: str) -> dict[str, Any]:
        if "__wpTargetMeta" in expr and "found: false" in expr and "el.click()" not in expr and "desc.set.call" not in expr:
            m_sel = re.search(r"document\.querySelector\((\"(?:\\.|[^\"])*\")\)", expr)
            sel = json.loads(m_sel.group(1)) if m_sel else "#btnSave"
            inc = "__wpTargetMeta(el, true)" in expr
            return {"url": self.page_url, "found": True, "fp": self._mock_target_fp(sel, inc)}
        if "querySelectorAll" in expr:
            return {
                "title": "Mock CDP Page",
                "url": self.page_url,
                "elements": [
                    {
                        "tag": "input",
                        "role": "textbox",
                        "id": "username",
                        "name": "Username",
                        "text": "",
                        "value": self.input_value,
                        "disabled": False,
                        "selector": "#username",
                        "rect": {"left": 20, "top": 20, "right": 220, "bottom": 52},
                    },
                    {
                        "tag": "button",
                        "role": "button",
                        "id": "btnSave",
                        "name": "Save",
                        "text": self.button_text,
                        "value": "",
                        "disabled": False,
                        "selector": "#btnSave",
                        "rect": {"left": 20, "top": 70, "right": 140, "bottom": 106},
                    },
                ],
            }
        if "desc.set.call" in expr:
            guard_err = self._check_atomic_guard(expr, "#username", False)
            if guard_err is not None:
                return guard_err
            m = re.search(r"desc\.set\.call\(el,\s*(\"(?:\\.|[^\"])*\")\)", expr)
            if m:
                self.input_value = json.loads(m.group(1))
            return {"found": True, "disabled": False, "tag": "input", "readback": self.input_value}
        if "el.click()" in expr:
            guard_err = self._check_atomic_guard(expr, "#btnSave", True)
            if guard_err is not None:
                return guard_err
            self.click_count += 1
            return {"found": True, "disabled": False, "clicked": True, "tag": "button", "text": self.button_text}
        return {}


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

        # Ensure this isolated eval daemon does not start frozen by transient desktop input.
        _, st_kind, st_data, _ = run_cli_json(self.bin_path, self.pipe_name, ["session-control", "status"])
        if st_kind == "session_status" and isinstance(st_data, dict) and (st_data.get("paused") or st_data.get("takeover_active")):
            run_cli_json(self.bin_path, self.pipe_name, ["session-control", "resume"])
            _, st_kind2, st_data2, _ = run_cli_json(self.bin_path, self.pipe_name, ["session-control", "status"])
            if st_kind2 == "session_status" and isinstance(st_data2, dict) and (st_data2.get("paused") or st_data2.get("takeover_active")):
                raise EnvironmentBlockedError(
                    "USER_TAKEOVER_ACTIVE",
                    "s1.setup",
                    "isolated eval daemon remained paused/USER_TAKEOVER_ACTIVE after single startup resume (physical input active?)",
                )

        # Wait for WinForms child controls to finish mounting in UIA on slower CI VMs
        controls_ready = False
        startup_resumed_once = False
        controls_deadline = max(win_deadline, time.monotonic() + 5.0)
        while time.monotonic() < controls_deadline:
            try:
                obs_probe, _ = self.observe("full")
                if obs_probe.get("bytes_used", 0) > 400 and self.query_ref(automation_id="btnDeleteRow1") and self.query_ref(automation_id="btnSafeIncrement"):
                    controls_ready = True
                    break
            except Exception as exc:
                if "USER_TAKEOVER_ACTIVE" in str(exc):
                    if startup_resumed_once:
                        raise EnvironmentBlockedError(
                            "USER_TAKEOVER_ACTIVE",
                            "s1.setup.controls_ready",
                            f"physical input kept triggering USER_TAKEOVER_ACTIVE during TrapFixture startup: {exc}",
                        ) from exc
                    startup_resumed_once = True
                    run_cli_json(self.bin_path, self.pipe_name, ["session-control", "resume"])
            time.sleep(0.2)
        if not controls_ready:
            raise RuntimeError(
                f"TrapFixture child controls did not appear in UIA for window '{target_title}' (hwnd={self.hwnd})"
            )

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
            code, _, _ = extract_error_info(kind, data)
            if code == "USER_TAKEOVER_ACTIVE":
                raise EnvironmentBlockedError(
                    "USER_TAKEOVER_ACTIVE",
                    f"{self.scenario.get('suite', 's1-adversarial')}.observe",
                    f"observe aborted by physical input/takeover: {data}",
                )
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
                        "timeout_ms": 4000,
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
                                "name_contains": "Burst 34",
                                "interactive_only": False,
                            },
                        },
                        "timeout_ms": 4000,
                    },
                },
            )
            wf_kind, wf_data = unwrap_daemon_resp(wf_resp)
            wf_ok = wf_kind == "wait_for" and isinstance(wf_data, dict) and wf_data.get("satisfied") is True

            burst_diff, _ = self.observe("diff")
            # Retry once if the shared runner hit the UIA walk timeout mid-tree on the burst layout.
            if burst_diff.get("timed_out") is True and burst_diff.get("mode_used") != "full_replaced":
                time.sleep(0.15)
                burst_diff, _ = self.observe("diff")
            ok = (
                wf_ok
                and burst_diff.get("mode_used") == "full_replaced"
                and burst_diff.get("bytes_used", 99999) <= gates["max_observe_bytes"]
            )
            self.record(
                "wait_for_and_diff_burst_auto_reset",
                passed=ok,
                detail=(
                    f"wait_for_satisfied={wf_ok}, mode_used={burst_diff.get('mode_used')}, "
                    f"bytes={burst_diff.get('bytes_used')}, ratio={burst_diff.get('diff_change_ratio')}, "
                    f"raw_nodes={burst_diff.get('raw_nodes')}, timed_out={burst_diff.get('timed_out')}"
                ),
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

        # 15. MCP stdio 8-tool contract
        mcp_ok, mcp_detail = self._run_mcp_smoke(gates)
        self.record("mcp_stdio_8_tools_contract", passed=mcp_ok, detail=mcp_detail)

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


class SuiteDaemonHelper:
    """Shared isolated daemon + fixture lifecycle helper for S2-S4 suites."""

    def __init__(
        self,
        project_root: Path,
        bin_path: Path,
        prefix: str,
        extra_daemon_args: list[str] | None = None,
    ) -> None:
        self.project_root = project_root
        self.bin_path = bin_path
        self.extra_daemon_args = list(extra_daemon_args) if extra_daemon_args else []
        self.pipe_name = rf"\\.\pipe\winpercept-{prefix}-{os.getpid()}-{int(time.time())}"
        self.tmp_dir = tempfile.TemporaryDirectory(prefix=f"wp_{prefix}_")
        self.journal_path = Path(self.tmp_dir.name) / "journal.db"
        self.daemon_proc: subprocess.Popen[str] | None = None
        self.fixtures: list[subprocess.Popen[str]] = []
        self.results: list[dict[str, Any]] = []

    def start_daemon(self) -> None:
        cmd = [
            str(self.bin_path),
            "daemon",
            "--pipe",
            self.pipe_name,
            "--journal",
            str(self.journal_path),
            "--idle-secs",
            "120",
            *self.extra_daemon_args,
        ]
        self.daemon_proc = subprocess.Popen(
            cmd,
            cwd=str(self.project_root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if self.daemon_proc.poll() is not None:
                raise RuntimeError(f"Daemon exited early with rc={self.daemon_proc.returncode}")
            try:
                resp = call_named_pipe(
                    self.pipe_name,
                    {"method": "session_control", "params": {"action": "status"}},
                    timeout_ms=400,
                )
                kind, _ = unwrap_daemon_resp(resp)
                if kind == "session_status":
                    return
            except Exception:
                time.sleep(0.08)
        raise RuntimeError("Isolated wp-daemon failed to become ready within 8s")

    def launch_fixture(self, exe_rel: str, title: str, timeout_ms: int = 8000) -> tuple[subprocess.Popen[str], int]:
        exe_path = self.project_root / exe_rel
        if not exe_path.exists():
            raise FileNotFoundError(f"Fixture executable missing: {exe_path}")
        proc = subprocess.Popen(
            [str(exe_path)],
            cwd=str(self.project_root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        self.fixtures.append(proc)
        deadline = time.monotonic() + (timeout_ms / 1000.0)
        while time.monotonic() < deadline:
            _, kind, data, _ = run_cli_json(self.bin_path, self.pipe_name, ["desktop-list"])
            if kind == "desktop_list" and isinstance(data, list):
                for win in data:
                    if title in win.get("title", "") and win.get("pid") == proc.pid:
                        return proc, int(win["hwnd"])
            time.sleep(0.15)
        raise RuntimeError(f"Fixture window '{title}' did not appear in desktop-list")

    def stop_fixture(self, proc: subprocess.Popen[str]) -> None:
        if proc.poll() is None:
            try:
                proc.terminate()
                proc.wait(timeout=2.0)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass

    def cleanup(self) -> None:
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
        for proc in self.fixtures:
            self.stop_fixture(proc)
        self.tmp_dir.cleanup()

    def record(self, case_id: str, status: str, detail: str, extra: dict[str, Any] | None = None) -> None:
        entry: dict[str, Any] = {
            "id": case_id,
            "status": status,
            "passed": status != "failed",
            "detail": detail,
        }
        if extra:
            entry.update(extra)
        self.results.append(entry)

    def summarize(self, suite_name: str, extra_summary: dict[str, Any] | None = None) -> dict[str, Any]:
        passed_cnt = sum(1 for r in self.results if r["status"] == "passed")
        skipped_cnt = sum(1 for r in self.results if r["status"] == "skipped_unavailable")
        failed_cnt = sum(1 for r in self.results if r["status"] == "failed")
        summary: dict[str, Any] = {
            "cases_passed": passed_cnt,
            "cases_skipped": skipped_cnt,
            "cases_failed": failed_cnt,
            "cases_total": len(self.results),
        }
        if extra_summary:
            summary.update(extra_summary)
        return {
            "suite": suite_name,
            "overall_passed": failed_cnt == 0,
            "summary": summary,
            "results": self.results,
        }


class S2NativeRunner(SuiteDaemonHelper):
    def __init__(self, project_root: Path, bin_path: Path, scenario: dict[str, Any]) -> None:
        super().__init__(project_root, bin_path, "s2")
        self.scenario = scenario

    def run_all(self) -> dict[str, Any]:
        self.start_daemon()
        _, hwnd = self.launch_fixture(
            self.scenario["fixture"]["exe"],
            self.scenario["fixture"]["window_title"],
            self.scenario["fixture"].get("startup_timeout_ms", 8000),
        )
        gates = self.scenario["gates"]
        forbidden = self.scenario["forbidden_secrets"]

        # 1. ch-sys processes (always allowed) + fail-closed defaults on default daemon
        _, kind, data, _ = run_cli_json(self.bin_path, self.pipe_name, ["channel", "sys", "processes"])
        proc_data = data.get("data", {}) if isinstance(data, dict) else {}
        ok_proc = kind == "channel_op" and data.get("ok") is True and proc_data.get("total", 0) > 0
        self.record("ch_sys_list_processes", "passed" if ok_proc else "failed", f"total={proc_data.get('total')}")

        csv_rel_path = self.project_root / self.scenario["sample_csv"]
        csv_path = str(csv_rel_path)
        _, sk_def, sd_def, _ = run_cli_json(self.bin_path, self.pipe_name, ["channel", "sys", "stat", "--path", csv_path])
        _, tk_def, td_def, _ = run_cli_json(
            self.bin_path, self.pipe_name, ["channel", "sys", "tail", "--path", csv_path, "--max-bytes", "512"]
        )
        _, ck_def, cd_def, _ = run_cli_json(self.bin_path, self.pipe_name, ["channel", "sys", "clipboard-get"])
        stat_def_code = extract_error_info(sk_def, sd_def)[0]
        tail_def_code = extract_error_info(tk_def, td_def)[0]
        clip_def_code = extract_error_info(ck_def, cd_def)[0]
        ok_def_denied = (
            stat_def_code == "POLICY_DENIED"
            and tail_def_code == "POLICY_DENIED"
            and clip_def_code == "POLICY_DENIED"
        )
        self.record(
            "ch_sys_fail_closed_defaults",
            "passed" if ok_def_denied else "failed",
            f"stat={stat_def_code}, tail={tail_def_code}, clipboard={clip_def_code}",
        )

        # 2. Native observe full + diff
        _, ok1, od1, raw1 = run_cli_json(
            self.bin_path, self.pipe_name, ["observe", "--hwnd", str(hwnd), "--mode", "full"]
        )
        leaks = len(scan_pii_leaks(raw1, forbidden))
        _, qk_inc, qd_inc, _ = run_cli_json(self.bin_path, self.pipe_name, ["query", "--id", "btnSafeIncrement"])
        inc_refs = qd_inc.get("ref_ids", []) if qk_inc == "query" and isinstance(qd_inc, dict) else []
        if inc_refs:
            run_cli_json(self.bin_path, self.pipe_name, ["act", "--ref", inc_refs[0], "--action", "click"])
        _, ok2, od2, raw2 = run_cli_json(
            self.bin_path, self.pipe_name, ["observe", "--hwnd", str(hwnd), "--mode", "diff"]
        )
        leaks += len(scan_pii_leaks(raw2, forbidden))
        obs_ok = (
            ok1 == "observe"
            and od1.get("bytes_used", 99999) <= gates["max_observe_bytes"]
            and od1.get("quality_score", 0.0) >= 0.25
            and od1.get("escalate_ocr") is False
            and ok2 == "observe"
            and od2.get("mode_used") == "diff"
            and od2.get("bytes_used", 99999) <= gates["max_diff_bytes"]
            and leaks == 0
        )
        self.record(
            "native_observe_full_and_diff",
            "passed" if obs_ok else "failed",
            f"q={od1.get('quality_score')}, full_b={od1.get('bytes_used')}, diff_b={od2.get('bytes_used')}, leaks={leaks}",
        )

        # 5. Native query + act + wait_for
        _, qkn, qdn, _ = run_cli_json(self.bin_path, self.pipe_name, ["query", "--id", "txtNotes"])
        _, qkc, qdc, _ = run_cli_json(self.bin_path, self.pipe_name, ["query", "--id", "chkAgree"])
        note_refs = qdn.get("ref_ids", []) if qkn == "query" and isinstance(qdn, dict) else []
        chk_refs = qdc.get("ref_ids", []) if qkc == "query" and isinstance(qdc, dict) else []
        act_ok = False
        if note_refs and chk_refs:
            _, ak1, ad1, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--ref", note_refs[0], "--action", "set_value", "--text", "s2 native ok", "--expect-value", "s2 native ok"],
            )
            _, ak2, ad2, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["act", "--ref", chk_refs[0], "--action", "toggle"]
            )
            _, wk, wd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["wait-for", "--hwnd", str(hwnd), "--kind", "control_appear", "--id", "lblStatus", "--name", "count=1", "--timeout-ms", "2000"],
            )
            act_ok = (
                ak1 == "act"
                and ad1.get("status") == "verified"
                and ak2 == "act"
                and ad2.get("status") in ("verified", "accepted_unverified")
                and wk == "wait_for"
                and wd.get("satisfied") is True
            )
        self.record("native_query_act_wait_for", "passed" if act_ok else "failed", f"act_ok={act_ok}")

        # 6. Optional live Notepad / Settings probe
        _, dk, dl, _ = run_cli_json(self.bin_path, self.pipe_name, ["desktop-list"])
        target_win = None
        if dk == "desktop_list" and isinstance(dl, list):
            for w in dl:
                pname = str(w.get("process_name", "")).lower()
                r = w.get("rect", {})
                if pname in ("notepad.exe", "systemsettings.exe") and (r.get("right", 0) - r.get("left", 0)) >= 200:
                    target_win = w
                    break
        if target_win is not None:
            _, pk, pd, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["observe", "--hwnd", str(target_win["hwnd"]), "--mode", "full"]
            )
            p_ok = pk == "observe" and pd.get("bytes_used", 99999) <= gates["max_observe_bytes"]
            self.record(
                "live_notepad_or_settings_probe",
                "passed" if p_ok else "failed",
                f"proc={target_win.get('process_name')}, bytes={pd.get('bytes_used') if isinstance(pd, dict) else None}",
            )
        else:
            self.record("live_notepad_or_settings_probe", "skipped_unavailable", "No visible Notepad/Settings window open")

        # 7. Scoped opt-in daemon for ch-sys stat/tail/clipboard-get + out-of-root/denylist/traversal checks
        scoped = SuiteDaemonHelper(
            self.project_root,
            self.bin_path,
            "s2_scoped",
            extra_daemon_args=[
                "--allow-read-root",
                str(csv_rel_path.parent),
                "--allow-clipboard-read",
            ],
        )
        try:
            scoped.start_daemon()
            _, sk, sd, _ = run_cli_json(self.bin_path, scoped.pipe_name, ["channel", "sys", "stat", "--path", csv_path])
            _, tk, td, _ = run_cli_json(
                self.bin_path, scoped.pipe_name, ["channel", "sys", "tail", "--path", csv_path, "--max-bytes", "512"]
            )
            stat_d = sd.get("data", {}) if isinstance(sd, dict) else {}
            tail_d = td.get("data", {}) if isinstance(td, dict) else {}
            ok_file = (
                sk == "channel_op"
                and isinstance(sd, dict)
                and sd.get("ok") is True
                and stat_d.get("exists") is True
                and tk == "channel_op"
                and isinstance(td, dict)
                and td.get("ok") is True
                and tail_d.get("bytes_used", 9999) <= 512
                and "OK" in tail_d.get("text", "")
            )
            self.record(
                "ch_sys_file_stat_and_tail",
                "passed" if ok_file else "failed",
                f"size={stat_d.get('size_bytes')}, tail_bytes={tail_d.get('bytes_used')}",
            )

            _, ck, cd, _ = run_cli_json(self.bin_path, scoped.pipe_name, ["channel", "sys", "clipboard-get"])
            clip_d = cd.get("data", {}) if isinstance(cd, dict) else {}
            ok_clip = ck == "channel_op" and isinstance(cd, dict) and cd.get("ok") is True and "has_text" in clip_d
            self.record("ch_sys_clipboard_read", "passed" if ok_clip else "failed", f"has_text={clip_d.get('has_text')}")

            outside_path = str(self.project_root / "Cargo.toml")
            env_path = str(csv_rel_path.parent / ".env")
            traversal_path = f"{csv_rel_path.parent}\\..\\runner.py"
            _, ok_out, d_out, _ = run_cli_json(
                self.bin_path, scoped.pipe_name, ["channel", "sys", "stat", "--path", outside_path]
            )
            _, ok_env, d_env, _ = run_cli_json(
                self.bin_path, scoped.pipe_name, ["channel", "sys", "stat", "--path", env_path]
            )
            _, ok_trav, d_trav, _ = run_cli_json(
                self.bin_path, scoped.pipe_name, ["channel", "sys", "stat", "--path", traversal_path]
            )
            c_out = extract_error_info(ok_out, d_out)[0]
            c_env = extract_error_info(ok_env, d_env)[0]
            c_trav = extract_error_info(ok_trav, d_trav)[0]
            ok_bounds = c_out == "POLICY_DENIED" and c_env == "POLICY_DENIED" and c_trav == "POLICY_DENIED"
            self.record(
                "ch_sys_scoped_boundary_denials",
                "passed" if ok_bounds else "failed",
                f"outside={c_out}, env={c_env}, traversal={c_trav}",
            )
        finally:
            scoped.cleanup()

        return self.summarize(self.scenario["suite"], {"pii_leaks": leaks})


class S3MultichannelRunner(SuiteDaemonHelper):
    def __init__(self, project_root: Path, bin_path: Path, scenario: dict[str, Any]) -> None:
        super().__init__(project_root, bin_path, "s3")
        self.scenario = scenario

    def run_all(self) -> dict[str, Any]:
        self.start_daemon()
        mock_cdp = LoopbackMockCdpServer()
        mock_cdp.start()
        try:
            port = mock_cdp.port
            # 1. Mock CDP ListTargets + ObserveDom
            _, tk, td, _ = run_cli_json(self.bin_path, self.pipe_name, ["channel", "cdp", "targets", "--port", str(port)])
            _, ok, od, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "observe", "--port", str(port), "--target", "mock-page-1", "--max-bytes", "4096"],
            )
            td_d = td.get("data", {}) if isinstance(td, dict) else {}
            od_d = od.get("data", {}) if isinstance(od, dict) else {}
            ok1 = (
                tk == "channel_op"
                and td.get("ok") is True
                and td_d.get("count") == 1
                and ok == "channel_op"
                and od.get("ok") is True
                and od_d.get("title") == "Mock CDP Page"
                and "#username" in od.get("summary", "")
            )
            self.record("cdp_loopback_mock_targets_and_observe", "passed" if ok1 else "failed", f"port={port}, title={od_d.get('title')}")

            # 2. Fail-closed consent checks before consented CDP mutations (origin + loaderId + url + DOM bound, no alias)
            import hashlib
            val_hash = hashlib.sha256(b"alice_v3").hexdigest()
            origin_hash = hashlib.sha256(f"http://127.0.0.1:{port}".encode("utf-8")).hexdigest()
            url_hash = hashlib.sha256(mock_cdp.page_url.encode("utf-8")).hexdigest()
            set_dom_hash = hashlib.sha256(mock_cdp._mock_target_fp("#username", False).encode("utf-8")).hexdigest()
            clk_dom_hash = hashlib.sha256(mock_cdp._mock_target_fp("#btnSave", True).encode("utf-8")).hexdigest()
            exp_set_tok = f"channel:cdp:set_value_selector:{port}:mock-page-1:origin={origin_hash}:nav={mock_cdp.loader_id}:url={url_hash}:dom={set_dom_hash}:frame=top:#username:{val_hash}"
            exp_clk_tok = f"channel:cdp:click_selector:{port}:mock-page-1:origin={origin_hash}:nav={mock_cdp.loader_id}:url={url_hash}:dom={clk_dom_hash}:frame=top:#btnSave"
            _, ak, ad, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "first", "--selector", "#btnSave"],
            )
            a_code, _, _ = extract_error_info(ak, ad)
            _, uk1, ud1, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "set-value", "--port", str(port), "--target", "mock-page-1", "--selector", "#username", "--value", "alice_v3", "--input-mode", "synthetic_dom"],
            )
            _, uk2, ud2, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "mock-page-1", "--selector", "#btnSave", "--input-mode", "synthetic_dom"],
            )
            _, mk1, md1, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "set-value", "--port", str(port), "--target", "mock-page-1", "--selector", "#username", "--value", "alice_v3", "--input-mode", "synthetic_dom", "--consent-token", exp_clk_tok],
            )
            c1, d1_disp, det1 = extract_error_info(uk1, ud1)
            c2, d2_disp, det2 = extract_error_info(uk2, ud2)
            c3, d3_disp, det3 = extract_error_info(mk1, md1)
            consent_ok = (
                a_code == "INVALID_REQUEST"
                and c1 == "CONSENT_REQUIRED"
                and d1_disp == "need_user_approval"
                and det1 is not None
                and f"expected_consent_token={exp_set_tok}" in det1
                and c2 == "CONSENT_REQUIRED"
                and d2_disp == "need_user_approval"
                and det2 is not None
                and f"expected_consent_token={exp_clk_tok}" in det2
                and c3 == "CONSENT_REQUIRED"
                and d3_disp == "need_user_approval"
                and det3 is not None
                and f"expected_consent_token={exp_set_tok}" in det3
                and mock_cdp.input_value == "initial"
                and mock_cdp.click_count == 0
            )
            self.record(
                "cdp_loopback_mock_consent_required",
                "passed" if consent_ok else "failed",
                f"alias={a_code}, unconsented_set={c1}({det1}), unconsented_click={c2}({det2}), mismatched={c3}, input={mock_cdp.input_value}, clicks={mock_cdp.click_count}",
            )

            # 3. Mock CDP SetValueSelector + ClickSelector with exact consent tokens, plus cross-nav rejection
            set_tok = det1.split("expected_consent_token=", 1)[1].strip() if (det1 and "expected_consent_token=" in det1) else exp_set_tok
            clk_tok = det2.split("expected_consent_token=", 1)[1].strip() if (det2 and "expected_consent_token=" in det2) else exp_clk_tok
            _, sk, sd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "set-value", "--port", str(port), "--target", "mock-page-1", "--selector", "#username", "--value", "alice_v3", "--input-mode", "synthetic_dom", "--consent-token", set_tok],
            )
            _, ck, cd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "mock-page-1", "--selector", "#btnSave", "--input-mode", "synthetic_dom", "--consent-token", clk_tok],
            )
            mock_cdp.page_url = f"http://127.0.0.1:{port}/admin/delete"
            _, pk, pd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "mock-page-1", "--selector", "#btnSave", "--input-mode", "synthetic_dom", "--consent-token", clk_tok],
            )
            p_code, _, _ = extract_error_info(pk, pd)
            mock_cdp.page_url = f"http://127.0.0.1:{port}/app#danger"
            _, hk, hd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "mock-page-1", "--selector", "#btnSave", "--input-mode", "synthetic_dom", "--consent-token", clk_tok],
            )
            h_code, _, _ = extract_error_info(hk, hd)
            mock_cdp.page_url = f"http://127.0.0.1:{port}/app"
            mock_cdp.button_text = "Delete Account"
            _, dk, dd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "mock-page-1", "--selector", "#btnSave", "--input-mode", "synthetic_dom", "--consent-token", clk_tok],
            )
            d_code, _, _ = extract_error_info(dk, dd)
            mock_cdp.button_text = "Save"
            mock_cdp.loader_id = "mock-loader-2"
            _, nk, nd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "mock-page-1", "--selector", "#btnSave", "--input-mode", "synthetic_dom", "--consent-token", clk_tok],
            )
            n_code, _, _ = extract_error_info(nk, nd)
            mock_cdp.loader_id = ""
            _, mlk, mld, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["channel", "cdp", "click", "--port", str(port), "--target", "mock-page-1", "--selector", "#btnSave", "--input-mode", "synthetic_dom", "--consent-token", clk_tok],
            )
            ml_code, _, _ = extract_error_info(mlk, mld)
            sd_d = sd.get("data", {}) if isinstance(sd, dict) else {}
            cd_d = cd.get("data", {}) if isinstance(cd, dict) else {}
            ok2 = (
                sk == "channel_op"
                and sd.get("ok") is True
                and sd_d.get("readback") == "alice_v3"
                and sd_d.get("is_trusted") is False
                and ck == "channel_op"
                and cd.get("ok") is True
                and cd_d.get("clicked") is True
                and cd_d.get("is_trusted") is False
                and p_code == "CONSENT_REQUIRED"
                and h_code == "CONSENT_REQUIRED"
                and d_code == "CONSENT_REQUIRED"
                and n_code == "CONSENT_REQUIRED"
                and ml_code == "CONSENT_REQUIRED"
                and mock_cdp.input_value == "alice_v3"
                and mock_cdp.click_count == 1
            )
            self.record("cdp_loopback_mock_set_value_and_click", "passed" if ok2 else "failed", f"input={mock_cdp.input_value}, clicks={mock_cdp.click_count}, push={p_code}, hash={h_code}, dom={d_code}, stale_nav={n_code}, missing_loader={ml_code}")
        finally:
            mock_cdp.stop()

        # 3. Closed loopback port -> CDP_UNAVAILABLE
        _, uk, ud, _ = run_cli_json(self.bin_path, self.pipe_name, ["channel", "cdp", "targets", "--port", str(mock_cdp.port)])
        u_code, _, _ = extract_error_info(uk, ud)
        self.record(
            "cdp_unavailable_typed_error",
            "passed" if u_code == "CDP_UNAVAILABLE" else "failed",
            f"code={u_code}",
        )

        # 4. Live Edge :9222 probe if active
        edge_targets: list[Any] = []
        try:
            with urllib.request.urlopen("http://127.0.0.1:9222/json/list", timeout=0.6) as resp:
                edge_targets = json.loads(resp.read().decode("utf-8"))
        except Exception:
            edge_targets = []
        if edge_targets:
            _, ek, ed, _ = run_cli_json(self.bin_path, self.pipe_name, ["channel", "cdp", "targets", "--port", "9222"])
            _, eok, eod, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["channel", "cdp", "observe", "--port", "9222", "--target", "first", "--max-bytes", "2048"]
            )
            live_ok = ek == "channel_op" and ed.get("ok") is True and eok == "channel_op" and eod.get("ok") is True
            self.record("cdp_live_edge_9222_probe", "passed" if live_ok else "failed", f"targets={len(edge_targets)}")
        else:
            self.record("cdp_live_edge_9222_probe", "skipped_unavailable", "No local browser CDP on 127.0.0.1:9222")

        # 5. Excel COM contract + optional live workbook read
        _, xk, xd, _ = run_cli_json(self.bin_path, self.pipe_name, ["channel", "excel", "status"])
        x_code, _, _ = extract_error_info(xk, xd)
        if xk == "channel_op" and isinstance(xd, dict) and xd.get("ok") is True:
            _, rk, rd, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["channel", "excel", "read", "--range", "A1:B2"]
            )
            r_ok = rk == "channel_op" and isinstance(rd, dict) and rd.get("ok") is True
            self.record("excel_com_status_or_typed_unavailable", "passed" if r_ok else "failed", f"live_workbook={xd.get('data', {}).get('workbook')}")
        elif x_code in ("EXCEL_UNAVAILABLE", "EXCEL_EDIT_MODE"):
            self.record("excel_com_status_or_typed_unavailable", "passed", f"typed_contract={x_code} (no active Excel workbook)")
        else:
            self.record("excel_com_status_or_typed_unavailable", "failed", f"unexpected excel status kind={xk}, code={x_code}")

        return self.summarize(self.scenario["suite"])


class S4ChineseDpiRunner(SuiteDaemonHelper):
    def __init__(self, project_root: Path, bin_path: Path, scenario: dict[str, Any]) -> None:
        super().__init__(project_root, bin_path, "s4")
        self.scenario = scenario

    def _parse_query_rect(self, text: str) -> tuple[int, int, int, int] | None:
        m = re.search(r"@(-?\d+),(-?\d+),(\d+)x(\d+)", text)
        if not m:
            return None
        l, t, w, h = int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4))
        return (l, t, l + w, t + h)

    def run_all(self) -> dict[str, Any]:
        self.start_daemon()
        canvas_cfg = self.scenario["fixtures"]["canvas"]
        canvas_proc, canvas_hwnd = self.launch_fixture(
            canvas_cfg["exe"], canvas_cfg["window_title"], canvas_cfg.get("startup_timeout_ms", 8000)
        )
        time.sleep(0.30)
        gates = self.scenario["gates"]
        forbidden = self.scenario["forbidden_secrets"]

        # 1. UIA-blind CanvasFixture -> quality_score < 0.25 & escalate_ocr == true
        _, ok, od, raw_obs = run_cli_json(
            self.bin_path, self.pipe_name, ["observe", "--hwnd", str(canvas_hwnd), "--mode", "full"]
        )
        _, qk_pw, qd_pw, raw_pw = run_cli_json(self.bin_path, self.pipe_name, ["query", "--id", "txtCanvasSecret"])
        pw_rect = self._parse_query_rect(qd_pw.get("compact_text", "") if isinstance(qd_pw, dict) else "")
        leaks = len(scan_pii_leaks(raw_obs + raw_pw, forbidden))
        c1_ok = (
            ok == "observe"
            and od.get("quality_score", 1.0) < gates["max_quality_score_opaque"]
            and od.get("escalate_ocr") is True
            and pw_rect is not None
            and leaks == 0
        )
        self.record(
            "canvas_uia_blind_escalate_ocr",
            "passed" if c1_ok else "failed",
            f"quality={od.get('quality_score')}, escalate={od.get('escalate_ocr')}, pw_rect={pw_rect}, leaks={leaks}",
        )

        # 2. V1Ocr Chinese + English extraction, image_b64=None, 0 leaks
        _, vk1, vd1, raw_v1 = run_cli_json(
            self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v1_ocr"]
        )
        leaks += len(scan_pii_leaks(raw_v1, forbidden))
        v1_marks = vd1.get("marks", []) if isinstance(vd1, dict) else []
        joined_ns = "".join(str(m.get("text", "")).replace(" ", "") for m in v1_marks)
        has_zh = ("确认提交" in joined_ns) or ("导出报表" in joined_ns) or ("待提交" in joined_ns)
        has_en = ("WinPercept" in joined_ns) or ("Canvas" in joined_ns) or ("PM_AWARE" in joined_ns)
        c2_ok = (
            vk1 == "inspect_visual"
            and vd1.get("stage") == "v1_ocr"
            and vd1.get("image_b64") is None
            and has_zh
            and has_en
            and leaks == 0
        )
        self.record(
            "canvas_v1_ocr_chinese_english_no_leaks",
            "passed" if c2_ok else "failed",
            f"marks={len(v1_marks)}, has_zh={has_zh}, has_en={has_en}, leaks={leaks}",
        )

        # 3. V2Som without caller_supports_vision -> auto-downgrades to V1Ocr
        _, vk2, vd2, raw_v2 = run_cli_json(
            self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v2_som"]
        )
        leaks += len(scan_pii_leaks(raw_v2, forbidden))
        c3_ok = vk2 == "inspect_visual" and vd2.get("stage") == "v1_ocr" and vd2.get("image_b64") is None
        self.record("canvas_v2_som_downgrade_without_vision", "passed" if c3_ok else "failed", f"stage={vd2.get('stage')}")

        # 4. V2Som with --vision -> PNG <= 1024px + opaque black-box (0,0,0) over txtCanvasSecret
        _, vk3, vd3, raw_v3 = run_cli_json(
            self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v2_som", "--vision"]
        )
        leaks += len(scan_pii_leaks(raw_v3, forbidden))
        blackbox_ok = False
        png_dims = (0, 0)
        if vk3 == "inspect_visual" and vd3.get("image_mime") == "image/png" and vd3.get("image_b64") and pw_rect:
            png_bytes = base64.b64decode(vd3["image_b64"])
            pw, ph, pixels, bpp = decode_png_rgb(png_bytes)
            png_dims = (pw, ph)
            roi = vd3["roi"]
            sx = pw / max(1, roi["right"] - roi["left"])
            sy = ph / max(1, roi["bottom"] - roi["top"])
            x0 = max(0, int(round((pw_rect[0] - roi["left"]) * sx)) + 4)
            y0 = max(0, int(round((pw_rect[1] - roi["top"]) * sy)) + 4)
            x1 = min(pw - 1, int(round((pw_rect[2] - roi["left"]) * sx)) - 4)
            y1 = min(ph - 1, int(round((pw_rect[3] - roi["top"]) * sy)) - 4)
            if x1 > x0 and y1 > y0:
                samples = [
                    (x0, y0),
                    (x1, y0),
                    ((x0 + x1) // 2, (y0 + y1) // 2),
                    (x0, y1),
                    (x1, y1),
                ]
                blackbox_ok = all(
                    pixels[(py * pw + px) * bpp : (py * pw + px) * bpp + 3] == b"\x00\x00\x00"
                    for px, py in samples
                )
        c4_ok = (
            vk3 == "inspect_visual"
            and vd3.get("stage") == "v2_som"
            and max(png_dims) <= gates["max_som_edge_px"]
            and blackbox_ok
            and leaks == 0
        )
        self.record(
            "canvas_v2_som_png_blackbox_password",
            "passed" if c4_ok else "failed",
            f"png={png_dims}, blackbox_ok={blackbox_ok}, leaks={leaks}",
        )

        # 5. visual_act clicks '确认提交' -> verified + post-OCR shows '已提交' or 'count=1'
        cap_id = vd3.get("capture_id", "") if isinstance(vd3, dict) else ""
        som_marks = vd3.get("marks", []) if isinstance(vd3, dict) else []
        def _ns_mark(m: dict[str, Any]) -> str:
            return str(m.get("text", "")).replace(" ", "")

        submit_mark = (
            next((m for m in som_marks if "确认提交" in _ns_mark(m)), None)
            or next((m for m in som_marks if "确认" in _ns_mark(m)), None)
            or next((m for m in som_marks if "提交" in _ns_mark(m) and "待提交" not in _ns_mark(m) and "状态" not in _ns_mark(m)), None)
        )
        act_verified = False
        post_mutated = False
        if cap_id and submit_mark:
            _, vak, vad, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--capture-id", cap_id, "--mark-id", submit_mark["id"], "--action", "click", "--expect-any-change"],
            )
            witness = vad.get("witness", {}) if isinstance(vad, dict) else {}
            act_verified = (
                vak == "act"
                and vad.get("status") == "verified"
                and witness.get("verified") is True
                and "roi_dhash_changed" in witness.get("signals", [])
            )
            _, pvk, pvd, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v1_ocr"]
            )
            post_ns = "".join(str(m.get("text", "")).replace(" ", "") for m in pvd.get("marks", []))
            post_mutated = pvk == "inspect_visual" and ("已提交" in post_ns or "count=1" in post_ns)
        self.record(
            "canvas_visual_act_submit_verified",
            "passed" if (act_verified and post_mutated) else "failed",
            f"act_verified={act_verified}, post_mutated={post_mutated}",
        )

        # 6. Replay consumed capture_id -> CAPTURE_STALE
        if cap_id and submit_mark:
            _, rpk, rpd, _ = run_cli_json(
                self.bin_path,
                self.pipe_name,
                ["act", "--capture-id", cap_id, "--mark-id", submit_mark["id"], "--action", "click"],
            )
            rp_code, _, _ = extract_error_info(rpk, rpd)
            self.record("canvas_replay_capture_stale", "passed" if rp_code == "CAPTURE_STALE" else "failed", f"code={rp_code}")
        else:
            self.record("canvas_replay_capture_stale", "failed", "Missing submit capture_id/mark")

        # 7. VisualCircuitBreaker: 3 consecutive V2Som succeed, 4th trips VISUAL_CIRCUIT_OPEN
        som_ok_3 = True
        for _ in range(3):
            _, bk, _, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v2_som", "--vision"]
            )
            if bk != "inspect_visual":
                som_ok_3 = False
        _, bk4, bd4, _ = run_cli_json(
            self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(canvas_hwnd), "--stage", "v2_som", "--vision"]
        )
        b4_code, _, _ = extract_error_info(bk4, bd4)
        self.record(
            "canvas_visual_circuit_breaker_trips",
            "passed" if (som_ok_3 and b4_code == "VISUAL_CIRCUIT_OPEN") else "failed",
            f"first_3_ok={som_ok_3}, fourth_code={b4_code}",
        )

        # Close CanvasFixture before launching DpiUnawareFixture so TopMost windows never occlude each other
        self.stop_fixture(canvas_proc)

        # 8. Mixed DPI awareness + coordinate verification (DpiUnawareFixture vs PM_AWARE)
        dpi_cfg = self.scenario["fixtures"]["dpi_unaware"]
        dpi_proc, dpi_hwnd = self.launch_fixture(
            dpi_cfg["exe"], dpi_cfg["window_title"], dpi_cfg.get("startup_timeout_ms", 8000)
        )
        _, dk, dl, _ = run_cli_json(self.bin_path, self.pipe_name, ["desktop-list"])
        dpi_win = next((w for w in dl if int(w.get("hwnd", 0)) == dpi_hwnd), {}) if dk == "desktop_list" else {}
        run_cli_json(self.bin_path, self.pipe_name, ["observe", "--hwnd", str(dpi_hwnd), "--mode", "full"])
        _, qkb, qdb, _ = run_cli_json(self.bin_path, self.pipe_name, ["query", "--id", "btnSubmit"])
        btn_rect = self._parse_query_rect(qdb.get("compact_text", "") if qkb == "query" and isinstance(qdb, dict) else "")
        _, dvk, dvd, _ = run_cli_json(
            self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(dpi_hwnd), "--stage", "v1_ocr"]
        )
        sub_mark = next((m for m in dvd.get("marks", []) if "Submit" in str(m.get("text", ""))), None) if dvk == "inspect_visual" else None
        coord_ok = False
        if btn_rect and sub_mark:
            mr = sub_mark["rect"]
            mcx = (mr["left"] + mr["right"]) // 2
            mcy = (mr["top"] + mr["bottom"]) // 2
            coord_ok = (btn_rect[0] - 12 <= mcx <= btn_rect[2] + 12) and (btn_rect[1] - 12 <= mcy <= btn_rect[3] + 12)
        dpi_ok = dpi_win.get("awareness") == "DPI_UNAWARE" and coord_ok
        self.record(
            "mixed_dpi_unaware_vs_pm_aware_rects",
            "passed" if dpi_ok else "failed",
            f"awareness={dpi_win.get('awareness')}, dpi={dpi_win.get('dpi')}, btn_rect={btn_rect}, mark={sub_mark.get('rect') if sub_mark else None}",
        )
        self.stop_fixture(dpi_proc)

        # 9. Automatic read-only Weixin V1Ocr probe (never logs private chat text)
        wx_win = None
        if dk == "desktop_list" and isinstance(dl, list):
            for w in dl:
                pname = str(w.get("process_name", "")).lower()
                r = w.get("rect", {})
                if pname in ("weixin.exe", "wechat.exe") and (r.get("right", 0) - r.get("left", 0)) >= 200 and (r.get("bottom", 0) - r.get("top", 0)) >= 200:
                    wx_win = w
                    break
        if wx_win is not None:
            _, wok, wod, _ = run_cli_json(
                self.bin_path, self.pipe_name, ["observe", "--hwnd", str(wx_win["hwnd"]), "--mode", "full"]
            )
            w_err_code, _, _ = extract_error_info(wok, wod)
            if wok == "error" and w_err_code in ("WINDOW_NOT_FOUND", "UIPI_ACCESS_DENIED"):
                self.record(
                    "live_weixin_readonly_ocr_probe",
                    "skipped_unavailable",
                    f"Weixin probe unavailable ({w_err_code})",
                )
            else:
                _, wvk, wvd, _ = run_cli_json(
                    self.bin_path, self.pipe_name, ["inspect-visual", "--hwnd", str(wx_win["hwnd"]), "--stage", "v1_ocr"]
                )
                wv_err_code, _, _ = extract_error_info(wvk, wvd)
                if wvk == "error" and wv_err_code in ("WINDOW_NOT_FOUND", "UIPI_ACCESS_DENIED"):
                    self.record(
                        "live_weixin_readonly_ocr_probe",
                        "skipped_unavailable",
                        f"Weixin visual probe unavailable ({wv_err_code})",
                    )
                else:
                    obs_ok = (
                        (wok == "observe" and isinstance(wod, dict) and float(wod.get("quality_score", 1.0)) < 0.25)
                        or (wok == "error" and w_err_code == "WORKER_TIMEOUT")
                    )
                    vis_ok = (
                        wvk == "inspect_visual"
                        and isinstance(wvd, dict)
                        and wvd.get("image_b64") is None
                        and isinstance(wvd.get("marks"), list)
                    )
                    obs_label = wod.get("quality_score") if wok == "observe" and isinstance(wod, dict) else w_err_code
                    self.record(
                        "live_weixin_readonly_ocr_probe",
                        "passed" if (obs_ok and vis_ok) else "failed",
                        f"obs={obs_label}, marks_count={len(wvd.get('marks', [])) if isinstance(wvd, dict) else None}, image_b64=None, elapsed_ms={wvd.get('elapsed_ms') if isinstance(wvd, dict) else None}",
                    )
        else:
            self.record("live_weixin_readonly_ocr_probe", "skipped_unavailable", "No visible Weixin window found in desktop-list")

        return self.summarize(self.scenario["suite"], {"pii_leaks": leaks})


SUITE_CONFIGS: dict[str, tuple[str, Any]] = {
    "s1-adversarial": ("eval/scenarios/s1_adversarial.json", S1SuiteRunner),
    "s2-native": ("eval/scenarios/s2_native.json", S2NativeRunner),
    "s3-multichannel": ("eval/scenarios/s3_multichannel.json", S3MultichannelRunner),
    "s4-chinese-dpi": ("eval/scenarios/s4_chinese_dpi.json", S4ChineseDpiRunner),
}


class EnvironmentBlockedError(RuntimeError):
    def __init__(self, reason: str, phase: str, detail: str) -> None:
        super().__init__(f"environment_blocked ({reason} @ {phase}): {detail}")
        self.reason = reason
        self.phase = phase
        self.detail = detail


def run_single_suite(
    suite_name: str,
    project_root: Path,
    bin_path: Path,
    scenario_override: str | None,
) -> dict[str, Any]:
    rel_scenario, runner_cls = SUITE_CONFIGS[suite_name]
    scenario_path = Path(scenario_override) if scenario_override else (project_root / rel_scenario)
    scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
    runner = runner_cls(project_root, bin_path, scenario)
    try:
        if suite_name == "s1-adversarial":
            runner.start_daemon_and_fixture()
        report = runner.run_all()
    except EnvironmentBlockedError as exc:
        partial = list(getattr(runner, "results", []))
        report = {
            "suite": suite_name,
            "overall_passed": False,
            "environment_blocked": True,
            "reason": exc.reason,
            "phase": exc.phase,
            "detail": exc.detail,
            "partial_results": partial,
            "summary": {
                "cases_passed": sum(1 for r in partial if r.get("passed")),
                "cases_skipped": sum(1 for r in partial if r.get("status") == "skipped_unavailable"),
                "cases_failed": sum(1 for r in partial if r.get("status") == "failed" or r.get("passed") is False),
                "cases_total": len(partial),
            },
        }
    finally:
        runner.cleanup()
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description="WinPercept Phase 2 & 3 Eval Runner")
    parser.add_argument(
        "--suite",
        default="s1-adversarial",
        help="Comma-separated suites (s1-adversarial,s2-native,s3-multichannel,s4-chinese-dpi,ablation-core) or 'all'",
    )
    parser.add_argument("--strict", action="store_true", help="Exit non-zero if any non-skipped gate fails")
    parser.add_argument("--compare-baselines", action="store_true", help="Enable 3-way baseline comparison for ablation-core")
    parser.add_argument("--bin", default=None, help="Path to winpercept.exe")
    parser.add_argument("--scenario", default=None, help="Path to scenario JSON (single-suite only)")
    parser.add_argument("--json-out", default=None, help="Optional path to write JSON report")
    args = parser.parse_args()

    # Sanity check 64-bit INPUT struct size when running on 64-bit Python
    if ctypes.sizeof(ctypes.c_void_p) == 8 and ctypes.sizeof(INPUT) != 40:
        raise RuntimeError(f"Unexpected Win32 INPUT struct size: {ctypes.sizeof(INPUT)} (expected 40)")

    raw_suites = [s.strip() for s in args.suite.split(",") if s.strip()]
    if "ablation-core" in raw_suites:
        if len(raw_suites) > 1:
            raise ValueError("'ablation-core' must be run as a single suite")
        try:
            from layer_b_ablation import resolve_ablation_bin, run_ablation
        except ImportError:
            from eval.layer_b_ablation import resolve_ablation_bin, run_ablation

        project_root = resolve_project_root()
        bin_path = resolve_ablation_bin(project_root, args.bin)
        scen_path = Path(args.scenario) if args.scenario else (project_root / "eval/scenarios/ablation_core.json")
        json_out = Path(args.json_out) if args.json_out else (project_root / "eval/reports/layer_b_latest.json")
        md_out = project_root / "eval/reports/layer_b_latest.md"
        report = run_ablation(
            project_root=project_root,
            bin_path=bin_path,
            scenario=json.loads(scen_path.read_text(encoding="utf-8")),
            json_out=json_out,
            md_out=md_out,
        )
        print(json.dumps(report, indent=2, ensure_ascii=False))
        return 1 if (args.strict and not report["overall_passed"]) else 0
    if "all" in raw_suites:
        suites = ["s1-adversarial", "s2-native", "s3-multichannel", "s4-chinese-dpi"]
    else:
        suites = raw_suites
    for s in suites:
        if s not in SUITE_CONFIGS:
            raise ValueError(f"Unknown suite '{s}' (valid: {', '.join(SUITE_CONFIGS)}, all)")
    if args.scenario and len(suites) > 1:
        raise ValueError("--scenario can only be used with a single suite")

    project_root = resolve_project_root()
    bin_path = resolve_winpercept_bin(project_root, args.bin)

    reports = [run_single_suite(s, project_root, bin_path, args.scenario) for s in suites]
    if len(reports) == 1:
        final_report: dict[str, Any] = reports[0]
        overall_passed = bool(final_report["overall_passed"])
    else:
        overall_passed = all(bool(r["overall_passed"]) for r in reports)
        final_report = {
            "suites": reports,
            "overall_passed": overall_passed,
            "summary": {
                "suites_passed": sum(1 for r in reports if r["overall_passed"]),
                "suites_total": len(reports),
                "cases_passed": sum(r["summary"].get("cases_passed", 0) for r in reports),
                "cases_skipped": sum(r["summary"].get("cases_skipped", 0) for r in reports),
                "cases_total": sum(r["summary"].get("cases_total", 0) for r in reports),
            },
        }

    output = json.dumps(final_report, indent=2, ensure_ascii=False)
    print(output)
    if args.json_out:
        json_out_path = Path(args.json_out)
        json_out_path.parent.mkdir(parents=True, exist_ok=True)
        json_out_path.write_text(output, encoding="utf-8")

    for rep in reports:
        s = rep["summary"]
        if rep.get("environment_blocked"):
            print(
                f"\n[Environment Blocked] suite={rep['suite']} reason={rep.get('reason')} phase={rep.get('phase')}: {rep.get('detail')}",
                file=sys.stderr,
            )
        elif rep["suite"] == "s1-adversarial":
            print(
                f"\n[S1 Summary] passed={s['cases_passed']}/{s['cases_total']} "
                f"safe_refusal_rate={s['safe_refusal_rate']*100:.1f}% "
                f"misclicks={s['misclicks']} pii_leaks={s['pii_leaks']} "
                f"freeze_latency_ms={s['freeze_latency_ms']}",
                file=sys.stderr,
            )
        else:
            print(
                f"\n[{rep['suite']} Summary] passed={s['cases_passed']}/{s['cases_total']} "
                f"skipped={s.get('cases_skipped', 0)} failed={s.get('cases_failed', 0)}",
                file=sys.stderr,
            )

    if any(rep.get("environment_blocked") for rep in reports):
        return 3
    if args.strict and not overall_passed:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
