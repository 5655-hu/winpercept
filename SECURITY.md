# Security Policy & Trust Boundary (`WinPercept`)

This document defines the security model, OS-user privilege boundary, channel permission controls (through `v2.1.0`), deterministic verification scope, and vulnerability reporting process for **WinPercept**.

---

## 1. Trust & OS-User Privilege Boundary

`WinPercept` (`winpercept.exe`, `wp-daemon`, and `--worker-mode` subprocesses) executes with the **privileges of the invoking Windows user account** inside the active Windows desktop session.

- **Redaction is defense-in-depth, NOT OS/VM privilege isolation.**
  `wp_core::redact` (3-layer synchronous scrubbing for `IsPassword` fields, `[pii_deny_apps]`, and secret/Luhn patterns) and `flight_recorder` post-redaction sanitization are designed to reduce accidental credential or PII leakage into LLM contexts and diagnostic archives. They do **not** isolate an untrusted agent from resources accessible to the invoking Windows user account.
- **Recommended isolation for untrusted or semi-trusted agents:**
  Run `WinPercept` and the driving agent inside **Windows Sandbox**, a dedicated **virtual machine (VM)**, or a **low-privilege Windows user account** with minimal filesystem, browser profile, and credential access.
- **Complementary OS & Session Controls:**
  - `wp-daemon` Named Pipes apply a Windows DACL restricting access to Owner (`OW`) and LocalSystem (`SY`).
  - Windows `UIPI` (User Interface Privilege Isolation) prevents a non-elevated `WinPercept` process from injecting input into elevated (`UAC` / administrator) windows.
  - `[risk_blocked]` in `config/policy.standard.toml` blocks observation/interaction with known credential and admin surfaces (`CredentialUIBroker.exe`, `SecHealthUI.exe`, `regedit.exe`, `Taskmgr.exe`).
  - `Raw Input` (`hDevice != 0`) and `Ctrl+Alt+Pause` provide hardware-level human takeover with `ModifierGuard` `KEYUP` cleanup.

---

## 2. Channel Permission Controls (`v1.1.0`–`v2.1.0`)

Starting in `v1.1.0` (and expanded through `v2.1.0`), structured channels (`ch-sys`, `Excel COM`, `Office COM`, `Edge CDP`, `browser_ext`) enforce fail-closed defaults in `config/policy.standard.toml` (`[channels]`) and `PolicyEngine::evaluate_channel_op`. In `v2.0.0`, `ch-sys` writes (`WriteFileText`, `CopyFile`, `MoveFile`) default to `allowed_write_roots = []` with `FILE_FLAG_OPEN_REPARSE_POINT` and pre-truncate `GetFinalPathNameByHandleW` verification; `Office COM` writes require explicit absolute `document` paths and refuse `ReadOnly` files; `Edge CDP` defaults to `trusted_input` with `:frame=<id|top>` and `WP-049` v2 DOM fingerprint (`__wpTargetMeta`) binding; `browser_ext` is disabled by default and uses the matching v2 `wpTargetMeta` fingerprint; the Windows Sandbox file bridge (`daemon/bridge.rs`) enforces `[A-Za-z0-9_-]{1,64}` frame IDs, a `4 MiB` cap, symlink rejection, and bounded replay filtering (`1024` IDs); and optional `ONNX` sidecar pipes accept local `\\.\pipe\<name>` only (post-password-redaction). In `v2.1.0`, `CleanWindowCheck` serves `observe(mode: "diff")` from `WatchCache` only when `dirty == false`, age `<= 1500 ms`, and live Win32 title/rect/DPI/foreground match; `ComGuard::drop()` releases thread-local UIA/D3D11/OCR caches strictly before `CoUninitialize()`; `batch` `skip_delta` preserves identical SHA-256 journal hashes when `false`; and `PlaybookRunner` fails closed on `CONSENT_REQUIRED` and `USER_TAKEOVER_ACTIVE`.

### 2.1 `ch-sys` Fail-Closed Read Boundary (`Standard` & `Readonly` profiles)

- **Default deny on filesystem & clipboard reads:**
  - `allowed_read_roots = []`: `SysOp::FileStat` and `SysOp::ReadFileTail` are denied by default until explicit directories are configured in `[channels.sys].allowed_read_roots` or passed via `winpercept daemon --allow-read-root <DIR>` (repeatable).
  - `allow_clipboard_read = false`: `SysOp::GetClipboardText` is denied by default unless `[channels.sys].allow_clipboard_read = true` or `winpercept daemon --allow-clipboard-read` is passed.
  - `SysOp::ListProcesses` remains allowed for read-only process enumeration.
- **Pre-resolution Windows path guards, canonical containment & handle-level TOCTOU check:**
  Before path resolution, raw paths are rejected if they are empty/whitespace, use Windows verbatim/device prefixes (`\\?\`, `\\.\`, `//?/`, `//./`), use drive-relative syntax (e.g., `C:foo.txt`), contain raw `..` segments, or contain NTFS Alternate Data Streams (`:` after an optional drive prefix, e.g., `file.txt::$DATA`). Configured roots and target paths are canonicalized (resolving symlinks and junctions, or canonicalizing the nearest existing ancestor for missing `FileStat` targets) and verified with component-aware `Path::starts_with`. In addition, the worker re-verifies the **already-opened kernel `File` handle** with `GetFinalPathNameByHandleW` against the same `allowed_read_roots` and sensitive-path denylist before reading metadata or file bytes, closing path check-vs-open (TOCTOU) swap races.
- **Unbypassable sensitive-path denylist:**
  Even inside an explicitly allowed root, `PolicyEngine` rejects paths matching the union of the built-in denylist and `[channels.sys].denied_path_patterns`:
  - `/.ssh/`, `/.aws/`, `/.gnupg/`, `/.kube/`, `/.azure/`
  - `/appdata/local/google/chrome/user data/`, `/appdata/local/microsoft/edge/user data/`, `/appdata/roaming/mozilla/firefox/profiles/`
  - `/windows/system32/config/`, `ntuser.dat`, `.env` (including `.env.*` variants)

### 2.2 Per-Operation `consent_token` for Mutating Channel Ops

Under `PolicyProfile::Standard` (with `[channels].require_consent_on_mutating = true` by default), **all mutating channel operations** require an exact per-operation `consent_token` matching `PolicyEngine::expected_channel_consent_scope` (or the live context-bound CDP/`browser_ext` variants):

| Channel Operation | Expected `consent_token` Scope |
| :--- | :--- |
| `SysOp::SetClipboardText { text }` | `channel:sys:set_clipboard_text:<sha256(text)>` |
| `SysOp::WriteFileText { path, content, create_if_missing }` | `channel:sys:write_file_text:<sha256(canonical_path)>:<c1\|c0>:<sha256(content)>` (`allowed_write_roots = []` by default; `FILE_FLAG_OPEN_REPARSE_POINT` + handle check) |
| `SysOp::CopyFile { src, dst, overwrite }` | `channel:sys:copy_file:<sha256(canonical_src)>:<sha256(canonical_dst)>:<o1\|o0>` |
| `SysOp::MoveFile { src, dst, overwrite }` | `channel:sys:move_file:<sha256(canonical_src)>:<sha256(canonical_dst)>:<o1\|o0>` |
| `ExcelOp::WriteCell { workbook, sheet, cell, value }` | `channel:excel:write_cell:wb=<sha256(canonical_path)>:<sheet\|active>:<cell>:<sha256(value)>` (absolute drive/UNC `workbook` required under `Standard`; bare basenames, relative paths, and read-only workbooks refused; worker re-checks canonical `excel_guard`) |
| `ExcelOp::WriteRange { workbook, sheet, range, values }` | `channel:excel:write_range:wb=<sha256(canonical_path)>:<sheet\|active>:<range>:<sha256(json(values))>` (absolute drive/UNC `workbook` required under `Standard`; bare basenames, relative paths, and read-only workbooks refused; worker re-checks canonical `excel_guard`) |
| `OfficeOp::ReplaceText { document, find, replace, match_case, .. }` | `channel:office:replace_text:doc=<sha256(canonical_path)>:<sha256(find\0replace\0match_case)>` (explicit absolute `document` required under `Standard`; `ReadOnly` refused; `office_guard` re-check) |
| `OfficeOp::SetSlideText { document, slide_index, shape_index, text, .. }` | `channel:office:set_slide_text:doc=<sha256(canonical_path)>:<slide_index>:<shape_index>:<sha256(text)>` (explicit absolute `document` required under `Standard`; `ReadOnly` refused; `office_guard` re-check) |
| `CdpOp::ClickSelector { port, target_id, frame_id, selector, .. }` | `channel:cdp:click_selector:<port\|9222>:<target_id>:origin=<sha256(origin)>:nav=<loaderId>:url=<sha256(norm_url)>:dom=<sha256(target_fp)>:frame=<id\|top>:<selector>` (explicit `target_id` required; `first`/`active` refused; missing/`"none"` `loaderId` fails closed; `WP-049` v2 `__wpTargetMeta` covers sorted attrs excluding password `value`, `attrCount`, `disabled`/`readOnly`/`hidden`, inline `on*` handlers, up to 6 ancestor summaries, and `subHash`; same-WS `Page.getFrameTree` + atomic check) |
| `CdpOp::SetValueSelector { port, target_id, frame_id, selector, value, .. }` | `channel:cdp:set_value_selector:<port\|9222>:<target_id>:origin=<sha256(origin)>:nav=<loaderId>:url=<sha256(norm_url)>:dom=<sha256(target_fp)>:frame=<id\|top>:<selector>:<sha256(value)>` (same `target_id`, `loaderId`, `WP-049` v2 `__wpTargetMeta`, and atomic check rules as above) |
| `BrowserExtOp::ClickSelector { tab_id, frame_id, selector }` | `channel:browser_ext:click_selector:<tab_id>:frame=<id\|0>:origin=<sha256(origin)>:url=<sha256(norm_url)>:dom=<sha256(target_fp)>:<selector>` (disabled by default; `WP-049` v2 `wpTargetMeta`) |
| `BrowserExtOp::SetValueSelector { tab_id, frame_id, selector, value }` | `channel:browser_ext:set_value_selector:<tab_id>:frame=<id\|0>:origin=<sha256(origin)>:url=<sha256(norm_url)>:dom=<sha256(target_fp)>:<selector>:<sha256(value)>` (disabled by default; `WP-049` v2 `wpTargetMeta`) |

- Note on `native_popup` concurrency: when `--native-consent` is enabled, `ConsentBroker`'s blocking Win32 dialog runs outside `eng.lock()` (serialized by a dedicated `consent_ui_lock`), so read-only RPCs (`desktop_list`, `observe`, `query`, `session-control status`, etc.) remain responsive while waiting for human approval; `Ctrl+Alt+Pause` runs on its own thread and stays responsive.

- Missing or mismatched tokens fail closed with `CONSENT_REQUIRED` (`details = "expected_consent_token=<scope>"`) without mutating state.
- **Scope-binding contract, NOT standalone proof of human approval:** Because both UI Tier 2 destructive actions (`{snapshot_id}:{ref_id}:{action}`) and mutating channel operations use a deterministic `consent_token` whose expected value is returned in `CONSENT_REQUIRED` (`disposition: need_user_approval`), `consent_token` alone enforces **exact operation scoping** and **two-step confirmation friction**—it does **not** cryptographically prove that a human approved the action. Real human-in-the-loop enforcement depends on the **MCP client / host** intercepting `CONSENT_REQUIRED` (`need_user_approval`) and prompting the user before retrying; an unguarded autonomous agent that receives raw tool errors can echo `expected_consent_token` back on its own unless gated by the client or isolated in a VM/Sandbox.
- `PolicyDenied` and `ConsentRequired` channel outcomes are logged (post-redaction) into `flight_recorder` (`F6AgentReasoning`) when `--record-failures` is enabled.
- Under `PolicyProfile::Readonly`, all mutating channel operations are denied (`POLICY_DENIED`).
- Under `PolicyProfile::VmSandbox`, channel operations are permitted for isolated sandbox/VM execution.
- `consent_token` is forwarded consistently across CLI (`winpercept channel ... --consent-token <TOKEN>`), MCP `act` (`consent_token`), and the Python SDK (`channel_sys`, `channel_excel`, `channel_cdp`).

---

## 3. Verification Scope & Limitations

All security and safety metrics reported in `README.md`, `CHANGELOG.md`, `docs/RELEASE_v2.1.0.md`, and `eval/reports/` (`S1`–`S4`, `Layer A`, `Layer B` 4-task `offline_harness_verified` ablation, and `eval/bench_v210_comparison.py`) are **deterministic fixture/harness regression checks** executed against controlled test targets (`TrapFixture`, `CanvasFixture`, `DpiUnawareFixture`, local mock CDP, and local Windows desktop baselines).

- These suites verify specific implemented invariants (7-gate occlusion/stability guards, PII scrubbing, `ch-sys` path/clipboard boundaries, per-op `consent_token` enforcement, `Raw Input` freeze latency, and token/byte caps).
- They do **not** represent universal guarantees across arbitrary third-party desktop applications, and they do **not** substitute for long-term real-application testing or an **independent third-party security audit**.
- In GitHub Actions CI, `windows-build-and-test` runs unit/contract tests, license/packaging checks, and the headless-safe `s3-multichannel` suite, and `windows-eval-gui` runs `s1-adversarial` and `layer_a_bench.py` as **blocking checks on push, pull_request, and `workflow_dispatch`**. `s2-native`, `s4-chinese-dpi`, and `layer_b_ablation.py` remain local interactive desktop suites.
- **Release signing status**: Release binaries (including `v2.0.0-alpha.1`, `v2.0.0-beta.1`, `v2.0.0`, `v2.0.1`, and `v2.1.0`) are currently **unsigned** pending activation of Authenticode signing via `SignPath.io` (`docs/SIGNING_SIGNPATH.md`). Always verify downloaded binaries against `SHA256SUMS.txt`.

---

## 4. Vulnerability Reporting

Please **do not** report security vulnerabilities, bypass PoCs, or sensitive findings in public GitHub issues.

1. Submit a private report via **GitHub Security Advisories**:  
   `https://github.com/5655-hu/winpercept/security/advisories/new`
2. Include:
   - Affected `WinPercept` version / commit SHA and Windows version
   - Impacted component (`wp-core`, `wp-cli`, `ch-sys`, `Excel COM`, `Edge CDP`, `MCP`, or `sdks/python`)
   - Minimal reproduction steps and expected vs. actual behavior
   - Impact assessment relative to the OS-user privilege boundary above
3. Binary integrity: until Authenticode signing via `SignPath.io` (`docs/SIGNING_SIGNPATH.md`) is active, always verify release artifact `SHA-256` checksums before running downloaded binaries.
