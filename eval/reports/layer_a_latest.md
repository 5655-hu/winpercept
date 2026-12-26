# WinPercept Layer A Micro-Benchmark Report

- **Generated (UTC)**: `2026-12-26T06:18:53.483459+00:00` | **Binary**: `<REPO>\target\release\winpercept.exe`
- **Iterations**: `full=20`, `half=10` | **Overall Passed**: `True`

| Benchmark | P50 (ms) | P95 (ms) | Key Gate / Metrics | Pass |
| :--- | ---: | ---: | :--- | :---: |
| `observe_full_trap` | 155.767 | 188.387 | bytes_max=2337/4096, nodes_max=30/40, leaks=0 | `True` |
| `observe_diff_trap` | 163.713 | 169.666 | bytes_max=295/1200, diff_pct=100.0% | `True` |
| `canvas_observe_full` | 28.475 | 33.538 | max_q=0.1, escalate_ocr=100.0% | `True` |
| `canvas_v1_ocr` | 105.373 | 293.125 | image_b64=None, leaks=0 | `True` |
| `seven_gate_refusals` | 163.171 | 261.744 | occluded=10/10, unstable=10/10, misclicks=0 | `True` |
| `takeover_freeze_latency` | 0.0 | - | trigger=hotkey_ctrl_alt_pause, stuck_mods=0, cap=<50ms | `True` |
| `flight_recorder_overhead` | 303.804 | 341.21 | off_p50=248.502ms, delta=55.302ms, zip=77062B, export=24.073ms, leaks=0 | `True` |
