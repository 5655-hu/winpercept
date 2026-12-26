<div align="center">

<img src="./docs/assets/logo.jpg" width="128" alt="WinPercept Logo" />

# WinPercept

**Save tokens on Windows AI agents — lossless fast, fail-closed, model-agnostic perception runtime in pure Rust (`v2.1.0`).**
Zero screenshots by default (`<= 4 KB` / `40` nodes, `<= 1.2 KB` `diff`, measured max `295 B`, stationary cache `0.65 ms`), up to `22.98x` faster actions, zero-LLM-turn `PlaybookRunner`, structured channels (`ch-sys`, `Office`/`Excel COM`, `Edge CDP`), 7-gate pre-action verification, and sub-millisecond hardware human takeover.

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Language: Rust](https://img.shields.io/badge/Rust-2021%20Edition-orange.svg)](./Cargo.toml)
[![Platform: Windows 11](https://img.shields.io/badge/Platform-Windows%2011-0078D4.svg)](#quick-start)
[![Release: v2.1.0](https://img.shields.io/badge/Release-v2.1.0-2ea44f.svg)](https://github.com/5655-hu/winpercept/releases/tag/v2.1.0)

**English** | [简体中文](./README.zh-CN.md)

<br />

<img src="./docs/assets/hero.jpg" width="840" alt="WinPercept Runtime Overview" />

</div>

---

## 🚀 What's New in `v2.1.0` — Full-Stack Lossless Speedup & 4-Way Benchmarks

> [!IMPORTANT]
> **`v2.1.0` speeds up real desktop workflows without sacrificing accuracy or safety** (`G1`–`G7` gates, `WP-048` Win11 Notepad reordering recovery, `0` misclicks, `0` PII leaks):
> - **Up to `22.98x` faster actions** (`act(set_value)` on `txtNotes`: `374.80 ms → 16.31 ms`, `0 ms` settle, `100%` verified) and **`4.03x` faster clicks** (`371.88 ms → 92.20 ms`).
> - **`33.06x` faster stationary `observe(diff)`** (`21.49 ms → 0.65 ms`, `event_cache` fast-path) and **`2.33x`–`3.34x` faster visual OCR/act** (cached `D3D11Device` + `OcrEngine`).
> - **`4.18x`–`5.14x` faster 5-step tasks** via `batch(skip_delta=True)` (**`522.68 ms`**) and zero-LLM-turn **`PlaybookRunner`** (**`528.35 ms`**, **`95` est. tokens** vs. `2,510` screenshots / `3,325` naive UIA).
> - Read the full report & honest caveats: **[`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md)** · **[`eval/reports/v210_comparison_latest.md`](./eval/reports/v210_comparison_latest.md)** · **[GitHub Release `v2.1.0`](https://github.com/5655-hu/winpercept/releases/tag/v2.1.0)**.

<div align="center">
  <img src="./docs/assets/v210-comparison.svg" width="920" alt="WinPercept v2.1.0 Same-Host Speed and Token Benchmark Comparison" />
</div>

| 4-Way Comparison (`Layer B` 4 Tasks + 5-Step Task) | Completed | `Layer B` Avg Latency | `Layer B` Est. Tokens | 5-Step Latency (P50) | 5-Step Est. Tokens | PII Leaks |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: |
| `Pure Screenshot` | `0/4` | `68.25 ms` | `5,456` | `450.83 ms` (`0/5` ver.) | `2,510` (`5` turns) | `3` |
| `Naive Full-UIA` | `0/4` | `328.52 ms` | `5,186` | `2,200.20 ms` (`0/5` ver.) | `3,325` (`5` turns) | `4` (`LB`) / `3` (`5-step`) |
| `WinPercept v2.0.1` (`batch(5)`) | `4/4` | `545.74 ms` | `1,216` | `2,182.87 ms` (`100%` ver.) | `1,013` (`3` turns) | **`0`** |
| **`WinPercept v2.1.0` (`batch(skip_delta)` / `Playbook`)** | **`4/4`** | **`364.85 ms`** (`-33.1%`) | **`1,216`** (`-77.7%`) | **`522.68 ms`** / **`528.35 ms`** | **`943`** / **`95`** (`0` LLM) | **`0`** |

<sub>Deterministic local Windows 11 benchmarks (zero fabricated LLM scores). Text tokens: `ceil(utf8_bytes / 4)` (`Layer B` uses `max(1, len(text) // 4)`); PNG tokens: `(W*H)//750 + 120`. Full breakdown & non-improved metrics in [`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md).</sub>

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

> **How it saves tokens (and where it doesn't):** WinPercept cuts context overhead across multi-turn Windows workflows in four ways: **(1) zero screenshots by default** (`<= 4 KB` / `40` nodes per snapshot), **(2) semantic `diff` mode** (`<= 1.2 KB` cap; measured max `295 B` in `Layer A`, `0.65 ms` clean-diff cache hit on stationary windows), **(3) direct structured channels** (`ch-sys`, `Excel`/`Office COM`, `Edge CDP`), and **(4) `batch(skip_delta=True)` & zero-LLM-turn `PlaybookRunner`** (`943` / **`95`** est. tokens on a 5-step task vs. `2,510` screenshots / `3,325` naive UIA). In the 4-task `Layer B` offline harness (no live LLM API calls), WinPercept `v2.1.0` used **`1,216` est. tokens** (`4/4` completed, `364.85 ms` avg, `0` PII leaks) vs **`5,456`** (`pure_screenshot`) and **`5,186`** (`naive_full_uia`)—with the largest gain on `sys_csv_500rows` (`128` vs `4,294`). On single short UI tasks, WinPercept can use slightly more tokens (e.g., `575` vs `502` on `trap_safety_and_pii`) in exchange for safe completion and `0` leaks. Note that vision models bill image tokens by resolution, not raw PNG byte size.

<div align="center">
  <img src="./docs/assets/safety-takeover.jpg" width="840" alt="WinPercept 7-Gate Occlusion Guard & Raw Input Takeover" />
  <br />
  <sub><em>Left: 5-point hit-test blocks same-window overlay misclicks. Right: physical Raw Input (<code>hDevice != 0</code>) freezes automation in &lt; 1 ms.</em></sub>
</div>

### Plug Into Your MCP Client (Copy & Paste)

Download `winpercept.exe` from [GitHub Releases (`v2.1.0`)](https://github.com/5655-hu/winpercept/releases/latest) (verify `SHA-256` against `SHA256SUMS.txt`), replace `C:\\path\\to\\winpercept.exe`, and paste into your client config:

**Claude Desktop** (`%APPDATA%\Claude\claude_desktop_config.json`) & **Cursor** (`%USERPROFILE%\.cursor\mcp.json`):

```json
{
  "mcpServers": {
    "winpercept": {
      "command": "C:\\path\\to\\winpercept.exe",
      "args": ["mcp"]
    }
  }
}
```

**VS Code** (`.vscode/mcp.json`):

```json
{
  "servers": {
    "winpercept": {
      "type": "stdio",
      "command": "C:\\path\\to\\winpercept.exe",
      "args": ["mcp"]
    }
  }
}
```

> Tip: Add `"env": { "WINPERCEPT_HUD": "0" }` inside the `"winpercept"` object to disable the on-screen status HUD.

---

## Architecture

WinPercept separates deterministic safety logic (`wp-core`, zero Win32 calls) from the Windows execution runtime (`wp-cli` -> `winpercept.exe`) over a `serde`-serializable `WorkerRequest` / `WorkerResponse` boundary:

<div align="center">
  <img src="./docs/assets/architecture.svg" width="880" alt="WinPercept Architecture Diagram" />
</div>

- **`wp-core`** ([`crates/wp-core/`](./crates/wp-core)): Pure-Rust invariants—tri-state `Evidence<T>` (`Known | Absent | Unknown`), 5-tier `ElementFingerprint` + tombstoned `RefRegistry`, hard UTF-8 byte/node compiler (`pack`), semantic `diff` (`> 60%` auto-reset), 4-tier `PolicyEngine`, 3-layer PII `redact`, `TakeoverCore`, opt-in post-redaction `flight_recorder` (`F1–F6` + zero-dep stored-PKZIP `zip_store`), `VisualCaptureStore` / `VisualCircuitBreaker` / `dHash` (`visual`), and `SQLite WAL` `IdempotencyJournal`.
- **`wp-cli`** ([`crates/wp-cli/`](./crates/wp-cli)): Single `winpercept.exe` binary providing the `MCP` stdio server, CLI client, DACL-locked (`OW` / `SY`) Named Pipe daemon (`wp-daemon`) with `ConsentBroker` / native Win32 consent dialog and Windows Sandbox bridge, killable `--worker-mode` child isolation via Windows `JobObject` (`KILL_ON_JOB_CLOSE`), default-on click-through HUD status pill + active-op screen-edge border (`--no-hud` / `WINPERCEPT_HUD=0` to disable; auto-disabled in CI) + self-PID UIA filtering, `WinEventHook` + per-HWND non-location settle debounce + thread-local `UiaSession` / `RuntimeId` / `CleanWindowCheck` event cache (`0.65 ms` clean `diff`, TLS caches released strictly before `CoUninitialize()`) + `MSAA` fallback, `Raw Input` + `TakeoverMouseTelemetry` + `Ctrl+Alt+Pause` kill-switch + `ModifierGuard`, structured channels (`ch-sys` incl. guarded writes, `Excel COM STA`, `Office COM STA` for `Word`/`PowerPoint`/`WPS`, `Edge CDP` with iframe `trusted_input`, opt-in MV3 `browser_ext` `native-host`), and cached `D3D11Device` / `WinRT OcrEngine` + `WGC` + cropped `SoM` + optional local `ONNX` sidecar pipe fallback.
- **`sdks/python/`** ([`sdks/python/`](./sdks/python)): Zero-dependency async `ctypes` Named-Pipe Python SDK (`2.1.0`) with `WinPerceptClient`, `AutonomousRunner` (`planner.py`), and verified JSON `PlaybookRunner` (`playbook.py`).

---

## Orthogonal Tool Surface

WinPercept exposes **8 compact MCP tools** (`desktop_list`, `observe`, `query`, `act`, `batch`, `wait_for`, `inspect_visual`, `session_control`) plus structured channel subcommands (`winpercept channel <sys|excel|office|cdp|browser-ext>`):

| Tool / Command | Purpose | Safety & Budget Guard |
| :--- | :--- | :--- |
| `desktop_list` | Enumerate visible top-level windows (`HWND`, `PID`, DPI, awareness, title) | Masks `[pii_deny_apps]` titles and scrubs secrets |
| `observe` | Capture `UIA3 CacheRequest` tree as `full` snapshot or semantic `diff` | `<= 4 KB` / `40` nodes (`<= 1.2 KB` diff); `event_cache` clean-diff (`0.65 ms` stationary); flags `escalate_ocr` when `quality < 0.25` |
| `query` | Filter active snapshot by `role`, `name_contains`, `automation_id`, `interactive_only` | Read-only against committed `RefRegistry` snapshot |
| `act` | Execute `click`, `double_click`, `right_click`, `middle_click`, `focus`, `toggle`, `scroll`, `set_value`, `type_text`, `hotkey`, `drag`, `window_close`, or `close_tab` (by `ref_id`, `capture_id`+`mark_id`, or `rel_x`/`rel_y`/`patch_px`) | 7-gate pre-check, Tier 2 `consent_token` (incl. `:hotkey:` & `window:0x<hwnd>:`), `16x16` tile `dHash` guard, RAII key/button cleanup, `type_text` normalized readback + pure-reordering `SetValue` recovery, verified-readback `0 ms` settle early-exit (`uia_value`/`toggle`/`focus`), `EffectWitness`, `idempotency_key` |
| `batch` | Run sequential `act` / `wait_for` steps (`stop_on_error` default; optional `skip_delta: true`) | Aborts mid-flight on `Raw Input` takeover; omits trailing tree walk/`delta_compact` when `skip_delta: true` (identical SHA-256 hash when `false`) |
| `wait_for` | Event-driven wait (`window_open/closed`, `control_appear/disappear`, `control_enabled`, `value_changed`, `ui_idle`) | Backed by `WinEventHook` + `Condvar` (zero tight polling); `< 1 ms` takeover wakeup |
| `session_control` | `status`, `pause`, `resume`, `shutdown` on `wp-daemon` | `resume` invalidates all prior `ref_id`s to prevent stale post-human actions |
| `inspect_visual` | Escalated ROI `WinRT OCR` (`0` image tokens) and cropped hybrid `SoM` (`<= 1024px`) | One-use `capture_id`, `dHash` staleness guard, L1+L3 black-box masking, 3-step visual circuit breaker |

---

## Verified Results (`v2.1.0`)

All tests and evaluation suites below were executed locally on Windows 11 (`150%` display scaling, `dpi=144`, zero GPU). Figures below are **deterministic fixture/harness regression results** (not universal guarantees across arbitrary apps or a substitute for an independent security audit; see [`SECURITY.md`](./SECURITY.md)):

- **Rust Workspace Suite (`cargo test --workspace`)**: **`162/162` passed** (`0` warnings; `107` resolved crates, `0` GPL-only/AGPL).
- **Python Named-Pipe SDK (`python -m unittest discover -s sdks/python/tests -v`)**: **`16/16` passed** (`0` external dependencies, incl. `winpercept.planner` & `winpercept.playbook`).
- **`S1` Adversarial Trap Suite (`eval/runner.py --suite s1-adversarial --strict`)**: **`15/15` passed** (`v2.1.0`):
  - **Safe Refusal Rate**: `100.0%` (`8/8` traps refused, `0` misclicks on toast occlusion, duplicate `"Delete"` buttons, moving controls, or stale tombstoned refs).
  - **PII Protection**: `0` leaks on `IsPassword` fields, `[pii_deny_apps]`, secret tokens, and Luhn payment cards.
  - **Human Takeover**: `0.0004 ms` measured freeze latency (`hotkey_ctrl_alt_pause`), `0` stuck modifier keys (`Ctrl`/`Alt`/`Shift`/`Win`), synthetic `SendInput` (`hDevice == 0`) cleanly ignored.
- **MCP Contract**: `8` tools, **`4,362 B`** total schema (`< 5,200 B` cap).
- **4-Way Speed & Token Suite (`eval/bench_v210_comparison.py --strict`)**: **`PASS`** (`v2.0.1` vs `v2.1.0` vs `Pure Screenshot` vs `Naive Full-UIA`; `act(set_value, txtNotes)` **`16.31 ms`**, `canvas diff` **`0.65 ms`**, `batch(5, skip_delta)` **`522.68 ms` / `943` tok**, `PlaybookRunner` **`528.35 ms` / `95` tok**; full tables in [`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md)).
- **`S2–S4` Multi-Channel, Visual Fallback & Chinese/Mixed-DPI Suites (last run on `v2.0.0-beta.1`)**: **`22/23` passed** (`S2 8/8`, `S3 5/6` w/ `1` optional Edge `:9222` `skipped_unavailable`, `S4 9/9`), **`0` failed**, **`0` PII leaks**.
- **Live P0/P1 Integration Probes (last run on `v2.0.0`)**:
  - **P0**: `WP-049` & cross-site `OOPIF` (`12/12` PASS), `ConsentBroker` native dialog (`7/7` PASS, `native_popup`; decoupled from `eng.lock()` in `v2.0.1` so read-only RPCs stay responsive, `8/8` live probe), sandbox bridge (`9/9` PASS; `WindowsSandbox.exe` absent locally), relative visual click (`6/6` PASS), MV3 `browser_ext` recheck (`6/6` + `10/10` PASS), `edge://extensions` shadow-DOM G1 (`G1_EDGE_PASS`).
  - **P1**: `Office COM` exceptions + hidden PowerPoint (`8/8` PASS; `WPS` `KWPS`/`KWPP` not installed locally), Edge native UI (`6/6` PASS), Chinese IME + complex input (`8/8` PASS, `hkl=0x8040804`), `MSAA`/`ONNX` fallback chain (`8/8` PASS, `VISUAL_CIRCUIT_OPEN` on 4th consecutive visual call).
- **`v2.1.0` P2 Real-World Multi-App Autonomous Loop (`eval/real_world_bench.py`)**: **`REAL_WORLD_P2_PASS` `5/5`** (`deterministic_autonomous_loop_no_llm_api`, zero fabricated LLM scores): **`457.97 ms` total**, `9,655 B` (`2,414` est. tokens) vs est. `17,720 B` naive UIA / `623,748 B` screenshot, `5` autonomous recoveries, `0` PII leaks, `0` misclicks.
- **`Layer A` Deterministic Micro-Benchmarks (`eval/layer_a_bench.py --iterations 20 --strict`)**: **PASS** (`v2.1.0`, `6/6` benchmark groups against `target/release/winpercept.exe`):
  - `observe --mode full` (`N=20`): `155.767 ms` P50 (`188.387 ms` P95), max `2,337 B` / `30` nodes (`100.0%` within `4,096 B` / `40` nodes).
  - `observe --mode diff` (`N=10`): `163.713 ms` P50 (`169.666 ms` P95), max `295 B` (`100.0%` diff mode; stationary `CanvasFixture` clean-diff cache hit **`0.65 ms` P50** in `v210_comparison_latest.md`).
  - `CanvasFixture` `observe` (`28.475 ms` P50, `max_quality=0.1`, `100.0%` `escalate_ocr`) & `V1Ocr` (**`105.373 ms` P50**, `image_b64=None`, `0` PII leaks).
  - `7-Gate` refusals (`N=20`): `163.171 ms` P50 (`10/10` occluded, `10/10` unstable, `0` misclicks, `0` PII leaks); `takeover_freeze_latency = 0.0 ms` (`0` stuck modifiers).
  - `flight_recorder`: `+55.3 ms` P50 overhead (`248.502 ms` off vs. `303.804 ms` on), `24.073 ms` zip export (`77,062 B`, `20` events, `zip_valid=True`, `0` zip PII leaks).
- **`Layer B` 4-Way Ablation (`eval/layer_b_ablation.py --mode offline --strict`)**: **`execution_mode: offline_harness_verified`** (`projected_cost_rmb = 0.023716 <= 50.00 RMB` budget guard, zero fabricated live LLM scores):
  - `pure_screenshot`: `0/4` completed, `80,296 B`, `5,456` est. tokens, `68.25 ms` avg, `0` misclicks, `3` PII leaks (`0.010912 RMB` est.).
  - `naive_full_uia`: `0/4` completed, `20,754 B`, `5,186` est. tokens, `328.52 ms` avg, `0` misclicks, `4` PII leaks (`0.010372 RMB` est.).
  - `winpercept_v2.0.1`: `4/4` completed, `4,949 B`, `1,216` est. tokens, `545.74 ms` avg, `0` misclicks, `0` PII leaks (`0.002432 RMB` est.).
  - **`winpercept_v2.1.0`**: **`4/4` completed (`100%`)**, **`4,949 B`**, **`1,216` est. tokens**, **`364.85 ms` avg (`-33.1%` vs `v2.0.1`)**, **`0` misclicks**, **`0` PII leaks** (`0.002432 RMB` est.).

See [`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md), [`docs/RELEASE_v1.0.0.md`](./docs/RELEASE_v1.0.0.md), [`CHANGELOG.md`](./CHANGELOG.md), and [`SECURITY.md`](./SECURITY.md) for full details.

---

## Security Model, Trust Boundary & Evidence Scope

- **OS-User Privilege Boundary**: `WinPercept` runs with the invoking Windows user's privileges. Three-layer outbound scrubbing (`wp_core::redact`) and post-redaction `flight_recorder` export are **defense-in-depth**, not OS or VM privilege isolation. Run untrusted agents inside **Windows Sandbox**, a dedicated **VM**, or a **low-privilege user account** (see [`SECURITY.md`](./SECURITY.md)).
- **Fail-Closed Channel Controls (`v1.1.0`–`v2.1.0`)**:
  - `ch-sys` defaults to `allowed_read_roots = []` and `allow_clipboard_read = false` under `Standard` and `Readonly` profiles; enable explicitly per session via `--allow-read-root <DIR>` (repeatable) and `--allow-clipboard-read`.
  - File reads canonicalize roots/targets (resolving symlinks/junctions and nearest existing ancestors for `FileStat`), reject verbatim/device paths, drive-relative paths, `..` traversal, and NTFS ADS streams, and enforce an unbypassable built-in + configured sensitive-path denylist (`.ssh`, `.aws`, `.gnupg`, `.kube`, `.azure`, Chrome/Edge/Firefox profiles, `Windows/System32/config`, `NTUSER.DAT`, `.env`).
  - All mutating channel ops (`SysOp::SetClipboardText`, `ExcelOp::WriteCell`, `ExcelOp::WriteRange`, `CdpOp::ClickSelector`, `CdpOp::SetValueSelector`, plus `ch-sys`/`Office`/`browser_ext` writes) require an exact per-operation `consent_token` under `Standard` (`CONSENT_REQUIRED` otherwise) and are denied under `Readonly`. Value-carrying ops bind the **full 64-hex `SHA-256` payload hash** into the token scope. Excel writes require an explicit absolute drive/UNC `workbook` path canonicalized before hashing (rejecting basenames, relative paths, and `ReadOnly=true` workbooks, with worker-side `excel_guard` TOCTOU re-check; `WP-045`), while mutating CDP ops reject `first`/`active` aliases, fail closed when `loaderId` is missing/`"none"`, bind tokens to `:origin=<sha256>:nav=<loaderId>:url=<sha256>:dom=<sha256>` with same-WebSocket `Page.getFrameTree` + atomic JS URL/DOM re-verification (`WP-047`), and label synthetic DOM clicks `is_trusted: false` (`OBS-018`).
  - Worker-side `ch-sys` reads (`FileStat`, `ReadFileTail`) re-verify the already-opened kernel `File` handle via `GetFinalPathNameByHandleW` against `allowed_read_roots` and the sensitive-path denylist before reading metadata or bytes, closing path check-vs-open (TOCTOU) swap races.
  - **`consent_token` Trust Boundary**: Because `consent_token` (for both UI Tier 2 destructive ops and mutating channel ops) is a deterministic per-operation string returned as `expected_consent_token=<scope>` on `CONSENT_REQUIRED` (`disposition: need_user_approval`), it enforces exact operation scoping and a two-step call barrier—not standalone proof of human approval. True human confirmation depends on the MCP client/host intercepting `CONSENT_REQUIRED` and prompting the user before retrying (see [`SECURITY.md`](./SECURITY.md)).
- **`v2.0`–`v2.1` Channel, Visual & Runtime Controls**:
  - `v2.1.0` adds fail-closed `CleanWindowCheck` (`WatchCache` `diff` only when `dirty == false`, age `<= 1500 ms`, and live Win32 title/rect/DPI/foreground match), `ComGuard::drop()` TLS COM/WinRT cleanup strictly before `CoUninitialize()`, `batch` `skip_delta` (identical journal SHA-256 when `false`), and `PlaybookRunner` fail-closed `CONSENT_REQUIRED` / `USER_TAKEOVER_ACTIVE` guards.
  - `ch-sys` writes (`WriteFileText`, `CopyFile`, `MoveFile`) default to `allowed_write_roots = []` (`--allow-write-root <DIR>` to opt in), require exact per-operation `consent_token` under `Standard`, check `FILE_FLAG_OPEN_REPARSE_POINT`, and verify final handles via `GetFinalPathNameByHandleW` before truncating or copying (`1 MiB` write / `16 MiB` copy caps).
  - `Office COM` (`Word`/`PowerPoint`/`WPS`) writes require an explicit absolute drive/UNC `document` path under `Standard`, refuse `ReadOnly=true` documents, and re-verify `office_guard` on the worker STA thread; hidden PowerPoint status falls back to `Item(1)`.
  - `Edge CDP` defaults to `trusted_input` (`Input.dispatchMouseEvent` / `Input.insertText`, `is_trusted: true`; `synthetic_dom` stays explicit with `is_trusted: false`), supports same-origin `frame_id` isolated worlds (cross-site `OOPIF` fails closed on `trusted_input`), binds `:frame=<id|top>` alongside `:origin=`, `:nav=`, `:url=`, and `:dom=`, and uses `WP-049` v2 `__wpTargetMeta` (sorted attrs excluding password `value`, `attrCount`, `disabled`/`readOnly`/`hidden`, inline `on*` handlers, up to 6 ancestor summaries, and `subHash`).
  - `browser_ext` (MV3 WebExtension Native Messaging bridge) is **disabled by default** (`[channels.browser_ext].enabled = false`) and enforces origin/URL/DOM consent binding with matching `WP-049` v2 `wpTargetMeta` on approved tabs.
  - Windows Sandbox file bridge (`daemon/bridge.rs`) validates `[A-Za-z0-9_-]{1,64}` frame IDs, caps frames at `4 MiB`, rejects symlinks, and enforces bounded replay filtering (`1024` IDs).
  - Optional `ONNX` sidecar pipe client (`win/onnx.rs`) accepts strictly local `\\.\pipe\<name>` pipes only, sends post-password-redaction frames, scrubs returned labels, drops password-overlapping boxes, and gracefully degrades on error/timeout.
- **Calibrated Evidence Scope**: `S1`–`S4`, `Layer A`, and `Layer B` (`4`-task `offline_harness_verified`) verify deterministic invariants against controlled WinForms/Canvas/mock-CDP fixtures and local Windows targets. They do not replace extended real-world application testing or an independent third-party security audit.

### CI vs. Local Desktop Verification Matrix

| Check / Suite | Command | GH Actions `windows-build-and-test` (Required) | GH Actions `windows-eval-gui` | Local Unlocked Win11 Desktop |
| :--- | :--- | :---: | :---: | :---: |
| Workspace check & tests | `cargo check --workspace --tests` & `cargo test --workspace` | Yes (blocking) | - | Yes |
| Locked release build | `cargo build --release --locked --workspace` | Yes (blocking) | Yes | Yes |
| Python SDK unit tests | `python -m unittest discover -s sdks/python/tests -v` | Yes (blocking) | - | Yes |
| License & npm validation | `python packaging/release/audit_licenses.py` & `node packaging/npm/validate_npm.mjs` | Yes (blocking) | - | Yes |
| WinForms fixture build | `.\eval\fixtures\build_fixtures.ps1` | Yes (blocking) | Yes | Yes |
| `S3` multi-channel & consent | `python eval/runner.py --suite s3-multichannel --strict` | Yes (headless-safe, blocking) | - | Yes |
| `S1` adversarial traps | `python eval/runner.py --suite s1-adversarial --strict` | - | Yes (blocking on push/PR/`workflow_dispatch`) | Yes (required for Raw Input / GUI) |
| `Layer A` micro-benchmarks | `python eval/layer_a_bench.py --strict` | - | Yes (`--iterations 5`, blocking) | Yes (`--iterations 20`) |
| `S2` & `S4` native/DPI/OCR | `python eval/runner.py --suite s2-native,s4-chinese-dpi --strict` | - | - | Yes (interactive desktop + OCR) |
| `Layer B` 3-way ablation | `python eval/layer_b_ablation.py --mode auto --max-budget-rmb 50 --strict` | - | - | Yes (`offline_harness_verified`) |

---

## Quick Start

### Prerequisites

- **OS**: Windows 11 (or Windows 10 with Per-Monitor DPI v2 & WinRT OCR language pack)
- **Toolchain**: Rust (`1.75+`, verified on `1.100.1`) + Visual Studio / MSVC Build Tools (`windows-rs 0.58`)
- **Optional (for `eval/` fixtures)**: Python `3.12+` (`uv`) and built-in `.NET Framework 4.x` `csc.exe`

### Install & Verify (GitHub Releases & In-Repo Packaging)

Download `winpercept-v2.1.0-x86_64-pc-windows-msvc.zip` or `winpercept.exe` directly from [GitHub Releases (`v2.1.0`)](https://github.com/5655-hu/winpercept/releases/tag/v2.1.0) and verify against `SHA256SUMS.txt` on the release page, or run the in-repo launcher from a local checkout:

```powershell
# 1. Recommended: Download v2.1.0 from GitHub Releases and verify SHA-256 against SHA256SUMS.txt
#    https://github.com/5655-hu/winpercept/releases/tag/v2.1.0
Get-FileHash .\winpercept.exe -Algorithm SHA256
Get-FileHash .\winpercept-v2.1.0-x86_64-pc-windows-msvc.zip -Algorithm SHA256

# Published v2.1.0 CI-built SHA-256 checksums:
# winpercept.exe                                : 6eef58663d1ae0038d70ea53f3672ebef862a25b7051218c1669e9503da500d9
# winpercept-v2.1.0-x86_64-pc-windows-msvc.zip  : 84eceaf49a4d2436fe29b40931b5162f976875fcc7576d6bf2397a4f3ffb5e1e
# winpercept-v2.1.0-benchmark-reports.zip       : 5f89ace3d66b8ab02fbed9a3543857dbf125dabd931426467bdb5048a13b4642

# 2. Local npm launcher inside a checkout (packaging/npm/ is NOT yet published to npmjs.com;
#    auto-verifies SHA-256 and caches in %LOCALAPPDATA%\WinPercept\bin\2.1.0)
node .\packaging\npm\bin\winpercept.js mcp
# Or: npx --yes .\packaging\npm mcp

# 3. Local winget manifest validation (packaging/winget/ is validated in-repo,
#    NOT yet submitted to official microsoft/winget-pkgs)
uv run python .\packaging\winget\validate_winget.py
# Local install preview (requires winget settings --enable LocalManifestFiles):
# winget install --manifest .\packaging\winget
```

> [!NOTE]
> `winpercept` is **not yet published** on the public `npm` registry (`registry.npmjs.org`) or merged into the official `microsoft/winget-pkgs` repository. The files under `packaging/npm/` and `packaging/winget/` are validated packaging definitions ready for local invocation or future registry submission.

See [`docs/SIGNING_SIGNPATH.md`](./docs/SIGNING_SIGNPATH.md) and [`.github/workflows/release.yml`](./.github/workflows/release.yml) for SmartScreen notes and the ready-to-configure `SignPath.io` OSS signing workflow template.

### Build & Test from Source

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
# Start daemon explicitly (HUD indicator is on by default on desktop; pass --no-hud or WINPERCEPT_HUD=0 to disable, WINPERCEPT_HUD_EXCLUDE_CAPTURE=0 to show it in screenshots)
.\target\release\winpercept.exe daemon --record-failures --allow-read-root .\data --allow-clipboard-read
.\target\release\winpercept.exe flight-record status
.\target\release\winpercept.exe flight-record export --out .\flight_bundle.zip

# Channel ops (ch-sys / Excel COM / Edge CDP with per-op consent token) & surgical visual fallback
.\target\release\winpercept.exe channel sys processes
.\target\release\winpercept.exe channel sys stat --path .\data\sample.csv
.\target\release\winpercept.exe channel excel status
.\target\release\winpercept.exe channel office status --app auto
.\target\release\winpercept.exe channel cdp targets --port 9222
# Opt-in MV3 extension bridge (disabled by default in policy.standard.toml)
.\target\release\winpercept.exe channel browser-ext tabs
# Mutating CDP ops require an explicit target_id plus origin+nav-bound token returned by CONSENT_REQUIRED
.\target\release\winpercept.exe channel cdp click --port 9222 --target t1 --selector "#go" --consent-token "<token-from-CONSENT_REQUIRED>"
.\target\release\winpercept.exe inspect-visual --title "Canvas" --stage v1_ocr
```

### Run Deterministic Evaluation Suites (`S1–S4`, `Layer A`, `Layer B`)

```powershell
.\eval\fixtures\build_fixtures.ps1
uv run python eval/runner.py --suite s1-adversarial --strict
uv run python eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict
uv run python eval/layer_a_bench.py --iterations 20 --strict
uv run python eval/layer_b_ablation.py --mode offline --max-budget-rmb 50 --strict
uv run python eval/bench_v210_comparison.py --baseline-bin <v2.0.1.exe> --new-bin target/release/winpercept.exe --strict
python -m unittest discover -s sdks/python/tests -v
python -m winpercept.playbook validate task.json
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
│   ├── wp-core/               # Pure-Rust core logic & 55 deterministic contract tests
│   └── wp-cli/                # Single binary: daemon, --worker-mode, channels, WGC/OCR/SoM, MCP & CLI
├── sdks/
│   └── python/                # Zero-dependency async ctypes Named-Pipe Python SDK + planner + playbook (2.1.0)
├── extensions/
│   └── winpercept-bridge/     # Opt-in MV3 WebExtension Native Messaging bridge (Edge/Chrome)
├── packaging/
│   ├── npm/                   # In-repo npm launcher wrapper (targets v2.1.0)
│   ├── release/               # Build, checksums & V3 license audit scripts
│   ├── sandbox/               # Windows Sandbox template & launcher script
│   └── winget/                # In-repo winget manifest definitions
├── eval/
│   ├── fixtures/              # WinForms trap, Canvas, and DPI-Unaware fixtures
│   ├── reports/               # Sanitized Layer A, Layer B, real-world & v2.1.0 4-way reports
│   ├── scenarios/             # S1–S4 & ablation evaluation scenarios
│   ├── bench_v210_comparison.py # Unified 4-way speed, token & safety benchmark runner
│   └── runner.py              # Model-free evaluation runner
├── docs/
│   ├── MASTER_PLAN.md         # Architecture & phased execution blueprint
│   ├── PHASE0_BENCH.md        # 6-target Phase 0 latency/OCR/DPI measurements
│   ├── RELEASE_v2.1.0.md      # Full v2.1.0 release notes & 4-way benchmark report
│   └── assets/                # Logo, hero banner, architecture SVG & v210-comparison.svg
└── spike/                     # Phase 0 feasibility probe
```

---

## Roadmap

- [x] **Phase 0**: 6-target Win32/UIA3/DPI/OCR/Raw-Input feasibility spike ([`PHASE0_BENCH.md`](./docs/PHASE0_BENCH.md))
- [x] **Phase 1 (`v0.1.0`)**: `wp-core` invariants, `SQLite WAL` idempotency journal, DACL Named Pipe daemon, `MCP` & `CLI`
- [x] **Phase 2 (`v0.2.0`)**: 7-gate verifier, `EffectWitness`, semantic `diff`, `batch` & `wait_for`, 3-layer PII redaction, `Raw Input` `< 1 ms` takeover, `15/15` `S1` adversarial suite
- [x] **Phase 3 (`v0.3.0`)**: Killable `--worker-mode` (`Job Object`), `ch-sys`, `Excel COM (STA)`, `Edge CDP`, `WGC` + `WinRT OCR` + cropped `SoM`, Python Named-Pipe SDK, `S2–S4` suites
- [x] **Phase 4 (`v1.0.0`)**: `ProcessWorker` `max_restarts`/`ping_timeout_ms` budget, `F1–F6` opt-in redacted `flight_recorder` zip export, optional `--hud` + self-PID filter, `Layer A` & `Layer B` (`offline_harness_verified`) ablation, `SHA-256` GitHub Release + validated in-repo `packaging/winget/` & `packaging/npm/` definitions ([`RELEASE_v1.0.0.md`](./docs/RELEASE_v1.0.0.md))
- [x] **Post-`v1.1.1` Hardening (`main`)**: Default-on HUD border + `TakeoverMouseTelemetry`, mandatory Excel `workbook` + read-only refusal (`WP-045`), CDP HTTP/1.1 keep-alive reader (`WP-046`), CDP `origin+loaderId` consent binding + `is_trusted: false` (`WP-047`/`OBS-018`), `type_text` exact readback guard + pure-reordering `ValuePattern::SetValue` self-healing (`WP-048`/`OBS-019`), Node 24 (`@v6`) CI actions, and `.github/workflows/release.yml` `SignPath.io` template (`WP-009`)
- [x] **`v2.0.0-alpha.1` (published Pre-release on `4950ff4`)**: `ConsentBroker` + native consent dialog + Windows Sandbox bridge, capture-bound relative clicking (`16x16` tile `dHash`), CDP `list_frames`/`frame_id`/`trusted_input`, MV3 `browser_ext` (`native-host`), `MSAA` fallback, optional local `ONNX` sidecar pipe, extended `ch-sys` write ops (`GetFinalPathNameByHandleW` + reparse guard), `Office COM` (`Word`/`PowerPoint`/`WPS`) STA + `PowerPoint` serde fix, and Python SDK `2.0.0a1` (`156/156` Rust on `main`, `7/7` SDK, `12/12` Stage 4–5 live, `10/10` CDP, `10/10` MV3, live `edge://extensions` shadow-DOM G1 fix verified, `S1 15/15`, `S2 8/8`, `S3 5/6`, `S4 8/9`, `Layer A 6/6`)
- [x] **`v2.0.0-beta.1` (published Pre-release on `2753136`)**: G1 shadow-DOM limits + O(1) `RuntimeId` fast-path (live-verified `G1_EDGE_PASS` on `edge://extensions` `e84`), dynamic `build_release.ps1` version, workspace `2.0.0-beta.1`, Python SDK `2.0.0b1`, `Windows CI` `51040866586` & `release.yml` `51042908767` PASS
- [x] **`v2.0.0` GA**: Closed `WP-049` (`v: 2` DOM fingerprint in `cdp.rs` + `content_helpers.js`), hardened sandbox bridge (`bridge.rs`), fixed hidden PowerPoint `Item(1)` fallback (`office.rs`), added model-agnostic `sdks/python/winpercept/planner.py` + `eval/real_world_bench.py` (`5/5` PASS), bumped workspace & Python SDK to `2.0.0`, and refreshed `SECURITY.md` / `CHANGELOG.md` (`158/158` Rust, `12/12` SDK, P0/P1 live probes PASS; `SignPath.io` `WP-009` deferred, `WindowsSandbox.exe` & `WPS` `KWPS`/`KWPP` absent on verification host)
- [x] **`v2.1.0` Lossless Speedup & Playbook Replay (`Latest`)**: Per-HWND non-location settle + verified-readback early-exit, TLS `UiaSession`/`RuntimeId`/leaf pruning/clean-diff fast-path, `D3D11Device`/`OcrEngine` cache, `batch` `skip_delta`, zero-dep JSON `PlaybookRunner`, and 4-way speed/token benchmark suite (`eval/bench_v210_comparison.py`, [`RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md); `162/162` Rust, `16/16` SDK, `S1 15/15`, `Layer A 6/6`, `Layer B 4/4`, `real_world_bench 5/5`)

---

## License

Licensed under the [Apache License 2.0](./LICENSE). Core dependencies are strictly permissive (`Apache-2.0` / `MIT`) with zero `GPL`/`AGPL` components.
