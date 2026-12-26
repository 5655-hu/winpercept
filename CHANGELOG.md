# Changelog

All notable changes to **WinPercept** are documented in this file.
WinPercept is licensed under the [Apache License 2.0](./LICENSE) and compiles into a single native Windows binary (`winpercept.exe`) plus a zero-dependency Python Named-Pipe SDK (`sdks/python/`).

## [Unreleased]

## [2.1.0] - 2026-12-26

### Added & Changed (Full-Stack Lossless Speedup — Zero Accuracy/Safety Compromise)
- **Per-HWND Non-Location Settle & Immediate Verified-Readback Early-Exit (`crates/wp-cli/src/win/events.rs`, `mod.rs`, `visual.rs`)**:
  - Tracked `last_event_ms_by_hwnd`, `last_non_location_event_ms_by_hwnd`, and `last_global_transition_ms` in `WatchInner` so continuous `location_change` animations never starve `wait_for_settle` quiet debounce.
  - Added immediate verified-readback early-exit (`snapshot_since`) for semantic `uia_value`, `uia_toggle`, and `uia_focus` once readback and any `expect` condition are already satisfied.
  - Kept full `40ms` / `40ms` settle floor & debounce for `100%` verified-event parity and `WP-048` Win11 Notepad reordering protection while eliminating `location_change` starvation.
- **Persistent Thread-Local `UiaSession`, Cached `RuntimeId`, Leaf Walker Pruning & Clean-Diff Fast-Path (`wp-core`, `wp-cli`)**:
  - Cached `IUIAutomation`, `walk_cache_req`, `ctrl_cond`, `state_cache_req`, and `g5_cache_req` per worker thread and released all thread-local UIA/D3D11/OCR caches strictly before `CoUninitialize()` in `ComGuard::drop()`.
  - Added `UIA_RuntimeIdPropertyId` to `build_cache_request` and read `read_cached_runtime_id` first, pruned redundant `ControlViewWalker` probes on atomic leaf control types, batched `read_live_state` via `BuildUpdatedCache`, and batched `G5` 5-point hit-testing via `ElementFromPointBuildCache` + `GetParentElementBuildCache`.
  - Added fail-closed `CleanWindowCheck` / `WorkerResponse::WindowTreeUnchanged` on `WalkWindow` so stationary watched windows return `observe(mode: "diff")` directly from `WatchCache` when `dirty == false`, age `<= 1500 ms`, and title/rect/DPI/foreground match.
- **Optional `batch` `skip_delta` Flag (`wp-core`, `wp-cli`, `sdks/python/`)**:
  - Added backward-compatible `skip_delta: bool` on `BatchRequest` (`--skip-delta` CLI, `skip_delta` MCP tool arg, `WinPerceptClient.batch(..., skip_delta=...)`), preserving identical SHA-256 journal hashes when `skip_delta == false`.
- **Cached `D3D11Device` / Staging Texture & `WinRT OcrEngine` (`crates/wp-cli/src/win/capture.rs`)**:
  - Reused worker-thread `ID3D11Device`, `IDirect3DDevice`, matching-size staging texture (with automatic recreate-and-retry on device loss), and `OcrEngine` across captures/OCR calls.
- **Verified JSON Playbook Replay (`sdks/python/winpercept/playbook.py`, `tests/test_playbook.py`)**:
  - Added zero-dep `ControlSelector`, `PlaybookStep`, `Playbook`, `PlaybookRunner`, `PlaybookReport`, and CLI (`python -m winpercept.playbook validate|run`) with auto-batching, bounded `reobserve` recovery, and fail-closed `CONSENT_REQUIRED` / `USER_TAKEOVER_ACTIVE` guards.
- **Minor Release Bump (`2.1.0`)**:
  - Bumped workspace (`wp-core`, `wp-cli`) and Python SDK (`sdks/python/`) from `2.0.1` to `2.1.0`.
- **4-Way Speed, Token & Accuracy Benchmarks (`eval/bench_v210_comparison.py`, `docs/RELEASE_v2.1.0.md`, `docs/assets/v210-comparison.svg`)**:
  - Same-host Windows 11 comparison across `Pure Screenshot`, `Naive Full-UIA`, `WinPercept v2.0.1`, and `WinPercept v2.1.0` (zero fabricated LLM scores): `act(set_value, txtNotes)` `374.80 -> 16.31 ms` (`22.98x`, `100%` verified), `canvas observe(diff)` `21.49 -> 0.65 ms` (`33.06x`), `act(click)` `371.88 -> 92.20 ms` (`4.03x`), `batch(5, skip_delta=True)` `522.68 ms` (`943` est. tokens vs `1,013` `v2.0.1 batch` / `2,510` screenshots / `3,325` naive UIA), `PlaybookRunner` 5-step `528.35 ms` (`95` est. tokens, `0` mid-task LLM turns, `0` misclicks, `0` PII leaks), and `Layer B` `4/4` completed at `364.85 ms` avg (`-33.1%` vs `v2.0.1` `545.74 ms`, `1,216` est. tokens vs `5,456` / `5,186`, `0` PII leaks). See [`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md) for full tables and non-improved rows.

## [2.0.1] - 2026-12-23

### Added & Changed
- **Packaging Updated to `v2.0.0` (`packaging/npm/`, `packaging/winget/`, `packaging/release/SHA256SUMS.v2.0.0.txt`, `1104949`)**:
  - Updated `packaging/npm/` (`package.json`, `bin/winpercept.js`, `validate_npm.mjs`, `README.md`), `packaging/winget/` (`WinPercept.WinPercept*.yaml`, `validate_winget.py`), and `SHA256SUMS.v2.0.0.txt` to published GitHub Release `v2.0.0` (`44fc487ed6327b89ec71734b3e7e818590784fe39204f05bf8acf3aa221c7f15`). Both `validate_npm.mjs` and `validate_winget.py` PASS.
- **Non-Blocking `native_popup` Consent Prompting (`crates/wp-cli/src/daemon/mod.rs`, `ipc.rs`, `1104949`)**:
  - Decoupled `consent_ui::prompt_native_consent` from `eng.lock()` using deferred consent state plus a dedicated `consent_ui_lock` so read-only RPCs stay responsive while the dialog waits (`desktop-list` `46.66ms`, `session-control status` `38.12ms` in live probe `8/8` PASS; `Batch` stays inline to avoid re-running succeeded steps).
- **Standalone Pointer & Wheel Verbs (`wp-core`, `wp-cli`, `sdks/python/`, `1104949`)**:
  - Added `ActionKind::RightClick`, `ActionKind::MiddleClick`, and `ActionKind::Scroll { dx, dy }` (bounded `-2400..=2400` Win32 wheel units, `120` = 1 notch, requiring non-zero delta and `allow_pointer_fallback` / `force_pointer`) across `protocol.rs`, `policy.rs`, `win/mod.rs`, `win/visual.rs`, `hud.rs`, `mcp/mod.rs` (schema `4,330 B < 5,200 B` verified), `main.rs` (`--dx`/`--dy`), and `sdks/python/winpercept/{types,client}.py` (`161/161` Rust tests, `12/12` SDK tests, live probe `4/4` PASS receiving `right_click`, `middle_click`, `scroll:-120`).
- **Fixed `S1` Burst Diff CI Race (`eval/runner.py`, `config/budget.default.toml`, `577b0bd`)**:
  - Changed `wait_for_and_diff_burst_auto_reset` to wait for `"Burst 34"` (the last of 35 burst buttons instead of `"Burst 0"`), retry once if `timed_out=True`, and bumped `wait_for` timeout to `4000ms`. Raised `observe.timeout_ms` in `config/budget.default.toml` from `500` to `650` (matching `G1_TIMEOUT_MS`). Verified `S1 15/15` locally (`raw_nodes=59`, `timed_out=False`, `ratio=0.7119`) and `Windows CI` `51273425295` green on both jobs.
- **Patch Release Bump (`2.0.1`)**:
  - Bumped workspace (`wp-core`, `wp-cli`) and Python SDK (`sdks/python/`) from `2.0.0` to `2.0.1`.

## [2.0.0] - 2026-12-23

### Security & Fixes (since `2.0.0-beta.1`)
- **CDP & MV3 DOM Fingerprint Hardening (`WP-049`, `crates/wp-cli/src/channels/cdp.rs`, `extensions/winpercept-bridge/content_helpers.js`, `d88bf7f`)**:
  - Upgraded `__wpTargetMeta` / `wpTargetMeta` to `v: 2` with dual-32-bit FNV-1a (`__wpHashStr` / `wpHashStr`), hashing sorted `el.attributes` (skipping password `value`), `attrCount`, `disabled`/`readOnly`/`hidden`, inline `on*` JS handler properties via `Function.prototype.toString`, up to 6 ancestor summaries (structural/form/link/`on*` attributes), and subtree HTML (`subHash`, skipping raw `innerHTML` if `hasPwdChild`).
  - Verified live via `WP-049` & cross-site `OOPIF` probe (`12/12` PASS: cross-site `127.0.0.1` vs `localhost` `OOPIF` fails closed on `trusted_input` and succeeds on explicit `synthetic_dom` with `is_trusted: false`) and MV3 recheck (`6/6` + `10/10` PASS).
- **Windows Sandbox Bridge Hardening (`crates/wp-cli/src/daemon/bridge.rs`, `ipc.rs`, `d88bf7f`)**:
  - Enforced `is_valid_bridge_id` (`[A-Za-z0-9_-]{1,64}`), `MAX_BRIDGE_FRAME_BYTES` (`4 MiB`), `symlink_metadata().is_file()` checks, and bounded `BridgeReplayFilter` (`MAX_REPLAY_IDS = 1024`) via `poll_bridge_once_with_replay` (`9/9` live bridge probe PASS).
- **Hidden PowerPoint `office status` Fallback (`crates/wp-cli/src/channels/office.rs`, `d88bf7f`)**:
  - Fell back to `coll.Item(1)` when `ActivePresentation`/`ActiveDocument` fails and `Count >= 1` (`8/8` Office exception live probe PASS, including `ReadOnly` refusal and basename/closed-doc rejection).

### Added (since `2.0.0-beta.1`)
- **Model-Agnostic Autonomous Planner & Real-World Benchmark (`sdks/python/winpercept/planner.py`, `eval/real_world_bench.py`, `d88bf7f`)**:
  - Added zero-dependency `AutonomousRunner`, `RecoveryPolicy`, `ConsentChallenge`, `StepContext`, `StepOutcome`, `StepTelemetry`, `LoopRunReport`, and `extract_expected_consent_token` outside `wp-core` (preserving vendor/model neutrality).
  - Added 5 unit tests in `sdks/python/tests/test_planner.py` (`12/12` Python SDK tests PASS) and 5-task live benchmark `eval/real_world_bench.py` (`REAL_WORLD_P2_PASS` `5/5`, `deterministic_autonomous_loop_no_llm_api`, `9,607 B` / `~2,402` est. tokens, `5` recoveries, `0` PII leaks, `0` misclicks).

### Changed
- **General Availability Release Bump (`2.0.0`)**:
  - Bumped workspace (`wp-core`, `wp-cli`) from `2.0.0-beta.1` to `2.0.0` and Python SDK from `2.0.0b1` to `2.0.0` (`Development Status :: 5 - Production/Stable`).
  - Refreshed `SECURITY.md` with `:frame=<id|top>`, `WP-049` v2 DOM fingerprint scope, `ch-sys` write / `Office COM` / `browser_ext` consent rows, sandbox bridge hardening, and `native_popup` concurrency notes.
- **Known Boundaries**:
  - Release binaries remain unsigned pending `SignPath.io` activation (`WP-009`, deferred).
  - `WindowsSandbox.exe` and `WPS` (`KWPS.Application` / `KWPP.Application`) were not installed on the verification host and remain unverified live on that host.
  - While `ConsentBroker`'s `native_popup` dialog is open, `eng.lock()` blocks concurrent RPCs (`Ctrl+Alt+Pause` remains responsive on its own thread).
  - Standalone `right_click`, `middle_click`, and `scroll` (wheel) are not separate `ActionKind` verbs yet.

## [2.0.0-beta.1] - 2026-12-22

### Fixed & Changed
- **G1 Shadow-DOM Verification Limits & O(1) `RuntimeId` Fast-Path (`crates/wp-cli/src/win/gates.rs`, `d507d9a`)**:
  - Raised G1 ceilings from `14/1500/450ms` to `G1_MAX_DEPTH = 16`, `G1_MAX_CANDIDATES = 2500`, `G1_TIMEOUT_MS = 650` (covering `BudgetConfig::default()`), added an O(1) `ElementFromPointBuildCache` exact `RuntimeId` fast-path verified via `GetAncestor(WindowFromPoint(pt), GA_ROOT) == hwnd_raw`, and added `g1_limits_cover_default_observe_budget` (`156/156` Rust tests PASS).
  - Live-verified against `edge://extensions` with 3 duplicate shadow-DOM `"详细信息"` buttons (`e64`, `e74`, `e84`): `act --ref e84 --action click` succeeded (`status: "verified"`, `channel: "uia_invoke"`, `0` `REF_NOT_FOUND`).
- **Dynamic Release Packaging Version (`packaging/release/build_release.ps1`, `d507d9a`)**:
  - Parsed default `$Version` dynamically from `Cargo.toml` `[workspace.package]` instead of hardcoding `"1.1.1"` (optional `-Version` override preserved).
- **Beta Version Bump & Refreshed Reports (`Cargo.toml`, `sdks/python/`, `eval/reports/layer_b_latest.md`, `packaging/release/LICENSE_AUDIT_v1.0.0.md`)**:
  - Bumped workspace (`wp-core`, `wp-cli`) to `2.0.0-beta.1` and Python SDK to `2.0.0b1`.
  - Updated `layer_b_latest.md` (`0.023720 RMB <= 50.00 RMB`, `winpercept` `4/4`, `4,954 B`, `1,218` est. tokens, `0` misclicks, `0` PII leaks) and `LICENSE_AUDIT_v1.0.0.md` (`107/107` permissive, `0` GPL/AGPL).

## [2.0.0-alpha.1] - 2026-12-22

### Added
- **Phase 0–Stage 2 (Consent Broker, Sandbox Bridge & Relative Visual Click, `wp-core`, `wp-cli`)**:
  - Added `ConsentBroker` (`crates/wp-core/src/consent.rs`) with `active_rule_count_at()`, `consent_mode` / `active_session_rules` on `SessionStatus`, native Win32 confirmation dialog (`daemon/consent_ui.rs`), and `--native-consent` / `--profile` daemon flags.
  - Added Sandbox bridge (`daemon/bridge.rs`, `--bridge-dir`) and Windows Sandbox launcher templates (`packaging/sandbox/template.wsb`, `launch_sandbox.ps1`).
  - Added capture-bound normalized relative clicking (`RelativePoint` `x_norm`/`y_norm`/`patch_px`) backed by `16x16` tile `dHash` grid (`compute_roi_tile_dhashes_bgra`, `resolve_relative_point_with_tile`) and password-rect guarding (`mint_capture_with_meta`, `dhash_rect`, unscaled OCR redaction rects), wired across MCP (`rel_x`/`rel_y`/`patch_px`), CLI (`--rel-x`/`--rel-y`/`--patch-px`), and Python SDK (`RelativePoint`).
- **Stage 3 (CDP Iframe/`trusted_input` & MV3 `browser_ext`, `wp-core`, `wp-cli`, `extensions/`)**:
  - Added `CdpOp::ListFrames` (`Page.getFrameTree`), isolated-world `frame_id` targeting (`Page.createIsolatedWorld`, OOPIF fail-closed), `:frame=<id|top>` consent binding, `verify_guard_frame_id`, and `CdpInputMode::TrustedInput` default (`Input.dispatchMouseEvent` with iframe `frameElement` offset + `Input.insertText` / `Backspace`, `is_trusted: true`, while keeping `synthetic_dom` explicit with `is_trusted: false`).
  - Added Edge/Chrome MV3 WebExtension bridge (`extensions/winpercept-bridge/`), Native Messaging host (`native_host.rs`, `chrome-extension://` auto-launch, `browser-ext <install|uninstall> --json` pure JSON via `.output()`), and `BrowserExtOp` (`disabled` by default under `[channels.browser_ext]`, origin/URL/DOM consent binding).
- **Stage 4 (`MSAA` Fallback & Optional `ONNX` Sidecar, `wp-core`, `wp-cli`)**:
  - Added `win/msaa.rs` (`IAccessible` `OBJID_CLIENT` fallback when `enable_msaa_fallback = true` and UIA3 fails or returns `<= 3` nodes, `STATE_SYSTEM_PROTECTED` redaction, `a11y_backend: "msaa"`).
  - Added `win/onnx.rs` (zero-weight local `\\.\pipe\<name>` post-redaction `ONNX` detector sidecar merged into `V2Som` NMS with secret scrubbing and graceful degradation).
- **Stage 5 (Extended `ch-sys` Writes & `Office COM` STA, `wp-core`, `wp-cli`)**:
  - Added `SysOp::ListDir`, `WriteFileText`, `CopyFile`, and `MoveFile` with `GetFinalPathNameByHandleW` handle verification, `FILE_FLAG_OPEN_REPARSE_POINT` symlink/reparse rejection, pre-truncate destination checks, `1 MiB`/`16 MiB` caps, and `--allow-write-root <DIR>`.
  - Added `channels/office.rs` (`OfficeStaClient` supporting `Word`, `PowerPoint`, `WPS Writer`, `WPS Presentation` with `RPC_E_CALL_REJECTED` -> `EXCEL_EDIT_MODE`, `ReadOnly` refusal, and strict `office_guard` full-path matching).
- **Python SDK `2.0.0a1` & Live Verification Fixes (`sdks/python/`, `wp-core`, `eval/`, `packaging/npm/`)**:
  - Fixed `OfficeAppKind::PowerPoint` wire serialization mismatch (`#[serde(rename = "powerpoint", alias = "power_point")]`) caught during live PowerPoint verification.
  - Upgraded `sdks/python/` to `2.0.0a1` (`RelativePoint`, `a11y_backend`, v2.0 `SessionStatus` fields, `normalize_target({"foreground": True})`, `channel_office`, `channel_browser_ext`, `cdp list_frames`, extended `ch-sys`, optional daemon spawn flags; `7/7` tests PASS).
  - Updated `packaging/npm/validate_npm.mjs` to accept `v2.x.y(-prerelease)` `--help` banners and updated `eval/runner.py` `s3-multichannel` mock CDP tests for `:frame=top:` and explicit `--input-mode synthetic_dom`.
  - Updated CLI `print_help()` with `--rel-x`/`--rel-y`/`--patch-px`, `--allow-write-root`, `--profile`, `--native-consent`, and `--bridge-dir`.

### Changed & Fixed
- **WP-045 Basename/Relative-Path Bypass Closure & CDP Fail-Closed Same-Document Binding (`wp-core`, `wp-cli`, `eval/`)**:
  - Required explicit absolute Windows drive/UNC `workbook` paths on `ExcelOp::WriteCell` / `ExcelOp::WriteRange` under `PolicyProfile::Standard` (rejecting bare basenames like `same.xlsx`, relative paths, drive-relative paths, device prefixes, and ADS streams), canonicalized `workbook` before hashing `:wb=<sha256>`, disabled basename fallback for Excel writes in `excel.rs`, and added worker-side `excel_guard` canonical path TOCTOU verification.
  - Hardened `cdp.rs` and `policy.rs` to **fail closed** when `Page.getFrameTree` errors or omits a valid `loaderId` (removing all `"none"` sentinel bypasses across `cdp_probe_page_context`, `cdp_evaluate_inner_guarded`, `verify_cdp_frame_guard`, and `evaluate_cdp_mutation_with_context`).
  - Bound mutating CDP consent tokens to `:origin=<sha256>:nav=<loaderId>:url=<sha256(norm_url)>:dom=<sha256(target_fp)>` and added atomic same-WebSocket JS pre-checks so same-document `history.pushState`, `#hash` route transitions, and target element DOM rewrites invalidate prior tokens before `.click()` / value mutation.
- **Win11 Notepad Pure-Reordering Self-Healing (`WP-048`, `wp-cli`) & CI Node 24 Upgrade (`ci.yml`)**:
  - Isolated `WP-048` via live timing matrix (`Win32 EDIT` `batch60`: `20/20` PASS; Win11 Notepad `11.2607.14.0` under `hkl=0x8040804`: reordered even at `perchar_5ms` `7/8`, while `ValuePattern::SetValue` passed `20/20` and persisted UTF-8/Chinese/CRLF to disk).
  - Added `is_pure_reordering()` and fail-closed `try_recover_type_text_via_set_value()` (`win/mod.rs`): when `type_text` (`clear_first=true`) produces a pure character reordering (exact same normalized Unicode multiset, no takeover, writable `ValuePattern`), WinPercept repairs the text via `ValuePattern::SetValue` and re-verifies readback (`channel=send_input_type_text+uia_value_recovery`, `type_text_reordered_recovered` + `value_readback_match`). Missing/extra/substituted characters or unsupported/read-only controls remain `accepted_unverified` (`value_readback_mismatch`).
  - Upgraded `.github/workflows/ci.yml` actions (`checkout`, `setup-python`, `setup-node`, `upload-artifact`) from `@v4`/`@v5` to `@v6` (`node24`-native) to eliminate Node.js 20 deprecation warnings.
- **Excel Mandatory Workbook Binding & Read-Only Write Guard (`WP-045`, `wp-core`, `wp-cli`)**:
  - Required explicit non-empty `workbook` on `ExcelOp::WriteCell` / `ExcelOp::WriteRange` under `PolicyProfile::Standard` (`INVALID_REQUEST` when omitted/blank, closing both single-process workbook-switch and dual-instance ROT-failover consent TOCTOU while keeping `VmSandbox` permissive).
  - Refused `write_cell` / `write_range` on read-only Excel workbooks (`ReadOnly=true`). Verified live (`29/29`: single-instance dual-workbook `14/14`, dual-instance ROT failover `9/9`, read-only refusal `6/6`).
- **CDP Origin + Navigation (`loaderId`) Consent Binding & Alias Rejection (`WP-047`, `OBS-018`, `wp-core`, `wp-cli`, `eval/`)**:
  - Rejected mutable aliases (`first`/`active`) on mutating CDP ops under `PolicyProfile::Standard`.
  - Probed live `(origin, loaderId)` via `Page.getFrameTree` (zero JS side effects), bound mutating CDP consent tokens to `:origin=<sha256>:nav=<loaderId>`, and added `CdpPageGuard` so workers re-verify `origin` and `loaderId` on the **same WebSocket** immediately before `Runtime.evaluate`.
  - Explicitly marked CDP DOM mutations with `is_trusted: false` in `ChannelResponse.data` and summary (`OBS-018`). Verified live on headless Edge 159 (`18/18`, including cross-origin navigation and same-origin `Page.reload` rejection).
- **Takeover Raw Mouse Displacement Telemetry (`wp-core`, `wp-cli`)**:
  - Added bounded, privacy-safe `TakeoverMouseTelemetry` (`takeover_mouse_telemetry` on `SessionStatus`, `#[serde(default)]`) with summary counters (`total_samples`, `total_manhattan`, `max_step_manhattan`, `rel_samples`, `abs_samples`, `sign_flips_x`, `sign_flips_y`, `distinct_devices`, `net_dx`, `net_dy`), locked `first_trigger_sample`, and a 64-entry ring buffer (`recent_samples`) tagged with opaque `hDevice` handles (`device_id`) so repeated `physical_mouse` freezes can be distinguished from optical jitter, high-polling sensor noise, or absolute-coordinate mapping without weakening takeover safety.
  - Added compact `mouse_telemetry ...` summary output to `winpercept session-control status` text mode when samples exist (full ring buffer in `--json` and MCP `session_control { action: "status" }`).
  - Added unit test coverage for oscillating jitter signature, trigger lock, ring-buffer capping, `resume()` reset, and absolute-coordinate delta tracking (`t_ms` is monotonic ms since `wp-raw-input` thread startup).
- **Default-On On-Screen HUD Indicator & Screen-Edge Highlight Border (`wp-cli`)**:
  - Upgraded `WinPerceptHudOverlay` (`daemon/hud.rs`) from an opt-in badge to default-on for interactive desktop sessions (auto-disabled when `CI=1` / `GITHUB_ACTIONS=true` or via `--no-hud` / `WINPERCEPT_HUD=0`), so MCP and CLI auto-spawned daemons display visible control feedback without manual flags.
  - Added a 4-edge click-through work-area highlight border (`WinPerceptHudOverlay` class, automatically excluded by `should_exclude_self_window` / `is_hud_overlay_hwnd` / `is_hud_overlay_element`) and an upgraded two-line status pill (`RUNNING` / `ACTIVE` / `PAUSED` / `TAKEOVER`, `Ctrl+Alt+Pause stop` hint).
  - Tracked in-flight daemon requests via RAII `HudOpGuard` with static PII-safe operation tags (`observe`, `act:type_text`, `channel:excel:read`, etc. — never typed text, titles, selectors, paths, or tokens) and a `1600ms` post-op visual pulse; defaulted `WDA_EXCLUDEFROMCAPTURE` to `true` (opt out via `WINPERCEPT_HUD_EXCLUDE_CAPTURE=0`) so `inspect_visual` / OCR stay clean.
- **CDP HTTP/1.1 Keep-Alive Response Reader (`WP-046`, `wp-cli`)**:
  - Replaced `stream.read_to_end()` in `channels/cdp.rs` with `read_http_response()` (parsing `Content-Length`, `Transfer-Encoding: chunked`, and `204`/`304` headers, returning immediately without waiting for EOF, and reporting `headers_complete`, `content_length`, `chunked`, `body_bytes`, and `total_bytes` on read errors/timeouts).
  - Added local `TcpListener` keep-alive integration tests covering `Content-Length`, `chunked`, and truncated-body diagnostics.
- **`type_text` Exact Normalized Readback Guard (`OBS-019`, `WP-048`, `wp-cli`)**:
  - Added `evaluate_type_text_readback()` (`win/mod.rs`) normalizing CRLF/CR and flagging `value_readback_mismatch` (downgrading `verified` to `false` / `LowVisualOnly`, without echoing text) instead of returning `verified`/`High` when post-action readback differs from expected input; emits `value_readback_unavailable` when `ValuePattern` is absent.
  - Added a takeover-aware `15ms` settle after `Ctrl+A` in `send_unicode_text(..., clear_first: true, ...)` (`win/input.rs`).
- **Stale Freeze Latency Fix & Native Lifecycle/Input/Drag Primitives (`WP-032`–`WP-035`, `wp-core`, `wp-cli`)**:
  - Added non-mutating `TakeoverController::last_freeze_latency_ms()` and stopped pre-flight rejections (`act`, `batch`, `wait_for`, `channel_op`, `visual_act`, `window_action`) from calling `measure_freeze_latency()`, fixing stale `trigger_instant` values (e.g., `48035ms` after idle takeover) while keeping true mid-flight abort measurement intact.
  - Added `wp_core::hotkey` strict chord parser, normalizer, and fail-closed safety classifier: blocks WinPercept's reserved kill-switch (`ctrl+alt+pause`/`cancel`) across all profiles, blocks OS lock/security chords (`ctrl+alt+delete`, `ctrl+shift+esc`, `win+l`, `win+r`, `win+x`) under `Standard`/`Readonly`, and requires normalized `:hotkey:<canonical>` consent tokens under `Standard` for destructive/closing chords (`delete`, `shift+delete`, `alt+f4`, `ctrl+w`, `ctrl+f4`, `ctrl+q`, `ctrl+shift+w`, `ctrl+shift+q`) even on non-destructive `listitem` controls.
  - Added `ActionKind::TypeText { text, clear_first }` (`KEYEVENTF_UNICODE` with newline/tab mapping, foreground check, no text echoing in logs/details), `ActionKind::Hotkey { hotkey }` (`--hotkey`, keeping `--key` strictly for `idempotency_key`; sets `KEYEVENTF_EXTENDEDKEY` for `Delete`/navigation keys; RAII modifier release), and `ActionKind::Drag { points, button, step_ms, hold_ms, focus_first }` (`2..=256` points, start-point occlusion check, G6 stability, per-step takeover abort, and RAII `MouseButtonGuard` guaranteed button release).
  - Added `DaemonRequest::WindowAction` / `WorkerRequest::WindowAction` (`window_close` via `WindowPattern::Close()` falling back to `PostMessageW(WM_CLOSE)`, never `TerminateProcess`; `close_tab` via foreground-verified `Ctrl+W`), returning `scope=window|tab` and modal/save-dialog witness (`dialog_opened`/`window_closed`), gated by `PolicyEngine::evaluate_window_action` (`window:0x<hwnd>:<action>` consent token under `Standard`).
  - Extended MCP `act` (preserving strictly 8 tools `< 5200B`) and CLI `act` flags (`--hotkey`, `--clear-first`, `--points`, `--from`/`--to`, `--button`, `--step-ms`, `--hold-ms`, `--focus-first`, `--wait-closed-ms`) with strict `validate_flags`.
  - Verified `cargo fmt --all -- --check` **PASS**, `cargo test --workspace --no-fail-fast --quiet` **129/129** (`65` `wp-cli` + `5` `worker_recovery` + `1` `wp-core` unit + `54` `contract_tests` + `4` `flight_tests`), and Python SDK **6/6**.
- **Takeover Episode Breakdown, Window-Close Witness, Rename Detail & Explorer Selection Policy (`WP-031`, `WP-036`–`WP-038`, `wp-core`, `wp-cli`)**:
  - Added backward-compatible `SessionStatus.takeover_episode_count` and `takeover_events_in_episode` (`#[serde(default)]`) so repeated key/mouse triggers within one freeze count as 1 episode while `resume()` resets in-episode count (`WP-031`).
  - Exempted pure selection/display item roles (`listitem`, `treeitem`, `dataitem`, `tabitem`, `text`) from destructive consent on `Click`/`Focus` only, keeping `DoubleClick`/`Toggle`/`SetValue` and all button/menu/link/custom/unknown roles gated (`WP-037`).
  - Detected `!IsWindow(hwnd)` as `"window_closed"` (direct readback signal) and `!post_state.accessible` on `uia_invoke` as `"element_closed_or_navigated"` (`WP-036`), and rewrote misleading `ValuePattern::SetValue immediate_readback_match=false` detail when the element closed/navigated before readback (`WP-038`).
- **Strict RPC Flag Validation, S1 Runtime Takeover Reporting & Excel Workbook Hardening (`WP-042`–`WP-045`, `OBS-017`, `wp-core`, `wp-cli`, `eval/`)**:
  - Enforced `validate_flags` across all RPC subcommands and every `channel <sys|excel|cdp> <op>` branch before calling/spawning the daemon; unknown flags exit `2` (`code: "INVALID_ARGUMENT"` under `--json`) without spawning (`WP-043`).
  - Added `EnvironmentBlockedError` in `eval/runner.py` so `USER_TAKEOVER_ACTIVE` during `S1` `setup()` or `run_all()` emits structured JSON (`environment_blocked: true`, `reason`, `phase`, `partial_results`) and exits `3` instead of a bare traceback (`WP-042`).
  - Added optional `workbook` binding (`#[serde(default)]`) to `ExcelOp::ReadRange`/`WriteCell`/`WriteRange`, normalized `:wb=<sha256>` consent scope when specified (legacy scope unchanged when omitted), fail-closed `ActiveWorkbook.FullName`/name verification, and `full_path`/`read_only`/`excel_pid` in `GetWorkbookStatus` (`WP-045`).
  - Added typed `cells` array (scalar JSON `number`/`boolean`/`string`/`empty`/`error` + optional `formula`) alongside legacy `values` in Excel `read` responses (`WP-044`), and exposed `channel excel write-range --range --values-json [--workbook]` in CLI (`OBS-017`).
- **Journal Spawn Serialization, Active-Journal Quarantine Guard & CLI Validation (`WP-025`–`WP-030`, `OBS-006`, `wp-core`, `wp-cli`)**:
  - Added per-pipe Windows named-mutex serialization (`Local\winpercept-spawn-<hash>`) and `CREATE_NEW_PROCESS_GROUP` in `call_or_spawn_daemon`, re-probing the pipe inside the lock so racing clients do not spawn duplicate daemons against `journal.db`.
  - Exposed canonical `SessionStatus.journal_path` (`#[serde(default)]`) and added `canonicalize_path_for_compare` / `same_path` (resolving `..`, relative paths, symlinks/junctions, 8.3 names, and `\\?\` prefixes) so `doctor --quarantine-journal --yes` blocks active custom-path daemons with `JOURNAL_IN_USE` and a shutdown command.
  - Updated `quarantine_journal` to classify Windows sharing/lock violations (`os_error` `32`/`33`) as `JOURNAL_IN_USE`, remove empty `journal-backup-*` directories when nothing moved, and emit `noop: true` when no journal files exist; changed absent `JournalFileMeta.size_bytes` to `Option<u64>` (`null`).
  - Decoupled `doctor`'s `daemon_pipe` check from storage failures (idle/unreachable pipe stays `warn`, failed checks reported in `start_blocked_by_failed_checks`).
  - Added `--version` / `-V`, `--flag=VALUE` support (including leading `--pipe=<NAME>`), and strict `validate_flags` checks for `doctor` and `daemon` (rejecting missing values consuming `--flags` and unknown flags with exit code `2`).
- **G6 Multi-Sample Geometry Stability & Moving Fixture Hardening (`wp-cli`, `eval/`)**:
  - Updated `check_gate_g6` to sample immediately (catching drift during G5) and every `20ms` over a `60ms` window (`3×20ms`), preventing Windows timer jitter (`>40ms` tick) or fast oscillations returning to start from bypassing G6; added 4 deterministic unit tests.
  - Re-checked `watch_cache.needs_stability_check(hwnd_raw)` inside `run_pointer_gates` so `LOCATIONCHANGE` events arriving during G1–G5 still trigger G6.
  - Updated `TrapFixture.cs` `btnMoving` from a 4-step `30ms` loop to an 8-step `15ms` non-wrapping path within the same `[0, 36]` px range.
- **Staged SQLite Journal Diagnostics, Layered `doctor` & Safe Quarantine (`WP-016`/`WP-017`/`WP-019`, `wp-core`, `wp-cli`)**:
  - Split `IdempotencyJournal::open`/`init` into separate stages (`create_dir`, `open`, `pragma_busy_timeout`, `pragma_journal_mode_wal`, `pragma_synchronous`, `create_schema`), attaching absolute path, SQLite primary/extended codes, OS error, sidecar metadata (`db`/`wal`/`shm`), and actionable hints; daemon fatal output now prints `details` too.
  - Added read-only `diagnose_journal` (directory writability, sidecar state, 16-byte SQLite header check, non-mutating read-only `PRAGMA quick_check(1)` with orphaned-WAL temp-copy fallback to avoid creating `-shm`, and temp WAL probe) plus `quarantine_journal` (atomic rename into timestamped `journal-backup-<ms>` directory, never permanently deletes).
  - Upgraded `winpercept doctor` to run layered storage, disk-space (`GetDiskFreeSpaceExW`), and non-spawning pipe probes (`--json` outputs structured `checks` array without extra text), plus `winpercept doctor --quarantine-journal [--journal <PATH>] --yes` (fail-closed without `--yes`, refuses while default daemon is live).
  - Updated `call_or_spawn_daemon` to capture spawned daemon stderr into a temp file and surface early fatal exits immediately instead of returning `WorkerTimeout` after 2.5s.
  - Allowed `--pipe <NAME>` before the subcommand as well as after (`WP-019`).
- **Foreground Window Marker (`WP-004`, `wp-core`, `wp-cli`, `sdks/python/`)**: Added backward-compatible `WindowSummary.is_foreground` (`#[serde(default)]`, computed via `GetForegroundWindow` + `GetAncestor(GA_ROOT)`), rendered as `fg=1` in MCP `desktop_list`, `*` in CLI `desktop-list`, and `is_foreground: bool = False` in the Python SDK.
- **Direct Foreground Targeting (`WP-002`, `wp-core`, `wp-cli`)**: Added `WindowTarget::Foreground` (`foreground: true` in MCP `observe` / `inspect_visual` / `wait_for`, `--foreground` in CLI) while keeping empty `observe({})` fail-closed with `INVALID_REQUEST`.
- **Electron/Custom Input Query Hint (`WP-003`, `wp-core`, `wp-cli`)**: Trimmed whitespace in `filter_nodes` role matching and added `summarize_snapshot_roles` so `query` returns a compact role summary hint when an exact `role` query yields `0` matches (without altering container quality scoring).
- **Docs Alignment (`WP-008`)**: Updated `README.md`, `README.zh-CN.md`, and `sdks/python/README.md` with current verified test counts (`108/108` Rust, `6/6` Python SDK).

## [1.1.1] - 2026-12-19

### Security & Hardening
- **Full `SHA-256` Payload Binding on Mutating Channel `consent_token`s (`wp-core`, `eval/`)**:
  - Replaced the 12-hex truncated prefix with full 64-hex `SHA-256` hashes and bound write payloads for `SysOp::SetClipboardText`, `ExcelOp::WriteCell`, `ExcelOp::WriteRange` (canonical JSON of `values`), and `CdpOp::SetValueSelector`.
- **Handle-Level `ch-sys` TOCTOU Guard (`wp-core`, `wp-cli`)**:
  - Passed optional `SysReadGuard` alongside `WorkerRequest::Channel` for `SysOp::FileStat` and `SysOp::ReadFileTail`, and re-verified the already-opened kernel `File` handle via `GetFinalPathNameByHandleW` against `allowed_read_roots` and the sensitive-path denylist before reading metadata or bytes.
- **Documentation Calibration (`SECURITY.md`, `README.md`, `README.zh-CN.md`)**:
  - Clarified that `consent_token` enforces operation scoping and a two-step call barrier—not standalone cryptographic proof of human approval—and noted that `v1.1.x` binaries remain unsigned pending `SignPath.io`.

### CI & Reliability
- **Blocking GUI Eval CI (`.github/workflows/ci.yml`)**:
  - Fixed the `TrapFixture` child-control startup race in `eval/runner.py` (`S1Harness.setup()`), then removed `continue-on-error` from `windows-eval-gui` so `S1` and `Layer A` block push, pull request, and `workflow_dispatch` CI.

## [1.1.0] - 2026-12-18

### Security & Hardening
- **Fail-Closed `ch-sys` Read Boundary (`wp-core`, `wp-cli`)**:
  - Added `ChannelPolicyConfig` and `SysChannelPolicy` (`[channels]` / `[channels.sys]` in `config/policy.standard.toml`) with fail-closed defaults: `allowed_read_roots = []` and `allow_clipboard_read = false`.
  - `SysOp::FileStat` and `SysOp::ReadFileTail` enforce pre-resolution Windows path guards (rejecting verbatim/device prefixes `\\?\` / `\\.\`, drive-relative paths, raw `..` segments, and NTFS Alternate Data Streams), canonicalize roots and targets (following symlinks/junctions or canonicalizing the nearest existing ancestor for missing `FileStat` paths), enforce `Path::starts_with` containment, and enforce a built-in + configured sensitive-path denylist (`/.ssh/`, `/.aws/`, `/.gnupg/`, `/.kube/`, `/.azure/`, Chrome/Edge/Firefox profiles, `/windows/system32/config/`, `ntuser.dat`, `.env`).
  - `SysOp::GetClipboardText` is denied under `Standard` and `Readonly` profiles unless explicitly enabled via `[channels.sys].allow_clipboard_read = true` or `winpercept daemon --allow-clipboard-read`.
  - Added repeatable `--allow-read-root <DIR>` and `--allow-clipboard-read` flags to `winpercept daemon`.
- **Per-Operation `consent_token` for All Mutating Channel Ops (`wp-core`, `wp-cli`, `sdks/python/`)**:
  - Wrapped `DaemonRequest::ChannelOp` in wire-compatible `ChannelOpRequest` (`#[serde(flatten)]` + optional `consent_token`).
  - Routed all `handle_channel_op` calls through `PolicyEngine::evaluate_channel_op`, logging `PolicyDenied` and `ConsentRequired` outcomes into `flight_recorder` (`F6AgentReasoning`).
  - Required exact per-operation `consent_token` matching `PolicyEngine::expected_channel_consent_scope` under `Standard` (`require_consent_on_mutating = true`) for all 5 mutating channel operations (`SysOp::SetClipboardText`, `ExcelOp::WriteCell`, `ExcelOp::WriteRange`, `CdpOp::ClickSelector`, `CdpOp::SetValueSelector`), returning `CONSENT_REQUIRED` (`expected_consent_token=<scope>`) otherwise; denied all mutating ops under `Readonly`.
  - Forwarded `consent_token` across `winpercept channel ... --consent-token <TOKEN>`, MCP `act`, and Python SDK (`channel_sys`, `channel_excel`, `channel_cdp`).

### CI, Packaging & Documentation
- **Expanded GitHub Actions CI (`.github/workflows/ci.yml`)**:
  - Added `workflow_dispatch` trigger, `cargo check --workspace --tests`, locked release build (`cargo build --release --locked --workspace`), `audit_licenses.py`, `validate_npm.mjs`, fixture build, and headless-safe `s3-multichannel --strict` in required `windows-build-and-test`, plus a separate `windows-eval-gui` job for `s1-adversarial` and `layer_a_bench.py --iterations 5` with report artifact uploads.
- **Security & Evidence Documentation (`SECURITY.md`, `README.md`, `README.zh-CN.md`)**:
  - Added `SECURITY.md` documenting the OS-user privilege boundary (redaction as defense-in-depth, not privilege isolation), channel permission controls, deterministic harness verification scope/limitations, and vulnerability reporting.
  - Added the **Security Model, Trust Boundary & Evidence Scope** section and **CI vs. Local Desktop Verification Matrix** to `README.md` and `README.zh-CN.md`, and calibrated regression harness evidence framing.
- **Version Alignment (`1.1.0`)**:
  - Bumped workspace, `wp-core`, `wp-cli`, and Python SDK (`sdks/python/`) versions to `1.1.0`, and updated `packaging/npm/validate_npm.mjs` `--help` version check to accept `winpercept v1.x.y` while preserving unpublished `v1.0.0` wrapper checks.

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
