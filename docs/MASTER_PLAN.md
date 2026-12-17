# Windows AI Perception Runtime — 3-Stage PMP Review & Integrated Execution Plan
# Windows AI 感知运行时 — 三阶段方案评审与整合落地执行计划

> [!NOTE]
> **Status（文档状态）**: Revised & Finalized (`v2`) — Incorporates all accepted Win32/concurrency fixes and solo-scope refinements. Ready for your review and approval before creating project folders or writing Phase 0 code.
>
> **文档状态**：已修订定稿（`v2`）—— 已吸收全部确认的 Win32/并发修正与单人工程收敛项。等待你审阅并批准后，再创建项目目录并启动 `Phase 0`。

---

## 0. Locked Evaluation Yardstick（已锁定的项目目标与评判标尺）

- **Core Goal（项目核心目标）**: Launch on GitHub as a standout flagship project, **must reach `v1.0` graduation（必须结项）**, competition-ready, and deliver real practical utility.
- **Team & Schedule（人力与工期）**: **1 solo developer（单人开发）**, **no fixed calendar deadline（无固定期限）**.
- **Hard Veto Rules（硬性限制 / 一票否决项）**:
  - **`V1` No Core Rewrite（禁止核心重写两遍）**: Single core language from Day 1 — **`Rust` core (`windows-rs`) + `Python` eval/SDK**. Any plan forcing 1 person to write a `Python` core and rewrite it in `C#`/`Rust` later triggers a hard veto.
  - **`V2` Zero GPU & Zero Mandatory Paid `VLM（视觉大模型）`**: Must run on a normal Windows 11 laptop using built-in `WinRT OCR` and cheap/text-only `LLM（大语言模型）` by default.
  - **`V3` Clean Permissive License（纯宽松开源许可）**: Core must be 100% `Apache-2.0` or `MIT`; strictly **zero `AGPL`/`GPL`/non-OSI** dependencies.
  - **`V4` Strictly Model-Agnostic（严格模型无关）**: No built-in LLM planner, chat UI, or vendor lock-in.
- **Target `v1.0` Practical Scope（`v1.0` 实用覆盖范围）**: Native Windows 11 apps + `Edge/Chrome (CDP)` + 1 high-frequency Office/File shortcut (`Excel COM` / local file) + 1–2 Chinese or opaque apps (e.g., WeChat / `WPS` or Canvas fixture via `WinRT OCR`).
- **Evaluation Priority Weights（评判优先级权重，满分 100）**:
  1. Differentiation & GitHub/Competition Impact（差异化与 GitHub/参赛卖点）: **35%**
  2. Fail-Closed Safety & Reliability（安全防误点与可靠性）: **30%**
  3. Solo Finishability & Engineering Executability（单人可结项性与工程落地性）: **20%**
  4. Real-World Practical Utility（日常实用覆盖）: **15%**

---

## Stage 1: Independent Audit & Mine-Clearing（阶段一：独立审查与排雷）

### Overview Scorecard（四份方案综合评分总览）

| Proposal（方案） | Source File（源文件） | Veto Status（红线审查） | Diff/Comp `35%` | Safety `30%` | Solo Finish `20%` | Practical `15%` | **Weighted Score（总分）** |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **A. `WinSense`** | [WinSense感知运行时-全部汇总.md](file:///c:/Users/Lenovo/Desktop/GGGG/WinSense%E6%84%9F%E7%9F%A5%E8%BF%90%E8%A1%8C%E6%97%B6-%E5%85%A8%E9%83%A8%E6%B1%87%E6%80%BB.md) | ⚠️ **V1 Vetoed** | 74 | 88 | 52 | 64 | **72 / 100** |
| **B. `WinPercept`** | [DESIGN.md](file:///c:/Users/Lenovo/Desktop/GGGG/winpercept/DESIGN.md) | ✅ **Pass All** | 92 | 91 | 74 | 80 | **86 / 100** |
| **C. `WinSight`** | [winsight_runtime.md](file:///c:/Users/Lenovo/Desktop/GGGG/winsight_runtime.md) | ✅ **Pass All** | 87 | 83 | 76 | 90 | **84 / 100** |
| **D. `WinPerception v0.1`** | [模型无关的Windows-AI感知运行时设计方案-v0.1.md](file:///c:/Users/Lenovo/Desktop/GGGG/%E6%A8%A1%E5%9E%8B%E6%97%A0%E5%85%B3%E7%9A%84Windows-AI%E6%84%9F%E7%9F%A5%E8%BF%90%E8%A1%8C%E6%97%B6%E8%AE%BE%E8%AE%A1%E6%96%B9%E6%A1%88-v0.1.md) | ⚠️ **V1 Vetoed** | 66 | 87 | 55 | 65 | **70 / 100** |

---

### Proposal A: `WinSense` — [WinSense感知运行时-全部汇总.md](file:///c:/Users/Lenovo/Desktop/GGGG/WinSense%E6%84%9F%E7%9F%A5%E8%BF%90%E8%A1%8C%E6%97%B6-%E5%85%A8%E9%83%A8%E6%B1%87%E6%80%BB.md)

#### 1. Core Highlights（核心亮点）
1. **Out-of-process `Broker / Provider Worker（代理与提供者隔离进程）` architecture**: Windows `UIA（用户界面自动化）` and `COM（组件对象模型）` calls frequently hang on frozen apps. Isolating providers into timeout-bounded, killable workers ensures a frozen target app never locks up the main runtime.

> **1. 进程级隔离的 `Broker / Provider Worker` 架构**：Windows 的用户界面自动化（UIA）和组件对象模型（COM）调用在目标软件卡死时极易挂起。将采集器隔离为可超时、可强杀的子进程，能保证单个卡死软件绝不拖死主服务。

2. **Ultra-disciplined protocol & truth hygiene**: Shrinks `MCP（模型上下文协议）` to just 6 tools, uses hard `byte budgets（字节硬预算）` (`<= 2KB` observe, `<= 768B` act), elevates `UNKNOWN` as a legitimate outcome instead of faking success, and defines `model_roundtrips_per_task` as the top cost KPI. Its GitHub audit also caught 12 hallucinated repo names from LLM brainstorming (Section 6.3).

> **2. 极度克制的协议与真实性纪律**：将模型上下文协议（MCP）收敛到 6 个工具，采用本地字节硬预算（`observe <= 2KB`、`act <= 768B`），把 `UNKNOWN` 确立为合法结果以防谎报成功，并以 `model_roundtrips_per_task` 作为头号成本指标；其 GitHub 核验还清除了 12 个模型编造的假仓库名（第 6.3 节）。

#### 2. Flaws, Risks & Hard-Veto Violations（漏洞与风险）
- **Hard Veto Violation (`V1`)**: Section 10.11 chooses a `Python` spike followed by a `C#/.NET 8` long-term core and explicitly rejects `Rust` ("不要一开始上 Rust"). This violates `V1` and puts a solo developer into a two-language rewrite trap.
- **Heavy bloat, thin implementation specs**: More than half of the 1,648-line document is multi-model debate logs (`#34–#85`). Section 10.12 only lists abstract type names (`AppKey`, `Snapshot`) with **zero implementable pseudocode** for tree pruning, hit-testing, or diffing.
- **Missing schedule & budget (`【信息缺失，需补充】`)**: Section 10.14 lists phases `P0–P5` with **zero effort/time estimates** and **zero monetary budget**.
- **Solo scope underestimation**: Requires building 3 SDKs (`Python`, `TypeScript`, `C#`), a local trusted confirmation UI, SBOM, and Windows installer, while cutting `COM` adapters from MVP and leaving local `OCR` engine selection and Chinese desktop app support vague.
- **Over-rigid `expect` rule**: Claiming "no postcondition, no execution" (Section 9.2) breaks exploratory clicks where the caller does not know the exact next UI state yet.

> - **触发硬性红线（`V1`）**：第 10.11 节明确要求先写 `Python` 尖刺再转 `C#/.NET 8` 长期核心，并排斥 `Rust`，直接违背 `V1` 且会把单人开发者拖进双语言重写陷阱。
> - **过程冗余但落地细节薄弱**：1,648 行中大半是 17 个模型的评审过程流水账；第 10.12 节只列了抽象类名，缺乏裁剪、命中测试、Diff 的可执行伪代码。
> - **工期与资金预算缺失（`【信息缺失，需补充】`）**：第 10.14 节把路线拆为 `P0–P5`，但完全没有给出任何耗时估算和资金预算。
> - **单人工作量严重低估且实用性滞后**：同时要求交付三语言 SDK、本地可信弹窗 UI、SBOM 和安装包，却把 `COM` 通道从 MVP 砍掉，对本地 `OCR` 引擎和国产软件也没落到具体方案。
> - **`expect` 约束过死**：第 9.2 节要求“无后置条件不执行”，会导致探索型点击无法推进。

#### 3. Composite Score（综合评分）: **72 / 100** *(⚠️ V1 Vetoed)*
Strong safety thinking (`88`) and killable worker design, but disqualified as a primary blueprint by the `V1` Python-to-C# rewrite violation (`52` solo finishability), missing effort estimates, lack of runnable pseudocode, and delayed practical channels (`64`).

> 安全理念（`88`）和可杀 Worker 架构很扎实，但因触发 `V1` 双语言重写红线（单人可结项性仅 `52`）、缺失耗时估算与落地伪代码、且实用通道后置（`64`），不能作为主蓝图直接采用，只宜吸收其精华模块。

---

### Proposal B: `WinPercept` — [DESIGN.md](file:///c:/Users/Lenovo/Desktop/GGGG/winpercept/DESIGN.md)

#### 1. Core Highlights（核心亮点）
1. **Directly implementable fail-closed core**: Provides concrete `Rust` structs and executable pseudocode for `Evidence<T>` (`Known | Absent | Unknown`), 5-tier `ElementFingerprint` with **tombstoned non-recycled `ref_id`s**, a 7-gate pre-action verifier (5-point hit-test + 2-sample geometry stability + `UIPI（用户界面特权隔离）` check), `uia_quality_score < 0.25` auto-escalation, and `EffectWitness`.

> **1. 可直接落代码的强安全内核**：给出了完整的 `Rust` 结构体与可执行伪代码，覆盖三态证据 `Evidence<T>`（已知/缺失/未知）、五层控件指纹与**永不复用的墓碑 `ref_id`**、七重动作前校验（五点命中测试 + 双采样防抖 + 用户界面特权隔离 `UIPI` 检查）、`uia_quality_score < 0.25` 自动升级与 `EffectWitness` 后验。

2. **Highest GitHub & competition credibility**: Grounded in GitHub API-verified prior art (`[FACT]`/`[EST]`/`[REC]` strictly separated), a two-layer evaluation framework (`Layer A` deterministic CI fixtures + `Layer B` 3-tier model `WindowsAgentArena`), a 6-bucket `F1–F6` failure-replay flywheel, and a crisp 3-act live competition demo script.

> **2. 最高的 GitHub 与参赛说服力**：竞品调研经 GitHub API 实地核验，严格区分事实/估算/建议；设计了双层评测体系（无模型确定性 CI 夹具 + 三档模型 `WindowsAgentArena`）、`F1–F6` 六类失败回放飞轮，以及极具冲击力的三幕式 3 分钟答辩剧本。

#### 2. Flaws, Risks & Hard-Veto Violations（漏洞与风险）
- **Hard Veto Check**: ✅ Passes all 4 vetoes (`V1`–`V4`).
- **Severe solo scope bloat**: Estimates **10–14 weeks** for 1 developer to build **9 Rust crates** (including `wp-ffi` C ABI DLL), Python + TypeScript SDKs, 4 distribution channels (`winget`/`scoop`/`npx`/`uvx`), Authenticode signing, 4 custom fixture apps, AND a 3-model `WindowsAgentArena` VM benchmark. For 1 solo dev, this easily stretches to 25+ weeks if not ruthlessly pruned.
- **Self-contradiction on Phase 0**: Section 17.4 stresses running a 3–5 day spike before writing MCP code, yet line 1338 marks *"Phase 0 Spike (Locked): Skipped"*—undermining its own #1 risk control.
- **Chinese desktop app & IME blind spot**: Suites `S1–S5` focus on Western/standard apps; **WeChat, `WPS`, DingTalk, and Chinese `IME（输入法）` quirks are completely absent**, weakening real daily utility in China.
- **In-process COM hang risk**: Uses an in-process `MTA（多线程套间）` worker pool inside `winperceptd`; if a third-party Windows `COM`/`UIA` provider deadlocks inside kernel/RPC wait, threads can leak rather than being cleanly killed like `WinSense`'s out-of-process worker.
- **Missing monetary budget (`【信息缺失，需补充】`)**: Proposes **Authenticode signing** (`Azure Trusted Signing` / `SignPath`) and **3-tier cloud LLM / VM benchmark runs** without listing actual cost estimates.

> - **红线审查**：✅ 全部通过四条硬性限制（`V1`–`V4`）。
> - **单人工作量严重膨胀**：估算 1 人 10–14 周做完 **9 个 Rust Crate**（含 C ABI 动态库）、双语言 SDK、四种打包渠道、代码签名、4 个自研夹具和三模型 `WindowsAgentArena` 虚拟机评测。如果不做大幅裁剪，单人极易拖到 25 周以上。
> - **Phase 0 自相矛盾**：第 17.4 节强调先做 3–5 天技术尖刺，但第 1338 行却记录“跳过 Phase 0”，违背了自身最核心的风险前置原则。
> - **国产软件与中文输入法盲区**：五个测试集完全围绕海外/标准软件，缺少微信、`WPS`、中文输入法（IME）场景，削弱国内日常实用性和本土参赛表现。
> - **进程内 COM 卡死隐患**：把 `UIA`/`COM` 放在守护进程内部的多线程套间（MTA）线程池中，遇到顽固卡死软件时无法像 `WinSense` 那样直接强杀子进程回收资源。
> - **资金预算缺失（`【信息缺失，需补充】`）**：提到代码签名证书（Authenticode）和三模型云端评测，但完全未估算金钱成本。

#### 3. Composite Score（综合评分）: **86 / 100** *(✅ Passes All Vetoes — Best Architectural Foundation)*
Top scores in Differentiation/Competition (`92`) and Safety (`91`) with ready-to-code Rust architecture. Main deduction is solo over-scoping (`74`) and missing Chinese desktop apps (`80`), both easy to fix during Stage 2/3 integration.

> 在差异化与参赛卖点（`92`）和安全防误点（`91`）两项权重最高的维度均拿第一，且 `Rust` 工程蓝图可直接落地。主要扣分点是单人范围过宽（`74`）和缺少国产软件覆盖（`80`），这两点可以在融合阶段通过裁剪和补齐解决。

---

### Proposal C: `WinSight` — [winsight_runtime.md](file:///c:/Users/Lenovo/Desktop/GGGG/winsight_runtime.md)

#### 1. Core Highlights（核心亮点）
1. **Best-in-class human takeover & Windows ergonomics**: Uses Win32 `Raw Input（原生硬件输入）` (`LLMHF_INJECTED` flag) to distinguish real human mouse/keyboard movement from injected input—freezing the agent in `< 50ms`—paired with Job-Object crash-safe modifier `KEYUP` recovery (never leaves `Ctrl`/`Alt` stuck) and a lightweight translucent status HUD.

> **1. 顶级的用户接管与 Windows 交互体验**：通过 Win32 原生硬件输入（Raw Input）的 `LLMHF_INJECTED` 标志区分真人键鼠与程序注入，实现 `< 50ms` 瞬间冻结交权；搭配 Job Object 崩溃自动释放 `Ctrl`/`Alt` 修饰键（杜绝卡键）与极简屏幕状态角标，非常适合比赛现场实演。

2. **Sharpest practical focus on Chinese real-world Windows apps**: Explicitly puts **WeChat Desktop, `WPS`, legacy `Qt/MFC`, and mixed `100% + 150%` DPI** into its core torture test suite, plus `skeleton + drill-down` pruning and a clear `ErrorDisposition` enum (`SafeRetry` / `InspectBeforeRetry` / `UserTakeover` / `FallbackVisual`) that tells calling agents exactly how to react.

> **2. 最接地气的国产桌面软件覆盖**：把微信桌面版、`WPS`、老旧 `Qt/MFC` 和混合 DPI（`100% + 150%`）直接列为核心折磨测试集，并结合“骨架+下钻”裁剪和清晰的 `ErrorDisposition` 处置枚举，直接指导上层 Agent 决策。

#### 2. Flaws, Risks & Hard-Veto Violations（漏洞与风险）
- **Hard Veto Check**: ✅ Passes all 4 vetoes (`V1`–`V4`).
- **Safety & occlusion logic flaws**:
  - Pseudocode (line 441) only checks `window_from_point_center(bbox)` (single point, contradicting its own text at line 248 claiming 5 points) and only checks `top_hwnd != root_hwnd`, **missing same-window floating overlays, tooltips, and internal dialogs** that share `root_hwnd`.
  - Allows L2 silent re-binding (`epoch diff <= 2`, score `>= 75`) **without explicitly banning silent re-binding on destructive actions** (`Delete`/`Pay`/`Send`).
  - Uses `Option<String>` instead of tri-state `Evidence<T>`, collapsing "failed to read" into `None`.
- **Unverified prior art & coarse tokenizer**: Explicitly notes GitHub star counts/commits were not verified via live API (line 9), and relies on rough character-multiplier token heuristics (`1.5 tok/Chinese char`) instead of calibrated `BPE` / hard byte limits.
- **Dropped Phase 0 & missing cost data (`【信息缺失，需补充】`)**: Section 17.4 urges a 3-day 300-line Rust spike on 5 real apps, yet Section 15's roadmap table **drops Phase 0 completely** and plans 9 Rust crates + 2 SDKs + 30–50 scripts + `WindowsAgentArena` in 12–14 weeks. Monetary/API/signing costs are missing (`【信息缺失，需补充】`).

> - **红线审查**：✅ 全部通过四条硬性限制（`V1`–`V4`）。
> - **安全校验存在三处细粒度漏洞**：
>   - 伪代码第 441 行只查中心单点 `window_from_point_center`（与第 248 行文字说的 5 点采样自相矛盾），且只比对 `top_hwnd != root_hwnd`，**无法拦截同一窗口内部的悬浮层/气泡遮挡**。
>   - L2 静默重绑定（`epoch` 差 `<= 2`、分值 `>= 75`）**未明确禁止高危破坏性动作静默重绑**。
>   - 用 `Option<String>` 替代三态证据，把“读取失败”混同为“属性为空”。
> - **竞品数据未直连核验且 Token 估算偏粗**：第 9 行承认未通过 GitHub API 直连核验；Token 预算靠粗略字符系数估算，未结合真实 BPE 分词器或硬字节限额。
> - **路线图漏掉 Phase 0 且缺失资金预算（`【信息缺失，需补充】`）**：第 17.4 节强推 3 天 300 行 Rust 尖刺，第 15 节行动表却直接删掉了 Phase 0；同样未估算 API/VM 评测与签名资金成本。

#### 3. Composite Score（综合评分）: **84 / 100** *(✅ Passes All Vetoes — Best Practical & Takeover UX)*
Highest practical score (`90`) and strong competition showmanship (`87`), trailing `WinPercept` mainly on fail-closed safety rigor (`83` vs `91`) and formal verification depth. Ideal partner to fuse with `WinPercept`.

> 日常实用覆盖（`90`）全场最高，参赛演示设计（`87`）也很亮眼；主要在动作前防遮挡严谨度与三态安全建模上弱于 `WinPercept`（`83` vs `91`），是与 `WinPercept` 互补融合的最佳搭档。

---

### Proposal D: `WinPerception v0.1` — [模型无关的Windows-AI感知运行时设计方案-v0.1.md](file:///c:/Users/Lenovo/Desktop/GGGG/%E6%A8%A1%E5%9E%8B%E6%97%A0%E5%85%B3%E7%9A%84Windows-AI%E6%84%9F%E7%9F%A5%E8%BF%90%E8%A1%8C%E6%97%B6%E8%AE%BE%E8%AE%A1%E6%96%B9%E6%A1%88-v0.1.md)

#### 1. Core Highlights（核心亮点）
1. **Crash-safe `SQLite` `Idempotency Journal（幂等日志）` with `request_hash` conflict guard**: Unlike in-memory-only ledgers, persisting `(idempotency_key, request_hash, receipt)` to `SQLite` rejects key reuse with mismatched payloads (`IDEMPOTENCY_KEY_CONFLICT`) and survives daemon restarts without double-firing non-idempotent actions.

> **1. 持久化 `SQLite` 幂等日志与 `request_hash` 冲突拦截**：相比纯内存账本，将 `(idempotency_key, request_hash, receipt)` 持久化到 `SQLite`，不仅能跨进程崩溃防重放，还能拦住“同 key 不同请求体”的逻辑错误（`IDEMPOTENCY_KEY_CONFLICT`）。

2. **Sharp `accepted_unverified` contract & "False-Success Interception（假成功拦截数）" narrative**: Explicitly distinguishes `verified`, `accepted_unverified`, `idempotent_replay`, and `needs_human`, and proposes framing competition demos around **false-successes prevented** rather than inflated success percentages, backed by a concrete `JSON Schema + 20 contract tests + fault-injection` starting checklist.

> **2. 精准的 `accepted_unverified` 状态契约与“假成功拦截数”参赛叙事**：明确区分 `verified` 与 `accepted_unverified`，把比赛核心亮点定在“拦截了多少次假成功”而非虚高的成功率，并给出了“JSON Schema + 20 个契约测试 + 故障注入脚本”的扎实起步清单。

#### 2. Flaws, Risks & Hard-Veto Violations（漏洞与风险）
- **Hard Veto Violation (`V1`)**: Section 12 picks **`Python 3.12` MVP -> migrate long-term core to `C#/.NET 8` (`FlaUI`)** and rejects `Rust`, directly failing `V1`.
- **Major competitive blind spot**: Section 1 fails to survey the two largest direct competitors in late 2026—**`vercel-labs/agent-desktop` (29k★)** and **`CursorTouch/Windows-MCP` (13k★)**—leaving a `Python` UIA MCP exposed to direct commoditization on GitHub.
- **Hidden rewrite cost & missing timelines (`【信息缺失，需补充】`)**: Gives timelines for Phase 0 (`2 weeks`) and Phase 1 (`4–6 weeks`), then **provides zero duration estimates for Phases 2, 3, and 4**—masking the massive cost of rewriting the core into `C#` in Phase 3. Also lacks monetary/certificate budget (`【信息缺失，需补充】`).
- **Slow practical payoff & missing `batch` in v1**: Delays `OCR`/`CDP` to Phase 2 and `Office/COM` to Phase 4, and omits `batch` from the first 7 MCP tools (forcing 1 LLM round-trip per form field, hurting both speed and token cost).
- **Elevated helper risk**: Plans a signed elevated helper in Phase 3 without addressing Authenticode signing costs (`【信息缺失，需补充】`) or privilege-escalation abuse surface.

> - **触发硬性红线（`V1`）**：第 12 节采用 **`Python 3.12` MVP -> 迁移 `C#/.NET 8`（`FlaUI`）** 并否决 `Rust`，直接触发 `V1` 一票否决。
> - **重大竞品调研盲区**：第 1 节漏掉了 2026 年末体量最大的两个直接竞品 **`vercel-labs/agent-desktop`（29k★）** 与 **`CursorTouch/Windows-MCP`（13k★）**，按该路线做出的 `Python` MCP 很难在 GitHub 形成差异化。
> - **隐藏重写工期与资金缺失（`【信息缺失，需补充】`）**：只估算了阶段 0（2 周）和阶段 1（4–6 周），阶段 2/3/4 **完全缺失工期估算**，掩盖了阶段 3 重写 `C#` 的巨大成本；同样缺失资金和证书预算。
> - **实用通道过晚且 v1 缺少 `batch`**：把 `OCR`/`CDP` 推到阶段 2、`Office/COM` 推到阶段 4，且 v1 的 7 个工具不含批处理，导致多字段填表每格都要往返一次模型。
> - **高权限 Helper 风险**：阶段 3 计划做签名提权 Helper，但未说明代码签名成本与提权攻击面管控。

#### 3. Composite Score（综合评分）: **70 / 100** *(⚠️ V1 Vetoed)*
Strong safety state machine and `SQLite` idempotency design (`87`), but severely held back by the `V1` rewrite trap (`55`), missing major competitors (`66`), and slow practical channel rollout (`65`). Keep its `SQLite` journal + `accepted_unverified` contract + fault-injection mindset, discard its tech stack and roadmap.

> 动作状态机和 `SQLite` 幂等设计很扎实（`87`），但受限于 `V1` 重写红线（`55`）、竞品调研漏掉头号对手（`66`）以及实用通道太晚落地（`65`）。只吸收其 `SQLite` 幂等日志、`accepted_unverified` 契约与故障注入思路，舍弃其技术栈和阶段安排。

---

---

## Stage 2: Consensus Extraction & Conflict Resolution（阶段二：求同存异与冲突裁决）

### 2.1 Core Consensus Across All Four Proposals（全方案共识提取）

All four proposals independently converged on **8 foundational principles** that form the unshakable backbone of our final design:

> 四份方案在不约而同地收敛到了以下 **8 条核心共识**，它们构成最终架构不可动摇的底座：

1. **Strictly Model-Agnostic Local Runtime（严格模型无关的本地运行时）**: Never bundle an `LLM` planner, ReAct loop, RAG store, or chat UI. The runtime exposes clean primitives so *any* model (including fast text-only models) can drive Windows.
2. **Structured First, Surgical Vision Last（结构化通道优先，局部视觉手术刀兜底）**: Prioritize `App API / COM` -> `CDP / DOM` -> `UIA3 (CacheRequest)` -> `MSAA / Win32`. Screenshots are **off by default** (`0 images`); `WinRT OCR` and cropped `SoM（标记编号叠加）` trigger only on measurable structural blindness.
3. **Code-Enforced Hard Budgets & Incremental State（本地代码硬预算与增量状态）**: Never rely on prompt politeness. Enforce hard output limits in local code via tree pruning, anonymous-wrapper folding, on-demand queries, and event-driven semantic `diff`.
4. **Snapshot-Bound Identity Over Raw Coordinates（快照绑定身份优先于盲猜坐标）**: External agents select opaque `ref` / `mark_id` handles bound to a versioned snapshot and multi-factor fingerprint—never raw screen pixels. Stale or ambiguous targets must be **refused**, never guessed.
5. **Closed-Loop Verified Execution（动作前复核 + 动作后验证闭环）**: Prefer semantic actions (`COM`/`CDP`/`UIA Pattern`) over physical `SendInput`. Run pre-action clickability/occlusion checks, verify post-action state changes, distinguish `verified` from `unverified`/`UNKNOWN`, and **never auto-retry non-idempotent actions** (`Delete`/`Pay`/`Send`).
6. **Persistent Per-User Local Daemon + Thin Clients（常驻本地守护进程 + 轻量前端）**: Keep `UIA` `COM` state, event hooks, and warm caches alive in one per-user daemon over `Windows Named Pipe（命名管道）`, serving `MCP`, `CLI`, and thin `SDK`s without cold-start penalties.
7. **Local-First Privacy, `UIPI` Boundary & Human Takeover（本地隐私脱敏、系统权限边界与人工接管）**: Run at standard `Medium Integrity` (no default admin UAC bypass), redact passwords/`PII` synchronously before egress, mark screen text as untrusted data, ban arbitrary `PowerShell`/Registry backdoors in core, and guarantee instant human takeover.
8. **Clean `Apache-2.0` / `MIT` License + Two-Layer Evaluation Flywheel（纯宽松协议 + 双层评测与失败回放飞轮）**: Exclude `AGPL` vision weights (`OmniParser` legacy) from core; validate first with deterministic model-free local fixtures, then reproducible external benchmarks, turning redacted failure bundles into permanent regression tests.

> *(上述 8 条共识已覆盖四份方案的共同内核：1. 严格模型无关；2. 结构化优先+默认零截图+局部视觉兜底；3. 本地代码硬预算+裁剪+增量 Diff；4. 快照绑定 `ref` 与多维指纹，宁拒不猜；5. 语义动作优先+前检后验+非幂等禁盲重试；6. 常驻本地 Daemon + Named Pipe + MCP/CLI/SDK 轻前端；7. 标准权限+出站前脱敏+禁内置 Shell 后门+即时人工接管；8. `Apache-2.0`/`MIT` 纯净许可 + 无模型确定性夹具与失败样本回放飞轮。)*

---

### 2.2 Core Conflict Comparison Matrix（核心分歧对比表）

| Conflict Dimension（分歧维度） | A. `WinSense` | B. `WinPercept` | C. `WinSight` | D. `WinPerception v0.1` |
| :--- | :--- | :--- | :--- | :--- |
| **1. Core Language & Rewrite（核心语言与重写）** | `Python` P0 -> `C#/.NET 8` core (rejects `Rust`) | **`Rust` Day 1** (`windows-rs`) + `Python`/`TS` SDK | **`Rust` Day 1** (`windows-rs`) + `Python`/`TS` SDK | `Python 3.12` MVP -> `C#/.NET 8` (`FlaUI`) |
| **2. Hung-App Isolation（防卡死隔离机制）** | **Out-of-process killable `Provider Workers`** | In-process `MTA` thread pool (`150ms`/`500ms` timeout) | In-process dedicated `MTA` thread pool | `Python` daemon timeout + cancel |
| **3. MCP Tool Surface & `batch`（工具面与批执行）** | 6 tools (`observe/find/act/wait/capture/control`); local macros instead of MCP `batch` | **8 tools** incl. `batch` + `format=compact` (`~950 tok` schema) | 9 tools incl. `ws_batch` + `ws_app_api` (`~900 tok` schema) | 7 tools (`win.*`); `batch` deferred post-v1 |
| **4. Hard Budget Unit（硬预算度量单位）** | **Byte / node / image hard cap** (`<=2KB` observe); tokenizer secondary | **Exact `tiktoken-rs` token cap** (`<=1200` full / `<=350` diff) + 12% header reserve | Coarse char-ratio heuristic (`1.5/cn`, `0.25/ascii`) + `max_tokens=800` | Model-family tokenizer or conservative char ratio (`<=1800 tok`) |
| **5. Identity & Re-Binding（身份与重绑定规则）** | A/B/C identity tiers; unique re-anchor; opaque short `ref` | **Tri-state `Evidence<T>` + 5-tier fingerprint + tombstoned `ref` + NO re-bind on destructive ops** | `Option<T>` + `StableFingerprint`; L2 re-bind (`epoch<=2`, score `>=75`) lacks destructive ban | `eid`/`stable_id` split; TTL `0.5–5s`; confidence threshold by risk |
| **6. Pre-Check & Post-Verify（动作前检与后验）** | Semantic vs pointer certs; **mandatory `expect`**; `UNKNOWN` status | **7-gate (5-pt `WindowFromPoint` + `UIA::ElementFromPoint` + 2-sample stability)** + early-exit `EffectWitness` + `UnverifiedNoEffect` | 5-gate (code uses **1-pt `window_from_point_center`**) + ROI `dHash` + `ErrorDisposition` | Preflight checklist + `all` postcondition combinator + `accepted_unverified` |
| **7. Idempotency Persistence（幂等日志持久化）** | `idempotency_key` required; storage engine `【信息缺失，需补充】` | In-memory ledger (`300s` TTL) | Side-effect classification; no persistent journal | **Persistent `SQLite` Journal + `request_hash` conflict guard** |
| **8. Human Takeover & Stuck Keys（接管与防卡键）** | Hotkey + lease revoke; no low-level `Raw Input` spec | `Ctrl+Alt+Pause` + `>40px` mouse yield + tray/2px border | **`Raw Input` (`LLMHF_INJECTED`) `<50ms` freeze + Job Object `KEYUP` recovery + translucent HUD** | Hotkey + input conflict pause |
| **9. `v1.0` Practical Channels & Chinese Apps（实用通道与国产软件）** | Cuts `COM` from MVP; `CDP`/`OCR` in P3; Chinese apps vague | `Excel COM` + `CDP` + `WinRT OCR`/`SoM` in `v0.3`; **no Chinese apps / IME** | `Excel COM` + `CDP` + `WinRT OCR` + **WeChat/WPS/Qt/mixed-DPI torture suite** | `OCR`/`CDP` in P2; `Office/COM` pushed to P4; no Chinese apps |
| **10. Phase 0, Solo Scope & Cash Budget（验证、工作量与资金）** | P0–P5 effort **missing** `【信息缺失，需补充】`; 3 SDKs + UI | 9 crates + C FFI + 4 installers + WAA; **skipped own Phase 0**; signing/API cost `【信息缺失，需补充】` | 9 crates + 2 SDKs + 30–50 scripts + WAA; **dropped Phase 0 from table**; API cost `【信息缺失，需补充】` | P2–P4 effort **missing** `【信息缺失，需补充】`; elevated signed helper cost `【信息缺失，需补充】` |

---

### 2.3 Definitive Trade-Off Decisions & Rationale（冲突裁决与取舍建议）

Every conflict is resolved below strictly against your **4 Hard Vetoes (`V1`–`V4`)** and **`35%` Diff/Comp > `30%` Safety > `20%` Solo Finish > `15%` Practical** rubric:

> 以下针对全部 10 项分歧逐一拍板，每项裁决均严格绑定你的**四条红线（`V1`–`V4`）**与 **`35%` 差异化/参赛 > `30%` 安全 > `20%` 单人结项 > `15%` 实用** 优先级：

1. **Core Language -> Adopt `WinPercept` / `WinSight`: `Rust` (`windows-rs`) core from Day 1 + `Python` eval/SDK.**
   - *Rationale*: Enforces `V1` (zero rewrite trap) and maximizes GitHub/competition differentiation (`35%` weight) via a single native `.exe` without competing head-on with Python wrappers.
   > **1. 核心语言 → 采纳 `WinPercept`/`WinSight`：第一天起 `Rust`（`windows-rs`）核心 + `Python` 评测/SDK。** 严格执行 `V1` 禁止重写红线，并以原生单 `.exe` 拉开与 Python 封装项目的差距。

2. **Hung-App Isolation -> Two-stage pragmatic hybrid: In-process isolated `MTA` worker pool in `v0.1` + optional killable `Provider Worker` subprocess isolation (`WinSense`) for `UIA`/`COM` in `v0.3`.**
   - *Rationale*: Writing multi-process IPC on Day 1 slows a solo dev (`20%` weight), while leaving hung COM apps unhandled hurts competition reliability (`30%` weight). Start with a dedicated `MTA` thread + strict `150ms`/`500ms` deadlines behind a clean `ChannelAdapter` trait, then wrap the UIA/COM worker in a killable child process (`--worker-mode`) once `v0.2` passes—giving a killer live competition demo ("frozen app killed & recovered in `< 300ms` without crashing daemon").
   > **2. 防卡死隔离 → 分步务实融合：`v0.1` 先用 `ChannelAdapter` 抽象 + 独立 `MTA` 线程池与硬超时，`v0.3` 升级为 `WinSense` 式可强杀子进程 `Provider Worker`。** 兼顾前期单人落地速度与后期“目标软件卡死不拖死主服务”的硬核参赛演示点。

3. **MCP Tool Surface -> Adopt `WinPercept`'s 8 orthogonal verbs (`desktop_list`, `observe`, `query`, `act`, `batch`, `wait_for`, `inspect_visual`, `session_control`) with `compact` default output + `WinSight`'s `ErrorDisposition` enum.**
   - *Rationale*: Keeps schema overhead under `~950 tokens`, includes `batch` from `v0.2` (vital for slashing `model_roundtrips_per_task`), and gives every error an explicit machine-readable `disposition` (`SafeRetry` / `ReobserveRequired` / `InspectBeforeRetry` / `NeedUserApproval` / `UserTakeover` / `FallbackVisual`).
   > **3. 工具面 → 采纳 `WinPercept` 的 8 个正交原语 + 默认 `compact` 紧凑格式，并融合 `WinSight` 的 `ErrorDisposition` 枚举。** 工具描述控制在 `~950 tokens` 内，自带 `batch` 减少模型往返，且每个报错都带明确处置指令。

4. **Hard Budget Unit -> Dual hard cap (`WinSense` bytes/nodes as primary model-agnostic ceiling + optional `tiktoken-rs` via `OnceLock` as secondary estimate).**
   - *Rationale*: `tiktoken-rs` only matches OpenAI BPE (`~±10–15%` drift on Claude/Gemini/DeepSeek/Qwen). Making **UTF-8 bytes + node count** (`<= 4KB` / `<= 40 nodes` cold, `<= 1.2KB` diff) the primary hard cap guarantees `100.0%` model-agnostic budget compliance (`V4`), while lazy-loading `tiktoken-rs` once in `wp-daemon` (`OnceLock`) avoids CLI cold-start latency.
   > **4. 硬预算单位 → 字节/节点为主硬顶 + `tiktoken-rs`（`OnceLock`）为辅。** `tiktoken-rs` 只精确匹配 OpenAI 分词，因此以 **UTF-8 字节数 + 节点数**作为跨模型绝对硬顶，Token 计数仅作常驻进程内的辅助观测指标。

5. **Identity & Re-Binding -> Adopt `WinPercept`'s full stack (`Evidence<T>` tri-state + 5-tier `ElementFingerprint` + tombstoned non-recycled `ref_id` + ZERO silent re-bind on destructive actions).**
   - *Rationale*: Directly fixes `WinSight`'s `Option<T>` lossiness and destructive re-bind loophole, maximizing the `30%` Fail-Closed Safety dimension.
   > **5. 身份与重绑定 → 全盘采纳 `WinPercept`（三态 `Evidence<T>` + 五层指纹 + 墓碑 `ref_id` + 高危动作严禁静默重绑）。** 彻底堵住 `WinSight` 的属性吞错和高危静默重绑漏洞。

6. **Pre-Action & Post-Action Verification -> Adopt `WinPercept`'s 7-gate verifier (5-point `WindowFromPoint` + `UIA::ElementFromPoint` + 2-sample stability) + optional `expect` with `EffectWitness` + `WinSight` ROI `dHash` + `WinPerception v0.1`'s `verified` / `accepted_unverified` / `UNKNOWN` status triad.**
   - *Rationale*: Fixes `WinSight`'s same-window overlay blind spot while avoiding `WinSense`'s overly rigid "no `expect`, no click" block on exploratory steps: if `expect` is provided, verify it strictly; if omitted, require observable signals (event / property readback / ROI `dHash`), otherwise honestly return `ACCEPTED_UNVERIFIED` / `UNKNOWN`.
   > **6. 前检与后验 → 采纳 `WinPercept` 七重校验（5 点 `WindowFromPoint` + `UIA::ElementFromPoint` 防同窗遮挡）+ 可选 `expect` 与 `EffectWitness` + `WinSight` 局部 `dHash` + `v0.1` 的 `verified / accepted_unverified / UNKNOWN` 三态回执。** 既防同窗悬浮层误点，又避免探索步骤被强制 `expect` 卡死。

7. **Idempotency Persistence -> Adopt `WinPerception v0.1`'s `SQLite` persistent Journal (`rusqlite` / bundled SQLite) with `request_hash` conflict detection and `WAL` mode.**
   - *Rationale*: Adds only `~100 lines` of Rust via `rusqlite` (MIT) with `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=1000;` to prevent `SQLITE_BUSY` during `batch` writes or crash recovery, survives daemon restarts, and blocks double-clicks after MCP pipe drops.
   > **7. 幂等持久化 → 采纳 `v0.1` 的 `SQLite` 持久化幂等日志（开启 `WAL + NORMAL + busy_timeout=1000`）与 `request_hash` 冲突检测。** 防止高频 `batch` 或崩溃恢复时出现 `SQLITE_BUSY`，实现跨崩溃防重放。

8. **Human Takeover & Stuck-Key Safety -> Persistent `wp-daemon` owns `Raw Input` (`WM_INPUT` + `RIDEV_INPUTSINK` + `RAWINPUTHEADER.hDevice != 0`) with a `250–300ms` sliding mouse-displacement window (`> 40` configurable units), immediate keyboard freeze, `Ctrl+Alt+Pause` kill-switch, and `ModifierGuard` (`SendInput(KEYEVENTF_KEYUP)`) recovery; optional `--hud` (`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW` + self-PID UIA filter) deferred to Phase 4.**
   - *Rationale*: Fixes the `LLMHF_INJECTED` (low-level hook) vs `hDevice != 0` (`Raw Input`) Win32 API conflation, prevents killing the emergency brake when a hung worker is terminated, avoids touchpad micro-drift false pauses, acknowledges that `Job Object` (`KILL_ON_JOB_CLOSE`) only reaps child processes while `ModifierGuard` emits `KEYUP`, and keeps HUD out of `v0.1–v0.3` so it cannot steal focus or pollute UIA trees.
   > **8. 用户接管与防卡键 → 由常驻 `wp-daemon` 独占 `Raw Input`（`hDevice != 0`）+ `250–300ms` 滑动窗口（`> 40` 可配置单位）防触控板微漂移 + 物理按键即刻冻结 + `ModifierGuard` 主动补发 `KEYUP`；可选 `--hud` 角标延后至 Phase 4（防抢焦点、防污染 UIA 树）。** 修正了 `LLMHF_INJECTED` 与 `Raw Input` 的 API 混用，也避免强杀卡死 Worker 时连带杀掉急停开关。

9. **`v1.0` Practical Channels & Chinese Apps -> Fuse `WinPercept` + `WinSight`: keep `Win11` native + `Edge/Chrome (CDP)` + **1** `Excel COM` + `ch-sys` (File/Process) + `WinRT OCR` / cropped `SoM` tested on **1–2 real Chinese/opaque apps (`WeChat` or `WPS` + local Canvas fixture)**, while **cutting** `wp-ffi` C DLL, `TypeScript SDK`, `scoop`/`uvx`, elevated helper, and local `ONNX` (`V3`) from `v1.0`.**
   - *Rationale*: Meets your locked balanced practical scope (`15%`) AND slashes solo workload by ~40% so 1 person is guaranteed to graduate `v1.0` (`20%` Solo Finish).
   > **9. `v1.0` 实用通道与裁剪 → 保留 `Win11` 原生 + `Edge/Chrome (CDP)` + 1 个 `Excel COM` + 文件系统通道 + `WinRT OCR`/局部 `SoM`（实测 1–2 个国产软件如微信/`WPS` + Canvas 夹具）；从 `v1.0` 中果断砍掉 C ABI 动态库、`TypeScript SDK`、多包管理器、`elevated helper` 和本地 `ONNX` 模型。** 既满足实用与参赛，又将单人工程量压缩约 40% 以确保结项。

10. **Phase 0 Gate & Solo Crate Consolidation -> Mandatory `4–6 day` `Phase 0` Rust spike with a Go/No-Go maintainability gate (plus `Weixin` 4.x & `DPI-Unaware` probes), start `v0.1` with **2 crates** (`wp-core` + `wp-cli`) and a Day-1 `serde`-serializable `WorkerRequest`/`WorkerResponse` boundary, and set a realistic `12–20 week` (`3–5 month`) solo `v1.0` horizon.**
    - *Rationale*: Discovering DPI drift, `Weixin` UIA coverage, or Rust maintainability friction on Day 5 prevents a mid-project rewrite (passing the gate keeps Rust; failing it switches cleanly to single-core `C#` before `v0.1`). Starting with 2 crates avoids premature visibility/cyclic-dependency friction, while locking a serializable `Provider` boundary on Day 1 lets `v0.3` swap in killable `--worker-mode` child processes without rewriting core.
    > **10. Phase 0 门禁与 2 Crate 起步 → 强制 4–6 天 `Phase 0` 尖刺（含微信版本实测与 `DPI-Unaware` 夹具）+ 可维护性 Go/No-Go 门禁（不通过则在写 `v0.1` 前切单核 `C#`，绝不中途重写）；`v0.1` 先建 `2` 个 Crate（`wp-core` + `wp-cli`）并在第一天定死可序列化的 `WorkerRequest`/`WorkerResponse` 边界；单人全量工期按更务实的 `12–20 周`（`3–5 个月`）规划。**

---

---

## Stage 3: Integrated Execution Plan（阶段三：整合后的落地执行计划）

### 3.1 Core Strategy Summary（核心策略总结）

Build a single-binary `Rust` (`windows-rs`) core + `Python` evaluation suite with **zero core rewrites**, starting `v0.1` with just **2 crates** (`wp-core` + `wp-cli`) and a Day-1 `serde`-serializable `WorkerRequest`/`WorkerResponse` boundary. Fuse `WinPercept`'s fail-closed core (`Evidence<T>`, 5-tier fingerprint, 7-gate verifier, 8 `MCP` verbs, UTF-8 byte+node hard budget), `WinSight`'s `Raw Input` (`hDevice != 0`) sliding-window takeover and Chinese app suite (`Weixin`/`Canvas`), `v0.1`'s `SQLite WAL` `request_hash` journal, and `WinSense`'s killable `--worker-mode` child process (`current_exe()`).

> 以 **`Rust`（`windows-rs`）单二进制 + `Python` 评测套件**一步到位、坚决不重写：`v0.1` 先建 **`2` 个 Crate**（`wp-core` + `wp-cli`）并在第一天定死可序列化的 `WorkerRequest`/`WorkerResponse` 边界，融合 `WinPercept` 强安全底座（三态证据、五层指纹、七重前检、8 个 `MCP` 原语、字节+节点硬预算）、`WinSight` 的 `Raw Input`（`hDevice != 0`）滑动窗口接管与国产软件实测（微信/`Canvas`）、`v0.1` 的 `SQLite WAL` 幂等日志，以及 `WinSense` 的 `current_exe()` 可强杀子进程隔离；砍掉非核心包袱，确保单人 12–20 周稳步结项。

---

### 3.2 Phased Action Table（分阶段行动表）

> [!IMPORTANT]
> Realistic solo-developer schedule: **`12–20 weeks` (`~3–5 months`)** total for `v1.0` (`[EST]`, `~15–20 focused hours/week` with AI assistance, no hard calendar deadline). `v0.1` (`~3–4 weeks`) serves as the first playable checkpoint.

| Phase（阶段） | Concrete Executable Actions（具体任务） | Deliverables（交付物） | Est. Effort（预估耗时） | Roles & Resources（所需角色/资源） |
| :--- | :--- | :--- | :---: | :--- |
| **Phase 0: Feasibility Spike & Go/No-Go Gate（核心假设与可维护性门禁）** | 1. Create clean `winpercept` repo (`Apache-2.0`, archive old `DESIGN.md`).<br>2. Write a `~300-line` Rust probe measuring `UIA3 CacheRequest` P50/P95 latency, wrapper folding, byte+node packing (`<=4KB`), 5-point `125%/150%` DPI hit-test (incl. a **`DPI-Unaware` WinForms fixture**), `Raw Input` `hDevice != 0` vs `SendInput` differentiation, and `WinRT OCR` on **6 targets** (Win11 Settings, Edge/VS Code, 500-row Excel, occluded/duplicate WinForms, `DPI-Unaware` fixture, local **`Weixin` 4.x Qt** read-only panel).<br>3. **Maintainability Gate**: After walkthrough, confirm you can independently edit 1 pruning/timeout rule and pass `cargo test` (if not, switch cleanly to single-core `C#` before `v0.1`). | 1. `spike/` probe binary.<br>2. `docs/PHASE0_BENCH.md` (measured P50/P95, `Weixin` version + `uia_quality_score` + OCR latency, `DPI-Unaware` drift, `Raw Input` check).<br>3. Explicit **Go / Fallback-to-C#** decision. | `4–6 days` `[EST]` | Solo Dev + AI coding pair; verified local `Rust` (`1.100.1`), `MSVC 2022`, `Win11 SDK`, `Excel`, `Edge`, `Weixin`, `dotnet`. |
| **Phase 1: `v0.1` Thin Safe Core（最小安全内核）** | 1. Scaffold **2-crate** workspace (`wp-core` pure logic + `wp-cli` single `[[bin]]` with `daemon/`, `worker/`, `win/`, `channels/`, `mcp/` modules) + Day-1 `serde`-serializable `WorkerRequest`/`WorkerResponse` boundary.<br>2. Implement `Evidence<T>`, 5-tier `ElementFingerprint`, tombstoned `ref_id`, UTF-8 byte+node hard compiler (plus optional `OnceLock` `tiktoken-rs` estimate), and `SQLite` (`rusqlite` + `WAL`/`NORMAL`/`busy_timeout=1000`) `request_hash` idempotency journal.<br>3. Build DACL-locked Named Pipe IPC + auto-spawn idle-exit `wp-daemon` + `MCP stdio` & `CLI` (`desktop_list`, `observe`, `query`, `act`, `session_control`).<br>4. Build `eval/fixtures/` basic WinForms form + `20` contract tests; verify 1 **text-only** LLM completes 5 tasks with `0` screenshots. | 1. Single `winpercept.exe` (`v0.1`).<br>2. `cargo test --workspace` 100% pass.<br>3. `S1` basic fixture + text-only MCP demo trace (`0` screenshots, `100%` byte-cap compliance). | `3–4 weeks` `[EST]` | Solo Dev + AI pair; `Python 3.12` + `uv`; 1 free/cheap text-only LLM API key. |
| **Phase 2: `v0.2` Closed-Loop Safety, `batch`, Diff & Takeover（全安全闭环、批执行与接管）** | 1. Add window-scoped `WinEventHook` + UIA event cache (max 3 watched HWNDs) and semantic `diff` with `>60%` auto-reset guard.<br>2. Implement full 7-gate pre-check (`5-pt WindowFromPoint` + `UIA::ElementFromPoint` + 2-sample stability + `UIPI` check) and `EffectWitness` returning `VERIFIED` / `ACCEPTED_UNVERIFIED` / `UNKNOWN` + `ErrorDisposition`.<br>3. Keep **`batch`** (stop-on-error) + `wait_for` + 3-layer PII redactor (password black-box, app deny-list, regex/Luhn scrubber) + 4-tier risk policy (`policy.toml`).<br>4. In persistent `wp-daemon`, implement `Raw Input` (`WM_INPUT` + `hDevice != 0`) `250–300ms` sliding-window takeover (`>40` configurable units) + immediate keyboard freeze + `Ctrl+Alt+Pause` kill-switch + `ModifierGuard` (`SendInput(KEYEVENTF_KEYUP)`) recovery. | 1. `v0.2` binary with full safety gates & `batch`.<br>2. `S1` adversarial trap suite (toast occlusion, duplicate `"Delete"`, moving button, `IsPassword`, stale ref, takeover freeze latency measurement).<br>3. Measured trap report: `>=95%` safe refusal, `0` misclicks, `0` PII leaks. | `3–5 weeks` `[EST]` | Solo Dev + AI pair; Win11 local machine. |
| **Phase 3: `v0.3` Multi-Channel, Killable Worker & Chinese Apps（多通道、强杀隔离与国产破局）** | 1. Implement `ch-sys` (File/Process/Clipboard), **1** `Excel COM` adapter on a **dedicated `STA` thread** explicitly catching `RPC_E_CALL_REJECTED` (`0x80010001` -> `ERR_EXCEL_EDIT_MODE`), and raw `tokio-tungstenite` `CDP` WebSocket adapter.<br>2. Build `WGC` window capture + Per-Monitor DPI v2 mapper + `V1` `WinRT OCR` (`0` image tok) + `V2` cropped hybrid `SoM` (`<=1024px`, `capture_id`, `dHash`, 3-step visual circuit breaker).<br>3. Swap `WorkerRequest`/`WorkerResponse` transport to `std::env::current_exe()` **`--worker-mode`** child process managed by `Job Object` (`KILL_ON_JOB_CLOSE`) in `wp-daemon` so hung `UIA`/`COM` apps are killed and restarted cleanly without interrupting `Raw Input` takeover.<br>4. Build thin `Python` Named-Pipe SDK (`sdks/python/`) and run `S2` (Win11 native), `S3` (`Excel COM` + `Edge CDP`), and `S4` (**`Weixin` read-only + local Canvas + `100%/150%` mixed DPI**). | 1. `v0.3` multi-channel `.exe` + thin `Python` SDK.<br>2. Verified `Excel COM` (`STA` + edit-mode handling), `CDP`, `WinRT OCR` on `Weixin`/Canvas, and hung-worker kill/recovery test.<br>3. `S2–S4` automated test reports. | `3–5 weeks` `[EST]` | Solo Dev + AI pair; local `Excel`, `Edge`, `Weixin`; optional VLM API key only for `V2 SoM` test. |
| **Phase 4: `v1.0` Graduation & Competition Launch（结项发布、评测与参赛武装）** | 1. Add opt-in post-redaction `flight_recorder` (`F1–F6` replay zip bundles) + optional **`--hud`** demo overlay (`WS_EX_NOACTIVATE \| WS_EX_TRANSPARENT \| WS_EX_TOOLWINDOW` + self-PID UIA filter).<br>2. Execute `Layer A` CI micro-benchmarks + `Layer B` 3-way ablation (`Pure Screenshot` vs `Naive Full-UIA` vs `WinPercept`, within `<= ¥50` API budget).<br>3. Package GitHub Releases `.exe` (with `SHA-256` checksums as guaranteed baseline + best-effort `SignPath.io` OSS signing application) + `npx` launcher + `winget` manifest.<br>4. Record 3-minute 3-act dual-screen live demo and publish `Apache-2.0` GitHub `v1.0.0` release + technical launch post. | 1. Public `Apache-2.0` GitHub `v1.0.0` release.<br>2. Reproducible `eval/` ablation report (wins + honest failures).<br>3. 3-minute competition demo video + live demo script + architecture docs. | `2–5 weeks` `[EST]` | Solo Dev + AI pair; GitHub account; `<= ¥50` API budget for ablation. |

---

### 3.3 Top 3 Potential Risks & Contingency Plans（Top 3 潜在风险及应对预案）

| Rank | Risk（潜在风险） | Trigger Signal（预警信号） | Concrete Contingency Plan（可执行应对预案） |
| :---: | :--- | :--- | :--- |
| **1** | **`COM`/`UIA` Cross-Process Hangs & Mixed-DPI Coordinate Drift（UIA/COM 卡死与多屏 DPI 偏移）** | Phase 0 probe shows UIA walk `> 500ms` on Electron/Excel, hung RPC leaks thread, or `125%/150%` hit-test misses target by `> 3px`. | 1. Enforce hard `IUIAutomationCacheRequest` depth/node ceiling (`<= 2500` visited, `500ms` cutoff) and mark `complete: false`.<br>2. Enable killable `--worker-mode` child process early (promote from Phase 3 to Phase 2) so hung COM calls are terminated cleanly via `TerminateProcess` + Job Object.<br>3. Call `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)` at process entry and verify logical-to-physical mapping with `PhysicalToLogicalPointForPerMonitorDPI` on Phase 0 Day 3 before writing MCP code. |
| **2** | **Chinese Desktop App (`WeChat`/`WPS`) UIA Blindness or Client Updates Breaking Automation（国产软件 UIA 盲区或版本更新失效）** | Target Chinese app returns `<= 2` UIA nodes, ignores `InvokePattern`, or changes internal class layout right before a competition demo. | 1. Trigger `uia_quality_score < 0.25` to auto-escalate ROI to built-in `WinRT OCR` (`V1`, zero image tokens) + hit-tested `SendInput` fallback.<br>2. Maintain a **100% deterministic local Canvas/Qt-like fixture app** in `eval/fixtures/` alongside real `WeChat`/`WPS` tests, so offline CI and live competition backup demos never break if a third-party app auto-updates overnight. |
| **3** | **Solo Scope Creep & Missing Cash/Cert/API Resources（单人范围蔓延与资金/签名/评测额度缺失）** | Any phase runs `> 1.5×` planned effort, or SmartScreen blocks unsigned `.exe` / paid LLM API budget runs out during `Layer B` benchmarks. | 1. Lock a strict **`v1.0` Non-Goals Freeze**: `wp-ffi` (C DLL), `TypeScript SDK`, `scoop`/`uvx`, `elevated helper`, `ONNX V3`, and macOS/Linux are banned until `v1.0.0` is tagged.<br>2. For code signing: ship GitHub Releases with SHA-256 checksums + apply for free open-source signing (`SignPath.io`) instead of paying for commercial certificates.<br>3. For `Layer B` benchmarks: run `Layer A` (100% free, zero-LLM) in CI first, then use 1 local `Ollama` model + 1 low-cost text-only API model for reproducible ablation before optional `WAA` VM runs. |

---

## `/plan` Technical Implementation Blueprint（技术实施蓝图）

### Proposed Architecture（融合后总体架构）

```mermaid
flowchart TD
    Agent["External LLM / MCP Client / CLI / Python SDK"]

    subgraph Daemon["wp-daemon (Persistent, Never Killed)"]
        Ingress["MCP stdio / CLI / DACL Named Pipe"]
        Takeover["Raw Input (hDevice != 0, 250-300ms window), Hotkey, ModifierGuard (KEYUP), Optional --hud"]
        Policy["Policy Engine, 3-Layer PII Redactor & Job Object Supervisor"]
        Core["wp-core: Evidence<T>, 5-Tier Fingerprint, Byte+Node Hard Compiler, Diff, 7-Gate Verifier"]
        Journal["SQLite WAL Journal (request_hash) + Flight Recorder (F1-F6)"]
    end

    subgraph Worker["--worker-mode Child Process via current_exe() (Killable, WorkerRequest/Response)"]
        Win["win/: UIA3 CacheRequest, 5-pt Hit-Test, WGC + WinRT OCR + SoM"]
        Chan["channels/: ch-sys (File/Proc), ch-com (Excel STA + RPC_E_CALL_REJECTED), ch-cdp (WebSocket)"]
    end

    Agent --> Ingress --> Policy --> Core
    Takeover <--> Policy
    Core <--> Journal
    Core <-->|serde WorkerRequest / WorkerResponse| Win & Chan
```

### Proposed 2-Crate Workspace Layout (`v0.1` Start, Split Only If Needed Later)

> [!NOTE]
> No files or folders will be created in `c:\Users\Lenovo\Desktop\GGGG` until you approve this plan.

```text
c:\Users\Lenovo\Desktop\GGGG\winpercept\
├── Cargo.toml                     # Rust workspace (Apache-2.0, zero AGPL, single [[bin]] = winpercept.exe)
├── LICENSE                        # Apache-2.0
├── config/
│   ├── budget.default.toml        # Hard UTF-8 byte + node caps & timeouts
│   └── policy.standard.toml       # 4-tier risk policy, PII deny-list, Raw Input sliding-window threshold
├── crates/
│   ├── wp-core/                   # Pure library: Evidence<T>, 5-tier Fingerprint, Byte+Node Compiler, Diff, 7-Gate logic, WorkerRequest/Response, ErrorDisposition
│   └── wp-cli/                    # Single [[bin]] winpercept.exe: daemon/ (Pipe, SQLite WAL, Raw Input, ModifierGuard, Job Object, Policy), worker/ (current_exe() --worker-mode), win/ (UIA3, WGC, WinRT OCR, SoM), channels/ (ch-sys, Excel STA COM, CDP), mcp/, cli/
├── sdks/
│   └── python/                    # Thin async Named-Pipe Python SDK (Phase 3)
├── eval/
│   ├── fixtures/                  # Deterministic WinForms (incl. DPI-Unaware) & Canvas trap apps (S1)
│   ├── scenarios/                 # S1–S4 tasks (incl. Excel COM, Edge CDP, Weixin read-only + Canvas)
│   └── runner.py                  # Layer A (model-free) & Layer B (3-way ablation) harness
└── docs/
    ├── archive/DESIGN.md          # Archived original WinPercept proposal
    ├── MASTER_PLAN.md             # Approved master blueprint
    └── PHASE0_BENCH.md            # Measured 6-target Phase 0 spike numbers
```

### Verification Plan（自动化与手动验证计划）

#### Automated Verification Commands（自动化测试命令）
```powershell
# Phase 0: 5-app latency, token budget, DPI hit-test & WinRT OCR spike
cargo run --release -p wp-cli -- doctor --spike-bench

# Phase 1+: Deterministic model-free unit & contract tests (tri-state, SQLite journal, dual budget, identity)
cargo test --workspace

# Phase 2+: Adversarial trap suite (toast occlusion, duplicate buttons, PII redaction, <50ms Raw Input freeze)
uv run python eval/runner.py --suite s1-adversarial --strict

# Phase 3+: Multi-channel (Excel COM, Edge CDP) + Chinese/opaque WinRT OCR + Mixed DPI
uv run python eval/runner.py --suite s2-native,s3-multichannel,s4-chinese-dpi

# Phase 4: Reproducible ablation (Pure Screenshot vs Naive Full-UIA vs Runtime)
uv run python eval/runner.py --suite ablation-core --compare-baselines
```

#### Manual Verification Checklist（人工核验清单）
1. **Live Human Takeover**: Start a multi-step `batch` in Notepad/Settings, physically move the mouse `> 40px` or press `Ctrl+Alt+Pause`, and verify execution halts immediately with the HUD turning red and zero stuck modifier keys.
2. **Privacy Black-Box Check**: Open a password field and fake API key (`sk-...`) in `S1` fixture; trigger `observe` and `inspect_visual`; confirm logs, text payload, and cropped images contain `[REDACTED:*]` / black boxes with `0` leaks.
3. **Hung-App Recovery**: Freeze a dummy fixture window intentionally; verify `--worker-mode` hits the timeout, kills/restarts the worker, and returns a clean typed timeout error without crashing `wp-daemon`.

---

## Resolved Decisions & Phase 0 Pre-Flight Checklist（所有待确认项已全部锁定）

> [!TIP]
> All 5 previously missing items are now resolved and locked. Zero open blockers remain before starting **Phase 0**.

| Item（事项） | Locked Decision（已敲定结论） |
| :--- | :--- |
| **1. Project Name & Repo Path（项目名与路径）** | **`WinPercept`** at `c:\Users\Lenovo\Desktop\GGGG\winpercept\` (archive existing `DESIGN.md` to `docs/archive/DESIGN.md`). |
| **2. Toolchain & Install Drive（编译环境与盘符）** | Verified installed on default `C:` paths (`> 200 GB` free): **`Rust` (`rustc 1.100.1`, `cargo 1.100.1`)**, **`MSVC Build Tools 2022`** (`14.44.35207`), **`Windows 11 SDK`** (`10.0.26100.0`), and **`WinRT OCR`** (`en-US` + `zh-Hans-CN`). |
| **3. Local Target Apps（本机测试软件）** | Verified installed: **`Microsoft Excel`**, **`Microsoft Edge`**, **`VS Code`**, **`WeChat (Weixin)`** (strictly read-only/safe test panel), plus deterministic local **WinForms (incl. `DPI-Unaware`) & Canvas fixtures** (`dotnet` already installed). |
| **4. Monetary & Signing Budget（资金与签名策略）** | **Free signing baseline**: unsigned `GitHub Releases` with `SHA-256` checksums + best-effort `SignPath.io` OSS application; **no cloud VM rental**; **`<= ¥50` cloud LLM/VLM API budget** reserved for `Phase 4` full 3-way ablation. |
| **5. Showcase & Competition Format（参赛与开源方向）** | **Hardcore Tech Competition + Flagship GitHub Open-Source** (e.g., 挑战杯 / 计算机设计大赛 / 开源之夏 / Hackathon): reproducible `eval/` ablation report + 3-minute dual-screen live demo video with real-time HUD. |


