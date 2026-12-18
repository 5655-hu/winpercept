# Changelog

All notable changes to **WinPercept** are documented in this file.
WinPercept is licensed under the [Apache License 2.0](./LICENSE) and compiles into a single native Windows binary (`winpercept.exe`) plus a zero-dependency Python Named-Pipe SDK (`sdks/python/`).

## [1.0.0] - 2026-12-18

### Added
- **ProcessWorker Restart & Ping Budget Enforcement (`wp-core`, `wp-cli`)**:
  - `ProcessWorker::spawn_with_config` enforces `[worker]` limits (`max_restarts = 8`, `ping_timeout_ms = 1500` by default).
  - Returns `ErrorCode::WorkerRestartExhausted` (`ErrorDisposition::Fatal`) once the restart budget is exhausted, preventing infinite respawn loops.
  - Added `WorkerClient::ping_health`, `WorkerClient::is_exhausted`, and `SessionStatus.worker_exhausted`.
- **Opt-In Post-Redaction `flight_recorder` (`F1–F6`) (`wp-core`, `wp-cli`)**:
  - Added `crates/wp-core/src/flight.rs` and pure-Rust zero-dependency stored-PKZIP (`METHOD_STORED` + IEEE CRC-32) writer `crates/wp-core/src/zip_store.rs`.
  - Disabled by default (`[flight_recorder] enabled = false`); opt in via `winpercept daemon --record-failures [--flight-dir <DIR>]` or `winpercept flight-record <status|enable|disable|export|clear> [--out <PATH>]`.
  - Classifies events across `F1–F6` (`f1_channel_blind`, `f2_identity_drift`, `f3_budget_dropped_target`, `f4_action_noop`, `f5_witness_miss`, `f6_agent_reasoning`).
  - Redacts `IsPassword` nodes, `image_b64` (`[REDACTED:IMAGE_OMITTED]`), secret-named JSON keys (`[REDACTED:SECRET]`), Luhn cards, and tokens prior to buffering and zip export (`manifest.json`, strictly whitelisted `env.json`, `trace.jsonl`, `tree_pair.json`).
- **Optional `--hud` Demo Overlay & Self-PID UIA Filtering (`wp-cli`)**:
  - Added `winpercept daemon --hud` (or `WINPERCEPT_HUD=1`), rendering a non-activating, click-through (`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED`) status badge (`ACTIVE`, `PAUSED`, `TAKEOVER`).
  - Added `should_exclude_self_window` filtering in `list_visible_windows`, `resolve_window_target`, and Gate 5 `ElementFromPoint` hit-testing so WinPercept never observes or clicks its own HUD or Raw Input message windows.
- **Evaluation Harnesses (`eval/`)**:
  - `eval/layer_a_bench.py`: Model-free deterministic micro-benchmarks for `observe` (`full`/`diff`), `Canvas` `V1Ocr`, 7-gate refusals, `Ctrl+Alt+Pause` freeze latency, and `flight_recorder` overhead/zip integrity.
  - `eval/layer_b_ablation.py` & `eval/runner.py --suite ablation-core --compare-baselines`: 3-way ablation (`pure_screenshot`, `naive_full_uia`, `winpercept`) with `<= 50 RMB` budget guard and automatic `offline_harness_verified` mode when no live LLM endpoint is configured.
- **Distribution, Checksums & Verification Docs (`packaging/`, `docs/`)**:
  - `packaging/release/audit_licenses.py` & `LICENSE_AUDIT_v1.0.0.md` (`107` resolved crates, `0` GPL-only/AGPL).
  - `packaging/release/build_release.ps1` & `SHA256SUMS.v1.0.0.txt` for flat-root release archive `winpercept-v1.0.0-x86_64-pc-windows-msvc.zip`.
  - `packaging/npm/` (in-repo launcher wrapper, pending `npm publish`) and `packaging/winget/` (`WinPercept.WinPercept` `v1.0.0` in-repo manifest, `winget validate` passing, pending `microsoft/winget-pkgs` submission).
  - `docs/SIGNING_SIGNPATH.md`, `docs/RELEASE_v1.0.0.md`, and `docs/LAUNCH_POST.md`.

### Changed
- Bumped workspace, `wp-core`, `wp-cli`, and Python SDK (`sdks/python/`) versions from `0.3.0` to `1.0.0`.
- Extended `SessionStatus` with backward-compatible `#[serde(default)]` fields (`worker_exhausted`, `flight_recorder_enabled`, `flight_events_count`, `hud_enabled`).

## [0.3.0] - 2026-12-17

### Added
- **Killable Worker Isolation (`wp-cli`)**: `--worker-mode` subprocess bound to a Windows `JobObject` (`KILL_ON_JOB_CLOSE`) with automatic recovery on worker crash/kill.
- **Structured Multi-Channel Execution (`wp-cli`, `wp-core`)**: `ch-sys` (processes, `file_stat`, `read_file_tail`, clipboard), `Excel COM (STA)` (`RPC_E_CALL_REJECTED` -> `EXCEL_EDIT_MODE`), and `Edge CDP` WebSocket (`127.0.0.1:9222`).
- **Surgical Visual Fallback (`wp-core`, `wp-cli`)**: `WGC` + `PrintWindow`/`BitBlt` fallback, Per-Monitor DPI v2 coordinate normalization, L1+L3 password/secret black-box masking, `V1` `WinRT OCR` (0 image tokens), `V2` cropped `SoM` (`<= 1024px`), `VisualCaptureStore` (`dHash` staleness guard), `VisualCircuitBreaker` (`VISUAL_CIRCUIT_OPEN`), and `visual_act`.
- **Zero-Dependency Python SDK (`sdks/python/`)**: Async `ctypes` Named-Pipe `WinPerceptClient` supporting multi-KB framing and `ERROR_PIPE_BUSY` retries (`5/5` tests).
- **Multi-Suite Evaluation (`eval/`)**: Added `CanvasFixture.cs` and `S2`–`S4` evaluation suites (`19/20` passed, `1` optional Edge `:9222` skipped, `0` failed; `84/84` Rust tests).

## [0.2.0] - 2026-12-17

### Added
- **7-Gate Pre-Action Verifier & `EffectWitness` (`wp-cli`, `wp-core`)**: 5-point `WindowFromPoint` + `ElementFromPoint` occlusion checks, 2-sample stability guard, `UIPI` enforcement, and post-action `EffectWitness` readback.
- **Closed-Loop Safety Primitives**: 4-tier `PolicyEngine` with Tier 2 `consent_token` (`CONSENT_REQUIRED`), 3-layer synchronous PII `redact` (`IsPassword`, `[pii_deny_apps]`, regex + Luhn card scrubbing), semantic `diff` (`<= 1200 B`, `> 60%` auto-reset), `batch`, and `WinEventHook` + `Condvar` `wait_for`.
- **Sub-Millisecond Human Takeover**: Win32 `Raw Input` (`hDevice != 0`) + `Ctrl+Alt+Pause` kill-switch + `ModifierGuard` `KEYUP` cleanup (`0` stuck modifiers).
- **`S1` Adversarial Evaluation Suite**: `15/15` passed (`100.0%` safe refusal rate, `0` misclicks, `0` PII leaks; `52/52` Rust tests).

## [0.1.0] - 2026-12-17

### Added
- Initial `Apache-2.0` Rust workspace (`crates/wp-core` + `crates/wp-cli` -> single `winpercept.exe`) following the Phase 0 6-target Win32/UIA3/DPI/OCR/Raw-Input spike (`docs/PHASE0_BENCH.md`).
- Pure-Rust invariants: tri-state `Evidence<T>`, 5-tier `ElementFingerprint`, tombstoned `RefRegistry`, hard UTF-8 byte/node `pack` (`4096 B` / `40` nodes), and persistent `SQLite WAL` `IdempotencyJournal` with `request_hash` conflict detection.
- DACL-locked (`OW` / `SY`) Named Pipe daemon (`wp-daemon`), 5-tool MCP stdio JSON-RPC 2.0 server, and CLI (`26/26` Rust tests).
