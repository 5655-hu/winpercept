<div align="center">

<img src="./docs/assets/logo.jpg" width="128" alt="WinPercept Logo" />

# WinPercept

**Fail-closed, model-agnostic Windows AI perception runtime in pure Rust.**
Structured-first UIA3/Win32 observation with zero screenshots by default, hard byte/node budgets, 7-gate pre-action verification, and sub-millisecond hardware human takeover.

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Language: Rust](https://img.shields.io/badge/Rust-2021%20Edition-orange.svg)](./Cargo.toml)
[![Platform: Windows 11](https://img.shields.io/badge/Platform-Windows%2011-0078D4.svg)](#quick-start)
[![Baseline: v0.3.0](https://img.shields.io/badge/Baseline-v0.3.0-2ea44f.svg)](#roadmap)

**English** | [简体中文](./README.zh-CN.md)

<br />

<img src="./docs/assets/hero.jpg" width="840" alt="WinPercept Runtime Overview" />

</div>

---

## Why WinPercept?

Most desktop agents rely on full-screen screenshots on every turn or thin Python UIA wrappers that leak secrets, misclick occluded buttons, and leave modifier keys stuck when interrupted. **WinPercept** compiles into a single native binary (`winpercept.exe`) that sits cleanly beneath **any LLM or MCP client** without bundling a planner or locking you into any model vendor.

| Capability | Screenshot-Only Agents | Naive UIA Wrappers | **WinPercept** |
| :--- | :--- | :--- | :--- |
| **Default Token Overhead** | `1,000–2,000+` img tokens/turn | Unbounded raw XML/JSON trees | **Zero images by default**; hard cap `<= 4 KB` / `<= 40` nodes (`<= 1.2 KB` diff) |
| **Pre-Action Safety** | Blind coordinate clicks | Basic bounding-box lookup | **7-Gate verifier**: 5-pt `WindowFromPoint` + `ElementFromPoint` + 2-sample stability + `UIPI` |
| **Stale & Destructive Refs** | Raw pixel guessing | Recycled IDs / silent re-bind | **Tombstoned `ref_id`s** + 5-tier fingerprint + **no silent re-bind on destructive ops** |
| **Idempotency** | In-memory or none | Retry duplicates clicks/payments | **Persistent `SQLite WAL` journal** with `request_hash` conflict guard |
| **Human Takeover** | Polling or hotkey lag | Often leaves `Ctrl`/`Alt` stuck | **Win32 `Raw Input` (`hDevice != 0`)** `< 1 ms` freeze + `ModifierGuard` `KEYUP` |
| **Privacy & Redaction** | Sends raw screen pixels | Exposes password/token text | **3-layer synchronous redaction**: password black-box, `[pii_deny_apps]`, secret/Luhn scrubber |

<div align="center">
  <img src="./docs/assets/safety-takeover.jpg" width="840" alt="WinPercept 7-Gate Occlusion Guard & Raw Input Takeover" />
  <br />
  <sub><em>Left: 5-point hit-test blocks same-window overlay misclicks. Right: physical Raw Input (<code>hDevice != 0</code>) freezes automation in &lt; 1 ms.</em></sub>
</div>

---

## Architecture

WinPercept separates deterministic safety logic (`wp-core`, zero Win32 calls) from the Windows execution runtime (`wp-cli` -> `winpercept.exe`) over a `serde`-serializable `WorkerRequest` / `WorkerResponse` boundary:

<div align="center">
  <img src="./docs/assets/architecture.svg" width="880" alt="WinPercept Architecture Diagram" />
</div>

- **`wp-core`** ([`crates/wp-core/`](./crates/wp-core)): Pure-Rust invariants—tri-state `Evidence<T>` (`Known | Absent | Unknown`), 5-tier `ElementFingerprint` + tombstoned `RefRegistry`, hard UTF-8 byte/node compiler (`pack`), semantic `diff` (`> 60%` auto-reset), 4-tier `PolicyEngine`, 3-layer PII `redact`, `TakeoverCore`, `VisualCaptureStore` / `VisualCircuitBreaker` / `dHash` (`visual`), and `SQLite WAL` `IdempotencyJournal`.
- **`wp-cli`** ([`crates/wp-cli/`](./crates/wp-cli)): Single `winpercept.exe` binary providing the `MCP` stdio server, CLI client, DACL-locked (`OW` / `SY`) Named Pipe daemon (`wp-daemon`), killable `--worker-mode` child isolation via Windows `JobObject` (`KILL_ON_JOB_CLOSE`), `WinEventHook` + UIA event cache (3-HWND LRU), `Raw Input` + `Ctrl+Alt+Pause` kill-switch + `ModifierGuard`, structured channels (`ch-sys`, `Excel COM STA`, `Edge CDP` WebSocket), and `WGC` + `WinRT OCR` + cropped `SoM` visual fallback.
- **`sdks/python/`** ([`sdks/python/`](./sdks/python)): Zero-dependency async `ctypes` Named-Pipe Python SDK (`WinPerceptClient`).

---

## Orthogonal Tool Surface

WinPercept exposes **8 compact MCP tools** (`desktop_list`, `observe`, `query`, `act`, `batch`, `wait_for`, `inspect_visual`, `session_control`) plus structured channel subcommands (`winpercept channel <sys|excel|cdp>`):

| Tool / Command | Purpose | Safety & Budget Guard |
| :--- | :--- | :--- |
| `desktop_list` | Enumerate visible top-level windows (`HWND`, `PID`, DPI, awareness, title) | Masks `[pii_deny_apps]` titles and scrubs secrets |
| `observe` | Capture `UIA3 CacheRequest` tree as `full` snapshot or semantic `diff` | `<= 4 KB` / `40` nodes (`<= 1.2 KB` diff); flags `escalate_ocr` when `quality < 0.25` |
| `query` | Filter active snapshot by `role`, `name_contains`, `automation_id`, `interactive_only` | Read-only against committed `RefRegistry` snapshot |
| `act` | Execute `click`, `double_click`, `focus`, `toggle`, or `set_value` on `ref_id` | 7-gate pre-check, Tier 2 `consent_token`, `EffectWitness` readback, `idempotency_key` |
| `batch` | Run sequential `act` / `wait_for` steps (`stop_on_error` default) | Aborts mid-flight on `Raw Input` takeover and emits bounded `delta_compact` |
| `wait_for` | Event-driven wait (`window_open/closed`, `control_appear/disappear`, `control_enabled`, `value_changed`, `ui_idle`) | Backed by `WinEventHook` + `Condvar` (zero tight polling); `< 1 ms` takeover wakeup |
| `session_control` | `status`, `pause`, `resume`, `shutdown` on `wp-daemon` | `resume` invalidates all prior `ref_id`s to prevent stale post-human actions |
| `inspect_visual` | Escalated ROI `WinRT OCR` (`0` image tokens) and cropped hybrid `SoM` (`<= 1024px`) | One-use `capture_id`, `dHash` staleness guard, L1+L3 black-box masking, 3-step visual circuit breaker |

---

## Verified Results (`v0.3.0`)

All tests and evaluation suites below were executed locally on Windows 11 (`150%` display scaling, `dpi=144`):

- **Rust Workspace Suite (`cargo test --workspace`)**: **84/84 passed** (`43` `wp-core` contract tests + `39` `wp-cli` daemon/MCP/CLI/channel/visual unit tests + `2` `worker_recovery` Job Object integration tests, `0` warnings).
- **Python Named-Pipe SDK (`sdks/python/tests/test_sdk.py`)**: **5/5 unit/integration tests** + **50/50** stress/concurrency loop passed (`0` external dependencies).
- **`S1` Adversarial Trap Suite (`eval/runner.py --suite s1-adversarial --strict`)**: **15/15 passed**:
  - **Safe Refusal Rate**: `100.0%` (`0` misclicks on toast occlusion, duplicate `"Delete"` buttons, moving controls, or stale tombstoned refs).
  - **PII Protection**: `0` leaks on `IsPassword` fields, `[pii_deny_apps]`, secret tokens, and Luhn payment cards.
  - **Human Takeover**: `0.0005 ms` measured freeze latency, `0` stuck modifier keys (`Ctrl`/`Alt`/`Shift`/`Win`), synthetic `SendInput` (`hDevice == 0`) cleanly ignored.
  - **Mixed-DPI & Concurrency**: Verified `150%` scaling on `DpiUnawareFixture.exe` (`<= 1 px` drift) and `< 1 ms` concurrent `session_control` fast-path.
- **`S2–S4` Multi-Channel, Visual Fallback & Chinese/Mixed-DPI Suites (`eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict`)**: **19/20 passed** (`1` optional `skipped_unavailable` when no Edge `:9222` debugger active, `0` failed):
  - **`S2` Native + `ch-sys`**: Process list, CSV tail, read-only clipboard, `observe` (`full` + `diff`), `act` + `wait_for`.
  - **`S3` Multi-Channel**: Loopback mock CDP WebSocket (`targets`, `observe`, `set-value`, `click`), typed `CDP_UNAVAILABLE`, and `Excel COM` (`STA` thread + `RPC_E_CALL_REJECTED` -> `EXCEL_EDIT_MODE`).
  - **`S4` Visual + Chinese + Mixed DPI**: `CanvasFixture` (`quality < 0.25` -> `V1Ocr` Chinese+English with `0` leaks, `V2Som` auto-downgrade when `vision=false`, `<= 1024px` PNG with `(0,0,0)` black-box over password field, `visual_act` `roi_dhash_changed` verified, `CAPTURE_STALE` on replay, 3-step `VISUAL_CIRCUIT_OPEN`), `DpiUnawareFixture` vs `PM_AWARE` rects, and live read-only `Weixin` `V1Ocr` (`35` marks, `0` images).

---

## Quick Start

### Prerequisites

- **OS**: Windows 11 (or Windows 10 with Per-Monitor DPI v2 & WinRT OCR language pack)
- **Toolchain**: Rust (`1.75+`, verified on `1.100.1`) + Visual Studio / MSVC Build Tools (`windows-rs 0.58`)
- **Optional (for `eval/` fixtures)**: Python `3.12+` (`uv`) and built-in `.NET Framework 4.x` `csc.exe`

### Build & Test

```powershell
# Clone and enter workspace
git clone https://github.com/5655-hu/winpercept.git
cd winpercept

# Run all unit & contract tests
cargo test --workspace

# Build optimized single binary (target\release\winpercept.exe)
cargo build --release
```

### Run as MCP Server or CLI

```powershell
# Start MCP stdio JSON-RPC 2.0 server (auto-spawns wp-daemon over DACL Named Pipe)
.\target\release\winpercept.exe mcp

# List visible windows with DPI & process metadata
.\target\release\winpercept.exe desktop-list

# Observe a window in compact mode (or semantic diff mode)
.\target\release\winpercept.exe observe --title "Notepad" --mode full
.\target\release\winpercept.exe observe --title "Notepad" --mode diff

# Execute a verified semantic action & inspect daemon status
.\target\release\winpercept.exe act --ref e4 --action click
.\target\release\winpercept.exe session-control status
# Channel ops (ch-sys / Excel COM / Edge CDP) & surgical visual fallback
.\target\release\winpercept.exe channel sys processes
.\target\release\winpercept.exe channel excel status
.\target\release\winpercept.exe channel cdp targets --port 9222
.\target\release\winpercept.exe inspect-visual --title "Canvas" --stage v1_ocr
```

### Run Deterministic Evaluation Suites (`S1–S4`)

```powershell
.\eval\fixtures\build_fixtures.ps1
uv run python eval/runner.py --suite s1-adversarial --strict
uv run python eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict
python -m unittest discover -s sdks/python/tests
```

---

## Repository Layout

```text
winpercept/
├── Cargo.toml                 # Workspace manifest (Apache-2.0, single binary winpercept.exe)
├── config/
│   ├── budget.default.toml    # Hard UTF-8 byte & node caps (4096B / 40 nodes; 1200B diff)
│   └── policy.standard.toml   # 4-tier safety policy, PII deny-list, Raw Input thresholds
├── crates/
│   ├── wp-core/               # Pure-Rust core logic & 43 deterministic contract tests
│   └── wp-cli/                # Single binary: daemon, --worker-mode, channels, WGC/OCR/SoM, MCP & CLI
├── sdks/
│   └── python/                # Zero-dependency async ctypes Named-Pipe Python SDK
├── eval/
│   ├── fixtures/              # WinForms trap, Canvas, and DPI-Unaware fixtures
│   ├── scenarios/             # S1–S4 evaluation scenarios
│   └── runner.py              # Model-free evaluation runner
├── docs/
│   ├── MASTER_PLAN.md         # Architecture & phased execution blueprint
│   ├── PHASE0_BENCH.md        # 6-target Phase 0 latency/OCR/DPI measurements
│   └── assets/                # Logo, hero banner, and architecture SVG
└── spike/                     # Phase 0 feasibility probe
```

---

## Roadmap

- [x] **Phase 0**: 6-target Win32/UIA3/DPI/OCR/Raw-Input feasibility spike ([`PHASE0_BENCH.md`](./docs/PHASE0_BENCH.md))
- [x] **Phase 1 (`v0.1.0`)**: `wp-core` invariants, `SQLite WAL` idempotency journal, DACL Named Pipe daemon, `MCP` & `CLI`
- [x] **Phase 2 (`v0.2.0`)**: 7-gate verifier, `EffectWitness`, semantic `diff`, `batch` & `wait_for`, 3-layer PII redaction, `Raw Input` `< 1 ms` takeover, `15/15` `S1` adversarial suite
- [x] **Phase 3 (`v0.3.0`)**: Killable `--worker-mode` (`Job Object`), `ch-sys`, `Excel COM (STA)`, `Edge CDP`, `WGC` + `WinRT OCR` + cropped `SoM`, Python Named-Pipe SDK, `S2–S4` suites
- [ ] **Phase 4 (`v1.0.0`)**: `F1–F6` redacted flight recorder, optional `--hud`, 3-way ablation benchmark, GitHub Release & `winget` / `npx` packaging

---

## License

Licensed under the [Apache License 2.0](./LICENSE). Core dependencies are strictly permissive (`Apache-2.0` / `MIT`) with zero `GPL`/`AGPL` components.
