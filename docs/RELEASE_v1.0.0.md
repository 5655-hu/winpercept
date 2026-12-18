# WinPercept v1.0.0 Release Notes

**WinPercept `v1.0.0`** (`Apache-2.0`) graduates the fail-closed, model-agnostic Windows AI perception runtime to its first stable release.
It compiles into a single native binary (`winpercept.exe`) with zero GPU requirements, zero mandatory paid VLMs, zero `GPL`/`AGPL` dependencies, and an `8`-tool MCP / CLI / Named-Pipe interface (`3,636` bytes total MCP tool schema).

---

## What's New in Phase 4 (`v0.3.0` -> `v1.0.0`)

### 1. `ProcessWorker` Restart & Health-Ping Budget Enforcement
- `WorkerConfig` (`config/budget.default.toml` `[worker]`) enforces `max_restarts = 8` and `ping_timeout_ms = 1500` via `ProcessWorker::spawn_with_config`.
- Added `WorkerClient::ping_health`, `WorkerClient::is_exhausted`, and `ErrorCode::WorkerRestartExhausted` (`ErrorDisposition::Fatal`) so repeatedly crashing or unresponsive `--worker-mode` children fail closed instead of looping indefinitely.
- `SessionStatus` exposes `worker_exhausted: bool` (`#[serde(default)]` for backward wire compatibility).

### 2. Opt-In Post-Redaction `flight_recorder` (`F1–F6` Zip Bundles)
- Implemented `crates/wp-core/src/flight.rs` and a pure-Rust zero-dependency stored-PKZIP (`METHOD_STORED` + IEEE CRC-32) writer (`crates/wp-core/src/zip_store.rs`) so zero external crates were added.
- **Strictly opt-in** (`[flight_recorder] enabled = false` by default). Enable via:
  - `winpercept daemon --record-failures [--flight-dir <DIR>]`
  - `winpercept flight-record <status|enable|disable|export|clear> [--out <PATH>] [--json]`
- Every recorded `FlightEvent`, `TreePairRecord`, and `ChannelResponse.data` payload is scrubbed through `wp_core::redact` before buffering and export (`IsPassword` black-boxing, `image_b64` -> `[REDACTED:IMAGE_OMITTED]`, secret-named JSON keys -> `[REDACTED:SECRET]`, secret/Luhn scrubbing, and invisible Unicode stripping).
- Exported bundles contain 4 sanitized entries: `manifest.json` (`F1–F6` counts, `redacted: true`), `env.json` (whitelisted `FlightEnvMeta` only, never `std::env::vars()`), `trace.jsonl`, and `tree_pair.json`.

### 3. Optional `--hud` Status Overlay & Self-PID UIA Filtering
- Added `winpercept daemon --hud` (or `WINPERCEPT_HUD=1`, off by default), spawning a lightweight Win32 `WinPerceptHudOverlay` top-right badge (`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED`, best-effort `WDA_EXCLUDEFROMCAPTURE`):
  - `ACTIVE` (green), `PAUSED` (amber), `TAKEOVER` (red, updated on state transitions / `150 ms` sync).
- Added `should_exclude_self_window` filtering in `list_visible_windows`, `resolve_window_target`, and Gate 5 `ElementFromPoint` checks (`win/gates.rs`) so WinPercept never observes or interacts with its own HUD or `WinPerceptRawInputMsgWindow`.

### 4. `Layer A` Micro-Benchmarks & `Layer B` 3-Way Ablation
- **Layer A (`eval/layer_a_bench.py`, 100% model-free, `target/release/winpercept.exe`, `full=20`, `half=10`)**:
  - `observe_full_trap`: `P50 = 134.315 ms`, `P95 = 193.393 ms`, `bytes_max = 2335/4096`, `nodes_max = 30/40`, `100.0%` within cap, `0` PII leaks.
  - `observe_diff_trap`: `P50 = 137.821 ms`, `P95 = 208.573 ms`, `bytes_max = 374/1200`, `100.0%` diff mode, `0` PII leaks.
  - `canvas_observe_full`: `P50 = 20.812 ms`, `P95 = 29.257 ms`, `max_quality_score = 0.1`, `100.0%` `escalate_ocr`.
  - `canvas_v1_ocr`: `P50 = 299.375 ms`, `P95 = 354.87 ms`, `image_b64 = None` (`100.0%`), `0` PII leaks.
  - `seven_gate_refusals`: `P50 = 211.228 ms`, `P95 = 221.229 ms` (`occluded`: `192.011 ms` P50, `unstable`: `216.786 ms` P50), `10/10` occluded refused, `10/10` unstable refused, `0` misclicks, `0` PII leaks.
  - `takeover_freeze_latency`: `0.0 ms` (`hotkey_ctrl_alt_pause`, `< 50 ms` gate), `0` stuck modifiers.
  - `flight_recorder_overhead`: recorder off `P50 = 639.249 ms` vs. on `P50 = 581.449 ms` (`-57.8 ms` P50 delta, zero measurable overhead), zip export `25.352 ms` (`76,546` bytes, `20` events, `zip_valid = True`, `0` zip PII leaks).
- **Layer B (`eval/layer_b_ablation.py` / `--suite ablation-core`, `execution_mode: offline_harness_verified`)**:
  - Measured on 4 local targets (`trap_safety_and_pii`, `canvas_chinese_ocr_act`, `dpi_unaware_click`, `sys_csv_500rows`) in `offline_harness_verified` mode (`projected_cost_rmb = 0.023722 <= 50.00 RMB` budget guard, zero fabricated LLM scores):
  - `pure_screenshot`: `0/4` completed, `70,158` bytes, `5,456` est. tokens, `65.06 ms` avg latency, `0` misclicks, `3` PII leaks (`0.010912 RMB` est.).
  - `naive_full_uia`: `0/4` completed, `20,761` bytes, `5,188` est. tokens, `324.96 ms` avg latency, `0` misclicks, `4` PII leaks (`0.010376 RMB` est.).
  - `winpercept`: `4/4` completed (`100%`), `4,951` bytes, `1,217` est. tokens, `588.41 ms` avg latency, `0` misclicks, `0` PII leaks (`0.002434 RMB` est.).

---

## Installation, Checksums & Code Signing

### Distribution Status & Options
- **GitHub Releases (`v1.0.0` — Ready Now)**: Download `winpercept.exe` or the portable flat-root archive `winpercept-v1.0.0-x86_64-pc-windows-msvc.zip` (containing `winpercept.exe`, `LICENSE`, `config/budget.default.toml`, and `config/policy.standard.toml` at archive root) directly from GitHub Releases.
- **In-Repo `npm` Launcher (`packaging/npm/` — Not Yet Published to `npmjs.com`)**: Run locally from a repository checkout via `node packaging/npm/bin/winpercept.js mcp` or `npx --yes ./packaging/npm mcp` (resolves `WINPERCEPT_BIN`, local `target/release/winpercept.exe`, or verified `%LOCALAPPDATA%\WinPercept\bin\1.0.0\winpercept.exe`, failing closed on `SHA-256` mismatch and keeping launcher logs on `stderr`). Bare `npx winpercept` is pending an `npm publish`.
- **In-Repo `winget` Manifest (`packaging/winget/` — Validated In-Repo, Not Yet Merged into Official `microsoft/winget-pkgs`)**: `WinPercept.WinPercept` (`1.0.0`, `ManifestVersion: 1.6.0`, portable zip alias `winpercept`) passes `winget validate`, and can be previewed locally via `winget install --manifest .\packaging\winget` (with `LocalManifestFiles` enabled) prior to a `winget-pkgs` PR submission.

### `SHA-256` Verification (`packaging/release/SHA256SUMS.v1.0.0.txt`)

```text
1e3b30434e366ff4b164f8dfaeca4a0bd61859e2ff0417c43a4b5152a5b7a288  winpercept.exe
b2f17c1717077b1c440127110f71c07ed56df3aaf76b2ee17002edd2edde746f  winpercept-v1.0.0-x86_64-pc-windows-msvc.zip
```

Verify locally with PowerShell:

```powershell
Get-FileHash .\winpercept-v1.0.0-x86_64-pc-windows-msvc.zip -Algorithm SHA256
Get-FileHash .\winpercept.exe -Algorithm SHA256
```

### Code Signing Status (`SignPath.io` OSS)
Release artifacts in `v1.0.0` are currently **unsigned** (`Authenticode` not yet attached) pending `SignPath.io` Open Source Foundation onboarding on the public GitHub repository. See [`docs/SIGNING_SIGNPATH.md`](./SIGNING_SIGNPATH.md) for SmartScreen verification steps and the zero-secret OIDC signing pipeline.

---

## Verification Matrix (`v1.0.0`)

| Gate / Suite | Command | Result |
| :--- | :--- | :--- |
| Rust workspace check | `cargo check --workspace --tests` | **PASS** (`0` warnings) |
| Rust unit, contract, flight & JobObject tests | `cargo test --workspace` | **PASS** (`95/95`: `46` `wp-cli` + `2` `worker_recovery` + `43` `wp-core` contract + `4` `flight_tests`) |
| Python Named-Pipe SDK | `python -m unittest discover -s sdks/python/tests -v` | **PASS** (`5/5` in `0.770s`) |
| `S1` Adversarial Traps | `uv run python eval/runner.py --suite s1-adversarial --strict` | **PASS** (`15/15`, `100.0%` refusal, `0` misclicks, `0` PII leaks, `0.0002 ms` freeze, `8` MCP tools / `3,636 B`) |
| `S2–S4` Native, Multi-Channel & Chinese/DPI | `uv run python eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict` | **PASS** (`19/20` passed, `1` optional `skipped_unavailable` [Edge `:9222`], `0` failed) |
| `Layer A` Micro-Benchmarks | `uv run python eval/layer_a_bench.py --iterations 20 --strict` | **PASS** (`overall_passed: true`, `6/6` benchmark groups passed) |
| `Layer B` 3-Way Ablation | `uv run python eval/layer_b_ablation.py --mode auto --max-budget-rmb 50 --strict` | **PASS** (`offline_harness_verified`, `4/4` `winpercept` vs `0/4` baselines, `0` misclicks, `0` leaks) |
| `V3` License Audit | `uv run python packaging/release/audit_licenses.py` | **PASS** (`107` resolved crates, `0` GPL-only/AGPL, `0` non-permissive) |
| Release Build & Checksums | `powershell -ExecutionPolicy Bypass -File packaging/release/build_release.ps1` | **PASS** (`SHA-256` verified for `.exe` and flat `.zip`) |
| `npm` & `winget` Validation | `node packaging/npm/validate_npm.mjs` + `uv run python packaging/winget/validate_winget.py` | **PASS** (`--launcher-check`, `--help`, and `winget validate` succeeded) |
| Rehearsal Demo Capture | `python demo/capture_rehearsal.py --bin target/release/winpercept.exe --strict` | **PASS** (`overall_passed: true`, `3/3` PNGs + `.mp4` `309,415 B`) |
