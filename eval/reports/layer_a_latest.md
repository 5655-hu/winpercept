# WinPercept Layer A Micro-Benchmark Report

- **Generated (UTC)**: `2026-12-18T06:50:41.988484+00:00` | **Binary**: `c:\Users\Lenovo\Desktop\GGGG\winpercept\target\release\winpercept.exe`
- **Iterations**: `full=20`, `half=10` | **Overall Passed**: `True`

| Benchmark | P50 (ms) | P95 (ms) | Key Gate / Metrics | Pass |
| :--- | ---: | ---: | :--- | :---: |
| `observe_full_trap` | 127.981 | 152.527 | bytes_max=2337/4096, nodes_max=30/40, leaks=0 | `True` |
| `observe_diff_trap` | 124.315 | 133.647 | bytes_max=295/1200, diff_pct=100.0% | `True` |
| `canvas_observe_full` | 21.721 | 30.146 | max_q=0.1, escalate_ocr=100.0% | `True` |
| `canvas_v1_ocr` | 326.636 | 373.651 | image_b64=None, leaks=0 | `True` |
| `seven_gate_refusals` | 193.185 | 201.155 | occluded=10/10, unstable=10/10, misclicks=0 | `True` |
| `takeover_freeze_latency` | 0.0 | - | trigger=hotkey_ctrl_alt_pause, stuck_mods=0, cap=<50ms | `True` |
| `flight_recorder_overhead` | 625.741 | 644.529 | off_p50=601.544ms, delta=24.197ms, zip=76615B, export=20.904ms, leaks=0 | `True` |
