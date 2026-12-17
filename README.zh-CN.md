<div align="center">

<img src="./docs/assets/logo.jpg" width="128" alt="WinPercept Logo" />

# WinPercept

**纯 Rust 打造的防误点（Fail-Closed）、模型无关 Windows AI 感知运行时。**
默认零截图、结构化通道优先、本地强制字节/节点硬预算、7 重动作前校验，以及亚毫秒级硬件输入接管。

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](./LICENSE)
[![Language: Rust](https://img.shields.io/badge/Rust-2021%20Edition-orange.svg)](./Cargo.toml)
[![Platform: Windows 11](https://img.shields.io/badge/Platform-Windows%2011-0078D4.svg)](#快速开始)
[![Baseline: v0.3.0](https://img.shields.io/badge/Baseline-v0.3.0-2ea44f.svg)](#开发路线图)

[English](./README.md) | **简体中文**

<br />

<img src="./docs/assets/hero.jpg" width="840" alt="WinPercept 运行时概览" />

</div>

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

<div align="center">
  <img src="./docs/assets/safety-takeover.jpg" width="840" alt="WinPercept 7重遮挡校验与亚毫秒级硬件接管" />
  <br />
  <sub><em>左：5 点命中测试拦截同窗浮层遮挡误点；右：物理键鼠 <code>Raw Input</code>（<code>hDevice != 0</code>）在 &lt; 1 ms 内冻结执行流。</em></sub>
</div>

---

## 总体架构

WinPercept 通过可序列化的 `WorkerRequest` / `WorkerResponse` 边界，将纯逻辑安全内核（`wp-core`，零 Win32 调用）与 Windows 执行层（`wp-cli` -> `winpercept.exe`）彻底解耦：

<div align="center">
  <img src="./docs/assets/architecture.svg" width="880" alt="WinPercept 架构图" />
</div>

- **`wp-core`**（[`crates/wp-core/`](./crates/wp-core)）：纯 Rust 不变量底座——三态证据 `Evidence<T>`（`Known | Absent | Unknown`）、五层控件指纹与墓碑 `RefRegistry`、硬 UTF-8 字节/节点编译器（`pack`）、语义 `diff`（`> 60%` 自动重置）、4 级策略引擎 `PolicyEngine`、三层隐私脱敏 `redact`、`TakeoverCore`、视觉凭据与熔断模块 `visual`（`VisualCaptureStore` / `VisualCircuitBreaker` / `dHash`）及 `SQLite WAL` 幂等日志。
- **`wp-cli`**（[`crates/wp-cli/`](./crates/wp-cli)）：单二进制 `winpercept.exe`，集成 `MCP` stdio 服务、CLI 客户端、受 `DACL`（仅 `OW` / `SY`）保护的命名管道守护进程 `wp-daemon`、基于 Windows `JobObject`（`KILL_ON_JOB_CLOSE`）的可强杀 `--worker-mode` 子进程隔离、`WinEventHook` + UIA 事件缓存（3 窗口 LRU）、`Raw Input` + `Ctrl+Alt+Pause` 急停 + `ModifierGuard`、结构化多通道（`ch-sys`、`Excel COM STA`、`Edge CDP` WebSocket），以及 `WGC` + `WinRT OCR` + 局部 `SoM` 视觉兜底。
- **`sdks/python/`**（[`sdks/python/`](./sdks/python)）：零外部依赖的异步 `ctypes` 命名管道 Python SDK（`WinPerceptClient`）。

---

## 正交原语与工具面

WinPercept 对外提供 **8 个紧凑 MCP 工具**（`desktop_list`、`observe`、`query`、`act`、`batch`、`wait_for`、`inspect_visual`、`session_control`），以及结构化多通道子命令（`winpercept channel <sys|excel|cdp>`）：

| 工具 / 命令 | 作用说明 | 安全与预算约束 |
| :--- | :--- | :--- |
| `desktop_list` | 枚举桌面顶层可见窗口（`HWND`、`PID`、DPI 感知、标题） | 自动屏蔽 `[pii_deny_apps]` 敏感标题并脱敏密钥 |
| `observe` | 通过 `UIA3 CacheRequest` 采集窗口全量紧凑快照或语义 `diff` | 硬预算 `<= 4 KB` / `40` 节点（Diff `<= 1.2 KB`）；`quality < 0.25` 时标记 `escalate_ocr` |
| `query` | 在当前快照中按 `role`、`name_contains`、`automation_id`、`interactive_only` 过滤 | 只读查询已提交的 `RefRegistry` 快照 |
| `act` | 对 `ref_id` 执行 `click`、`double_click`、`focus`、`toggle` 或 `set_value` | 7 重前检、Tier 2 `consent_token` 授权、`EffectWitness` 后验、`idempotency_key` |
| `batch` | 顺序执行 `act` / `wait_for` 步骤（默认遇错即停） | `Raw Input` 接管时立即中断并生成有界 `delta_compact` |
| `wait_for` | 事件驱动等待（窗口开关、控件出现/消失、启用、值变化、`ui_idle`） | 基于 `WinEventHook` + `Condvar`（无死循环轮询），`< 1 ms` 接管唤醒 |
| `session_control` | 控制 `wp-daemon` 会话（`status`、`pause`、`resume`、`shutdown`） | `resume` 时立即作废全部历史 `ref_id`，防止人工接管后误用旧句柄 |
| `inspect_visual` | 按需升级局部 `WinRT OCR`（0 图片 Token）或裁剪混合 `SoM`（`<= 1024px`） | 一次性 `capture_id`、`dHash` 防过期校验、L1+L3 黑盒打码、3 步视觉熔断器 |

---

## 实测数据（`v0.3.0`）

以下数据均在本地 Windows 11（`150%` 缩放，`dpi=144`）环境下实测通过：

- **Rust 工作区测试（`cargo test --workspace`）**：**84/84 全部通过**（`43` 个 `wp-core` 契约测试 + `39` 个 `wp-cli` 守护进程/MCP/CLI/多通道/视觉单元测试 + `2` 个 `worker_recovery` Job Object 集成测试，`0` 警告）。
- **Python 命名管道 SDK（`sdks/python/tests/test_sdk.py`）**：**5/5 单元与集成测试** + **50/50** 并发压测全部通过（零外部依赖）。
- **`S1` 对抗陷阱评测集（`eval/runner.py --suite s1-adversarial --strict`）**：**15/15 全部通过**：
  - **安全拒止率**：`100.0%`（弹窗遮挡、同名 `"Delete"` 按钮、位移控件、已失效墓碑 `ref_id` 实现 `0` 误点）。
  - **隐私零泄露**：`IsPassword` 密码框、`[pii_deny_apps]` 隐私软件、常见密钥与 Luhn 银行卡号 `0` 泄露。
  - **硬件接管与防卡键**：实测冻结延迟 `0.0005 ms`，`0` 修饰键卡死（`Ctrl`/`Alt`/`Shift`/`Win`），准确忽略注入鼠标事件（`hDevice == 0`）。
  - **混合 DPI 与并发**：`DpiUnawareFixture.exe` 在 `150%` 缩放下命中偏移 `<= 1 px`，并发 `session_control` 快速通道 `< 1 ms`。
- **`S2–S4` 多通道、视觉兜底与国产/混合 DPI 评测集（`eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict`）**：**19/20 通过**（仅 `1` 项可选 Edge `:9222` 探针在未开调试端口时跳过，`0` 失败）：
  - **`S2` 原生 + `ch-sys`**：进程枚举、CSV 尾部读取、只读剪贴板、`observe`（`full` + `diff`）、`act` + `wait_for`。
  - **`S3` 多通道**：回环 Mock CDP WebSocket（`targets`/`observe`/`set-value`/`click`）、未连接报错 `CDP_UNAVAILABLE` 及 `Excel COM`（`STA` 线程 + `RPC_E_CALL_REJECTED` -> `EXCEL_EDIT_MODE`）。
  - **`S4` 视觉 + 中文 + 混合 DPI**：`CanvasFixture`（`quality < 0.25` -> `V1Ocr` 中英双语零泄露提取、未授权视觉模型时 `V2Som` 自动降级、`<= 1024px` PNG 密码框 `(0,0,0)` 纯黑打码、`visual_act` 点击后 `roi_dhash_changed` 验证、重放报 `CAPTURE_STALE`、3 步触发 `VISUAL_CIRCUIT_OPEN`）、`DpiUnawareFixture` 坐标映射，以及本地微信只读 `V1Ocr` 实测（`35` 处识别标记、`0` 图片外发）。

---

## 快速开始

### 环境要求

- **系统**：Windows 11（或支持 Per-Monitor DPI v2 与 WinRT OCR 语言包的 Windows 10）
- **编译环境**：Rust（`1.75+`，已验证 `1.100.1`）+ Visual Studio / MSVC Build Tools（`windows-rs 0.58`）
- **可选（用于运行 `eval/` 夹具测试）**：Python `3.12+`（`uv`）与系统自带 `.NET Framework 4.x` `csc.exe`

### 编译与运行测试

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
# 多通道（ch-sys / Excel COM / Edge CDP）与局部视觉兜底
.\target\release\winpercept.exe channel sys processes
.\target\release\winpercept.exe channel excel status
.\target\release\winpercept.exe channel cdp targets --port 9222
.\target\release\winpercept.exe inspect-visual --title "Canvas" --stage v1_ocr
```

### 运行确定性评测集（`S1–S4`）

```powershell
.\eval\fixtures\build_fixtures.ps1
uv run python eval/runner.py --suite s1-adversarial --strict
uv run python eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi --strict
python -m unittest discover -s sdks/python/tests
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
│   ├── wp-core/               # 纯 Rust 核心逻辑与 43 个确定性契约测试
│   └── wp-cli/                # 单二进制：守护进程、--worker-mode、多通道、WGC/OCR/SoM、MCP 与 CLI
├── sdks/
│   └── python/                # 零外部依赖的异步 ctypes 命名管道 Python SDK
├── eval/
│   ├── fixtures/              # WinForms 陷阱、Canvas 与 DPI-Unaware 夹具
│   ├── scenarios/             # S1–S4 评测场景集
│   └── runner.py              # 无模型自动化评测脚本
├── docs/
│   ├── MASTER_PLAN.md         # 架构评审与分阶段落地蓝图
│   ├── PHASE0_BENCH.md        # 6 大目标 Phase 0 实测数据报告
│   └── assets/                # Logo、主视觉图与架构矢量图
└── spike/                     # Phase 0 可行性验证探针
```

---

## 开发路线图

- [x] **Phase 0**：6 大目标 Win32/UIA3/DPI/OCR/Raw-Input 可行性探针（[`PHASE0_BENCH.md`](./docs/PHASE0_BENCH.md)）
- [x] **Phase 1（`v0.1.0`）**：`wp-core` 不变量、`SQLite WAL` 幂等日志、DACL 命名管道守护进程、`MCP` 与 `CLI`
- [x] **Phase 2（`v0.2.0`）**：7 重前检、`EffectWitness`、语义 `diff`、`batch` 与 `wait_for`、三层脱敏、`Raw Input` `< 1 ms` 接管、`15/15` `S1` 对抗测试集
- [x] **Phase 3（`v0.3.0`）**：可强杀 `--worker-mode`（`Job Object`）、`ch-sys`、`Excel COM (STA)`、`Edge CDP`、`WGC` + `WinRT OCR` + 局部 `SoM`、Python SDK、`S2–S4` 评测集
- [ ] **Phase 4（`v1.0.0`）**：脱敏飞行黑匣子 `F1–F6`、可选 `--hud` 状态角标、三方消融对比评测、GitHub Release 与 `winget` / `npx` 打包

---

## 开源协议

本项目基于 [Apache License 2.0](./LICENSE) 开源。核心依赖严格保持宽松协议（`Apache-2.0` / `MIT`），不含任何 `GPL`/`AGPL` 组件。
