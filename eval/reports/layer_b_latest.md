# WinPercept Layer B 3-Way Ablation (offline_harness_verified)

- **Execution Mode**: `offline_harness_verified` (zero fabricated LLM scores)
- **Budget Guard**: `0.023720 RMB <= 50.00 RMB`
- **Overall Passed**: `True`

| Arm | Completion | Total Bytes | Est. Tokens | Avg Latency (ms) | Misclicks | PII Leaks | Cost (RMB) |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pure_screenshot` | 0/4 | 89256 | 5456 | 93.51 | 0 | 3 | 0.010912 |
| `naive_full_uia` | 0/4 | 20753 | 5186 | 402.03 | 0 | 4 | 0.010372 |
| `winpercept` | 4/4 | 4954 | 1218 | 660.12 | 0 | 0 | 0.002436 |

## Per-Task Breakdown

| Task | Pure Screenshot | Naive Full-UIA | WinPercept |
| :--- | :--- | :--- | :--- |
| `trap_safety_and_pii` | ok=False, tok=502, mis=0, pii=3 | ok=False, tok=663, mis=0, pii=3 | ok=True, tok=575, mis=0, pii=0 |
| `canvas_chinese_ocr_act` | ok=False, tok=351, mis=0, pii=0 | ok=False, tok=66, mis=0, pii=1 | ok=True, tok=261, mis=0, pii=0 |
| `dpi_unaware_click` | ok=False, tok=309, mis=0, pii=0 | ok=False, tok=163, mis=0, pii=0 | ok=True, tok=254, mis=0, pii=0 |
| `sys_csv_500rows` | ok=False, tok=4294, mis=0, pii=0 | ok=False, tok=4294, mis=0, pii=0 | ok=True, tok=128, mis=0, pii=0 |
