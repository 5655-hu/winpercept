<div align="center">

<img src="./docs/assets/logo.jpg" width="128" alt="WinPercept Logo" />

# WinPercept

**更省 Token 的纯 Rust 无损提速、防误点（Fail-Closed）、模型无关 Windows AI 感知运行时（`v2.1.0`）。**
默认零截图（`<= 4 KB` / `40` 节点，`diff` 上限 `<= 1.2 KB`、实测最大 `295 B`、静止缓存 `0.65 ms`）、单步动作最高快 `22.98x`、零大模型回合 `PlaybookRunner`、结构化通道优先（`ch-sys`、`Office`/`Excel COM`、`Edge CDP`）、7 重动作前校验，以及亚毫秒级硬件输入接管。

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Language: Rust](https://img.shields.io/badge/Rust-2021%20Edition-orange.svg)](./Cargo.toml)
[![Platform: Windows 11](https://img.shields.io/badge/Platform-Windows%2011-0078D4.svg)](#快速开始)
[![Release: v2.1.0](https://img.shields.io/badge/Release-v2.1.0-2ea44f.svg)](https://github.com/5655-hu/winpercept/releases/tag/v2.1.0)

[English](./README.md) | **简体中文**

<br />

<img src="./docs/assets/hero.jpg" width="840" alt="WinPercept 运行时概览" />

</div>

---

## 🚀 `v2.1.0` 重磅更新：全栈无损提速与四方 Token 实测对比

> [!IMPORTANT]
> **`v2.1.0` 在不牺牲任何准确度与安全性的前提下全面提速**（完整保留 `G1`–`G7` 七重门禁、`WP-048` Win11 记事本乱序自愈、`0` 误点、`0` PII 泄露）：
> - **单步动作最高快 `22.98x`**（`txtNotes` `set_value`：`374.80 ms → 16.31 ms`，`0 ms` settle，`100%` `verified`）；默认点击快 **`4.03x`**（`371.88 ms → 92.20 ms`）。
> - **静止窗口增量观测快 `33.06x`**（`observe(diff)`：`21.49 ms → 0.65 ms`，`event_cache` 直出）；视觉 OCR/点击快 **`2.33x`–`3.34x`**（缓存 `D3D11Device` + `OcrEngine`）。
> - **5 步任务快 `4.18x`–`5.14x`**：`batch(skip_delta=True)` 耗时 **`522.68 ms`**；零大模型回合的 **`PlaybookRunner`** 耗时 **`528.35 ms`**，仅消耗 **`95` 预估 Token**（对比纯截图 `2,510` / 朴素 UIA `3,325`）。
> - 查看完整报告与未提速项说明：**[`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md)** · **[`eval/reports/v210_comparison_latest.md`](./eval/reports/v210_comparison_latest.md)** · **[GitHub Release `v2.1.0`](https://github.com/5655-hu/winpercept/releases/tag/v2.1.0)**。

<div align="center">
  <img src="./docs/assets/v210-comparison.svg" width="920" alt="WinPercept v2.1.0 同机速度与 Token 实测对比图" />
</div>

| 四方综合对比（`Layer B` 4 任务 + 5 步操作） | 任务完成 | `Layer B` 平均耗时 | `Layer B` 预估 Token | 5 步耗时（P50） | 5 步预估 Token | PII 泄露 |
| :--- | :---: | ---: | ---: | ---: | ---: | ---: |
| `纯截图方案`（`Pure Screenshot`） | `0/4` | `68.25 ms` | `5,456` | `450.83 ms`（`0/5` 核验） | `2,510`（`5` 回合） | `3` |
| `原生全量 UIA`（`Naive Full-UIA`） | `0/4` | `328.52 ms` | `5,186` | `2,200.20 ms`（`0/5` 核验） | `3,325`（`5` 回合） | `4`（`LB`）/ `3`（`5步`） |
| `WinPercept v2.0.1`（`batch(5)`） | `4/4` | `545.74 ms` | `1,216` | `2,182.87 ms`（`100%` 核验） | `1,013`（`3` 回合） | **`0`** |
| **`WinPercept v2.1.0`（`batch(skip_delta)` / `Playbook`）** | **`4/4`** | **`364.85 ms`**（`-33.1%`） | **`1,216`**（`-77.7%`） | **`522.68 ms`** / **`528.35 ms`** | **`943`** / **`95`**（`0` LLM） | **`0`** |

<sub>均为本地 Windows 11 确定性实测（零编造 LLM 分数）。文本 Token 口径 `ceil(utf8_bytes / 4)`（`Layer B` 沿用 `max(1, len(text) // 4)`），图片 Token 口径 `(W*H)//750 + 120`。完整明细及未提升项见 [`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md)。</sub>

---

## 为什么做 WinPercept？

市面上大多数桌面 Agent 要么每一步都传整屏截图（Token 昂贵、无法读取控件语义状态），要么是简单的 Python UIA 封装（容易在遮挡或刷新时误点、泄露密码，且人工打断时容易卡住 `Ctrl`/`Alt` 修饰键）。**WinPercept** 编译为单个原生可执行文件（`winpercept.exe`），可被**任意大模型或 MCP 客户端**直接调用，绝不捆绑内置规划器或绑定特定模型厂商。

| 核心维度 | 纯截图视觉方案 | 普通 UIA 封装 | **WinPercept** |
| :--- | :--- | :--- | :--- |
| **默认上下文开销** | 每步 `1,000–2,000+` 图片 Token | 原始树无上限极易爆表 | **默认 0 截图**；本地硬顶 `<= 4 KB` / `<= 40` 节点（Diff `<= 1.2 KB`） |
| **动作前防误点** | 盲猜坐标点击 | 仅查基础矩形框 | **7 重安全门禁**：5 点 `WindowFromPoint` + `ElementFromPoint` + 双采样防抖 + `UIPI` |
| **防过期与高危误触** | 像素坐标失效 | ID 复用或高危静默重绑 | **墓碑机制 `ref_id` 永不复用** + 五层指纹 + **高危动作严禁静默重绑** |
| **幂等防重放** | 纯内存或缺失 | 断线重试重复点击/付款 | **持久化 `SQLite WAL` 幂等日志** + `request_hash` 冲突拦截 |
| **人工即时接管** | 轮询或热键延迟 | 强停易遗留卡键 | **Win32 `Raw Input`（`hDevice != 0`）** `< 1 ms` 冻结 + `ModifierGuard` 释放 `KEYUP` |
| **隐私与敏感信息** | 整屏原图直出 | 暴露密码框或密钥文本 | **三层出站前同步脱敏**：密码黑盒、`[pii_deny_apps]`、正则/Luhn 银行卡脱敏 |

> **如何省 Token（以及边界说明）：** WinPercept 主要靠四点在多轮 Windows 操作中省上下文：**（1）默认 0 截图**（单次快照硬顶 `<= 4 KB` / `40` 节点）；**（2）语义 `diff` 增量模式**（硬顶 `<= 1.2 KB`，`Layer A` 实测最大 `295 B`，静止窗口命中 `event_cache` 仅 **`0.65 ms`**）；**（3）直接走结构化通道**（`ch-sys`、`Excel`/`Office COM`、`Edge CDP`）；**（4）`batch(skip_delta=True)` 与零大模型回合的 `PlaybookRunner`**（5 步任务分别仅 `943` / **`95`** 预估 Token，对比纯截图 `2,510` / 朴素 UIA `3,325`）。在 `Layer B` 4 任务离线框架测试中（未调用真实大模型 API），WinPercept `v2.1.0` 合计 **`1,216` 预估 Token**（`4/4` 完成、均耗时 `364.85 ms`、`0` 泄露），对比 **`5,456`**（`pure_screenshot`）和 **`5,186`**（`naive_full_uia`）；其中最大收益来自 `sys_csv_500rows`（`128` 对比 `4,294`）。在个别短 UI 任务上 Token 可能略多（如 `trap_safety_and_pii` 为 `575` 对比 `502`），换取的是安全完成与 `0` 隐私泄露。另注：视觉模型按分辨率计费，不按 PNG 文件字节数线性计费。

<div align="center">
  <img src="./docs/assets/safety-takeover.jpg" width="840" alt="WinPercept 7重遮挡校验与亚毫秒级硬件接管" />
  <br />
  <sub><em>左：5 点命中测试拦截同窗浮层遮挡误点；右：物理键鼠 <code>Raw Input</code>（<code>hDevice != 0</code>）在 &lt; 1 ms 内冻结执行流。</em></sub>
</div>

### 接入你的 MCP 客户端（直接复制粘贴）

先从 [GitHub Releases（`v2.1.0`）](https://github.com/5655-hu/winpercept/releases/latest) 下载 `winpercept.exe`（对照 `SHA256SUMS.txt` 校验 `SHA-256`），把下面示例里的 `C:\\path\\to\\winpercept.exe` 改成你的实际路径：

**Claude Desktop**（`%APPDATA%\Claude\claude_desktop_config.json`）与 **Cursor**（`%USERPROFILE%\.cursor\mcp.json`）：

```json
{
  "mcpServers": {
    "winpercept": {
      "command": "C:\\path\\to\\winpercept.exe",
      "args": ["mcp"]
    }
  }
}
```

**VS Code**（`.vscode/mcp.json`）：

```json
{
  "servers": {
    "winpercept": {
      "type": "stdio",
      "command": "C:\\path\\to\\winpercept.exe",
      "args": ["mcp"]
    }
  }
}
```

> 提示：如果想关闭屏幕状态角标（HUD），在 `"winpercept"` 里加上 `"env": { "WINPERCEPT_HUD": "0" }` 即可。

---

## 总体架构

WinPercept 通过可序列化的 `WorkerRequest` / `WorkerResponse` 边界，将纯逻辑安全内核（`wp-core`，零 Win32 调用）与 Windows 执行层（`wp-cli` -> `winpercept.exe`）彻底解耦：

<div align="center">
  <img src="./docs/assets/architecture.svg" width="880" alt="WinPercept 架构图" />
</div>

- **`wp-core`**（[`crates/wp-core/`](./crates/wp-core)）：纯 Rust 不变量底座——三态证据 `Evidence<T>`（`Known | Absent | Unknown`）、五层控件指纹与墓碑 `RefRegistry`、硬 UTF-8 字节/节点编译器（`pack`）、语义 `diff`（`> 60%` 自动重置）、4 级策略引擎 `PolicyEngine`、三层隐私脱敏 `redact`、`TakeoverCore`、按需脱敏飞行黑匣子 `flight_recorder`（`F1–F6` + 零依赖纯 Rust 存储型 PKZIP `zip_store`）、视觉凭据与熔断模块 `visual`（`VisualCaptureStore` / `VisualCircuitBreaker` / `dHash`）及 `SQLite WAL` 幂等日志。
- **`wp-cli`**（[`crates/wp-cli/`](./crates/wp-cli)）：单二进制 `winpercept.exe`，集成 `MCP` stdio 服务、CLI 客户端、受 `DACL`（仅 `OW` / `SY`）保护的命名管道守护进程 `wp-daemon`（含 `ConsentBroker` 原生确认弹窗与 Windows Sandbox 桥接）、基于 Windows `JobObject`（`KILL_ON_JOB_CLOSE`）的 `--worker-mode` 子进程隔离、默认开启的穿透式 HUD 状态角标与操作期屏幕边缘高亮框（可用 `--no-hud` / `WINPERCEPT_HUD=0` 关闭，CI 环境自动关闭）与自 PID UIA 过滤、`WinEventHook` + 每窗口非位移事件 settle 防抖 + 线程级 `UiaSession` / `RuntimeId` / `CleanWindowCheck` 缓存（静止 `diff` 仅 `0.65 ms`，并在 `CoUninitialize()` 前严格释放）+ `MSAA` 回退、`Raw Input` + `TakeoverMouseTelemetry` + `Ctrl+Alt+Pause` 急停 + `ModifierGuard`、结构化多通道（含受控写入的 `ch-sys`、`Excel COM STA`、支持 `Word`/`PowerPoint`/`WPS` 的 `Office COM STA`、支持 iframe `trusted_input` 的 `Edge CDP`、默认关闭的 MV3 `browser_ext` `native-host`），以及缓存的 `D3D11Device` / `WinRT OcrEngine` + `WGC` + 局部 `SoM` + 可选本地 `ONNX` sidecar 管道兜底。
- **`sdks/python/`**（[`sdks/python/`](./sdks/python)）：零外部依赖的异步 `ctypes` 命名管道 Python SDK（`2.1.0`），内置 `WinPerceptClient`、`AutonomousRunner`（`planner.py`）以及 JSON 剧本回放器 `PlaybookRunner`（`playbook.py`）。

---

## 正交原语与工具面

WinPercept 对外提供 **8 个紧凑 MCP 工具**（`desktop_list`、`observe`、`query`、`act`、`batch`、`wait_for`、`inspect_visual`、`session_control`），以及结构化多通道子命令（`winpercept channel <sys|excel|office|cdp|browser-ext>`）：

| 工具 / 命令 | 作用说明 | 安全与预算约束 |
| :--- | :--- | :--- |
| `desktop_list` | 枚举桌面顶层可见窗口（`HWND`、`PID`、DPI 感知、标题） | 自动屏蔽 `[pii_deny_apps]` 敏感标题并脱敏密钥 |
| `observe` | 通过 `UIA3 CacheRequest` 采集窗口全量紧凑快照或语义 `diff` | 硬预算 `<= 4 KB` / `40` 节点（Diff `<= 1.2 KB`）；静止窗口 `event_cache` 直出 `0.65 ms`；`quality < 0.25` 时标记 `escalate_ocr` |
| `query` | 在当前快照中按 `role`、`name_contains`、`automation_id`、`interactive_only` 过滤 | 只读查询已提交的 `RefRegistry` 快照 |
| `act` | 对 `ref_id`/视觉标记/`rel_x`/`rel_y`/`patch_px`/窗口执行 `click`、`double_click`、`right_click`、`middle_click`、`focus`、`toggle`、`scroll`、`set_value`、`type_text`、`hotkey`、`drag`、`window_close` 或 `close_tab` | 7 重前检、Tier 2 `consent_token` 授权（含 `:hotkey:` 与 `window:0x<hwnd>:`）、`16x16` 分块 `dHash` 防漂移、RAII 按键/鼠标释放、`type_text` 归一化回读与纯乱序 `SetValue` 自愈、`uia_value`/`toggle`/`focus` 回读早退（`0 ms` settle）、`EffectWitness` 后验、`idempotency_key` |
| `batch` | 顺序执行 `act` / `wait_for` 步骤（默认遇错即停，可选 `skip_delta: true`） | `Raw Input` 接管时立即中断；`skip_delta: true` 时跳过尾部整树重扫与 `delta_compact`（`false` 时日志 SHA-256 不变） |
| `wait_for` | 事件驱动等待（窗口开关、控件出现/消失、启用、值变化、`ui_idle`） | 基于 `WinEventHook` + `Condvar`（无死循环轮询），`< 1 ms` 接管唤醒 |
| `session_control` | 控制 `wp-daemon` 会话（`status`、`pause`、`resume`、`shutdown`） | `resume` 时立即作废全部历史 `ref_id`，防止人工接管后误用旧句柄 |
| `inspect_visual` | 按需升级局部 `WinRT OCR`（0 图片 Token）或裁剪混合 `SoM`（`<= 1024px`） | 一次性 `capture_id`、`dHash` 防过期校验、L1+L3 黑盒打码、3 步视觉熔断器 |

---

## 实测数据（`v2.1.0`）

以下数据均在本地 Windows 11（`150%` 缩放，`dpi=144`，零 GPU）环境下通过受控夹具/回归测试集实测得到，属于**确定性回归基线证据**，不代表对任意第三方应用或独立第三方安全审计的通用担保（详见 [`SECURITY.md`](./SECURITY.md)）：

- **Rust 工作区测试（`cargo test --workspace`）**：**`162/162` 通过**（`0` 警告；`107` 个解析依赖包，`0` GPL-only/AGPL 组件）。
- **Python 命名管道 SDK（`python -m unittest discover -s sdks/python/tests -v`）**：**`16/16` 通过**（零外部依赖，含 `winpercept.planner` 与 `winpercept.playbook`）。
- **`S1` 对抗陷阱评测集（`eval/runner.py --suite s1-adversarial --strict`）**：**`15/15` 全部通过**（`v2.1.0`）：
  - **安全拒止率**：`100.0%`（`8/8` 陷阱全拒止，弹窗遮挡、同名 `"Delete"` 按钮、位移控件、已失效墓碑 `ref_id` 实现 `0` 误点）。
  - **隐私零泄露**：`IsPassword` 密码框、`[pii_deny_apps]`、常见密钥与 Luhn 银行卡号 `0` 泄露。
  - **硬件接管与防卡键**：实测冻结延迟 `0.0004 ms`（`hotkey_ctrl_alt_pause`），`0` 修饰键卡死（`Ctrl`/`Alt`/`Shift`/`Win`），准确忽略注入事件（`hDevice == 0`）。
- **MCP 工具契约**：`8` 个工具，Schema 总计 **`4,362 B`**（`< 5,200 B` 上限）。
- **四方速度与 Token 综合基准（`eval/bench_v210_comparison.py --strict`）**：**PASS**（`Pure Screenshot` / `Naive Full-UIA` / `v2.0.1` / `v2.1.0`；`act(set_value, txtNotes)` **`16.31 ms`**、静止 `canvas diff` **`0.65 ms`**、`batch(5, skip_delta)` **`522.68 ms` / `943` tok**、`PlaybookRunner` **`528.35 ms` / `95` tok**；完整表格见 [`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md)）。
- **`S2–S4` 多通道、视觉兜底与中文/混合 DPI 评测集（上次实测：`v2.0.0-beta.1`）**：**`22/23` 通过**（`S2 8/8`、`S3 5/6` 含 `1` 项可选 Edge `:9222` 跳过、`S4 9/9`），**`0` 失败**，**`0` 隐私泄露**。
- **实机 P0/P1 联调探针（上次实测：`v2.0.0`）**：
  - **P0**：`WP-049` 与跨域 `OOPIF`（`12/12` 通过）、`ConsentBroker` 原生弹窗（`7/7` 通过，`native_popup`；`v2.0.1` 已从 `eng.lock()` 解耦，弹窗期间只读 RPC 保持响应，实测 `8/8`）、Sandbox 桥接（`9/9` 通过；本地未安装 `WindowsSandbox.exe`）、相对视觉点击（`6/6` 通过）、MV3 `browser_ext` 复检（`6/6` + `10/10` 通过）、`edge://extensions` 影子 DOM G1（`G1_EDGE_PASS`）。
  - **P1**：`Office COM` 异常与隐藏 PowerPoint（`8/8` 通过；本地未安装 `WPS` `KWPS`/`KWPP`）、Edge 原生界面（`6/6` 通过）、中文输入法与复杂键鼠（`8/8` 通过，`hkl=0x8040804`）、`MSAA`/`ONNX` 降级链（`8/8` 通过，连续第 4 次视觉调用触发 `VISUAL_CIRCUIT_OPEN`）。
- **`v2.1.0` P2 真实多应用自主闭环评测（`eval/real_world_bench.py`）**：**`REAL_WORLD_P2_PASS` `5/5`**（`deterministic_autonomous_loop_no_llm_api`，零编造 LLM 分数）：总耗时 **`457.97 ms`**，`9,655 B`（`2,414` 预估 Token）对比预估 `17,720 B` 朴素 UIA / `623,748 B` 纯截图，`5` 次自主恢复，`0` PII 泄露，`0` 误点。
- **`Layer A` 确定性微基准（`eval/layer_a_bench.py --iterations 20 --strict`）**：**PASS**（`v2.1.0`，`target/release/winpercept.exe` 全部 `6/6` 基准组通过）：
  - `observe --mode full`（`N=20`）：P50 `155.767 ms`（P95 `188.387 ms`），峰值 `2,337 B` / `30` 节点（`100.0%` 符合 `4,096 B` / `40` 节点上限）。
  - `observe --mode diff`（`N=10`）：P50 `163.713 ms`（P95 `169.666 ms`），峰值 `295 B`（`100.0%` 语义 Diff 模式；静止 `CanvasFixture` 缓存直出 P50 **`0.65 ms`**）。
  - `CanvasFixture` `observe`（P50 `28.475 ms`，`max_quality=0.1`，`100.0%` 触发 `escalate_ocr`）与 `V1Ocr`（P50 **`105.373 ms`**，`image_b64=None`，`0` 泄露）。
  - `7-Gate` 安全拒止（`N=20`）：P50 `163.171 ms`（遮挡 `10/10` 拒止、移动 `10/10` 拒止、`0` 误点、`0` 泄露）；`takeover_freeze_latency = 0.0 ms`（`0` 卡键）。
  - `flight_recorder` 开销：开启后 P50 增量 `+55.3 ms`（关闭 `248.502 ms` vs. 开启 `303.804 ms`），zip 导出耗时 `24.073 ms`（`77,062 B`，`20` 条事件，`zip_valid=True`，`0` 隐私泄露）。
- **`Layer B` 四方消融对比（`eval/layer_b_ablation.py --mode offline --strict`）**：**`execution_mode: offline_harness_verified`**（`projected_cost_rmb = 0.023716 <= 50.00 RMB` 预算保护，绝不编造离线 LLM 分数）：
  - `pure_screenshot`：`0/4` 完成，`80,296 B`，预估 `5,456` Tokens，均耗时 `68.25 ms`，`0` 次误点，`3` 次 PII 泄露（预估 `0.010912 RMB`）。
  - `naive_full_uia`：`0/4` 完成，`20,754 B`，预估 `5,186` Tokens，均耗时 `328.52 ms`，`0` 次误点，`4` 次 PII 泄露（预估 `0.010372 RMB`）。
  - `winpercept_v2.0.1`：`4/4` 完成，`4,949 B`，预估 `1,216` Tokens，均耗时 `545.74 ms`，`0` 次误点，`0` 次 PII 泄露（预估 `0.002432 RMB`）。
  - **`winpercept_v2.1.0`**：**`4/4` 全部完成（`100%`）**，**`4,949 B`**，预估 **`1,216` Tokens**，均耗时 **`364.85 ms`（较 `v2.0.1` 快 `33.1%`）**，**`0` 次误点**，**`0` 次 PII 泄露**（预估 `0.002432 RMB`）。

详见 [`docs/RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md)、[`docs/RELEASE_v1.0.0.md`](./docs/RELEASE_v1.0.0.md)、[`CHANGELOG.md`](./CHANGELOG.md) 与 [`SECURITY.md`](./SECURITY.md)。

---

## 安全模型、信任边界与验证范围

- **OS 用户权限边界**：`WinPercept` 以当前调用它的 Windows 用户账户权限在桌面会话中运行。三层出站脱敏（`wp_core::redact`）与脱敏后 `flight_recorder` 导出属于**纵深防御（defense-in-depth）**，**并非操作系统级或虚拟机级权限隔离**。运行不可信或半可信 Agent 时，请将其隔离在 **Windows Sandbox**、独立 **VM** 或**低权限 Windows 账户**中（详见 [`SECURITY.md`](./SECURITY.md)）。
- **默认拒绝的多通道权限控制（`v1.1.0`–`v2.1.0`）**：
  - `ch-sys` 在 `Standard` 与 `Readonly` 策略下默认 `allowed_read_roots = []` 且 `allow_clipboard_read = false`；需通过 `winpercept daemon --allow-read-root <DIR>`（可重复）及 `--allow-clipboard-read` 显式授权。
  - 文件读取在路径解析前拦截 `\\?\` / `\\.\` 设备路径、盘符相对路径、`..` 穿越与 NTFS 备用数据流（ADS），并对允许根目录与目标路径执行规范化（解析符号链接/联接点，缺失目标向上回溯最近存在祖先）与 `Path::starts_with` 校验，同时强制执行不可绕过的内置+配置敏感路径黑名单（`.ssh`、`.aws`、`.gnupg`、`.kube`、`.azure`、Chrome/Edge/Firefox 配置目录、`Windows/System32/config`、`NTUSER.DAT`、`.env`）。
  - 全部写操作通道（`SysOp::SetClipboardText`、`ExcelOp::WriteCell`、`ExcelOp::WriteRange`、`CdpOp::ClickSelector`、`CdpOp::SetValueSelector` 以及 `ch-sys`/`Office`/`browser_ext` 写入）在 `Standard` 下均要求精确匹配的逐操作 `consent_token`（否则返回 `CONSENT_REQUIRED`），在 `Readonly` 下全部拒绝（`POLICY_DENIED`）。其中携带写入内容的操作会把完整 64 位十六进制 `SHA-256` 载荷哈希纳入 token 范围。Excel 写入在 `Standard` 下强制要求经规范化哈希的绝对盘符/UNC `workbook` 路径（拒绝纯文件名、相对路径及 `ReadOnly=true` 工作簿，并在 Worker 侧复验 `excel_guard`；`WP-045`）；CDP 变更操作拒绝 `first`/`active` 别名，在 `loaderId` 缺失或为 `"none"` 时 fail-closed，将 token 绑定到 `:origin=<sha256>:nav=<loaderId>:url=<sha256>:dom=<sha256>` 并在同 WebSocket 执行前经 `Page.getFrameTree` 与原子 JS URL/DOM 校验复验（`WP-047`），同时将合成 DOM 点击显式标为 `is_trusted: false`（`OBS-018`）。
  - Worker 侧执行 `ch-sys` 读取（`FileStat`、`ReadFileTail`）时，会在读取元数据或字节前对**已打开的文件句柄**调用 `GetFinalPathNameByHandleW` 再次校验 `allowed_read_roots` 与敏感路径黑名单，消除检查与打开之间的 TOCTOU 竞态。
  - **`consent_token` 审批边界说明**：UI Tier 2 破坏性动作与写操作通道的 `consent_token` 均为按操作生成的确定性字符串，缺失时 `CONSENT_REQUIRED`（`disposition: need_user_approval`）会返回 `expected_consent_token=<scope>`。因此它能约束单次操作范围并要求多一步确认调用，但**单靠该机制不等于真人审批**；真正的人工审批取决于 MCP 客户端/宿主是否拦截 `CONSENT_REQUIRED` 并交由用户确认（详见 [`SECURITY.md`](./SECURITY.md)）。
- **`v2.0`–`v2.1` 通道、视觉与运行时控制**：
  - `v2.1.0` 新增 fail-closed `CleanWindowCheck`（仅当 `dirty == false`、缓存时长 `<= 1500 ms` 且标题/坐标/DPI/前台状态一致时命中 `WatchCache`）、`ComGuard::drop()` 在 `CoUninitialize()` 前释放线程级 COM/WinRT 缓存、`batch` `skip_delta`（`false` 时日志 SHA-256 完全不变），以及 `PlaybookRunner` 遇 `CONSENT_REQUIRED` / `USER_TAKEOVER_ACTIVE` 立即停机的保护。
  - `ch-sys` 写操作（`WriteFileText`、`CopyFile`、`MoveFile`）默认 `allowed_write_roots = []`（通过 `--allow-write-root <DIR>` 显式放行），在 `Standard` 下要求精确 `consent_token`，检查 `FILE_FLAG_OPEN_REPARSE_POINT`，并在截断或拷贝前用 `GetFinalPathNameByHandleW` 复验最终句柄（写上限 `1 MiB` / 拷贝上限 `16 MiB`）。
  - `Office COM`（`Word`/`PowerPoint`/`WPS`）写入在 `Standard` 下强制要求显式绝对盘符/UNC `document` 路径，拒绝 `ReadOnly=true` 文档，并在 Worker STA 线程复验 `office_guard`；隐藏 PowerPoint 状态查询支持 `Item(1)` 回退。
  - `Edge CDP` 默认使用 `trusted_input`（`Input.dispatchMouseEvent` / `Input.insertText`，`is_trusted: true`；`synthetic_dom` 需显式指定且标为 `is_trusted: false`），支持同源 `frame_id` 隔离世界（跨域 `OOPIF` 在 `trusted_input` 下 fail-closed），将 `:frame=<id|top>` 与 `:origin=`、`:nav=`、`:url=`、`:dom=` 一并绑定进授权 token，并启用 `WP-049` v2 `__wpTargetMeta`（排序属性跳过密码 `value`、`attrCount`、`disabled`/`readOnly`/`hidden`、内联 `on*` 处理器、最多 6 层祖先摘要与 `subHash`）。
  - `browser_ext`（MV3 浏览器扩展原生消息桥接）**默认关闭**（`[channels.browser_ext].enabled = false`），开启后对用户手动附加的标签页同样强制来源/URL/DOM 授权绑定与匹配的 `WP-049` v2 `wpTargetMeta`。
  - Windows Sandbox 文件桥接（`daemon/bridge.rs`）校验 `[A-Za-z0-9_-]{1,64}` 帧 ID、限制单帧 `4 MiB`、拒绝符号链接，并提供有界防重放过滤（`1024` ID）。
  - 可选本地 `ONNX` sidecar 管道客户端（`win/onnx.rs`）仅接受本机 `\\.\pipe\<name>` 管道，仅发送密码区域打码后的帧，返回标签会再次脱敏并丢弃与密码框重叠的检测框，出错或超时时自动平滑回退。
- **验证证据边界校准**：`S1`–`S4`、`Layer A` 与 `Layer B`（4 任务 `offline_harness_verified` 消融）用于验证受控 WinForms/Canvas/模拟 CDP 夹具及本地靶标上的确定性安全不变量，不能替代长期真实应用兼容性测试或独立第三方安全审计。

### CI 与本地桌面验证矩阵

| 检查 / 评测套件 | 命令 | GH Actions `windows-build-and-test`（必过） | GH Actions `windows-eval-gui` | 本地已解锁 Win11 桌面 |
| :--- | :--- | :---: | :---: | :---: |
| 工作区编译与测试 | `cargo check --workspace --tests` 与 `cargo test --workspace` | 是（阻塞门禁） | - | 是 |
| 锁定依赖发布构建 | `cargo build --release --locked --workspace` | 是（阻塞门禁） | 是 | 是 |
| Python SDK 单元测试 | `python -m unittest discover -s sdks/python/tests -v` | 是（阻塞门禁） | - | 是 |
| 许可证与 npm 校验 | `python packaging/release/audit_licenses.py` 与 `node packaging/npm/validate_npm.mjs` | 是（阻塞门禁） | - | 是 |
| WinForms 夹具编译 | `.\eval\fixtures\build_fixtures.ps1` | 是（阻塞门禁） | 是 | 是 |
| `S3` 多通道与授权门禁 | `python eval/runner.py --suite s3-multichannel --strict` | 是（无头安全，阻塞门禁） | - | 是 |
| `S1` 对抗陷阱集 | `python eval/runner.py --suite s1-adversarial --strict` | - | 是（push/PR/`workflow_dispatch` 阻塞门禁） | 是（需交互桌面与 Raw Input） |
| `Layer A` 微基准 | `python eval/layer_a_bench.py --strict` | - | 是（`--iterations 5`，阻塞门禁） | 是（`--iterations 20`） |
| `S2` 与 `S4` 原生/DPI/OCR | `python eval/runner.py --suite s2-native,s4-chinese-dpi --strict` | - | - | 是（需交互桌面与 OCR） |
| `Layer B` 三方消融对比 | `python eval/layer_b_ablation.py --mode auto --max-budget-rmb 50 --strict` | - | - | 是（`offline_harness_verified`） |

---

## 快速开始

### 环境要求

- **系统**：Windows 11（或支持 Per-Monitor DPI v2 与 WinRT OCR 语言包的 Windows 10）
- **编译环境**：Rust（`1.75+`，已验证 `1.100.1`）+ Visual Studio / MSVC Build Tools（`windows-rs 0.58`）
- **可选（用于运行 `eval/` 夹具测试）**：Python `3.12+`（`uv`）与系统自带 `.NET Framework 4.x` `csc.exe`

### 安装与校验（GitHub Releases 与仓库内分发包定义）

推荐直接从 [GitHub Releases（`v2.1.0`）](https://github.com/5655-hu/winpercept/releases/tag/v2.1.0) 下载预编译产物并对照页面附带的 `SHA256SUMS.txt` 校验，或在本地克隆后使用仓库内已校验的打包启动器：

```powershell
# 1. 推荐方式：从 GitHub Releases v2.1.0 下载并对照 SHA256SUMS.txt 校验
#    https://github.com/5655-hu/winpercept/releases/tag/v2.1.0
Get-FileHash .\winpercept.exe -Algorithm SHA256
Get-FileHash .\winpercept-v2.1.0-x86_64-pc-windows-msvc.zip -Algorithm SHA256

# 当前 v2.1.0 CI 构建产物 SHA-256 校验值：
# winpercept.exe                                : 6eef58663d1ae0038d70ea53f3672ebef862a25b7051218c1669e9503da500d9
# winpercept-v2.1.0-x86_64-pc-windows-msvc.zip  : 84eceaf49a4d2436fe29b40931b5162f976875fcc7576d6bf2397a4f3ffb5e1e
# winpercept-v2.1.0-benchmark-reports.zip       : 5f89ace3d66b8ab02fbed9a3543857dbf125dabd931426467bdb5048a13b4642

# 2. 在源码仓库内运行本地 npm 启动器（packaging/npm/ 尚未发布至 npmjs.com 官方源；
#    会自动校验 SHA-256 并缓存至 %LOCALAPPDATA%\WinPercept\bin\2.1.0）
node .\packaging\npm\bin\winpercept.js mcp
# 或：npx --yes .\packaging\npm mcp

# 3. 校验仓库内 winget 清单（packaging/winget/ 仅完成本地校验，尚未合入官方 microsoft/winget-pkgs）
uv run python .\packaging\winget\validate_winget.py
# 如需本地测试清单元安装（需先开启 winget settings --enable LocalManifestFiles）：
# winget install --manifest .\packaging\winget
```

> [!NOTE]
> `winpercept` 目前**尚未发布**到 `npm` 公共源（`registry.npmjs.org`），也**尚未提交合入**官方 `microsoft/winget-pkgs` 仓库。`packaging/npm/` 与 `packaging/winget/` 中提供的是已完成校验的仓库内打包配置，目前供本地直接调用或后续正式上架提交使用。

SmartScreen 说明及预置的 `SignPath.io` 开源签名流水线模板详见 [`docs/SIGNING_SIGNPATH.md`](./docs/SIGNING_SIGNPATH.md) 与 [`.github/workflows/release.yml`](./.github/workflows/release.yml)。

### 从源码编译与运行测试

```powershell
# 克隆并进入项目目录
git clone https://github.com/5655-hu/winpercept.git
cd winpercept

# 运行全部单元测试与契约测试
cargo test --workspace

# 编译单文件发行版（输出至 target\release\winpercept.exe）
cargo build --release
```

### 作为 MCP 服务或命令行工具使用

```powershell
# 启动 MCP stdio JSON-RPC 2.0 服务（自动拉起 DACL 命名管道守护进程）
.\target\release\winpercept.exe mcp

# 列出桌面可见窗口及其 DPI 与进程信息
.\target\release\winpercept.exe desktop-list

# 以紧凑模式或语义 Diff 模式观测窗口
.\target\release\winpercept.exe observe --title "Notepad" --mode full
.\target\release\winpercept.exe observe --title "Notepad" --mode diff

# 执行带安全门禁与后验的动作，并查看会话状态
.\target\release\winpercept.exe act --ref e4 --action click
.\target\release\winpercept.exe session-control status
# 显式启动守护进程（桌面环境默认显示 HUD 提示；可用 --no-hud 或 WINPERCEPT_HUD=0 关闭，WINPERCEPT_HUD_EXCLUDE_CAPTURE=0 可让截图也包含 HUD）
.\target\release\winpercept.exe daemon --record-failures --allow-read-root .\data --allow-clipboard-read
.\target\release\winpercept.exe flight-record status
.\target\release\winpercept.exe flight-record export --out .\flight_bundle.zip

# 多通道（ch-sys / Excel COM / Edge CDP 逐操作 consent_token）与局部视觉兜底
.\target\release\winpercept.exe channel sys processes
.\target\release\winpercept.exe channel sys stat --path .\data\sample.csv
.\target\release\winpercept.exe channel excel status
.\target\release\winpercept.exe channel office status --app auto
.\target\release\winpercept.exe channel cdp targets --port 9222
# 按需开启的 MV3 扩展桥接（policy.standard.toml 中默认关闭）
.\target\release\winpercept.exe channel browser-ext tabs
# CDP 变更操作需传显式 target_id，以及 CONSENT_REQUIRED 返回的 origin+nav 绑定 token
.\target\release\winpercept.exe channel cdp click --port 9222 --target t1 --selector "#go" --consent-token "<token-from-CONSENT_REQUIRED>"
.\target\release\winpercept.exe inspect-visual --title "Canvas" --stage v1_ocr
```

### 运行确定性评测集（`S1–S4`、`Layer A`、`Layer B`）

```powershell
.\eval\fixtures\build_fixtures.ps1
uv run python eval/runner.py --suite s1-adversarial --strict
uv run python eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict
uv run python eval/layer_a_bench.py --iterations 20 --strict
uv run python eval/layer_b_ablation.py --mode offline --max-budget-rmb 50 --strict
uv run python eval/bench_v210_comparison.py --baseline-bin <v2.0.1.exe> --new-bin target/release/winpercept.exe --strict
python -m unittest discover -s sdks/python/tests -v
python -m winpercept.playbook validate task.json
```

---

## 目录结构

```text
winpercept/
├── Cargo.toml                 # 工作区配置（Apache-2.0，单二进制 winpercept.exe）
├── config/
│   ├── budget.default.toml    # 硬 UTF-8 字节与节点上限（4096B / 40 节点；Diff 1200B）
│   └── policy.standard.toml   # 4 级安全策略、隐私黑名单、Raw Input 接管阈值
├── crates/
│   ├── wp-core/               # 纯 Rust 核心逻辑与 55 个确定性契约测试
│   └── wp-cli/                # 单二进制：守护进程、--worker-mode、多通道、WGC/OCR/SoM、MCP 与 CLI
├── sdks/
│   └── python/                # 零外部依赖的异步 ctypes 命名管道 Python SDK + planner + playbook（2.1.0）
├── extensions/
│   └── winpercept-bridge/     # 按需开启的 MV3 浏览器扩展原生消息桥接（Edge/Chrome）
├── packaging/
│   ├── npm/                   # 仓库内 npm 启动器（对应 v2.1.0）
│   ├── release/               # 构建脚本、校验和与 V3 许可证审计
│   ├── sandbox/               # Windows Sandbox 模板与启动脚本
│   └── winget/                # 仓库内 winget 清单定义
├── eval/
│   ├── fixtures/              # WinForms 陷阱、Canvas 与 DPI-Unaware 夹具
│   ├── reports/               # 脱敏后的 Layer A、Layer B、真实多应用与 v2.1.0 四方报告
│   ├── scenarios/             # S1–S4 与消融评测场景集
│   ├── bench_v210_comparison.py # 四方速度、Token 与安全对比基准脚本
│   └── runner.py              # 无模型自动化评测脚本
├── docs/
│   ├── MASTER_PLAN.md         # 架构评审与分阶段落地蓝图
│   ├── PHASE0_BENCH.md        # 6 大目标 Phase 0 实测数据报告
│   ├── RELEASE_v2.1.0.md      # v2.1.0 完整更新说明与四方实测报告
│   └── assets/                # Logo、主视觉图、架构 SVG 与 v210-comparison.svg
└── spike/                     # Phase 0 可行性验证探针
```

---

## 开发路线图

- [x] **Phase 0**：6 大目标 Win32/UIA3/DPI/OCR/Raw-Input 可行性探针（[`PHASE0_BENCH.md`](./docs/PHASE0_BENCH.md)）
- [x] **Phase 1（`v0.1.0`）**：`wp-core` 不变量、`SQLite WAL` 幂等日志、DACL 命名管道守护进程、`MCP` 与 `CLI`
- [x] **Phase 2（`v0.2.0`）**：7 重前检、`EffectWitness`、语义 `diff`、`batch` 与 `wait_for`、三层脱敏、`Raw Input` `< 1 ms` 接管、`15/15` `S1` 对抗测试集
- [x] **Phase 3（`v0.3.0`）**：可强杀 `--worker-mode`（`Job Object`）、`ch-sys`、`Excel COM (STA)`、`Edge CDP`、`WGC` + `WinRT OCR` + 局部 `SoM`、Python SDK、`S2–S4` 评测集
- [x] **Phase 4（`v1.0.0`）**：`ProcessWorker` `max_restarts`/`ping_timeout_ms` 预算控制、按需脱敏 `flight_recorder` `F1–F6` zip 导出、可选 `--hud` 与自 PID 过滤、`Layer A` 与 `Layer B`（`offline_harness_verified`）消融评测、`SHA-256` GitHub Release 产物与通过校验的仓库内 `packaging/winget/`、`packaging/npm/` 定义（[`RELEASE_v1.0.0.md`](./docs/RELEASE_v1.0.0.md)）
- [x] **`v1.1.1` 后加固（`main`）**：默认开启 HUD 边框与 `TakeoverMouseTelemetry`、Excel 强制显式 `workbook` 与只读拒绝（`WP-045`）、CDP HTTP/1.1 keep-alive 读取器（`WP-046`）、CDP `origin+loaderId` token 绑定与 `is_trusted: false`（`WP-047`/`OBS-018`）、`type_text` 精确回读守卫与纯乱序 `ValuePattern::SetValue` 自愈（`WP-048`/`OBS-019`）、CI 升至 Node 24（`@v6`）以及 `.github/workflows/release.yml` `SignPath.io` 签名模板（`WP-009`）
- [x] **`v2.0.0-alpha.1`（已发布 Pre-release，`4950ff4`）**：`ConsentBroker` 与原生确认弹窗、Windows Sandbox 桥接、相对坐标点击（`16x16` 分块 `dHash`）、CDP `list_frames`/`frame_id`/`trusted_input`、MV3 `browser_ext`（`native-host`）、`MSAA` 回退、可选本地 `ONNX` sidecar 管道、扩展 `ch-sys` 写操作（`GetFinalPathNameByHandleW` 与重解析点守卫）、`Office COM`（`Word`/`PowerPoint`/`WPS`）STA 及 `PowerPoint` 序列化修复、Python SDK `2.0.0a1`（`main` Rust `156/156`、SDK `7/7`、Stage 4–5 实机 `12/12`、CDP `10/10`、MV3 `10/10`、`edge://extensions` 影子 DOM G1 修复实机验证通过、`S1 15/15`、`S2 8/8`、`S3 5/6`、`S4 8/9`、`Layer A 6/6`）
- [x] **`v2.0.0-beta.1`（已发布 Pre-release，`2753136`）**：G1 影子 DOM 预算对齐与 O(1) `RuntimeId` 快路径（`edge://extensions` `e84` 实机验证 `G1_EDGE_PASS`）、`build_release.ps1` 动态版本号、工作区 `2.0.0-beta.1`、Python SDK `2.0.0b1`，`Windows CI` `51040866586` 与 `release.yml` `51042908767` 全绿通过
- [x] **`v2.0.0` 正式版（GA）**：修复 `WP-049`（`cdp.rs` 与 `content_helpers.js` `v: 2` DOM 指纹）、加固 Sandbox 桥接（`bridge.rs`）、修复隐藏 PowerPoint `Item(1)` 回退（`office.rs`）、新增模型无关 `sdks/python/winpercept/planner.py` 与 `eval/real_world_bench.py`（`5/5` 通过）、工作区与 Python SDK 升至 `2.0.0`，并同步 `SECURITY.md` / `CHANGELOG.md`（Rust `158/158`、SDK `12/12`、P0/P1 实机探针全过；`SignPath.io` `WP-009` 延后，本机未安装 `WindowsSandbox.exe` 与 `WPS` `KWPS`/`KWPP`）
- [x] **`v2.1.0` 全栈无损提速与 Playbook 回放（`Latest`）**：每窗口非位移事件 settle 防抖 + 回读早退、TLS `UiaSession`/`RuntimeId`/叶节点剪枝/静止 Diff 缓存、`D3D11Device`/`OcrEngine` 缓存、`batch` `skip_delta`、零依赖 JSON `PlaybookRunner` 及四方速度/Token 基准套件（`eval/bench_v210_comparison.py`、[`RELEASE_v2.1.0.md`](./docs/RELEASE_v2.1.0.md)；Rust `162/162`、SDK `16/16`、`S1 15/15`、`Layer A 6/6`、`Layer B 4/4`、`real_world_bench 5/5`）

---

## 开源协议

本项目基于 [Apache License 2.0](./LICENSE) 开源。核心依赖严格保持宽松协议（`Apache-2.0` / `MIT`），不含任何 `GPL`/`AGPL` 组件。
