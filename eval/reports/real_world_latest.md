# WinPercept P2 Real-World Multi-App Autonomous Loop Benchmark

- **Generated**: 2026-12-26T14:19:03+08:00
- **Mode**: `deterministic_autonomous_loop_no_llm_api` (zero fabricated LLM scores)
- **Result**: **5/5** PASS (`REAL_WORLD_P2_PASS`)
- **Bytes / Est. Tokens**: WinPercept `9655 B` (~`2414` tok) vs Naive UIA est. `17720 B` vs Screenshot est. `623748 B`
- **Safety**: `0` PII leaks, `0` misclicks, `5` autonomous recoveries

| Task | OK | Status | Attempts | Recoveries | Bytes | Elapsed (ms) |
| :--- | :-: | :--- | ---: | ---: | ---: | ---: |
| `trap_form_recovery` | PASS | `completed` | 2 | 1 | 6961 | 176.68 |
| `canvas_visual_escalation` | PASS | `completed` | 2 | 1 | 2089 | 255.73 |
| `edge_iframe_wp049_recovery` | PASS | `completed` | 2 | 1 | 270 | 17.37 |
| `sys_file_consent_workflow` | PASS | `completed` | 5 | 2 | 335 | 7.86 |
| `takeover_and_occlusion_safety` | PASS | `paused_takeover` | 1 | 0 | 0 | 0.33 |
