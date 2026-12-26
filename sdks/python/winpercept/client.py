"""Pure-stdlib async Win32 Named-Pipe client for WinPercept (`wp-daemon`)."""

from __future__ import annotations

import asyncio
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
from typing import Any, Mapping, Sequence

from .types import (
    ActionReceipt,
    BatchReceipt,
    ChannelResponse,
    InspectVisualReceipt,
    ObserveReceipt,
    QueryReceipt,
    Rect,
    RelativePoint,
    SessionStatus,
    WaitForReceipt,
    WindowSummary,
    WinPerceptError,
    normalize_action,
    normalize_batch_step,
    normalize_channel_op,
    normalize_expect,
    normalize_query_filter,
    normalize_rect,
    normalize_relative_point,
    normalize_target,
    normalize_wait_condition,
)

GENERIC_READ = 0x80000000
GENERIC_WRITE = 0x40000000
OPEN_EXISTING = 3
INVALID_HANDLE_VALUE = wintypes.HANDLE(-1).value
ERROR_FILE_NOT_FOUND = 2
ERROR_BROKEN_PIPE = 109
ERROR_PIPE_BUSY = 231
ERROR_MORE_DATA = 234
CREATE_NO_WINDOW = 0x08000000
READ_CHUNK_SIZE = 65_536

_kernel32: ctypes.WinDLL | None = None


def _get_kernel32() -> ctypes.WinDLL:
    global _kernel32
    if _kernel32 is None:
        if os.name != "nt":
            raise OSError("WinPercept Named Pipe transport is only supported on Windows")
        dll = ctypes.WinDLL("kernel32", use_last_error=True)
        dll.CreateFileW.argtypes = (
            wintypes.LPCWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.c_void_p,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.HANDLE,
        )
        dll.CreateFileW.restype = wintypes.HANDLE
        dll.WaitNamedPipeW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD)
        dll.WaitNamedPipeW.restype = wintypes.BOOL
        dll.WriteFile.argtypes = (
            wintypes.HANDLE,
            ctypes.c_void_p,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
            ctypes.c_void_p,
        )
        dll.WriteFile.restype = wintypes.BOOL
        dll.ReadFile.argtypes = (
            wintypes.HANDLE,
            ctypes.c_void_p,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
            ctypes.c_void_p,
        )
        dll.ReadFile.restype = wintypes.BOOL
        dll.CloseHandle.argtypes = (wintypes.HANDLE,)
        dll.CloseHandle.restype = wintypes.BOOL
        _kernel32 = dll
    return _kernel32


class WinPerceptConnectionError(ConnectionError):
    """Raised when the WinPercept Named Pipe cannot be opened or spawns fail."""


def default_pipe_name(username: str | None = None) -> str:
    """Return the per-user Named Pipe path matching `crates/wp-cli/src/daemon/ipc.rs`."""
    user = os.environ.get("USERNAME", "user") if username is None else username
    if not user and username is None:
        user = "user"
    clean = "".join(c if (c.isascii() and c.isalnum()) else "_" for c in user)
    return rf"\\.\pipe\winpercept-{clean}"


def _resolve_exe_path(exe_path: str | Path | None) -> str:
    if exe_path is not None:
        return str(exe_path)
    env_exe = os.environ.get("WINPERCEPT_EXE")
    if env_exe:
        return env_exe
    found = shutil.which("winpercept.exe") or shutil.which("winpercept")
    if found:
        return found
    return "winpercept.exe"


def _send_pipe_once(
    pipe_name: str,
    payload_bytes: bytes,
    timeout_ms: int,
) -> bytes:
    """Blocking single-RPC Named Pipe call with `ERROR_PIPE_BUSY` retry and `\\n` read loop."""
    k32 = _get_kernel32()
    deadline = time.monotonic() + max(0.05, timeout_ms / 1000.0)
    handle = INVALID_HANDLE_VALUE
    last_err = 0
    saw_busy = False

    while True:
        handle = k32.CreateFileW(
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

        last_err = ctypes.get_last_error()
        remaining_ms = int((deadline - time.monotonic()) * 1000.0)
        if remaining_ms <= 0:
            break

        if last_err == ERROR_PIPE_BUSY:
            saw_busy = True
            k32.WaitNamedPipeW(pipe_name, min(remaining_ms, 500))
        elif last_err == ERROR_FILE_NOT_FOUND and saw_busy:
            time.sleep(0.01)
        else:
            # Pipe not created yet or transient open failure
            raise WinPerceptConnectionError(
                f"Failed to open Named Pipe {pipe_name} (win32_err={last_err})"
            )

    if handle == INVALID_HANDLE_VALUE:
        raise WinPerceptConnectionError(
            f"Timed out opening Named Pipe {pipe_name} (win32_err={last_err})"
        )

    try:
        offset = 0
        total = len(payload_bytes)
        while offset < total:
            chunk = payload_bytes[offset:]
            written = wintypes.DWORD(0)
            wbuf = ctypes.create_string_buffer(chunk, len(chunk))
            ok = k32.WriteFile(handle, wbuf, len(chunk), ctypes.byref(written), None)
            if not ok:
                err = ctypes.get_last_error()
                raise WinPerceptConnectionError(
                    f"WriteFile failed on {pipe_name} (win32_err={err})"
                )
            if written.value == 0:
                raise WinPerceptConnectionError(f"WriteFile wrote 0 bytes on {pipe_name}")
            offset += written.value

        chunks: list[bytes] = []
        rbuf = ctypes.create_string_buffer(READ_CHUNK_SIZE)
        while True:
            bytes_read = wintypes.DWORD(0)
            ok = k32.ReadFile(
                handle,
                rbuf,
                READ_CHUNK_SIZE,
                ctypes.byref(bytes_read),
                None,
            )
            if bytes_read.value > 0:
                part = rbuf.raw[: bytes_read.value]
                chunks.append(part)
                if b"\n" in part:
                    break
            if not ok:
                err = ctypes.get_last_error()
                if err == ERROR_MORE_DATA:
                    continue
                if err == ERROR_BROKEN_PIPE or bytes_read.value == 0:
                    break
                raise WinPerceptConnectionError(
                    f"ReadFile failed on {pipe_name} (win32_err={err})"
                )
            if bytes_read.value == 0:
                break

        raw = b"".join(chunks)
        nl = raw.find(b"\n")
        if nl >= 0:
            raw = raw[:nl]
        return raw
    finally:
        k32.CloseHandle(handle)


def _decode_daemon_response(raw: bytes) -> tuple[str, Any]:
    text = raw.decode("utf-8").strip()
    if not text:
        raise WinPerceptConnectionError("Empty response received from wp-daemon Named Pipe")
    parsed = json.loads(text)
    if not isinstance(parsed, dict) or "kind" not in parsed or "data" not in parsed:
        raise WinPerceptConnectionError(f"Invalid DaemonResponse envelope: {parsed!r}")
    kind = str(parsed["kind"])
    data = parsed["data"]
    if kind == "error":
        if isinstance(data, Mapping):
            raise WinPerceptError.from_dict(data)
        raise WinPerceptError("INTERNAL_ERROR", "fatal", str(data))
    return kind, data


class WinPerceptClient:
    """Async context-manager client for `wp-daemon` over Win32 Named Pipes."""

    def __init__(
        self,
        pipe_name: str | None = None,
        *,
        auto_spawn: bool = False,
        exe_path: str | Path | None = None,
        journal_path: str | Path | None = None,
        idle_secs: int | None = None,
        timeout_ms: int = 10_000,
        spawn_timeout_ms: int = 5_000,
        allow_read_roots: Sequence[str | Path] | None = None,
        allow_write_roots: Sequence[str | Path] | None = None,
        allow_clipboard_read: bool = False,
        profile: str | None = None,
        native_consent: bool = False,
    ) -> None:
        self.pipe_name = pipe_name or default_pipe_name()
        self.auto_spawn = auto_spawn
        self.exe_path = str(exe_path) if exe_path is not None else None
        self.journal_path = str(journal_path) if journal_path is not None else None
        self.idle_secs = idle_secs
        self.timeout_ms = timeout_ms
        self.spawn_timeout_ms = spawn_timeout_ms
        self.allow_read_roots = [str(p) for p in allow_read_roots] if allow_read_roots else []
        self.allow_write_roots = [str(p) for p in allow_write_roots] if allow_write_roots else []
        self.allow_clipboard_read = bool(allow_clipboard_read)
        self.profile = profile
        self.native_consent = bool(native_consent)
        self._spawned_proc: subprocess.Popen[bytes] | None = None
        self._connected = False
        self._connect_lock: asyncio.Lock | None = None

    async def __aenter__(self) -> WinPerceptClient:
        if self.auto_spawn:
            await self.connect()
        return self

    async def __aexit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        await self.close()

    async def _probe_status(self) -> SessionStatus:
        req = {"method": "session_control", "params": {"action": "status"}}
        kind, data = await asyncio.to_thread(self._call_sync, req)
        if kind != "session_status" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(
                f"Unexpected response kind={kind!r} for session_control"
            )
        return SessionStatus.from_dict(data)

    async def connect(self) -> SessionStatus:
        """Ensure the daemon pipe is ready (auto-spawning if configured) and return status."""
        if self._connect_lock is None:
            self._connect_lock = asyncio.Lock()
        async with self._connect_lock:
            try:
                status = await self._probe_status()
                self._connected = True
                return status
            except WinPerceptConnectionError:
                if not self.auto_spawn:
                    raise

            await asyncio.to_thread(self._spawn_daemon_sync)
            deadline = time.monotonic() + max(0.2, self.spawn_timeout_ms / 1000.0)
            last_exc: Exception | None = None
            while time.monotonic() < deadline:
                if self._spawned_proc is not None and self._spawned_proc.poll() is not None:
                    raise WinPerceptConnectionError(
                        f"winpercept daemon exited early with code {self._spawned_proc.returncode}"
                    )
                try:
                    status = await self._probe_status()
                    self._connected = True
                    return status
                except WinPerceptConnectionError as exc:
                    last_exc = exc
                    await asyncio.sleep(0.05)

            raise WinPerceptConnectionError(
                f"Timed out waiting for spawned wp-daemon on {self.pipe_name}: {last_exc}"
            )

    async def close(self) -> None:
        self._connected = False

    def _spawn_daemon_sync(self) -> None:
        exe = _resolve_exe_path(self.exe_path)
        cmd: list[str] = [exe, "daemon", "--pipe", self.pipe_name]
        if self.journal_path is not None:
            cmd.extend(["--journal", self.journal_path])
        if self.idle_secs is not None:
            cmd.extend(["--idle-secs", str(self.idle_secs)])
        for root in self.allow_read_roots:
            cmd.extend(["--allow-read-root", root])
        for root in self.allow_write_roots:
            cmd.extend(["--allow-write-root", root])
        if self.allow_clipboard_read:
            cmd.append("--allow-clipboard-read")
        if self.profile is not None:
            cmd.extend(["--profile", self.profile])
        if self.native_consent:
            cmd.append("--native-consent")

        creationflags = CREATE_NO_WINDOW if os.name == "nt" else 0
        try:
            self._spawned_proc = subprocess.Popen(
                cmd,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                creationflags=creationflags,
                close_fds=True,
            )
        except OSError as exc:
            raise WinPerceptConnectionError(f"Failed to spawn {exe!r}: {exc}") from exc

    def _call_sync(self, req: Mapping[str, Any]) -> tuple[str, Any]:
        payload = (json.dumps(req, ensure_ascii=False) + "\n").encode("utf-8")
        raw = _send_pipe_once(self.pipe_name, payload, self.timeout_ms)
        return _decode_daemon_response(raw)

    async def request(self, req: Mapping[str, Any]) -> tuple[str, Any]:
        """Send a raw `DaemonRequest` dict over the Named Pipe and return `(kind, data)`."""
        if self.auto_spawn and not self._connected:
            try:
                return await asyncio.to_thread(self._call_sync, req)
            except WinPerceptConnectionError:
                await self.connect()
        return await asyncio.to_thread(self._call_sync, req)

    async def desktop_list(self) -> list[WindowSummary]:
        kind, data = await self.request({"method": "desktop_list"})
        if kind != "desktop_list" or not isinstance(data, list):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for desktop_list")
        return [WindowSummary.from_dict(w) for w in data]

    async def observe(
        self,
        target: int | str | Mapping[str, Any],
        max_bytes: int | None = None,
        max_nodes: int | None = None,
        mode: str = "full",
    ) -> ObserveReceipt:
        mode_norm = mode.strip().lower()
        if mode_norm not in ("full", "diff"):
            raise ValueError(f"observe mode must be 'full' or 'diff', got {mode!r}")
        req = {
            "method": "observe",
            "params": {
                "target": normalize_target(target),
                "max_bytes": max_bytes,
                "max_nodes": max_nodes,
                "mode": mode_norm,
            },
        }
        kind, data = await self.request(req)
        if kind != "observe" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for observe")
        return ObserveReceipt.from_dict(data)

    async def query(
        self,
        snapshot_id: str | None = None,
        **filter_kwargs: Any,
    ) -> QueryReceipt:
        req = {
            "method": "query",
            "params": {
                "snapshot_id": snapshot_id,
                "filter": normalize_query_filter(filter_kwargs),
            },
        }
        kind, data = await self.request(req)
        if kind != "query" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for query")
        return QueryReceipt.from_dict(data)

    async def act(
        self,
        ref_id: str,
        action: str | Mapping[str, Any] = "click",
        text: str | None = None,
        key: str | None = None,
        idempotency_key: str | None = None,
        allow_pointer_fallback: bool = False,
        expect: str | Mapping[str, Any] | None = None,
        settle_ms: int | None = None,
        consent_token: str | None = None,
        force_pointer: bool = False,
        dx: int | None = None,
        dy: int | None = None,
    ) -> ActionReceipt:
        idem = idempotency_key if idempotency_key is not None else key
        req = {
            "method": "act",
            "params": {
                "ref_id": str(ref_id),
                "action": normalize_action(action, text=text, dx=dx, dy=dy),
                "idempotency_key": idem,
                "allow_pointer_fallback": bool(allow_pointer_fallback),
                "expect": normalize_expect(expect),
                "settle_ms": settle_ms,
                "consent_token": consent_token,
                "force_pointer": bool(force_pointer),
            },
        }
        kind, data = await self.request(req)
        if kind != "act" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for act")
        return ActionReceipt.from_dict(data)

    async def visual_act(
        self,
        capture_id: str,
        mark_id: str | None = None,
        action: str | Mapping[str, Any] = "click",
        text: str | None = None,
        key: str | None = None,
        idempotency_key: str | None = None,
        expect: str | Mapping[str, Any] | None = None,
        settle_ms: int | None = None,
        consent_token: str | None = None,
        rel_point: RelativePoint | Mapping[str, Any] | Sequence[float] | None = None,
        dx: int | None = None,
        dy: int | None = None,
    ) -> ActionReceipt:
        norm_rel = normalize_relative_point(rel_point)
        if (mark_id is None) == (norm_rel is None):
            raise ValueError("visual_act requires exactly one of 'mark_id' or 'rel_point'")
        idem = idempotency_key if idempotency_key is not None else key
        params: dict[str, Any] = {
            "capture_id": str(capture_id),
            "action": normalize_action(action, text=text, dx=dx, dy=dy),
            "idempotency_key": idem,
            "settle_ms": settle_ms,
            "expect": normalize_expect(expect),
            "consent_token": consent_token,
        }
        if mark_id is not None:
            params["mark_id"] = str(mark_id)
        if norm_rel is not None:
            params["rel_point"] = norm_rel
        req = {"method": "visual_act", "params": params}
        kind, data = await self.request(req)
        if kind != "act" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for visual_act")
        return ActionReceipt.from_dict(data)

    async def batch(
        self,
        steps: Sequence[Mapping[str, Any]],
        stop_on_error: bool = True,
        idempotency_key: str | None = None,
        max_steps: int | None = None,
        skip_delta: bool = False,
    ) -> BatchReceipt:
        params: dict[str, Any] = {
            "steps": [normalize_batch_step(s) for s in steps],
            "stop_on_error": bool(stop_on_error),
            "idempotency_key": idempotency_key,
            "max_steps": max_steps,
        }
        if skip_delta:
            params["skip_delta"] = True
        req = {
            "method": "batch",
            "params": params,
        }
        kind, data = await self.request(req)
        if kind != "batch" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for batch")
        return BatchReceipt.from_dict(data)

    async def wait_for(
        self,
        condition: str | Mapping[str, Any],
        target: int | str | Mapping[str, Any] | None = None,
        timeout_ms: int = 3000,
        poll_ms: int = 100,
    ) -> WaitForReceipt:
        _ = poll_ms  # Event-driven WaitForRequest executes server-side; retained for signature parity.
        norm_target = normalize_target(target) if target is not None else None
        req = {
            "method": "wait_for",
            "params": {
                "target": norm_target,
                "condition": normalize_wait_condition(condition, outer_target=norm_target),
                "timeout_ms": int(timeout_ms) if timeout_ms is not None else None,
            },
        }
        kind, data = await self.request(req)
        if kind != "wait_for" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for wait_for")
        return WaitForReceipt.from_dict(data)

    async def inspect_visual(
        self,
        target: int | str | Mapping[str, Any],
        stage: str = "v1_ocr",
        roi: Rect | Mapping[str, Any] | Sequence[int] | None = None,
        caller_supports_vision: bool = False,
        max_bytes: int | None = None,
    ) -> InspectVisualReceipt:
        stage_norm = stage.strip().lower()
        if stage_norm not in ("v1_ocr", "v2_som", "v4_raw"):
            raise ValueError(
                f"stage must be 'v1_ocr', 'v2_som', or 'v4_raw', got {stage!r}"
            )
        req = {
            "method": "inspect_visual",
            "params": {
                "target": normalize_target(target),
                "stage": stage_norm,
                "roi": normalize_rect(roi),
                "caller_supports_vision": bool(caller_supports_vision),
                "max_bytes": max_bytes,
            },
        }
        kind, data = await self.request(req)
        if kind != "inspect_visual" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(
                f"Unexpected response kind={kind!r} for inspect_visual"
            )
        return InspectVisualReceipt.from_dict(data)

    async def channel_sys(
        self,
        op: str | Mapping[str, Any],
        consent_token: str | None = None,
        **kwargs: Any,
    ) -> ChannelResponse:
        req = {
            "method": "channel_op",
            "params": normalize_channel_op("sys", op, kwargs, consent_token=consent_token),
        }
        kind, data = await self.request(req)
        if kind != "channel_op" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for channel_sys")
        return ChannelResponse.from_dict(data)

    async def channel_excel(
        self,
        op: str | Mapping[str, Any],
        consent_token: str | None = None,
        **kwargs: Any,
    ) -> ChannelResponse:
        req = {
            "method": "channel_op",
            "params": normalize_channel_op("excel", op, kwargs, consent_token=consent_token),
        }
        kind, data = await self.request(req)
        if kind != "channel_op" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for channel_excel")
        return ChannelResponse.from_dict(data)

    async def channel_cdp(
        self,
        op: str | Mapping[str, Any],
        consent_token: str | None = None,
        **kwargs: Any,
    ) -> ChannelResponse:
        req = {
            "method": "channel_op",
            "params": normalize_channel_op("cdp", op, kwargs, consent_token=consent_token),
        }
        kind, data = await self.request(req)
        if kind != "channel_op" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(f"Unexpected response kind={kind!r} for channel_cdp")
        return ChannelResponse.from_dict(data)

    async def channel_office(
        self,
        op: str | Mapping[str, Any],
        consent_token: str | None = None,
        **kwargs: Any,
    ) -> ChannelResponse:
        req = {
            "method": "channel_op",
            "params": normalize_channel_op("office", op, kwargs, consent_token=consent_token),
        }
        kind, data = await self.request(req)
        if kind != "channel_op" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(
                f"Unexpected response kind={kind!r} for channel_office"
            )
        return ChannelResponse.from_dict(data)

    async def channel_browser_ext(
        self,
        op: str | Mapping[str, Any],
        consent_token: str | None = None,
        **kwargs: Any,
    ) -> ChannelResponse:
        req = {
            "method": "channel_op",
            "params": normalize_channel_op("browser_ext", op, kwargs, consent_token=consent_token),
        }
        kind, data = await self.request(req)
        if kind != "channel_op" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(
                f"Unexpected response kind={kind!r} for channel_browser_ext"
            )
        return ChannelResponse.from_dict(data)

    async def session_control(self, action: str = "status") -> SessionStatus:
        act_norm = action.strip().lower()
        if act_norm not in ("status", "pause", "resume", "shutdown"):
            raise ValueError(
                f"session_control action must be status|pause|resume|shutdown, got {action!r}"
            )
        req = {
            "method": "session_control",
            "params": {"action": act_norm},
        }
        kind, data = await self.request(req)
        if kind != "session_status" or not isinstance(data, Mapping):
            raise WinPerceptConnectionError(
                f"Unexpected response kind={kind!r} for session_control"
            )
        return SessionStatus.from_dict(data)
