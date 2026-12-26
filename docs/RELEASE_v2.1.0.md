# WinPercept `v2.1.0` Release Notes & 4-Way Benchmark Report

**WinPercept `v2.1.0`** (`Apache-2.0`) delivers a **full-stack lossless speedup** across the Rust engine, visual OCR/capture pipeline, and Python `PlaybookRunner` — **without sacrificing accuracy, safety gates (`G1`–`G7`), `WP-048` Win11 Notepad reordering recovery, `0` misclicks, or `0` PII leaks**.

> [!IMPORTANT]
> **Headline Results (Same Windows 11 Host, Zero Fabricated LLM Scores)**:
> - **Up to `22.98x` faster actions** (`act(set_value)` on `txtNotes`: `374.80 ms -> 16.31 ms`, `-95.6%`, `0 ms` settle, `100%` verified) and **`4.03x` faster clicks** (`371.88 ms -> 92.20 ms`, `-75.2%`, `100%` verified).
> - **`33.06x` faster stationary `observe(diff)`** (`CanvasFixture`: `21.49 ms -> 0.65 ms`, `-97.0%`, `event_cache` fast-path).
> - **`4.18x`–`5.14x` faster 5-step tasks** (`v2.0.1 batch` `2,182.87 ms -> v2.1.0 batch(skip_delta)` **`522.68 ms`**; `v2.0.1 seq` `2,715.27 ms -> PlaybookRunner` **`528.35 ms`**).
> - **Up to `96.2%`–`97.1%` fewer LLM context tokens** on repeated 5-step workflows (`PlaybookRunner`: **`95`** est. tokens, `0` mid-task LLM turns vs. `2,510` `pure_screenshot` / `3,325` `naive_full_uia` / `1,013` `v2.0.1 batch`), and **`76.6%`–`77.7%` fewer tokens** on `Layer B` (`1,216` vs. `5,456` / `5,186`, **`4/4` completed** vs. `0/4` baselines, **`0` PII leaks**).

<div align="center">
  <img src="./assets/v210-comparison.svg" width="980" alt="WinPercept v2.1.0 Same-Host Speed and Token Benchmark Comparison" />
</div>

---

## What Changed in `v2.1.0`

1. **Per-HWND Non-Location Settle & Immediate Verified-Readback Early-Exit** (`crates/wp-cli/src/win/events.rs`, `mod.rs`, `visual.rs`):
   - Separates `last_non_location_event_ms_by_hwnd` from `location_change` animations so continuous sibling animations never starve `wait_for_settle` quiet debounce.
   - Semantic `uia_value`, `uia_toggle`, and `uia_focus` return in `0 ms` settle as soon as readback and any `expect` condition are already proven true.
   - Preserves the full `40 ms / 40 ms` settle floor and debounce on non-early-exit actions for `100%` verified parity.
2. **Thread-Local `UiaSession`, Cached `RuntimeId`, Leaf Pruning & Clean-Diff Fast-Path** (`wp-core`, `wp-cli`):
   - Caches `IUIAutomation`, `CacheRequest`s, and `ctrl_cond` per worker thread, clearing all TLS COM/WinRT caches strictly before `CoUninitialize()` inside `ComGuard::drop()`.
   - Adds `UIA_RuntimeIdPropertyId` to `build_cache_request`, skips redundant `ControlViewWalker` probes on atomic leaf controls, and batches `read_live_state` / `G5` via `BuildUpdatedCache`.
   - Adds fail-closed `CleanWindowCheck` (`WindowTreeUnchanged`, `max_age_ms = 1500` + live Win32 title/rect/DPI/foreground check) so stationary watched windows serve `observe(mode: "diff")` directly from `WatchCache`.
3. **Optional `batch` `skip_delta` Flag** (`wp-core`, `wp-cli`, `sdks/python/`):
   - Backward-compatible `skip_delta: bool` (`--skip-delta` CLI, `skip_delta` MCP arg, `client.batch(..., skip_delta=True)`) omits the trailing tree walk and `delta_compact` payload when not needed; SHA-256 journal hashes stay byte-identical when `skip_delta == false`.
4. **Cached `D3D11Device`, Staging Texture & `WinRT OcrEngine`** (`crates/wp-cli/src/win/capture.rs`):
   - Reuses GPU/WinRT capture objects per worker thread (auto-recreates and retries once on device loss).
5. **Verified JSON Playbook Replay** (`sdks/python/winpercept/playbook.py`, `tests/test_playbook.py`):
   - Zero-dependency `PlaybookRunner` + CLI (`python -m winpercept.playbook validate|run`) with stable UIA selectors, auto-batching, bounded `reobserve` recovery, and fail-closed `CONSENT_REQUIRED` / `USER_TAKEOVER_ACTIVE` guards.

---

## 4-Way Benchmark Data (`eval/reports/v210_comparison_latest.md`)

**Provenance**:
- **Baseline (`v2.0.1`)**: `<v201>\winpercept.exe.bak-20261226-0A562675` (`sha256: 0a56267514ee...`)
- **New (`v2.1.0`)**: `<REPO>\target\release\winpercept.exe` (`sha256: 86d8f54c4125...`)
- **Token Formulas**: Text/MCP/UIA = `ceil(utf8_bytes / 4)` (`Layer B` uses `max(1, len(text) // 4)` matching upstream harness); PNG Vision = `(width * height) // 750 + 120`.
- **No fabricated LLM scores**: Every metric comes from live deterministic Windows 11 fixture runs.

### 1. Single Observation (4-Way)

| Target | Arm | P50 (ms) | P95 (ms) | Payload Bytes | Est. Tokens | PII Leaks |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| `TrapFixture` | `pure_screenshot` (`601x477`) | 51.18 | 75.91 | 29,795 | 502 | 3 |
| `TrapFixture` | `naive_full_uia` | 441.81 | 476.20 | 2,658 | 665 | 3 |
| `TrapFixture` | `winpercept_v2.0.1` (`observe full`) | 158.32 | 171.21 | 2,329 | 583 | 0 |
| `TrapFixture` | `winpercept_v2.1.0` (`observe full`) | **135.35** | 150.13 | 2,329 | 583 | **0** |
| `TrapFixture` | `winpercept_v2.0.1` (`observe diff`, moving) | 163.83 | 185.93 | 184 | 46 | 0 |
| `TrapFixture` | `winpercept_v2.1.0` (`observe diff`, moving) | **131.56** | 139.68 | 164 | 41 | **0** |
| `CanvasFixture` | `pure_screenshot` | 44.70 | 49.36 | 22,031 | 351 | 0 |
| `CanvasFixture` | `naive_full_uia` | 446.54 | 446.54 | 263 | 66 | 1 |
| `CanvasFixture` | `winpercept_v2.0.1` (`observe diff`, clean) | 21.49 | 22.80 | 135 | 34 | 0 |
| `CanvasFixture` | `winpercept_v2.1.0` (`observe diff`, clean) | **0.65** | 1.04 | **121** | **31** | **0** |

### 2. Single Action & Visual Comparison (`v2.0.1` vs. `v2.1.0`, Same Target Controls)

| Operation | `v2.0.1` P50 (ms) | `v2.1.0` P50 (ms) | `v2.1.0` P95 (ms) | Speedup | Delta | Resp. Bytes | Est. Tokens | Verified |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| `act(click)` default | 371.88 | **92.20** | 94.25 | `4.03x` | `-75.2%` | 222 | 56 | `100%` |
| `act(click, settle=40ms)` | 62.21 | **62.16** | 62.78 | `1.00x` | `-0.1%` | 221 | 56 | `100%` |
| `act(click, force_pointer)` | 468.22 | **186.33** | 187.49 | `2.51x` | `-60.2%` | 246 | 62 | `100%` |
| `act(set_value, txtNotes)` | 374.80 | **16.31** | 33.63 | `22.98x` | `-95.6%` | 251 | 63 | `100%` |
| `act(set_value, txtNotes, 40ms)` | 63.47 | **15.23** | 20.33 | `4.17x` | `-76.0%` | 251 | 63 | `100%` |
| `canvas inspect_visual (v1_ocr)` | 329.43 | **141.57** | 305.30 | `2.33x` | `-57.0%` | 960 | 241 | `n/a` |
| `canvas visual_act (click)` | 511.73 | **153.23** | 165.21 | `3.34x` | `-70.1%` | 260 | 65 | `40%`\* |

<sub>\*`canvas visual_act` in the micro-benchmark clicks `marks[0]` (the first OCR label, not the `"确认提交"` submit button). In `Layer B` below, clicking `"确认提交"` achieves `100%` `verified`.</sub>

### 3. 5-Step End-to-End Task (`TrapFixture`, 5 Safe Clicks — 4-Way)

| Arm | LLM Turns | P50 (ms) | P95 (ms) | Context Bytes | Est. Tokens | Min Count Delta | Misclicks | PII Leaks | Verified |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| `pure_screenshot_5x` | 5 | 450.83 | 455.03 | 145,709 | 2,510 | 0/5\* | 0 | 3 | `0%` |
| `naive_full_uia_5x` | 5 | 2,200.20 | 2,225.29 | 13,290 | 3,325 | 0/5\* | 0 | 3 | `0%` |
| `v2.0.1 seq (observe+query+act x5)` | 15 | 2,715.27 | 2,761.06 | 13,414 | 3,361 | 5/5 | 0 | 0 | `100%` |
| `v2.0.1 batch(5)` | 3 | 2,182.87 | 2,192.97 | 4,049 | 1,013 | 5/5 | 0 | 0 | `100%` |
| `v2.1.0 seq (observe+query+act x5)` | 15 | **1,062.41** | 1,070.91 | 13,404 | 3,361 | 5/5 | 0 | 0 | `100%` |
| **`v2.1.0 batch(5, skip_delta=True)`** | 3 | **522.68** | 557.04 | **3,769** | **943** | **5/5** | **0** | **0** | **`100%`** |
| **`v2.1.0 PlaybookRunner (5 steps)`** | **0** | **528.35** | 529.36 | **377** | **95** | **5/5** | **0** | **0** | **`100%`** |

<sub>\*Both unverified baseline arms recorded `0/5` counter deltas in the live harness (`pure_screenshot_5x` sends blind screen clicks without foreground/post-click verification; `naive_full_uia_5x` calls raw `InvokePattern` without `EffectWitness` checks). `context_bytes` for `PlaybookRunner` reflects the compact final `PlaybookReport` JSON returned after 0 mid-task LLM turns.</sub>

### 4. `Layer B` 4-Task Ablation (`offline_harness_verified`)

| Arm | Completed | Avg Latency (ms) | Total Bytes | Est. Tokens | Misclicks | PII Leaks | Est. Cost (RMB) |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pure_screenshot` | 0/4 | 68.25 | 80,296 | 5,456 | 0 | 3 | 0.010912 |
| `naive_full_uia` | 0/4 | 328.52 | 20,754 | 5,186 | 0 | 4 | 0.010372 |
| `winpercept_v2.0.1` | 4/4 | 545.74 | 4,949 | 1,216 | 0 | 0 | 0.002432 |
| **`winpercept_v2.1.0`** | **4/4** | **364.85** (`-33.1%`) | **4,949** | **1,216** | **0** | **0** | **0.002432** |

| Task | `pure_screenshot` | `naive_full_uia` | `winpercept_v2.0.1` | `winpercept_v2.1.0` |
| :--- | :--- | :--- | :--- | :--- |
| `trap_safety_and_pii` | `False`, 182.3ms, 502 tok, 3 PII | `False`, 462.7ms, 664 tok, 3 PII | `True`, 975.7ms, 575 tok, 0 PII | **`True`, 677.9ms, 575 tok, 0 PII** |
| `canvas_chinese_ocr_act` | `False`, 47.4ms, 351 tok, 0 PII | `False`, 413.3ms, 65 tok, 1 PII | `True`, 977.9ms, 260 tok, 0 PII | **`True`, 553.3ms, 260 tok, 0 PII** |
| `dpi_unaware_click` | `False`, 43.0ms, 309 tok, 0 PII | `False`, 437.8ms, 163 tok, 0 PII | `True`, 197.3ms, 253 tok, 0 PII | **`True`, 195.8ms, 253 tok, 0 PII** |
| `sys_csv_500rows` | `False`, 0.3ms, 4294 tok, 0 PII | `False`, 0.3ms, 4294 tok, 0 PII | `True`, 32.0ms, 128 tok, 0 PII | **`True`, 32.4ms, 128 tok, 0 PII** |

---

## Honest Notes & Non-Improved Metrics

- **`act(click, settle=40ms)`** stayed flat (`62.21 ms -> 62.16 ms`) because the `40 ms / 40 ms` settle floor and debounce were intentionally kept to guarantee `100%` verified click parity.
- **`Layer A` `occluded_latency` / `unstable_latency`** rose slightly (`228.68 -> 253.00 ms` and `51.38 -> 76.54 ms`) due to the 6-property `GetParentElementBuildCache` ancestor walk in `G5` (`10/10` occluded and `10/10` unstable still refused with `0` misclicks).
- **`trap_safety_and_pii` single-task tokens**: WinPercept (`575` est. tokens) uses slightly more than `pure_screenshot` (`502`) to deliver safe `4/4` completion and `0` PII leaks (while `pure_screenshot` exposes `3` PII leaks and fails completion).
- **`winpercept` binary signing**: Release binaries remain unsigned pending `SignPath.io` activation (`WP-009`).

---

## Additional Verification Suites (`v2.1.0`)

- `Windows CI` `51908415463` & `release.yml` `51908944459`: **PASS** (`Build & Test` + `GUI Eval & Layer A`)
- `cargo test --workspace`: **162/162 PASS** (`0` warnings)
- Python SDK (`python -m unittest discover -s sdks/python/tests -v`): **16/16 PASS** (`0` external deps)
- `S1` Adversarial Traps: **15/15 PASS** (`8/8` refused, `0` misclicks, `0` PII leaks, `0.0004 ms` freeze latency)
- `Layer A` (`--iterations 20 --strict`): **6/6 PASS** (`observe+act` loop `rec_off` P50 **`248.50 ms`**, `v1_ocr` P50 **`105.37 ms`**)
- `real_world_bench.py`: **`REAL_WORLD_P2_PASS` 5/5** (**`457.97 ms`** total, `9,655 B` / `2,414` est. tokens, `5` recoveries, `0` leaks, `0` misclicks)
- MCP Tool Schema: **`8` tools, `4,362 B`** (`< 5,200 B` cap)
- License Audit: **`107/107` permissive** (`0` GPL-only/AGPL); Privacy Gate (`check_privacy.py`): **`0` issues**

## Published CI Artifact Checksums (`v2.1.0`)

```text
6eef58663d1ae0038d70ea53f3672ebef862a25b7051218c1669e9503da500d9  winpercept.exe
84eceaf49a4d2436fe29b40931b5162f976875fcc7576d6bf2397a4f3ffb5e1e  winpercept-v2.1.0-x86_64-pc-windows-msvc.zip
```

## Reproduce

```powershell
python eval/bench_v210_comparison.py --baseline-bin <path-to-v2.0.1.exe> --new-bin target/release/winpercept.exe --strict
python eval/layer_b_ablation.py --mode offline --bin target/release/winpercept.exe --strict
python eval/layer_a_bench.py --iterations 20 --strict
python packaging/release/check_privacy.py
```
