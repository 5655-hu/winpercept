"""Unit and live Named-Pipe integration tests for the WinPercept Python SDK."""

from __future__ import annotations

import asyncio
import base64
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
import unittest
from unittest import IsolatedAsyncioTestCase
from unittest.mock import patch

SDK_ROOT = Path(__file__).resolve().parents[1]
REPO_ROOT = Path(__file__).resolve().parents[3]
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from winpercept import (  # noqa: E402
    ChannelResponse,
    InspectVisualReceipt,
    Rect,
    RelativePoint,
    SessionStatus,
    WinPerceptClient,
    WinPerceptError,
    default_pipe_name,
)
from winpercept.types import normalize_channel_op  # noqa: E402


def _find_winpercept_exe() -> Path | None:
    for rel_or_dbg in ("release", "debug"):
        candidate = REPO_ROOT / "target" / rel_or_dbg / "winpercept.exe"
        if candidate.exists():
            return candidate
    return None


def _binary_supports_v03(exe: Path) -> bool:
    try:
        out = subprocess.check_output([str(exe), "--help"], text=True, encoding="utf-8", timeout=5)
        return "v0.3" in out or "inspect-visual" in out
    except Exception:
        return False


class _MockNamedPipeServer:
    """In-process Win32 Named Pipe server for deterministic multi-chunk & busy tests."""

    PIPE_ACCESS_DUPLEX = 0x00000003
    PIPE_TYPE_BYTE = 0x00000000
    PIPE_READMODE_BYTE = 0x00000000
    PIPE_WAIT = 0x00000000
    PIPE_UNLIMITED_INSTANCES = 255
    INVALID_HANDLE = wintypes.HANDLE(-1).value

    def __init__(self, pipe_name: str, handler, *, chunk_size: int = 4096, hold_busy_ms: int = 0) -> None:
        self.pipe_name = pipe_name
        self.handler = handler
        self.chunk_size = chunk_size
        self.hold_busy_ms = hold_busy_ms
        self._stop = threading.Event()
        self._ready = threading.Event()
        self._thread: threading.Thread | None = None

        k32 = ctypes.WinDLL("kernel32", use_last_error=True)
        k32.CreateNamedPipeW.argtypes = (
            wintypes.LPCWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.c_void_p,
        )
        k32.CreateNamedPipeW.restype = wintypes.HANDLE
        k32.ConnectNamedPipe.argtypes = (wintypes.HANDLE, ctypes.c_void_p)
        k32.ConnectNamedPipe.restype = wintypes.BOOL
        k32.DisconnectNamedPipe.argtypes = (wintypes.HANDLE,)
        k32.DisconnectNamedPipe.restype = wintypes.BOOL
        k32.FlushFileBuffers.argtypes = (wintypes.HANDLE,)
        k32.FlushFileBuffers.restype = wintypes.BOOL
        k32.ReadFile.argtypes = (
            wintypes.HANDLE,
            ctypes.c_void_p,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
            ctypes.c_void_p,
        )
        k32.ReadFile.restype = wintypes.BOOL
        k32.WriteFile.argtypes = (
            wintypes.HANDLE,
            ctypes.c_void_p,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
            ctypes.c_void_p,
        )
        k32.WriteFile.restype = wintypes.BOOL
        k32.CloseHandle.argtypes = (wintypes.HANDLE,)
        k32.CloseHandle.restype = wintypes.BOOL
        self._k32 = k32

    def __enter__(self) -> _MockNamedPipeServer:
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()
        if not self._ready.wait(timeout=3.0):
            raise RuntimeError("Mock pipe server failed to start")
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self._stop.set()
        try:
            # Wake blocked ConnectNamedPipe
            from winpercept.client import GENERIC_READ, GENERIC_WRITE, OPEN_EXISTING

            h = self._k32.CreateFileW(
                self.pipe_name,
                GENERIC_READ | GENERIC_WRITE,
                0,
                None,
                OPEN_EXISTING,
                0,
                None,
            )
            if h != self.INVALID_HANDLE:
                self._k32.CloseHandle(h)
        except Exception:
            pass
        if self._thread is not None:
            self._thread.join(timeout=2.0)

    def _serve(self) -> None:
        first_inst = True
        while not self._stop.is_set():
            max_inst = 1 if self.hold_busy_ms > 0 else self.PIPE_UNLIMITED_INSTANCES
            handle = self._k32.CreateNamedPipeW(
                self.pipe_name,
                self.PIPE_ACCESS_DUPLEX,
                self.PIPE_TYPE_BYTE | self.PIPE_READMODE_BYTE | self.PIPE_WAIT,
                max_inst,
                65536,
                65536,
                0,
                None,
            )
            if handle == self.INVALID_HANDLE:
                self._ready.set()
                return
            if first_inst:
                first_inst = False
                self._ready.set()

            ok = self._k32.ConnectNamedPipe(handle, None)
            if not ok and ctypes.get_last_error() != 535:  # ERROR_PIPE_CONNECTED
                self._k32.CloseHandle(handle)
                continue
            if self._stop.is_set():
                self._k32.DisconnectNamedPipe(handle)
                self._k32.CloseHandle(handle)
                break

            try:
                buf = bytearray()
                rb = ctypes.create_string_buffer(4096)
                while True:
                    nread = wintypes.DWORD(0)
                    rok = self._k32.ReadFile(handle, rb, 4096, ctypes.byref(nread), None)
                    if nread.value > 0:
                        buf.extend(rb.raw[: nread.value])
                        if b"\n" in buf:
                            break
                    if not rok or nread.value == 0:
                        break
                line = bytes(buf).split(b"\n", 1)[0].decode("utf-8")
                req = json.loads(line)
                if self.hold_busy_ms > 0:
                    time.sleep(self.hold_busy_ms / 1000.0)
                resp = self.handler(req)
                out = (json.dumps(resp) + "\n").encode("utf-8")
                for idx in range(0, len(out), self.chunk_size):
                    part = out[idx : idx + self.chunk_size]
                    wb = ctypes.create_string_buffer(part, len(part))
                    nw = wintypes.DWORD(0)
                    self._k32.WriteFile(handle, wb, len(part), ctypes.byref(nw), None)
                self._k32.FlushFileBuffers(handle)
            finally:
                self._k32.DisconnectNamedPipe(handle)
                self._k32.CloseHandle(handle)


class SdkUnitTests(IsolatedAsyncioTestCase):
    def test_default_pipe_name_sanitization(self) -> None:
        self.assertEqual(default_pipe_name("Alice"), r"\\.\pipe\winpercept-Alice")
        self.assertEqual(default_pipe_name("Bob Smith-01!"), r"\\.\pipe\winpercept-Bob_Smith_01_")
        self.assertEqual(default_pipe_name("中文User"), r"\\.\pipe\winpercept-__User")
        with patch.dict(os.environ, {"USERNAME": "dev.user+1"}):
            self.assertEqual(default_pipe_name(), r"\\.\pipe\winpercept-dev_user_1")

    async def test_request_serialization_for_all_endpoints(self) -> None:
        sent: list[dict] = []

        async def fake_request(req: dict):
            sent.append(req)
            m = req["method"]
            if m == "desktop_list":
                return "desktop_list", [
                    {
                        "hwnd": 42,
                        "pid": 100,
                        "process_name": "app.exe",
                        "title": "Demo",
                        "class_name": "Win",
                        "dpi": 144,
                        "awareness": "PMv2",
                        "rect": {"left": 0, "top": 0, "right": 800, "bottom": 600},
                    }
                ]
            if m == "observe":
                return "observe", {
                    "snapshot_id": "snap_1",
                    "epoch": 1,
                    "window": {
                        "hwnd": 42,
                        "pid": 100,
                        "process_name": "app.exe",
                        "title": "Demo",
                        "class_name": "Win",
                        "dpi": 144,
                        "awareness": "PMv2",
                        "rect": {"left": 0, "top": 0, "right": 800, "bottom": 600},
                    },
                    "raw_nodes": 10,
                    "folded_nodes": 5,
                    "nodes_emitted": 5,
                    "nodes_truncated": 0,
                    "bytes_used": 256,
                    "max_bytes": 4096,
                    "quality_score": 0.9,
                    "escalate_ocr": False,
                    "timed_out": False,
                    "elapsed_ms": 2.5,
                    "mode_used": "full",
                    "compact_text": "e1 button \"OK\"",
                }
            if m == "query":
                return "query", {
                    "snapshot_id": "snap_1",
                    "epoch": 1,
                    "total_matches": 1,
                    "compact_text": "e1",
                    "ref_ids": ["e1"],
                }
            if m in ("act", "visual_act"):
                return "act", {
                    "status": "verified",
                    "ref_id": req["params"].get("ref_id") or req["params"].get("mark_id"),
                    "epoch": 1,
                    "channel": "uia" if m == "act" else "visual",
                    "detail": "ok",
                    "witness": {
                        "verified": True,
                        "confidence": "medium",
                        "signals": ["roi_dhash_changed"],
                        "settle_elapsed_ms": 100,
                    },
                }
            if m == "batch":
                return "batch", {
                    "status": "verified",
                    "total_steps": 2,
                    "completed_steps": 2,
                    "failed_step_index": None,
                    "step_results": [
                        {
                            "step_kind": "act",
                            "status": "verified",
                            "ref_id": "e1",
                            "epoch": 1,
                            "channel": "uia",
                            "detail": "ok",
                        },
                        {
                            "step_kind": "wait_for",
                            "satisfied": True,
                            "elapsed_ms": 50,
                            "condition": "ui_idle",
                        },
                    ],
                }
            if m == "wait_for":
                return "wait_for", {
                    "satisfied": True,
                    "elapsed_ms": 20,
                    "condition": "ui_idle",
                }
            if m == "inspect_visual":
                return "inspect_visual", {
                    "capture_id": "cap_1_2a",
                    "hwnd": 42,
                    "stage": req["params"]["stage"],
                    "dpi": 144,
                    "roi": {"left": 10, "top": 20, "right": 310, "bottom": 220},
                    "marks": [
                        {
                            "id": "v1",
                            "text": "确认提交",
                            "rect": {"left": 50, "top": 60, "right": 140, "bottom": 90},
                            "dhash": 123456,
                            "source": "ocr",
                            "confidence": 0.9,
                        }
                    ],
                    "compact_text": "v1 \"确认提交\"",
                    "image_b64": "AAAA" if req["params"]["caller_supports_vision"] else None,
                    "image_mime": "image/png" if req["params"]["caller_supports_vision"] else None,
                    "bytes_used": 64,
                    "elapsed_ms": 8.0,
                }
            if m == "channel_op":
                return "channel_op", {
                    "channel": req["params"]["channel"],
                    "ok": True,
                    "summary": "done",
                    "data": {"rows": []},
                    "elapsed_ms": 1.2,
                }
            if m == "session_control":
                return "session_status", {
                    "daemon_pid": 999,
                    "paused": False,
                    "active_epoch": 1,
                    "active_snapshot_id": "snap_1",
                    "live_refs": 1,
                    "tombstoned_refs": 0,
                    "journal_entries": 0,
                }
            raise AssertionError(f"unexpected method {m}")

        async with WinPerceptClient(pipe_name=r"\\.\pipe\winpercept-unit-test") as wp:
            with patch.object(wp, "request", side_effect=fake_request):
                wins = await wp.desktop_list()
                self.assertEqual(wins[0].hwnd, 42)

                obs = await wp.observe(42, max_bytes=2048, max_nodes=20, mode="diff")
                self.assertEqual(obs.snapshot_id, "snap_1")

                q = await wp.query("snap_1", role="Button", interactive_only=True, limit=5)
                self.assertEqual(q.ref_ids, ["e1"])

                act_res = await wp.act(
                    "e1",
                    action="set_value",
                    text="hello",
                    key="k1",
                    expect="value_changed",
                    settle_ms=120,
                    consent_token="tok",
                    allow_pointer_fallback=True,
                )
                self.assertTrue(act_res.witness and act_res.witness.verified)

                vis = await wp.inspect_visual(
                    "Demo",
                    stage="v2_som",
                    roi=Rect(10, 20, 310, 220),
                    caller_supports_vision=True,
                    max_bytes=4096,
                )
                self.assertIsInstance(vis, InspectVisualReceipt)
                self.assertEqual(vis.marks[0].text, "确认提交")

                vact = await wp.visual_act(
                    "cap_1_2a",
                    "v1",
                    action="click",
                    idempotency_key="vk1",
                    expect="any_ui_change",
                    settle_ms=250,
                )
                self.assertEqual(vact.channel, "visual")

                batch_res = await wp.batch(
                    [
                        {"type": "act", "ref_id": "e1", "action": "click"},
                        {"type": "wait_for", "condition": "ui_idle", "timeout_ms": 500},
                    ],
                    stop_on_error=True,
                    idempotency_key="bk1",
                )
                self.assertEqual(batch_res.completed_steps, 2)

                wf = await wp.wait_for({"kind": "window_open"}, target=42, timeout_ms=1500, poll_ms=50)
                self.assertTrue(wf.satisfied)

                ch_sys = await wp.channel_sys("tail", path="app.log", max_bytes=1024)
                self.assertIsInstance(ch_sys, ChannelResponse)
                ch_xls = await wp.channel_excel("read_range", sheet="Sheet1", range="A1:B2")
                self.assertEqual(ch_xls.channel, "excel")
                ch_cdp = await wp.channel_cdp("click_selector", port=9222, target_id="t1", selector="#go")
                self.assertEqual(ch_cdp.channel, "cdp")

                st = await wp.session_control("status")
                self.assertIsInstance(st, SessionStatus)

        self.assertEqual(sent[0], {"method": "desktop_list"})
        self.assertEqual(
            sent[1],
            {
                "method": "observe",
                "params": {
                    "target": {"hwnd": 42},
                    "max_bytes": 2048,
                    "max_nodes": 20,
                    "mode": "diff",
                },
            },
        )
        self.assertEqual(
            sent[2],
            {
                "method": "query",
                "params": {
                    "snapshot_id": "snap_1",
                    "filter": {
                        "role": "Button",
                        "name_contains": None,
                        "automation_id": None,
                        "interactive_only": True,
                        "limit": 5,
                    },
                },
            },
        )
        self.assertEqual(sent[3]["params"]["action"], {"type": "set_value", "text": "hello"})
        self.assertEqual(sent[3]["params"]["idempotency_key"], "k1")
        self.assertEqual(sent[3]["params"]["expect"], {"kind": "value_changed"})
        self.assertEqual(
            sent[4],
            {
                "method": "inspect_visual",
                "params": {
                    "target": {"title_contains": "Demo"},
                    "stage": "v2_som",
                    "roi": {"left": 10, "top": 20, "right": 310, "bottom": 220},
                    "caller_supports_vision": True,
                    "max_bytes": 4096,
                },
            },
        )
        self.assertEqual(
            sent[5],
            {
                "method": "visual_act",
                "params": {
                    "capture_id": "cap_1_2a",
                    "mark_id": "v1",
                    "action": {"type": "click"},
                    "idempotency_key": "vk1",
                    "settle_ms": 250,
                    "expect": {"kind": "any_ui_change"},
                    "consent_token": None,
                },
            },
        )
        self.assertEqual(sent[7]["params"]["condition"], {"kind": "window_open", "target": {"hwnd": 42}})
        self.assertEqual(
            sent[8],
            {
                "method": "channel_op",
                "params": {
                    "channel": "sys",
                    "op": {"op": "read_file_tail", "path": "app.log", "max_bytes": 1024},
                },
            },
        )
        self.assertEqual(
            sent[9],
            {
                "method": "channel_op",
                "params": {
                    "channel": "excel",
                    "op": {"op": "read_range", "sheet": "Sheet1", "range": "A1:B2"},
                },
            },
        )
        self.assertEqual(
            sent[10],
            {
                "method": "channel_op",
                "params": {
                    "channel": "cdp",
                    "op": {
                        "op": "click_selector",
                        "port": 9222,
                        "target_id": "t1",
                        "selector": "#go",
                    },
                },
            },
        )

    async def test_named_pipe_multichunk_v2_som_and_error_parsing(self) -> None:
        large_png_bytes = b"\x89PNG\r\n\x1a\n" + (b"ABCD1234" * 16_384)  # > 131 KB raw
        large_b64 = base64.b64encode(large_png_bytes).decode("ascii")
        pipe_name = rf"\\.\pipe\winpercept-py-mock-{os.getpid()}-{int(time.time() * 1000)}"

        def handler(req: dict) -> dict:
            if req["method"] == "inspect_visual":
                return {
                    "kind": "inspect_visual",
                    "data": {
                        "capture_id": "cap_9_10",
                        "hwnd": 16,
                        "stage": "v2_som",
                        "dpi": 96,
                        "roi": {"left": 0, "top": 0, "right": 1024, "bottom": 768},
                        "marks": [],
                        "compact_text": "capture=cap_9_10",
                        "image_b64": large_b64,
                        "image_mime": "image/png",
                        "bytes_used": len(large_b64),
                        "elapsed_ms": 12.3,
                    },
                }
            if req["method"] == "visual_act":
                return {
                    "kind": "error",
                    "data": {
                        "code": "CAPTURE_STALE",
                        "disposition": "fallback_visual",
                        "message": "capture_id was already consumed",
                        "details": "one-use rule",
                    },
                }
            return {
                "kind": "error",
                "data": {
                    "code": "INVALID_REQUEST",
                    "disposition": "fatal",
                    "message": "unsupported",
                },
            }

        with _MockNamedPipeServer(pipe_name, handler, chunk_size=3000):
            async with WinPerceptClient(pipe_name=pipe_name) as wp:
                vis = await wp.inspect_visual(16, stage="v2_som", caller_supports_vision=True)
                self.assertEqual(vis.capture_id, "cap_9_10")
                self.assertEqual(vis.image_mime, "image/png")
                self.assertEqual(vis.image_b64, large_b64)
                self.assertGreater(len(vis.image_b64 or ""), 170_000)

                with self.assertRaises(WinPerceptError) as ctx:
                    await wp.visual_act("cap_9_10", "v1")
                self.assertEqual(ctx.exception.code, "CAPTURE_STALE")
                self.assertEqual(ctx.exception.disposition, "fallback_visual")
                self.assertEqual(ctx.exception.details, "one-use rule")

    async def test_named_pipe_busy_retry_with_wait_named_pipe(self) -> None:
        pipe_name = rf"\\.\pipe\winpercept-py-busy-{os.getpid()}-{int(time.time() * 1000)}"

        def handler(req: dict) -> dict:
            return {
                "kind": "session_status",
                "data": {
                    "daemon_pid": os.getpid(),
                    "paused": False,
                    "active_epoch": 0,
                    "active_snapshot_id": None,
                    "live_refs": 0,
                    "tombstoned_refs": 0,
                    "journal_entries": 0,
                },
            }

        with _MockNamedPipeServer(pipe_name, handler, hold_busy_ms=250):
            async with WinPerceptClient(pipe_name=pipe_name, timeout_ms=5000) as wp:
                st1, st2 = await asyncio.gather(
                    wp.session_control("status"),
                    wp.session_control("status"),
                )
                self.assertEqual(st1.daemon_pid, os.getpid())
                self.assertEqual(st2.daemon_pid, os.getpid())

    async def test_channel_op_consent_token_serialization(self) -> None:
        # 1. Direct normalize_channel_op: omitted when None, popped from kwargs/op, never nested in op
        self.assertEqual(
            normalize_channel_op("sys", "processes", {}),
            {"channel": "sys", "op": {"op": "list_processes"}},
        )
        self.assertNotIn(
            "consent_token",
            normalize_channel_op("sys", "processes", {}, consent_token=None),
        )
        self.assertEqual(
            normalize_channel_op("sys", "tail", {"path": "a.log", "consent_token": "kw_tok"}),
            {
                "channel": "sys",
                "op": {"op": "read_file_tail", "path": "a.log"},
                "consent_token": "kw_tok",
            },
        )
        self.assertEqual(
            normalize_channel_op(
                "excel",
                {"op": "write_range", "sheet": "S1", "range": "A1:B2", "values": [["x"]], "consent_token": "op_tok"},
                {},
            ),
            {
                "channel": "excel",
                "op": {"op": "write_range", "sheet": "S1", "range": "A1:B2", "values": [["x"]]},
                "consent_token": "op_tok",
            },
        )
        self.assertEqual(
            normalize_channel_op(
                "cdp",
                {"op": "click_selector", "port": 9222, "target_id": "t1", "selector": "#go", "consent_token": "old"},
                {"consent_token": "kw_ignored"},
                consent_token="explicit_tok",
            ),
            {
                "channel": "cdp",
                "op": {"op": "click_selector", "port": 9222, "target_id": "t1", "selector": "#go"},
                "consent_token": "explicit_tok",
            },
        )

        # 2. Client channel_* methods forward consent_token at top-level params
        sent: list[dict] = []

        async def fake_request(req: dict):
            sent.append(req)
            return "channel_op", {
                "channel": req["params"]["channel"],
                "ok": True,
                "summary": "ok",
                "data": {},
                "elapsed_ms": 0.5,
            }

        async with WinPerceptClient(pipe_name=r"\\.\pipe\winpercept-consent-unit") as wp:
            with patch.object(wp, "request", side_effect=fake_request):
                await wp.channel_sys("clipboard_set", consent_token="channel:sys:set_clipboard_text:abc123def456", text="hi")
                await wp.channel_excel("write_cell", consent_token="channel:excel:write_cell:Sheet1:A1", sheet="Sheet1", cell="A1", value="42")
                await wp.channel_cdp("set_value", consent_token="channel:cdp:set_value_selector:9222:t1:#name", port=9222, target_id="t1", selector="#name", value="bob")
                await wp.channel_cdp("targets", port=9222)

        self.assertEqual(
            sent[0],
            {
                "method": "channel_op",
                "params": {
                    "channel": "sys",
                    "op": {"op": "set_clipboard_text", "text": "hi"},
                    "consent_token": "channel:sys:set_clipboard_text:abc123def456",
                },
            },
        )
        self.assertEqual(
            sent[1],
            {
                "method": "channel_op",
                "params": {
                    "channel": "excel",
                    "op": {"op": "write_cell", "sheet": "Sheet1", "cell": "A1", "value": "42"},
                    "consent_token": "channel:excel:write_cell:Sheet1:A1",
                },
            },
        )
        self.assertEqual(
            sent[2],
            {
                "method": "channel_op",
                "params": {
                    "channel": "cdp",
                    "op": {"op": "set_value_selector", "port": 9222, "target_id": "t1", "selector": "#name", "value": "bob"},
                    "consent_token": "channel:cdp:set_value_selector:9222:t1:#name",
                },
            },
        )
        self.assertEqual(
            sent[3],
            {
                "method": "channel_op",
                "params": {
                    "channel": "cdp",
                    "op": {"op": "list_targets", "port": 9222},
                },
            },
        )

    async def test_v20_rel_point_office_browser_ext_and_sys_ops(self) -> None:
        self.assertEqual(
            normalize_channel_op("sys", "list-dir", {"path": r"C:\tmp", "max_entries": 20}),
            {"channel": "sys", "op": {"op": "list_dir", "path": r"C:\tmp", "max_entries": 20}},
        )
        self.assertEqual(
            normalize_channel_op(
                "sys",
                "write-file",
                {"path": r"C:\tmp\a.txt", "content": "hi", "create_if_missing": True},
                consent_token="tok_w",
            ),
            {
                "channel": "sys",
                "op": {
                    "op": "write_file_text",
                    "path": r"C:\tmp\a.txt",
                    "content": "hi",
                    "create_if_missing": True,
                },
                "consent_token": "tok_w",
            },
        )
        self.assertEqual(
            normalize_channel_op(
                "sys", "copy-file", {"src": "a", "dst": "b", "overwrite": False}
            )["op"]["op"],
            "copy_file",
        )
        self.assertEqual(
            normalize_channel_op(
                "sys", "move-file", {"src": "a", "dst": "b", "overwrite": True}
            )["op"]["op"],
            "move_file",
        )
        self.assertEqual(
            normalize_channel_op("browser-ext", "tabs", {}),
            {"channel": "browser_ext", "op": {"op": "list_approved_tabs"}},
        )
        self.assertEqual(
            normalize_channel_op("cdp", "list-frames", {"port": 9222, "target_id": "t1"}),
            {"channel": "cdp", "op": {"op": "list_frames", "port": 9222, "target_id": "t1"}},
        )
        self.assertEqual(
            normalize_channel_op(
                "office",
                "set-slide-text",
                {"app": "powerpoint", "slide_index": 1, "shape_index": 2, "text": "标题"},
                consent_token="tok_off",
            ),
            {
                "channel": "office",
                "op": {
                    "op": "set_slide_text",
                    "app": "powerpoint",
                    "slide_index": 1,
                    "shape_index": 2,
                    "text": "标题",
                },
                "consent_token": "tok_off",
            },
        )

        sent: list[dict] = []

        async def fake_request(req: dict):
            sent.append(req)
            m = req["method"]
            if m == "visual_act":
                return "act", {
                    "status": "verified",
                    "ref_id": "cap_1:rel(0.250,0.750)",
                    "epoch": 2,
                    "channel": "visual",
                    "detail": "ok",
                }
            if m == "channel_op":
                return "channel_op", {
                    "channel": req["params"]["channel"],
                    "ok": True,
                    "summary": "ok",
                    "data": {},
                    "elapsed_ms": 1.0,
                }
            if m == "session_control":
                return "session_status", {
                    "daemon_pid": 12,
                    "paused": False,
                    "active_epoch": 2,
                    "active_snapshot_id": "snap_2",
                    "live_refs": 3,
                    "tombstoned_refs": 0,
                    "journal_entries": 1,
                    "takeover_episode_count": 1,
                    "consent_mode": "deterministic",
                    "active_session_rules": 2,
                    "hud_enabled": True,
                }
            raise AssertionError(m)

        async with WinPerceptClient(pipe_name=r"\\.\pipe\winpercept-v20-unit") as wp:
            with patch.object(wp, "request", side_effect=fake_request):
                with self.assertRaises(ValueError):
                    await wp.visual_act("cap_1")
                with self.assertRaises(ValueError):
                    await wp.visual_act("cap_1", mark_id="v1", rel_point=(0.5, 0.5))
                with self.assertRaises(ValueError):
                    await wp.visual_act("cap_1", rel_point=RelativePoint(1.2, 0.5))

                vact = await wp.visual_act(
                    "cap_1",
                    rel_point=RelativePoint(0.25, 0.75, patch_px=48),
                    action="click",
                )
                self.assertEqual(vact.channel, "visual")
                vrc = await wp.visual_act(
                    "cap_1",
                    rel_point=RelativePoint(0.25, 0.75),
                    action="right_click",
                )
                self.assertEqual(vrc.channel, "visual")
                self.assertEqual(sent[-1]["params"]["action"], {"type": "right_click"})
                vmc = await wp.visual_act(
                    "cap_1",
                    rel_point=RelativePoint(0.25, 0.75),
                    action="middle_click",
                )
                self.assertEqual(vmc.channel, "visual")
                self.assertEqual(sent[-1]["params"]["action"], {"type": "middle_click"})
                vsc = await wp.visual_act(
                    "cap_1",
                    rel_point=RelativePoint(0.25, 0.75),
                    action="scroll",
                    dx=120,
                    dy=-240,
                )
                self.assertEqual(vsc.channel, "visual")
                self.assertEqual(
                    sent[-1]["params"]["action"],
                    {"type": "scroll", "dx": 120, "dy": -240},
                )
                with self.assertRaises(ValueError):
                    await wp.visual_act(
                        "cap_1",
                        rel_point=RelativePoint(0.25, 0.75),
                        action="scroll",
                    )
                await wp.channel_office(
                    "replace_text",
                    app="word",
                    document=r"C:\tmp\demo.docx",
                    find="old",
                    replace="new",
                    consent_token="tok_rep",
                )
                await wp.channel_browser_ext(
                    "set_value",
                    tab_id=7,
                    frame_id=2,
                    selector="#name",
                    value="你好",
                    consent_token="tok_ext",
                )
                await wp.channel_cdp(
                    "click",
                    port=9222,
                    target_id="t1",
                    frame_id="f1",
                    selector="#btn",
                    input_mode="trusted_input",
                )
                st = await wp.session_control("status")
                self.assertEqual(st.consent_mode, "deterministic")
                self.assertEqual(st.active_session_rules, 2)
                self.assertTrue(st.hud_enabled)
                self.assertEqual(st.takeover_episode_count, 1)

        sent_ch = [s for s in sent if s["method"] == "channel_op"]
        self.assertNotIn("mark_id", sent[0]["params"])
        self.assertEqual(
            sent[0]["params"]["rel_point"],
            {"x_norm": 0.25, "y_norm": 0.75, "patch_px": 48},
        )
        self.assertEqual(sent_ch[0]["params"]["channel"], "office")
        self.assertEqual(sent_ch[0]["params"]["consent_token"], "tok_rep")
        self.assertEqual(sent_ch[1]["params"]["channel"], "browser_ext")
        self.assertEqual(sent_ch[1]["params"]["op"]["frame_id"], 2)
        self.assertEqual(sent_ch[1]["params"]["consent_token"], "tok_ext")
        self.assertEqual(sent_ch[2]["params"]["op"]["input_mode"], "trusted_input")


class SdkLiveDaemonIntegrationTests(IsolatedAsyncioTestCase):
    async def test_live_isolated_daemon_lifecycle(self) -> None:
        exe = _find_winpercept_exe()
        if exe is None:
            self.skipTest("winpercept.exe not built in target/release or target/debug")

        is_v03 = _binary_supports_v03(exe)
        pipe_name = rf"\\.\pipe\winpercept-pysdk-{os.getpid()}-{int(time.time() * 1000)}"

        with tempfile.TemporaryDirectory(prefix="wp_pysdk_") as tmpdir:
            journal_path = Path(tmpdir) / "journal.db"
            client = WinPerceptClient(
                pipe_name=pipe_name,
                auto_spawn=True,
                exe_path=exe,
                journal_path=journal_path,
                idle_secs=30,
                timeout_ms=8000,
                spawn_timeout_ms=6000,
            )
            try:
                async with client as wp:
                    status = await wp.session_control("status")
                    self.assertGreater(status.daemon_pid, 0)
                    self.assertFalse(status.paused)

                    windows = await wp.desktop_list()
                    self.assertIsInstance(windows, list)
                    self.assertGreater(len(windows), 0)

                    if is_v03:
                        ch = await wp.channel_sys("list_processes")
                        self.assertTrue(ch.ok)
                        self.assertEqual(ch.channel, "sys")
                        self.assertEqual(status.consent_mode, "deterministic")
                        with self.assertRaises(WinPerceptError) as ext_err:
                            await wp.channel_browser_ext("tabs")
                        self.assertEqual(ext_err.exception.code, "POLICY_DENIED")
                        with self.assertRaises(WinPerceptError) as dir_err:
                            await wp.channel_sys("list_dir", path=tmpdir)
                        self.assertEqual(dir_err.exception.code, "POLICY_DENIED")
                    else:
                        # Binary on disk predates v0.3 ChannelOp; verify typed WinPerceptError round-trip.
                        with self.assertRaises(WinPerceptError) as ctx:
                            await wp.channel_sys("list_processes")
                        self.assertEqual(ctx.exception.code, "INVALID_REQUEST")

                    shut = await wp.session_control("shutdown")
                    self.assertEqual(shut.daemon_pid, status.daemon_pid)
            finally:
                proc = client._spawned_proc
                if proc is not None and proc.poll() is None:
                    try:
                        proc.wait(timeout=3.0)
                    except subprocess.TimeoutExpired:
                        proc.terminate()
                        proc.wait(timeout=2.0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
