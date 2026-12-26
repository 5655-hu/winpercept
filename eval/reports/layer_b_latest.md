# WinPercept Layer B 3-Way Ablation (offline_harness_verified)

- **Execution Mode**: `offline_harness_verified` (zero fabricated LLM scores)
- **Budget Guard**: `0.023716 RMB <= 50.00 RMB`
- **Overall Passed**: `True`

| Arm | Completion | Total Bytes | Est. Tokens | Avg Latency (ms) | Misclicks | PII Leaks | Cost (RMB) |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `pure_screenshot` | 0/4 | 80296 | 5456 | 68.25 | 0 | 3 | 0.010912 |
| `naive_full_uia` | 0/4 | 20754 | 5186 | 328.52 | 0 | 4 | 0.010372 |
| `winpercept` | 4/4 | 4949 | 1216 | 364.85 | 0 | 0 | 0.002432 |

## Per-Task Breakdown

| Task | Pure Screenshot | Naive Full-UIA | WinPercept |
| :--- | :--- | :--- | :--- |
| `trap_safety_and_pii` | ok=False, tok=502, mis=0, pii=3 | ok=False, tok=664, mis=0, pii=3 | ok=True, tok=575, mis=0, pii=0 |
| `canvas_chinese_ocr_act` | ok=False, tok=351, mis=0, pii=0 | ok=False, tok=65, mis=0, pii=1 | ok=True, tok=260, mis=0, pii=0 |
| `dpi_unaware_click` | ok=False, tok=309, mis=0, pii=0 | ok=False, tok=163, mis=0, pii=0 | ok=True, tok=253, mis=0, pii=0 |
| `sys_csv_500rows` | ok=False, tok=4294, mis=0, pii=0 | ok=False, tok=4294, mis=0, pii=0 | ok=True, tok=128, mis=0, pii=0 |
