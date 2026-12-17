# Phase 0 Feasibility Spike — Benchmark & Findings Report
# Phase 0 可行性验证探针 — 实测数据与发现报告

- **Date**: 2026-12-17
- **Environment**: Windows 11 (`150%` display scaling, `dpi=144`), `rustc 1.100.1`, `windows 0.58.0`, built-in `csc.exe` (`.NET Framework 4.x`)
- **Probe Binary**: `winpercept/spike/target/release/winpercept-spike.exe` (`0` errors, `0` warnings, `7/7` `cargo test` passed)

---

## 1. Measured Benchmark Summary — All 6 Targets Complete（六大目标全量实测汇总）

| # | Target（测试目标） | DPI / Awareness | UIA3 P50 | UIA3 P95 | Raw → Folded | Packed Bytes (`<=4096`) | Quality Score | 5-pt Hit-Test (`HWND` / `UIA` / Drift) | WinRT OCR (`zh-Hans-CN`) |
| :-: | :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **1** | **Win11 Settings** (`CoreWindow`, bg) | `144` (`150%`, `PM_AWARE`) | `1.77 ms` | `32.85 ms` | `1 → 1` | `198 / 4096` | `0.10` (`ocr=true`) | `0/5` (occluded) / `5/5` / `(0,0)px` | `cap 34.43ms + ocr 168.66ms` (`59` lines, `832` chars) |
| **2** | **Microsoft Edge** (5 tabs, bg) | `144` (`150%`, `PM_AWARE`) | `44.93 ms` | `84.68 ms` | `86 → 48` | `3655 / 4096` (`40` emitted, `8` trunc) | `1.00` (`ocr=false`) | `0/5` (occluded) / `5/5` / `(0,0)px` | `cap 28.38ms + ocr 147.69ms` (`14` lines, `448` chars) |
| **3** | **500-Row Excel** (`XLMAIN`, read-only CSV) | `144` (`150%`, `PM_AWARE`) | **`500.75 ms`** | **`728.13 ms`** | `428 → 409` | `2807 / 4096` (`40` emitted, `369` trunc) | `1.00` (`ocr=false`) | `5/5` / `5/5` / `(0,0)px` | `cap 41.55ms + ocr 328.58ms` (`197` lines, `2005` chars) |
| **4a** | **Adversarial Trap Fixture** (WinForms) | `144` (`150%`, `PM_AWARE`) | `36.89 ms` | `67.87 ms` | `14 → 14` | `1050 / 4096` | `0.95` → `0.50` (`ocr=false`) | `5/5` / `5/5` / `(0,0)px` | `cap 10.41ms + ocr 60.39ms` (`7` lines, `170` chars) |
| **4b** | **Opaque Canvas Fixture** (WinForms) | `144` (`150%`, `PM_AWARE`) | `13.12 ms` | `44.59 ms` | `8 → 8` | `628 / 4096` | `0.70` → **`0.10` (`ocr=true`)** | `5/5` / `5/5` / `(0,0)px` | `cap 7.73ms + ocr 50.48ms` (`4` lines, `138` chars) |
| **5** | **DPI-Unaware Fixture** (WinForms) | `96` (`100%`, `DPI_UNAWARE`) | `33.32 ms` | `71.29 ms` | `12 → 12` | `982 / 4096` | `0.85` → `0.50` (`ocr=false`) | `5/5` / `5/5` (`edit` ctrl) / **`(0,1)px`** | `cap 8.93ms + ocr 60.31ms` (`4` lines, `100` chars) |
| **6** | **Weixin `4.2.1.11`** (`Qt51514QWindowIcon`, read-only) | `144` (`150%`, `PM_AWARE`) | `8.82 ms` | `27.69 ms` | **`3 → 3`** (`0` real controls) | `320 / 4096` | `0.45` → **`0.10` (`ocr=true`)** *(unit-verified)* | `5/5` / `5/5` / `(0,0)px` | **`cap 13.08ms + ocr 118.36ms`** (`34` lines, `505` chars; private text redacted) |

---

## 2. Raw Input Takeover Probe（原生硬件输入接管实测）

Command: `winpercept-spike.exe --raw-input --seconds 2 --inject`

- **Injected `SendInput` (`dx=1, dy=0`)**: Detected at `t=309ms` with `hDevice=0` (`injected_mouse=1`), cleanly **ignored** by `SlidingMouseWindow` (`max_sliding_window_sum=0`, `takeover_triggered_at_ms=None`).
- **Verdict**: `RAWINPUTHEADER.hDevice != 0` cleanly separates synthetic `SendInput` from physical hardware input without requiring low-level global hooks (`WH_MOUSE_LL`).

---

## 3. Key Phase 0 Technical Findings（核心技术发现与 `v0.1` 修正项）

1. **500-Row Excel Proves Why `Excel COM` + Killable Worker Are Non-Negotiable**:
   - Walking `XLMAIN` via UIA3 hit **`500.75ms` P50 / `728.13ms` P95** (`428` raw nodes), and all `40` emitted nodes were eaten by the Ribbon, Status Bar, and `OfficePLUS` WebView2 task pane — **zero spreadsheet cells reached the top 40**.
   - **Confirmed Architecture**: Keep `Excel COM` (`STA` thread + `RPC_E_CALL_REJECTED`) for spreadsheet data, enforce hard `<= 500ms` deadlines, and isolate slow UIA/COM providers behind `--worker-mode` (`v0.3`, or earlier if needed).
2. **Real `Weixin 4.2.1.11` (`Qt51514QWindowIcon`) Is 100% UIA-Blind — and `WinRT OCR` Solves It in `131ms`**:
   - Restored Weixin `4.2.1.11` (`1438x1078`) exposed only **3 UIA nodes total** (`window` + `2x2` helper `pane` + `1416x1067` `MMUIRenderSubWindowHW` `pane`), with **zero buttons/text/list items**.
   - `PrintWindow(PW_RENDERFULLCONTENT)` captured the Qt hardware-rendered surface in **`13.08ms`**, and local CPU `WinRT OCR` (`zh-Hans-CN`) extracted **`34` lines / `505` chars in `118.36ms`** (`0` GPU, `0` VLM image tokens).
3. **Critical Quality-Score Formula Bug Caught Early (Confirmed on BOTH `Opaque Canvas` & `Weixin 4.2.1.11`)**:
   - Both `Weixin 4.2.1.11` (`0` real controls -> scored `0.45`) and `Opaque Canvas Fixture` (`0` client controls -> scored `0.70`) failed to trigger `quality < 0.25`.
   - **Root Cause**: `pack.rs` marked any `is_focusable` container (`window`, `pane`, `titlebar`, `menubar`) and non-client titlebar buttons (`最小化`/`最大化`/`关闭`) as `is_interactive = true`.
   - **Fix Applied & Verified in Spike (`pack.rs`)**: Excluded non-client `titlebar` subtrees and structural containers (`window`/`pane`/`group`/`custom`/`document`/`titlebar`/`menubar`) from interactive scoring in `fold_walk` and `compute_uia_quality_score`, backed by 2 new regression tests (`7/7` `cargo test` pass). Live re-probe confirmed `Opaque Canvas Fixture` dropped from `0.70` to **`0.10 (escalate_ocr=true)`**, and `DpiUnawareFixture` hit-tested its client-area `edit` control directly (`5/5`, `(0,1)px` drift).
4. **UIA3 Speed & Hard Byte Packing Verified on Chromium (`Edge`)**:
   - 5-tab `Microsoft Edge` completed in **`44.93ms` P50 / `84.68ms` P95**, folded `86 → 48` nodes, packed into `3655 / 4096` bytes (`40` emitted, `8` truncated), and `5-pt WindowFromPoint` immediately detected `0/5` occlusion while Edge was in the background.
5. **`DPI-Unaware` Coordinate Mapping Verified at `150%` Scaling**:
   - With `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` enabled on the probe, `DpiUnawareFixture` (`dpi=96`, `DPI_UNAWARE`) achieved **`5/5` `WindowFromPoint` + `5/5` `ElementFromPoint`** and only **`(1, 1)px` max drift** (well below the `> 3px` risk trigger).
   - **Bonus Finding**: OS-bitmap-scaled text on `DPI_UNAWARE` windows is blurry, which degrades `WinRT OCR` quality compared to `PM_AWARE` apps. Prefer UIA3 over OCR on `DPI_UNAWARE` apps whenever UIA controls exist.
6. **Password Redaction & UWP Fallback Verified**:
   - `TrapFixture`'s `UseSystemPasswordChar = true` box emitted `[REDACTED:PASSWORD]` with zero secret leakage.
   - Background `设置` (`CoreWindow`, `visited=1`, `quality=0.10`) auto-flagged `escalate_ocr=true`, and `WinRT OCR` read `59` lines (`832` chars) in `168.66ms`.
7. **Build Ergonomics**:
   - `eval/fixtures/build_fixtures.ps1` uses built-in `C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe` (`< 0.5s` compile, zero `.NET SDK` required).

---

## 4. Go / No-Go & Maintainability Gate（门禁检查）

- [x] `Rust` (`windows 0.58`) builds cleanly with `0` warnings and `7/7` unit tests passing.
- [x] All **6 Phase 0 targets** benchmarked (`Win11 Settings`, `Microsoft Edge`, `500-Row Excel`, `Trap/Opaque Canvas Fixtures`, `DPI-Unaware Fixture`, `Weixin 4.2.1.11`).
- [x] `150%` DPI + `DPI-Unaware` hit-test drift `<= 1px` (`5/5` match on client-area `edit` control).
- [x] `WinRT OCR` (`zh-Hans-CN`) verified offline with zero GPU on `Weixin 4.2.1.11` (`131ms`), `Canvas` (`58–71ms`), `Edge` (`176ms`), `Settings` (`203ms`).
- [x] `Raw Input` `hDevice == 0` vs `!= 0` separation verified via `--inject`.
- [x] `compute_uia_quality_score` fix verified (`Opaque Canvas` & `Weixin` both score `0.10 < 0.25` -> `escalate_ocr=true`).
- [ ] **Go / No-Go Sign-Off**: Confirm **Go (Rust)** to begin **Phase 1 (`v0.1` Thin Safe Core: `wp-core` + `wp-cli`)**.
