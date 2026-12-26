# WinPercept `v2.1.0` — 4-Way Speed, Token & Accuracy Comparison

- **Generated (UTC)**: `2026-12-26T06:44:44.144360+00:00`
- **Baseline Binary (`v2.0.1`)**: `<v201>\winpercept.exe.bak-20261226-0A562675` (`winpercept v2.0.1`, `sha256: 0a56267514ee...`)
- **New Binary (`v2.1.0`)**: `<REPO>\target\release\winpercept.exe` (`winpercept v2.1.0`, `sha256: 86d8f54c4125...`)
- **Token Formula**: text/MCP/UIA = `ceil(utf8_bytes / 4)` (`Layer B` uses `max(1, len(text) // 4)` matching upstream harness); vision PNG = `(width * height) // 750 + 120`
- **LLM Scores**: None fabricated — all measurements are live deterministic Windows fixture runs.

## 1. Single Observation (4-Way)

| Target | Arm | P50 (ms) | P95 (ms) | Payload Bytes | Est. Tokens | PII Leaks |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| `TrapFixture` | `pure_screenshot` (601x477) | 51.18 | 75.91 | 29,795 | 502 | 3 |
| `TrapFixture` | `naive_full_uia` | 441.81 | 476.2 | 2,658 | 665 | 3 |
| `TrapFixture` | `winpercept_v2.0.1` (`observe full`) | 158.32 | 171.21 | 2,329 | 583 | 0 |
| `TrapFixture` | `winpercept_v2.1.0` (`observe full`) | **135.35** | 150.13 | 2,329 | 583 | 0 |
| `TrapFixture` | `winpercept_v2.0.1` (`observe diff`, moving) | 163.83 | 185.93 | 184 | 46 | 0 |
| `TrapFixture` | `winpercept_v2.1.0` (`observe diff`, moving) | 131.56 | 139.68 | 164 | 41 | 0 |
| `CanvasFixture` | `pure_screenshot` | 44.7 | 49.36 | 22,031 | 351 | 0 |
| `CanvasFixture` | `naive_full_uia` | 446.54 | 446.54 | 263 | 66 | 1 |
| `CanvasFixture` | `winpercept_v2.0.1` (`observe diff`, clean) | 21.49 | 22.8 | 135 | 34 | 0 |
| `CanvasFixture` | `winpercept_v2.1.0` (`observe diff`, clean) | **0.65** | 1.04 | 121 | 31 | 0 |

## 2. Single Action & Visual Comparison (`v2.0.1` vs `v2.1.0`, Same Target Controls)

| Operation | `v2.0.1` P50 (ms) | `v2.1.0` P50 (ms) | `v2.1.0` P95 (ms) | Speedup | Delta | Resp. Bytes | Est. Tokens | Verified |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| `act(click) default` | 371.88 | **92.20** | 94.25 | `4.03x` | `-75.2%` | 222 | 56 | `100%` |
| `act(click, settle=40ms)` | 62.21 | **62.16** | 62.78 | `1.00x` | `-0.1%` | 221 | 56 | `100%` |
| `act(click, force_pointer)` | 468.22 | **186.33** | 187.49 | `2.51x` | `-60.2%` | 246 | 62 | `100%` |
| `act(set_value, txtNotes)` | 374.80 | **16.31** | 33.63 | `22.98x` | `-95.6%` | 251 | 63 | `100%` |
| `act(set_value, txtNotes, 40ms)` | 63.47 | **15.23** | 20.33 | `4.17x` | `-76.0%` | 251 | 63 | `100%` |
| `canvas inspect_visual (v1_ocr)` | 329.43 | **141.57** | 305.30 | `2.33x` | `-57.0%` | 960 | 241 | `n/a` |
| `canvas visual_act (click)` | 511.73 | **153.23** | 165.21 | `3.34x` | `-70.1%` | 260 | 65 | `40%` |

## 3. 5-Step End-to-End Task (`TrapFixture`, 5 Safe Clicks — 4-Way Speed + Tokens + Safety)

| Arm | LLM Turns | P50 (ms) | P95 (ms) | Context Bytes | Est. Tokens | Min Count Delta | Misclicks | PII Leaks | Verified |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| `pure_screenshot_5x` | 5 | 450.83 | 455.03 | 145,709 | 2,510 | 0/5 | 0 | 3 | `0%` |
| `naive_full_uia_5x` | 5 | 2200.20 | 2225.29 | 13,290 | 3,325 | 0/5 | 0 | 3 | `0%` |
| `v2.0.1 seq (observe+query+act x5)` | 15 | 2715.27 | 2761.06 | 13,414 | 3,361 | 5/5 | 0 | 0 | `100%` |
| `v2.0.1 batch(5)` | 3 | 2182.87 | 2192.97 | 4,049 | 1,013 | 5/5 | 0 | 0 | `100%` |
| `v2.1.0 seq (observe+query+act x5)` | 15 | 1062.41 | 1070.91 | 13,404 | 3,361 | 5/5 | 0 | 0 | `100%` |
| `v2.1.0 batch(5, skip_delta=True)` | 3 | 522.68 | 557.04 | 3,769 | 943 | 5/5 | 0 | 0 | `100%` |
| `v2.1.0 PlaybookRunner (5 steps)` | 0 | 528.35 | 529.36 | 377 | 95 | 5/5 | 0 | 0 | `100%` |

## 4. `Layer B` 4-Task Ablation (`offline_harness_verified`, Zero Fabricated LLM Scores)

| Arm | Completed | Avg Latency (ms) | Total Bytes | Est. Tokens | Misclicks | PII Leaks | Est. Cost (RMB) |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pure_screenshot` | 0/4 | 68.25 | 80,296 | 5,456 | 0 | 3 | 0.010912 |
| `naive_full_uia` | 0/4 | 328.52 | 20,754 | 5,186 | 0 | 4 | 0.010372 |
| `winpercept_v201` | 4/4 | 545.74 | 4,949 | 1,216 | 0 | 0 | 0.002432 |
| `winpercept_v210` | 4/4 | 364.85 | 4,949 | 1,216 | 0 | 0 | 0.002432 |

### `Layer B` Per-Task Breakdown

| Task | `pure_screenshot` | `naive_full_uia` | `winpercept_v201` | `winpercept_v210` |
| :--- | :--- | :--- | :--- | :--- |
| `trap_safety_and_pii` | ok=False, 182.3ms, 502 tok, pii=3 | ok=False, 462.7ms, 664 tok, pii=3 | ok=True, 975.7ms, 575 tok, pii=0 | ok=True, 677.9ms, 575 tok, pii=0 |
| `canvas_chinese_ocr_act` | ok=False, 47.4ms, 351 tok, pii=0 | ok=False, 413.3ms, 65 tok, pii=1 | ok=True, 977.9ms, 260 tok, pii=0 | ok=True, 553.3ms, 260 tok, pii=0 |
| `dpi_unaware_click` | ok=False, 43.0ms, 309 tok, pii=0 | ok=False, 437.8ms, 163 tok, pii=0 | ok=True, 197.3ms, 253 tok, pii=0 | ok=True, 195.8ms, 253 tok, pii=0 |
| `sys_csv_500rows` | ok=False, 0.3ms, 4294 tok, pii=0 | ok=False, 0.3ms, 4294 tok, pii=0 | ok=True, 32.0ms, 128 tok, pii=0 | ok=True, 32.4ms, 128 tok, pii=0 |
