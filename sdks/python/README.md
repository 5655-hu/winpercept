# WinPercept Python SDK (`v2.1.0` / `2.1.0`)

Thin, zero-dependency async Python 3.12 client for the `WinPercept` Windows AI perception runtime (`wp-daemon`) over DACL-locked Win32 Named Pipes.

## Key Features

- **Zero external runtime dependencies**: Pure Python 3.12 standard library (`asyncio`, `ctypes`, `json`, `os`, `subprocess`, `dataclasses`).
- **Apache-2.0 licensed**: Matches the `wp-core` and `wp-cli` workspace.
- **Full `v2.1.0` Named-Pipe protocol compatibility**:
  - Verified Playbook Replay (`winpercept.playbook`: `ControlSelector`, `PlaybookStep`, `Playbook`, `PlaybookRunner`, `PlaybookReport`, CLI `python -m winpercept.playbook`) with auto-batching and bounded `reobserve` recovery
  - `batch(..., skip_delta=True)` to skip trailing UIA tree walks when `delta_compact` is unneeded
  - UIA observation & control (`desktop_list`, `observe` with `a11y_backend`, `query`, `act`, `batch`, `wait_for`, `session_control`)
  - Model-agnostic recovery planner (`winpercept.planner`: `AutonomousRunner`, `RecoveryPolicy`, `ConsentChallenge`, `StepContext`, `StepOutcome`, `StepTelemetry`, `LoopRunReport`)
  - Backward-compatible `SessionStatus` parsing (`consent_mode`, `active_session_rules`, `takeover_episode_count`, `worker_exhausted`, `flight_recorder_enabled`, `flight_events_count`, `hud_enabled`, `journal_path`)
  - Visual escalation ladder (`inspect_visual` with `v1_ocr` / `v2_som` / `v4_raw`, `visual_act` with one-use `capture_id` + `mark_id` **or** `RelativePoint` `rel_point`)
  - Multi-channel execution (`channel_sys` incl. `list_dir` / `write_file_text` / `copy_file` / `move_file`, `channel_excel`, `channel_office`, `channel_cdp` incl. `list_frames` / `frame_id` / `input_mode`, and `channel_browser_ext`)
- **Multi-KB Named Pipe framing**: Loops `ReadFile` until `\n` for large `v2_som` / `v4_raw` base64 PNG payloads and retries `ERROR_PIPE_BUSY (231)` with `WaitNamedPipeW`.
- **Optional daemon auto-spawn**: Pass `auto_spawn=True` (and optional `exe_path`, `allow_read_roots`, `allow_write_roots`, `allow_clipboard_read`, `profile`, `native_consent`) to launch `winpercept.exe daemon --pipe <name>` automatically when no daemon is listening.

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

Verified `16/16` tests passing (`winpercept.exe` `v2.1.0`):

```powershell
uv run python -m unittest discover -s sdks/python/tests -v
```
