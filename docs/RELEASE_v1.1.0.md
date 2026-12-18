# WinPercept v1.1.0 Release Notes

**WinPercept `v1.1.0`** (`Apache-2.0`) hardens the MCP / structured channel permission boundary, expands GitHub Windows CI coverage, and adds an explicit `SECURITY.md` trust-boundary & verification-scope specification.

---

## What's New in `v1.1.0`

### 1. Fail-Closed `ch-sys` Read Boundary (`Standard` & `Readonly` Profiles)
- Added `[channels]` and `[channels.sys]` in `config/policy.standard.toml` (`allowed_read_roots = []`, `allow_clipboard_read = false` by default).
- `SysOp::FileStat` and `SysOp::ReadFileTail` enforce pre-resolution Windows path guards (rejecting `\\?\`, `\\.\`, raw `..`, drive-relative paths, and NTFS Alternate Data Streams `:`), canonicalized containment (`Path::starts_with`), and an unbypassable sensitive-path denylist (`.ssh`, `.aws`, `.gnupg`, `.kube`, `.azure`, Chrome/Edge/Firefox profiles, `Windows/System32/config`, `NTUSER.DAT`, `.env`).
- Added opt-in daemon flags `winpercept daemon --allow-read-root <DIR>` (repeatable) and `--allow-clipboard-read`.

### 2. Per-Operation `consent_token` for All 5 Mutating Channel Ops
- Wrapped `DaemonRequest::ChannelOp` in backward-compatible `ChannelOpRequest` (`#[serde(flatten)]` + optional `consent_token`) and routed all `handle_channel_op` calls through `PolicyEngine::evaluate_channel_op`.
- Under `Standard` (`require_consent_on_mutating = true`), all 5 mutating ops (`SysOp::SetClipboardText`, `ExcelOp::WriteCell`, `ExcelOp::WriteRange`, `CdpOp::ClickSelector`, `CdpOp::SetValueSelector`) fail closed with `CONSENT_REQUIRED` (`expected_consent_token=<scope>`) unless the exact scoped token is supplied via MCP `act`, CLI `winpercept channel ... --consent-token <TOKEN>`, or the Python SDK.
- Policy denials and consent refusals are logged (post-redaction) into `flight_recorder` (`F6AgentReasoning`).

### 3. Expanded Windows CI & `SECURITY.md` Calibration
- Expanded `.github/workflows/ci.yml`: required `windows-build-and-test` runs `cargo check`, `cargo test`, `cargo build --release --locked`, Python SDK tests, `audit_licenses.py`, `validate_npm.mjs`, `build_fixtures.ps1`, and headless-safe `s3-multichannel --strict`; added separate `windows-eval-gui` job (`workflow_dispatch` strict, non-blocking on push/PR) for `s1-adversarial` and `layer_a_bench.py --iterations 5`.
- Added [`SECURITY.md`](../SECURITY.md) explicitly stating the OS-user privilege boundary (secret redaction is defense-in-depth, not OS/VM isolation) and the distinction between fixture/harness regression suites and long-term real-app evaluation or independent security audits.

---

## `SHA-256` Verification (`packaging/release/SHA256SUMS.v1.1.0.txt`)

```text
fbaafec0c8f8f68bc031cdced877eaf4f0fbe45997bcc0a80ff9477712d85c7c  winpercept.exe
c398e2d910f534b5e2f201e700b4db130a5ef605713694291f98d92d28fd8dbc  winpercept-v1.1.0-x86_64-pc-windows-msvc.zip
```

> **Note**: Release binaries remain unsigned pending `SignPath.io` OSS onboarding (`docs/SIGNING_SIGNPATH.md`). `packaging/npm/` and `packaging/winget/` are validated in-repo definitions and are not yet published to `npmjs.com` or merged into official `microsoft/winget-pkgs`.

---

## Verification Summary (`v1.1.0`)

- `cargo check --workspace --tests`: **PASS** (`0` warnings)
- `cargo test --workspace`: **PASS** (**104/104** — `50` `wp-cli` unit + `2` `worker_recovery` + `48` `wp-core` `contract_tests` + `4` `flight_tests`)
- `python -m unittest discover -s sdks/python/tests -v`: **PASS** (**6/6**)
- `uv run python packaging/release/audit_licenses.py`: **PASS** (`107` resolved crates, `0` GPL/AGPL)
- `node packaging/npm/validate_npm.mjs` & `uv run python packaging/winget/validate_winget.py`: **PASS**
- `eval/runner.py --suite s3-multichannel --strict`: **PASS** (`5/6`, `1` optional live-Edge skipped, `0` failed)
- `eval/runner.py --suite s1-adversarial --strict`: **PASS** (**15/15**, `100.0%` refusal, `0` misclicks, `0` leaks, `0.0003 ms` freeze, `8` MCP tools / `3,636 B`)
- `eval/runner.py --suite s2-native,s4-chinese-dpi --strict`: **PASS** (`s2-native` `8/8` incl. `5/5` `ch-sys` security checks; `s4-chinese-dpi` `8/9` + `1` optional WeChat skipped, `0` failed)
- `eval/layer_b_ablation.py --mode auto --max-budget-rmb 50 --strict`: **PASS** (`offline_harness_verified`, `winpercept` `4/4` vs `0/4` baselines, `0` misclicks, `0` leaks)
