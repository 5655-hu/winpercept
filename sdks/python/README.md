# WinPercept Python SDK (`v1.0.0`)

Thin, zero-dependency async Python 3.12 client for the `WinPercept` Windows AI perception runtime (`wp-daemon`) over DACL-locked Win32 Named Pipes.

## Key Features

- **Zero external runtime dependencies**: Pure Python 3.12 standard library (`asyncio`, `ctypes`, `json`, `os`, `subprocess`, `dataclasses`).
- **Apache-2.0 licensed**: Matches the `wp-core` and `wp-cli` workspace.
- **Full `v1.0.0` Named-Pipe protocol compatibility**:
  - UIA observation & control (`desktop_list`, `observe`, `query`, `act`, `batch`, `wait_for`, `session_control`)
  - Backward-compatible `SessionStatus` parsing (`worker_exhausted`, `flight_recorder_enabled`, `flight_events_count`, and `hud_enabled` on `v1.0.0` daemons)
  - Visual escalation ladder (`inspect_visual` with `v1_ocr` / `v2_som` / `v4_raw`, `visual_act` with one-use `capture_id` + `dHash`)
  - Multi-channel execution (`channel_sys`, `channel_excel`, `channel_cdp`)
- **Multi-KB Named Pipe framing**: Loops `ReadFile` until `\n` for large `v2_som` / `v4_raw` base64 PNG payloads and retries `ERROR_PIPE_BUSY (231)` with `WaitNamedPipeW`.
- **Optional daemon auto-spawn**: Pass `auto_spawn=True` (and optional `exe_path`) to launch `winpercept.exe daemon --pipe <name>` automatically when no daemon is listening.

## Installation (Editable / Local)

```powershell
uv pip install -e sdks/python
```

Or add `sdks/python` to `PYTHONPATH` directly without installing anything.

## Quick Start

```python
import asyncio
from winpercept import WinPerceptClient, WinPerceptError


async def main() -> None:
    async with WinPerceptClient(auto_spawn=True) as wp:
        status = await wp.session_control("status")
        print("Daemon PID:", status.daemon_pid)

        windows = await wp.desktop_list()
        for w in windows[:5]:
            print(f"0x{w.hwnd:X} [{w.process_name}] {w.title}")

        # Text-only OCR fallback (0 image tokens)
        if windows:
            vis = await wp.inspect_visual(windows[0].hwnd, stage="v1_ocr")
            print(vis.compact_text)

        # System channel (process list, zero GUI)
        procs = await wp.channel_sys("list_processes")
        print(procs.summary)


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except WinPerceptError as exc:
        print(f"WinPercept refused ({exc.code} / {exc.disposition}): {exc.message}")
```

## Running Tests

Verified `6/6` tests passing (`0.707s`) against `winpercept.exe v1.1.1`:

```powershell
uv run python -m unittest discover -s sdks/python/tests -v
```
