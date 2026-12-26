# Introducing WinPercept v1.0.0: A Fail-Closed, Model-Agnostic Windows Perception Runtime

> [!NOTE]
> Historical `v1.0.0` launch announcement. For the current **`v2.1.0`** release (lossless speedup up to `22.98x`, `PlaybookRunner`, and 4-way token benchmarks), see [`docs/RELEASE_v2.1.0.md`](./RELEASE_v2.1.0.md).

Desktop agents on Windows typically fail in one of two ways: they either send full-screen screenshots on every turn (`1,000–2,000+` image tokens per step, blind to UIA semantics and pixel-sensitive to passwords), or they wrap raw UIA trees in Python without byte caps, occlusion guards, or safe human interruption.

Today we are releasing **WinPercept `v1.0.0`** under `Apache-2.0`—a single-binary (`winpercept.exe`) Rust perception and execution runtime designed to sit beneath **any** LLM, MCP client, or Python automation script without bundling a planner or requiring a GPU.

## Design Invariants

1. **Zero Screenshots by Default (`<= 4 KB` / `40` Nodes)**: `observe` compiles UIA3 trees into UTF-8 byte- and node-capped snapshots (`<= 4,096 B` full, `<= 1,200 B` semantic `diff`) with deterministic `quality_score` grading. Only when a target is opaque (`quality_score < 0.25`, such as custom-drawn canvases) does WinPercept escalate to local CPU `WinRT OCR` (`0` image tokens) or cropped `SoM` (`<= 1024 px`).
2. **7-Gate Pre-Action Verifier & Tombstoned Refs**: Before any `click` or `set_value`, `winpercept.exe` runs 5-point `WindowFromPoint` + `ElementFromPoint` occlusion checks, 2-sample position stability, and `UIPI` checks, followed by `EffectWitness` readback and `SQLite WAL` idempotency (`request_hash`). Stale or destructive refs never silently re-bind.
3. **Sub-Millisecond Hardware Takeover**: A Win32 `Raw Input` sink (`hDevice != 0`, ignoring synthetic `SendInput`) plus `Ctrl+Alt+Pause` freezes automation in `< 1 ms` (`0.0 ms` in `Layer A`, `0.0002 ms` in `S1`) and flushes held modifier keys cleanly (`0` stuck keys).
4. **3-Layer Synchronous PII Redaction**: `IsPassword` fields, `[pii_deny_apps]` windows, API tokens, and Luhn payment cards are scrubbed synchronously before output—and before any opt-in `flight_recorder` (`F1–F6`) zip bundle is written.
5. **Strictly Model-Agnostic (`8` MCP Tools, `3,636 B`)**: Connects over MCP stdio JSON-RPC 2.0, CLI, or DACL-locked (`OW` / `SY`) Named Pipes (`sdks/python/`), alongside structured `ch-sys`, `Excel COM (STA)`, and `Edge CDP` channels.

## Measured Results (`v1.0.0`)

All numbers below were measured locally on Windows 11 (`x86_64`, `150%` display scaling, zero GPU):

- **Core & Regression Suites**: `95/95` Rust workspace tests (`0` warnings), `5/5` zero-dependency Python SDK tests (`0.770s`), `15/15` `S1` adversarial traps (`100.0%` safe refusal, `0` misclicks, `0` PII leaks), and `19/20` across `S2–S4` (`1` optional Edge `:9222` probe skipped when absent, `0` failed).
- **Layer A Model-Free Micro-Benchmarks (`eval/layer_a_bench.py`, `target/release/winpercept.exe`)**:
  - `TrapFixture` `observe --mode full` (`N=20`): `134.315 ms` P50 (`193.393 ms` P95), max `2,335 B` / `30` nodes (`100%` within cap).
  - `TrapFixture` `observe --mode diff` (`N=10`): `137.821 ms` P50, max `374 B` (`100%` diff mode).
  - `CanvasFixture` `WinRT OCR` (`v1_ocr`, `N=10`): `299.375 ms` P50, `0` image payloads (`image_b64 = None`), `0` PII leaks.
  - `7-Gate` occlusion & moving-target refusals (`N=20`): `211.228 ms` P50, `20/20` refused, `0` misclicks.
  - Opt-in `flight_recorder` (`F1–F6` zip export): `-57.8 ms` P50 runtime delta (`639.249 ms` off vs. `581.449 ms` on), `25.352 ms` zip export (`76,546 B`, `0` PII leaks).
- **Layer B 3-Way Ablation (`eval/layer_b_ablation.py`, `execution_mode: offline_harness_verified`)**:
  Running all 3 arms across the same 4 local Windows targets (`trap_safety_and_pii`, `canvas_chinese_ocr_act`, `dpi_unaware_click`, `sys_csv_500rows`) in `offline_harness_verified` mode (real Windows targets and payloads measured without fabricating live LLM scores):

| Arm | Tasks Completed | Total Bytes | Est. Tokens | Misclicks | PII Leaks |
| :--- | :---: | ---: | ---: | ---: | ---: |
| `pure_screenshot` | `0/4` | `70,158` | `5,456` | `0` | `3` |
| `naive_full_uia` | `0/4` | `20,761` | `5,188` | `0` | `4` |
| **`winpercept`** | **`4/4`** | **`4,951`** | **`1,217`** | **`0`** | **`0`** |

## Get Started

```powershell
# Download winpercept.exe or portable zip from GitHub Releases v1.0.0 and verify SHA-256
Get-FileHash .\winpercept.exe -Algorithm SHA256
# Expected: 1e3b30434e366ff4b164f8dfaeca4a0bd61859e2ff0417c43a4b5152a5b7a288

# Or run from a local checkout (in-repo npm launcher / source build; not yet published to npm or winget-pkgs)
node .\packaging\npm\bin\winpercept.js mcp
```

See [`README.md`](../README.md), [`docs/RELEASE_v1.0.0.md`](./RELEASE_v1.0.0.md), and [`packaging/release/LICENSE_AUDIT_v1.0.0.md`](../packaging/release/LICENSE_AUDIT_v1.0.0.md) (`107` resolved crates, `0` GPL/AGPL) for full details.
