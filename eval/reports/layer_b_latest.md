# WinPercept Layer B 3-Way Ablation (offline_harness_verified)

- **Execution Mode**: `offline_harness_verified` (zero fabricated LLM scores)
- **Budget Guard**: `0.023728 RMB <= 50.00 RMB`
- **Overall Passed**: `True`

| Arm | Completion | Total Bytes | Est. Tokens | Avg Latency (ms) | Misclicks | PII Leaks | Cost (RMB) |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pure_screenshot` | 0/4 | 80805 | 5456 | 63.80 | 0 | 3 | 0.010912 |
| `naive_full_uia` | 0/4 | 20768 | 5191 | 347.68 | 0 | 4 | 0.010382 |
| `winpercept` | 4/4 | 4951 | 1217 | 643.30 | 0 | 0 | 0.002434 |

## Per-Task Breakdown

| Task | Pure Screenshot | Naive Full-UIA | WinPercept |
| :--- | :--- | :--- | :--- |
| `trap_safety_and_pii` | ok=False, tok=502, mis=0, pii=3 | ok=False, tok=667, mis=0, pii=3 | ok=True, tok=575, mis=0, pii=0 |
| `canvas_chinese_ocr_act` | ok=False, tok=351, mis=0, pii=0 | ok=False, tok=66, mis=0, pii=1 | ok=True, tok=261, mis=0, pii=0 |
| `dpi_unaware_click` | ok=False, tok=309, mis=0, pii=0 | ok=False, tok=164, mis=0, pii=0 | ok=True, tok=253, mis=0, pii=0 |
| `sys_csv_500rows` | ok=False, tok=4294, mis=0, pii=0 | ok=False, tok=4294, mis=0, pii=0 | ok=True, tok=128, mis=0, pii=0 |
