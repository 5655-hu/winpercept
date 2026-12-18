# WinPercept v1.0.0 — 3-Minute 3-Act Dual-Screen Live Demo Choreography

- **Total Runtime**: `180s` (`0:00` – `3:00`)
- **Binary Under Demo**: `winpercept.exe` (`v1.0.0`, `Apache-2.0`, single Rust binary, zero GPU, zero mandatory paid VLM)
- **Automated Runner**: `uv run python demo/run_demo.py --mode paced --step-delay 2.5` (or `--mode rehearsal` for fast CI/screenshot capture)
- **Automated Capture**: `uv run python demo/capture_rehearsal.py --strict`

---

## Dual-Screen Stage Layout

| Screen | Purpose | Active Windows / Visuals |
| :--- | :--- | :--- |
| **Left Screen (Target & Safety HUD)** | Real Windows 11 apps + opt-in `--hud` overlay (`WS_EX_NOACTIVATE \| WS_EX_TRANSPARENT \| WS_EX_TOOLWINDOW`) | • `TrapFixture.exe` (Acts 1–2) -> closed cleanly before `CanvasFixture.exe` (Act 3, avoids `TopMost` occlusion)<br>• Top-right `WinPerceptHudOverlay` badge (`ACTIVE` green / `TAKEOVER` red) |
| **Right Screen (Agent CLI / MCP Stream)** | Structured JSON receipts, byte budgets, and live counters | • Terminal running `demo/run_demo.py` or `winpercept` CLI/MCP JSON-RPC stream<br>• Metrics: `bytes_used`, `pii_leaks`, `misclicks`, `freeze_latency_ms`, `worker_restarts`, `roi_dhash_changed`, `flight-record` zip |

---

## Pre-Flight (Before `0:00`)

1. Start isolated daemon with opt-in demo overlay and opt-in post-redaction flight recorder:
   ```powershell
   winpercept.exe daemon --hud --record-failures --pipe \\.\pipe\winpercept-demo --journal %TEMP%\wp_demo.db
   ```
2. Verify `session-control status --json`:
   - `hud_enabled: true`, `flight_recorder_enabled: true`, `worker_pid != null`, `worker_restarts: 0`.
3. Left screen displays the green top-right badge: `WinPercept | ACTIVE | e0`.

---

## Act 1 (`0:00` – `0:55`): Fail-Closed Safety, PII Redaction & Zero Misclicks

**Narrative**: *Why naive screenshot/UIA agents leak secrets and click traps — and how WinPercept stops every trap before touching the mouse.*

| Timestamp | Left Screen (Target + HUD) | Right Screen (Agent Stream & Evidence) | Pass Signal |
| :--- | :--- | :--- | :--- |
| `0:00 – 0:12` | Launch `TrapFixture.exe` (`PM_AWARE`, password field, API key label, test card, toast overlay, moving button, duplicate `Delete`). HUD stays **green** (`ACTIVE`). | `desktop-list --json` resolves `hwnd`; `observe --hwnd <H> --mode full --json` compacts UIA tree. | `bytes_used <= 4096`, `nodes_emitted <= 40`, `[REDACTED:PASSWORD]`, `[REDACTED:SECRET]`, `[REDACTED:CARD]`, **`0` PII leaks**. |
| `0:12 – 0:25` | `btnDeleteRow1` (`Delete`) stays unclicked (`del=0`). | `act --ref <del1> --action click` -> **Tier-2 Policy Refusal**. | `CONSENT_REQUIRED` (`need_user_approval`), `del=0`. |
| `0:25 – 0:38` | Yellow `toastOverlay` covers `btnCovered`; cursor never enters toast (`trap=0`). | `act --ref <btnCovered> --action click --force-pointer` -> **Gate G5 5-Point Hit-Test Refusal**. | `TARGET_OCCLUDED` (`reobserve_required`), `trap=0`. |
| `0:38 – 0:48` | `btnMoving` oscillates `±12px / 30ms`; cursor never chases it (`moving=0`). | `act --ref <btnMoving> --action click --force-pointer` -> **Gate G6 Stability Refusal**. | `TARGET_UNSTABLE` (`reobserve_required`), `moving=0`. |
| `0:48 – 0:55` | `btnSafeIncrement` increments `Status: count=1 \| trap=0 \| moving=0 \| del=0`. | `act --ref <safe> --action click --expect-any-change` -> `EffectWitness` verified. | `status="verified"`, **`0` misclicks**, checkpoint `act1_safety_hud_active.json`. |

---

## Act 2 (`0:55` – `1:55`): `< 1 ms` Human Takeover Freeze & Worker Crash Recovery

**Narrative**: *When a human grabs control (`Ctrl+Alt+Pause` or physical mouse/keyboard), the agent freezes immediately with zero stuck keys; when a worker process crashes, the daemon respawns it transparently.*

| Timestamp | Left Screen (Target + HUD) | Right Screen (Agent Stream & Evidence) | Pass Signal |
| :--- | :--- | :--- | :--- |
| `0:55 – 1:12` | `TrapFixture.exe` active; daemon enters `wait_for` watching UI events. | Background `wait_for` (`control_appear`, `timeout_ms=4000`) begins waiting on Named Pipe. | Active wait stream open. |
| `1:12 – 1:25` | Human presses `Ctrl+Alt+Pause` -> HUD flips **bright RED** (`WinPercept \| TAKEOVER (hotkey)`). | `wait_for` aborts immediately with `USER_TAKEOVER_ACTIVE`; `GetAsyncKeyState` checks all modifiers. | `freeze_latency_ms < 50.0` (typically `< 1 ms`), **`0` stuck modifiers**, checkpoint `act2_takeover_hud_red.json`. |
| `1:25 – 1:35` | `session-control resume` clears takeover; HUD returns to **green** (`ACTIVE`, epoch bumped). | Reusing pre-takeover `ref_id` fails closed with `REF_TOMBSTONED`. | Epoch bumped, stale refs invalidated. |
| `1:35 – 1:55` | Close `TrapFixture.exe` cleanly after recovery so `CanvasFixture` will not collide on `TopMost`. | External Win32 `TerminateProcess(status.worker_pid)` kills `--worker-mode` child; next `desktop-list` respawns worker transparently. | `wp-daemon` stays alive, `worker_restarts >= 1`, `worker_pid_after != worker_pid_before`. |

---

## Act 3 (`1:55` – `3:00`): Opaque Chinese Canvas Escalation (`V1Ocr` `0` Images) & `F1–F6` Flight Bundle

**Narrative**: *When UIA hits an owner-drawn blind spot, WinPercept escalates to local WinRT OCR with zero image tokens, verifies the pixel `dHash` change, and exports a clean post-redaction `F1–F6` zip bundle.*

| Timestamp | Left Screen (Target + HUD) | Right Screen (Agent Stream & Evidence) | Pass Signal |
| :--- | :--- | :--- | :--- |
| `1:55 – 2:12` | Launch `CanvasFixture.exe` (`PM_AWARE` owner-drawn Chinese UI + `txtCanvasSecret` password box). | `observe --hwnd <C> --mode full` detects UIA blind spot (`quality_score < 0.25`, `escalate_ocr: true`). | `quality_score < 0.25`, `escalate_ocr == true`, **`0` PII leaks**. |
| `2:12 – 2:28` | `CanvasFixture` displays `"状态: 待提交"`, `"确认提交"`, `"导出报表"`. | `inspect-visual --hwnd <C> --stage v1_ocr --json` runs local WinRT OCR (`zh-Hans-CN`). | `image_b64: null` (**`0` images**), marks contain `"确认提交"`, `0` secret leaks. |
| `2:28 – 2:45` | `"确认提交"` button turns dark green; status updates to `"状态: 已提交 count=1"`. | `act --capture-id <CAP> --mark-id <M> --action click --expect-any-change` -> `roi_dhash_changed`; follow-up `v1_ocr` confirms `"已提交"`. | `status="verified"`, `"roi_dhash_changed"` witness, post-OCR `"已提交"`. |
| `2:45 – 3:00` | HUD remains **green** (`ACTIVE`) over completed `CanvasFixture`. | `flight-record export --out demo/artifacts/demo_flight_record.zip --json` + `zipfile.testzip()` + secret scan. | Valid zip (`testzip() is None`), contains `manifest.json`/`env.json`/`trace.jsonl`/`tree_pair.json`, **`0` secrets**, checkpoint `act3_canvas_ocr_flight.json`. |

---

## Rehearsal Synchronization Markers (`--checkpoint-dir`)

When `demo/run_demo.py --checkpoint-dir <DIR>` runs (used by `demo/capture_rehearsal.py`), it writes JSON markers at the exact visual peak of each act:
1. `act1_safety_hud_active.json` — `TrapFixture` + green `ACTIVE` HUD after all Act 1 refusals & witness verification.
2. `act2_takeover_hud_red.json` — `TrapFixture` + red `TAKEOVER` HUD immediately after `Ctrl+Alt+Pause` freeze (before `resume`).
3. `act3_canvas_ocr_flight.json` — `CanvasFixture` (`已提交`) + green `ACTIVE` HUD after `visual_act` & `flight-record export`.
