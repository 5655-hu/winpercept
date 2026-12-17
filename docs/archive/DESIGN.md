# Model-Agnostic Windows AI Perception Runtime — Architecture & Implementation Plan

> **Document Status**: Complete 17-Section Architecture & Implementation Design (Finalized 2026-12-16). Facts are tagged `[FACT]` (verified via GitHub API on 2026-12-16), estimates `[EST]`, and design recommendations `[REC]`.

## Goal Description

Design and plan a standalone, model-agnostic Windows AI perception and action runtime (working codename: **WinPercept**). Any LLM or Agent (via MCP, CLI, SDK, or local IPC) can plug in to understand and operate Windows accurately, fast, and with strict local token budgets.

---

## 1. GitHub Prior Art Survey (Verified 2026-12-16)

All repository metrics, licenses, commit dates, and source-tree structures below are `[FACT]` verified via authenticated `gh api` on **2026-12-16**. Benchmarks mentioned only in project READMEs/websites without independent re-execution here are explicitly marked **Self-Reported / Unverified**.

### 1.1 Landscape Matrix

| Project | Stars / Lang | License | Last Push / Status | Verified Code Evidence | What It Solves | What It Misses |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| [vercel-labs/agent-desktop](https://github.com/vercel-labs/agent-desktop) | 29,124 / Rust | Apache-2.0 | 2026-12-16 (Active) | `crates/windows`, `crates/core/actionability`, `refs/identity_proof.rs`, `effect_witness.rs`, `CONCEPTS.md` | Cross-platform A11y tree CLI + C FFI + MCP; tri-state evidence (`Known`/`Absent`/`Unknown`); pre-click actionability gates; Chromium wrapper folding; partial-walk markers. | **A11y-tree-only**: no CDP, COM, file/log, OCR, or SoM visual fallback for Canvas/Qt/owner-drawn/legacy Win32 apps; cross-OS lowest-common-denominator limits Windows-deep channels (WGC dirty-rect, event-driven UIA cache, COM). |
| [CursorTouch/Windows-MCP](https://github.com/CursorTouch/Windows-MCP) | 12,981 / Python | MIT | 2026-12-14 (Active) | `tree/budget.py`, `ia2.py`, `cache_utils.py`, `desktop/control_consent.py`, `control_recovery.py` | Fast MCP onboarding on Windows; IAccessible2 support; element-count cap (`DEFAULT_MAX_TREE_ELEMENTS=500`); consent & overlay hooks. | Flat node-count cap (not a token-exact compiler); no semantic diff streaming; Python `comtypes` overhead; mixes raw OS tools (`powershell`/`registry`) with perception without clean runtime isolation. |
| [microsoft/UFO](https://github.com/microsoft/UFO) (UFO²/UFO³) | 10,249 / Python | MIT | 2026-10-30 (Active) | `ufo/`, `galaxy/`, `automator/`, `rag/`, `experience/` | Hybrid UIA + Vision + Office COM/App API; Picture-in-Picture (PiP) virtual desktop execution; multi-device orchestration. | Heavy monolithic AgentOS coupled to its own HostAgent/AppAgent prompts & RAG; **not** a thin, model-agnostic perception runtime. |
| [microsoft/OmniParser](https://github.com/microsoft/OmniParser) | 25,684 / Python | Repo `LICENSE` is **CC-BY-4.0** (README badge says MIT; Jul 2026 HF V2.0 weights retrained as MIT) | 2026-11-25 (Active) | `util/`, `omnitool/`, `eval/` | Pure-vision icon detection + Florence-2 captioning + Set-of-Marks (SoM) grounding. | High latency / GPU dependency; full-screen visual token cost; blind to semantic UIA states (`disabled`, `checked`, `value`, `offscreen`); license mismatch between repo `LICENSE` and README/older AGPL YOLO extensions. |
| [trycua/cua](https://github.com/trycua/cua) | 36,017 / Rust+Py+TS | MIT (`cua-perception` ext is **AGPL-3.0-only**, frozen) | 2026-12-16 (Active) | `libs/cua-driver`, `libs/cua-bench`, `libs/python/som` | Cross-OS VM sandboxes + background MCP driver (`cua-driver` is macOS-first, Linux helpers); one-use `capture_id` binding for pixel clicks. | Not Windows-first; visual perception extension is frozen and carries AGPL-3.0 copyleft risk. |
| [mediar-ai/terminator](https://github.com/mediar-ai/terminator) | 1,681 / Rust | MIT | 2026-06-02 (Slowed) | `crates/terminator/src/ui_tree_diff.rs`, `selector.rs`, `extension_bridge.rs`, `platforms/windows/` | Fast Rust Windows UIA; Playwright-like selectors; UI tree diff; browser extension bridge. | Maintenance slowed (6+ months); selector/workflow-replay focus rather than hard token-budgeted perception + visual/OCR fusion + actionability proofs. |
| [sbroenne/mcp-windows](https://github.com/sbroenne/mcp-windows) | 148 / C# (.NET 10) | MIT | 2026-12-16 (Active, small) | `src/Sbroenne.WindowsMcp`, `docs/*-benchmark.md`, `tests/` | Controls-first native .NET UIA + changes-only snapshots + MCP & `wincli` + screenshot/OCR fallback. | Small community; benchmark results in `docs/` & website are **Self-Reported / Unverified** here; no CDP/COM multi-channel routing or local-SLM/SoM fusion. |
| [microsoft/playwright-mcp](https://github.com/microsoft/playwright-mcp) | 41,122 / TS | Apache-2.0 | 2026-12-15 (Very Active) | Standard browser MCP | Gold-standard Accessibility Snapshot + compact `ref` ID interaction pattern. | Browser-only; zero support for native Win32/WPF/WinUI/Qt/COM desktop apps. |
| [simular-ai/Agent-S](https://github.com/simular-ai/Agent-S) | 13,216 / Swift+Py | Apache-2.0 | 2026-12-14 (Active) | `gui_agents/`, `agent_s4/`, `app/` | End-to-end desktop agent harness; OSWorld benchmark leader claims (**Self-Reported / Paper**). | Full agent loop rather than a standalone low-token Windows perception runtime. |
| [bytedance/UI-TARS-desktop](https://github.com/bytedance/UI-TARS-desktop) | 39,603 / TS | Apache-2.0 | 2026-10-09 (**ARCHIVED**) | Archived repo | Vision-first multimodal GUI agent stack. | **Archived** — do not build on it; vision-first token/latency profile. |
| [screenpipe/screenpipe](https://github.com/screenpipe/screenpipe) | 22,783 / Rust | **Screenpipe Commercial License** (non-OSI) | 2026-12-16 (Active) | `crates/`, `LICENSE.md` | Continuous passive local recording & OCR/audio workflow discovery. | Not an interactive low-latency control runtime; commercial license restricts business use. |
| Early/Niche MCPs (`deploymenttheory/windows-mcp-server` 20★ Go, `YordiLorenzo/oriel` 3★ C#, `cmalpass/clif` 1★ C#) | 1–20★ | MIT / Apache-2.0 | Nov–Dec 2026 | `oriel` has only 3 source files (`Engine.cs`, `Mcp.cs`, `Program.cs`) | Single-binary packaging, post-action change summaries. | Too early/minimal; claims (e.g., universal reliability) lack independent benchmark evidence. |

**Verified Supporting Ecosystem `[FACT]`**:
- **Benchmarks**: [microsoft/WindowsAgentArena](https://github.com/microsoft/WindowsAgentArena) (930★, MIT, pushed 2026-10-26), [xlang-ai/OSWorld](https://github.com/xlang-ai/OSWorld) (3,313★, Apache-2.0, pushed 2026-12-14), [likaixin2000/ScreenSpot-Pro-GUI-Grounding](https://github.com/likaixin2000/ScreenSpot-Pro-GUI-Grounding) (395★, MIT, pushed 2026-12-04).
- **Windows UIA Bindings**: [FlaUI/FlaUI](https://github.com/FlaUI/FlaUI) (3,250★, C#, MIT), [pywinauto/pywinauto](https://github.com/pywinauto/pywinauto) (6,510★, Python, BSD-3-Clause), [yinkaisheng/Python-UIAutomation-for-Windows](https://github.com/yinkaisheng/Python-UIAutomation-for-Windows) (3,593★, Python, Apache-2.0), [leexgone/uiautomation-rs](https://github.com/leexgone/uiautomation-rs) (209★, Rust, Apache-2.0, pushed 2026-12-12).

### 1.2 What to Borrow vs. What Not to Copy `[REC]`

- **Borrow**:
  1. **Tri-state evidence (`Known` / `Absent` / `Unknown`) & fail-closed actionability gates** from `vercel-labs/agent-desktop` — never treat a failed UIA read as "false".
  2. **Compact `ref` IDs + Snapshot IDs + Drill-down** from `microsoft/playwright-mcp` & `agent-desktop`.
  3. **One-use `capture_id` binding** from `trycua/cua` (`cua-driver`) — pixel/SoM clicks must match the exact capture they came from.
  4. **Hybrid GUI + Native App API/COM** concept from `microsoft/UFO`, but exposed cleanly as a **pluggable perception/action channel** without coupling to an agent loop.
  5. **UI tree diff & incremental change replies** from `mediar-ai/terminator` and `sbroenne/mcp-windows`.
- **Do NOT Copy**:
  1. **Monolithic AgentOS coupling** (`microsoft/UFO`, `Agent-S`): keep planning/prompts strictly outside the runtime.
  2. **Pure-vision default** (`OmniParser`, `UI-TARS-desktop`): screenshots must be an escalated fallback, never the default channel.
  3. **AGPL / Non-OSI dependencies** (`cua-perception` AGPL-3.0 YOLO, `screenpipe` commercial license): keep core MIT/Apache-2.0 clean.
  4. **Unbounded or naive node-count-only truncation** (`Windows-MCP` flat 500-node cap): replace with priority-ranked **hard token-budget compilation**.

### 1.3 Clear Differentiation Opportunity `[REC]`

Even in late 2026 with `vercel-labs/agent-desktop` (29k★) and `CursorTouch/Windows-MCP` (13k★), **nobody has combined all four of these in one Windows-first, model-agnostic runtime**:
1. **Multi-Channel Windows Fusion** (App API/COM + CDP/DOM + Event-driven UIA/MSAA + File/Log + On-demand WinRT OCR / SoM / Vision crop) under one unified ref/snapshot protocol.
2. **Deterministic Hard Token-Budget Compiler** enforced in local code (not prompts), combining semantic pruning + event-driven incremental diffs.
3. **Strict Closed-Loop Action Safety** (pre-action hit-test/occlusion/UIPI/stability verification + post-action effect witness + refusal over guessing).
4. **Windows-Native Depth without Cross-OS LCD Compromises** (COM MTA + `IUIAutomationCacheRequest`, WGC dirty-rect diff, per-monitor DPI v2, UIPI elevation detection, local PII redaction).

---

## 2. Project Positioning, Target Users, Core Selling Points & Differentiation

### 2.1 Project Positioning `[REC]`

**WinPercept** is a **local, model-agnostic Windows perception and verified-execution runtime**. Conceptually, it sits between *any* external AI Agent/LLM and the Windows operating system—acting as a **compiler and safety gate** that turns noisy OS state into minimal, verifiable, token-budgeted facts.

| In Scope (What WinPercept IS) | Out of Scope (What WinPercept IS NOT) |
| :--- | :--- |
| Multi-channel Windows state perception (COM, CDP, UIA/MSAA, File/Log, on-demand OCR/SoM/Vision) | An LLM client, prompt framework, or ReAct planning loop |
| Local hard token-budget compiler (pruning, ranking, semantic diffing) | A chat desktop app or general personal assistant UI |
| Versioned snapshot store, stable control identity, ambiguity/staleness resolver | A VM hypervisor or cloud sandbox farm (leave that to `trycua/cua` or Windows Sandbox) |
| Pre-action actionability verifier + post-action `EffectWitness` diff generator | An unrestricted PowerShell/Registry backdoor exposed as a default perception tool |
| Local privacy redaction, risk classification, and human-takeover gate | A training framework for custom vision-language models |

### 2.2 Target Users & Concrete Use Cases `[REC]`

| User Persona | Core Pain Point Today | How WinPercept Helps |
| :--- | :--- | :--- |
| **1. AI Agent & Coding-Agent Developers** (MCP / SDK / CLI integrators) | Every desktop step burns 1,500–4,000 vision/tree tokens, misclicks shifted buttons, or stalls on large Electron/ERP trees. | Plugs in via MCP/CLI/SDK; works even with **text-only** fast models; returns compact diffs + guaranteed click verification. |
| **2. Enterprise RPA & Internal Ops Teams** | Legacy WinForms/WPF/SAP/Office apps lack web APIs; uploading screenshots of customer/financial data to cloud VLMs violates compliance. | Keeps perception local; routes Office via COM and legacy UI via UIA; redacts sensitive fields before serialization; enforces fail-closed confirmation gates. |
| **3. Desktop QA & Automation Engineers** | Coordinate tests break on DPI/theme/layout changes; UIA scripts are fragile and hard to debug when an element silently fails to respond. | Stable multi-factor element identity, deterministic `EffectWitness` post-action assertions, and structured failure-sample bundles. |
| **4. GUI-Agent Researchers** | Hard to tell whether a benchmark failure on `WindowsAgentArena` was caused by bad LLM planning or broken UI perception/grounding. | Clean perception substrate with full telemetry (channel used, latency, token count, refusal reason) to isolate perception vs. reasoning errors. |

### 2.3 Core Selling Points (Engineering Guarantees) `[REC]`

1. **Zero-Screenshot Default + Local Hard Token Budget**: Screenshots are disabled by default. Local code—not prompt instructions—enforces an exact byte/token budget per response (e.g., `<= 1,200 tokens` for a focused window snapshot, `<= 350 tokens` for a post-action diff `[EST]`), guaranteeing predictable cost and zero context explosion.
2. **Multi-Channel Windows Fusion Under One `ref` Protocol**: Whether a control comes from Office COM, Chrome/WebView2 CDP, Windows UIA/MSAA, or an escalated WinRT OCR/SoM crop, the external agent sees one unified `ref` handle and one consistent action/error schema.
3. **Fail-Closed Accuracy (Refuse Over Guess)**: Never silently click a stale or ambiguous target. Before any physical click, the runtime verifies `Enabled`, `Visible`, `Hit-Test` (not occluded by another window/toast), `Geometry Stability`, and `UIPI` (User Interface Privilege Isolation) match. If uncertain, it returns a structured `RefusalReason` + recovery suggestion.
4. **Speed via Locality & Compound Primitives**: Event-driven caching (`IUIAutomationEventHandler` + `WinEventHook`), batched `IUIAutomationCacheRequest`, and compound operations (`act_and_verify`, `wait_until`, `batch_steps`) cut both OS traversal latency and expensive LLM round-trips.
5. **Model-Agnostic & Text-Model Friendly**: Because 80–90% of standard desktop tasks (`[EST]`) resolve cleanly via structured channels (COM/CDP/UIA), even cheap, fast **text-only** LLMs or small local models can drive Windows accurately—reserving VLMs strictly for custom-rendered canvases.

### 2.4 Comparison vs. Existing Approaches `[FACT]` / `[REC]`

| Dimension | Pure-Vision CUA (`OmniParser`, `UI-TARS`) `[FACT]` | Cross-OS A11y CLI (`vercel-labs/agent-desktop`) `[FACT]` | Python Windows MCP (`CursorTouch/Windows-MCP`) `[FACT]` | Desktop AgentOS (`microsoft/UFO`) `[FACT]` | **WinPercept (This Design)** `[REC]` |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Model Agnostic / Thin Runtime** | Partial (needs VLM) | Yes (CLI / C FFI / MCP) | Yes (MCP) | No (coupled AgentOS) | **Yes (MCP + CLI + SDK + Local IPC)** |
| **Default Token Cost** | High (full screenshots) | Low–Medium (A11y JSON) | Medium (flat 500-node cap) | High (screenshots + RAG + multi-agent) | **Strict local hard token budget + diffs** |
| **Windows Multi-Channel Fusion** | Vision only | A11y tree only | UIA + IA2 + screenshot + raw OS tools | UIA + Vision + COM (coupled) | **COM + CDP + UIA/MSAA + File/Log + OCR/SoM** |
| **Canvas / Legacy App Fallback** | Always vision | Hard wall (no visual fallback) | Full screenshot fallback | Vision fallback | **Escalated ROI crop → WinRT OCR → SoM → VLM** |
| **Pre-Action Safety & Post-Action Proof** | Weak (pixel guess) | Strong (actionability + witness) | Partial (consent/recovery) | App-agent heuristic | **Fail-closed pre-check + `EffectWitness` + UIPI/PII guard** |
| **License Hygiene** | CC-BY-4.0 / AGPL traps | Apache-2.0 | MIT | MIT | **MIT / Apache-2.0 clean core (no AGPL)** |

---

## 3. Overall Architecture, Module Breakdown & Data Flow

### 3.1 Layered System Architecture `[REC]`

WinPercept uses a **local single-daemon + thin-client** architecture (`winperceptd` over Windows Named Pipe `\\.\pipe\winpercept-<uid>`). Keeping one warm local daemon allows persistent UIA/WinEvent hooks, hot caches, and CDP sessions—avoiding cold-start penalties on every MCP or CLI call.

```mermaid
flowchart TD
    Agent["External LLM / Agent (Any Model, Any Framework)"]

    subgraph L1["L1: Transport & Client Surface"]
        MCP["MCP Server (stdio / Streamable HTTP)"]
        CLI["CLI (winpercept)"]
        SDK["SDKs (Python / TS / C ABI)"]
    end

    subgraph L2["L2: Session, Policy & Privacy Gate"]
        Policy["Policy Engine (Allowlist, Risk Tier, UIPI Check)"]
        Redactor["Local PII & Secret Redactor"]
        Takeover["Human-Takeover & Consent Broker"]
    end

    subgraph L3["L3: Perception & Token-Budget Core"]
        Router["Channel Router (Cost & Capability Scoring)"]
        Cache["Event-Driven State Store & Snapshot Ring"]
        Resolver["Identity & Version Resolver (ref <-> Fingerprint)"]
        Compiler["Hard Token-Budget Compiler (Prune, Rank, Diff)"]
    end

    subgraph L4["L4: Closed-Loop Action & Verification"]
        PreCheck["Pre-Action Verifier (Hit-Test, Occlusion, Stability)"]
        Executor["Action Executor (Pattern/API First -> SendInput)"]
        Witness["Post-Action EffectWitness (Events + Diff + DirtyRect)"]
    end

    subgraph L5["L5: Pluggable Windows Channel Adapters"]
        ChCOM["ch-com (Office / Shell / App COM)"]
        ChCDP["ch-cdp (Chromium / Edge / Electron / WebView2)"]
        ChUIA["ch-uia (UIA3 CacheRequest + MSAA / IA2)"]
        ChSys["ch-sys (Window / Process / File / Log / Clipboard)"]
        ChVis["ch-vis (WGC Capture + WinRT OCR + SoM + Crop)"]
    end

    subgraph L6["L6: Observability"]
        Recorder["Flight Recorder (Metrics, Traces, Failure Bundles)"]
    end

    Agent --> MCP & CLI & SDK
    MCP & CLI & SDK --> Policy
    Policy --> Router & PreCheck
    Router --> ChCOM & ChCDP & ChUIA & ChSys & ChVis
    ChCOM & ChCDP & ChUIA & ChSys & ChVis --> Cache
    Cache --> Resolver
    Cache --> Compiler
    Compiler --> Redactor --> Agent
    PreCheck --> Takeover --> Executor
    Executor --> ChCOM & ChCDP & ChUIA & ChVis
    Executor --> Witness
    Witness --> Cache
    Witness --> Compiler
    L3 -.-> Recorder
    L4 -.-> Recorder
```

### 3.2 Module Breakdown & Contracts `[REC]`

| Module | Core Responsibility | Key Input -> Output Contract | Isolation / Concurrency Rule |
| :--- | :--- | :--- | :--- |
| **`transport`** | Adapts MCP, CLI, SDK, and Named Pipe RPC to one internal `RuntimeRequest` / `RuntimeResponse` schema. | Wire JSON/RPC -> Typed `Request` | Stateless; enforces request schema & max payload size. |
| **`policy_privacy`** | Enforces app/window allowlists, risk tiers (`READ`, `MUTATE`, `DESTRUCTIVE`, `AUTH`), UIPI privilege boundaries, and pre-serialization PII masking. | `Request` + `RawPayload` -> `Permit / Deny / AskHuman` + `RedactedPayload` | Runs synchronously before execution and before *any* data leaves the daemon. |
| **`channel_router`** | Selects primary and fallback channels per target `(hwnd, process, window_class, task_intent)` using deterministic capability & cost rules. | `ObserveQuery` -> Ordered `ChannelPlan` | Pure decision logic + cached app capability table (`TTL = 60s`). |
| **`state_store`** | Maintains per-window cached UI subtrees, snapshot ring buffer (last `N=16` snapshots/session), and dirty flags driven by OS events. | OS Events + Adapter Snapshots -> Versioned `Snapshot(snap_id, epoch)` | Lock-free reads / RwLock per `hwnd`; never blocks on dead apps. |
| **`identity_resolver`** | Maps short opaque `ref` handles (`e12`) to multi-factor fingerprints (`RuntimeId`, `AutomationId`, role, name, anchor path, geometry) and detects staleness/ambiguity. | `(snap_id, ref_id)` -> `ResolvedTarget` or `Stale / Ambiguous Error` | Strictly session-scoped; refuses cross-session or cross-epoch silent remapping. |
| **`budget_compiler`** | Compiles raw channel nodes into minimal output under a **hard token cap** (`max_tokens`) via structural pruning, task-relevance ranking, and diffing. | `Tree / Delta` + `TokenBudget` -> `CompactPayload` + `TruncationMap` | Deterministic local code; exact token counter guarantees `actual_tokens <= budget`. |
| **`action_engine`** | Runs fail-closed pre-action checks, dispatches semantic actions first (`Invoke`/`Value`/COM/CDP) before physical input, and builds post-action `EffectWitness`. | `ActionRequest` -> `ActionResult(status, witness, delta)` | Serializes physical mouse/keyboard actions via a global input mutex; semantic COM/CDP/UIA actions can run window-scoped. |
| **`channel_adapters`** | Five isolated Windows adapters (`ch-com`, `ch-cdp`, `ch-uia`, `ch-sys`, `ch-vis`). | Channel Command -> Tri-State Evidence (`Known`/`Absent`/`Unknown`) | Each cross-process COM/UIA call runs on a dedicated **MTA worker pool** with hard timeouts (`150ms` op / `500ms` walk) so frozen apps never hang the daemon. |
| **`flight_recorder`** | Logs per-step latency breakdown, channel hit rates, token counts, refusal codes, and opt-in redacted failure bundles for evaluation. | Internal Events -> JSONL Trace + Replay Pack | Async ring-buffer writer; zero hot-path latency impact. |

### 3.3 End-to-End Closed-Loop Data Flow `[REC]`

A key speed principle is **collapsing `act + wait + re-observe` into one local round-trip** (`act_and_verify`) so the LLM does not spend an extra API call just to ask "did my click work?".

```mermaid
sequenceDiagram
    participant A as External Agent / LLM
    participant G as Policy & Redactor
    participant C as Router / Store / Compiler
    participant E as Action & Witness Engine
    participant W as Windows OS (COM / CDP / UIA / WGC)

    Note over A,W: Step 1: Minimal Observation (Zero Screenshot Default)
    A->>G: observe(scope="focused_window", mode="diff", max_tokens=800)
    G->>C: Permit READ
    C->>W: Check dirty flags (WinEvent / UIA events) -> Incremental UIA CacheRequest
    W-->>C: Changed subtree nodes (tri-state evidence)
    C->>C: Update Snapshot(s7), assign compact refs, compile <= 800 tokens
    C->>G: Compact diff payload
    G->>G: Mask passwords / tokens / PII fields
    G-->>A: {snap_id:"s7", channel:"uia", tokens:240, delta:[...]}

    Note over A,W: Step 2: Verified Action (Single Round-Trip)
    A->>G: act(snap_id="s7", ref="e14", op="click", expect="dialog_close_or_value_change")
    G->>G: Check risk tier & UIPI boundary
    G->>E: Permit MUTATE
    E->>W: Pre-check: Resolve ref -> Enabled + Visible + HitTest + 2-sample Stability
    alt Pre-check fails (Stale / Occluded / Ambiguous / UIPI blocked)
        E-->>A: {status:"REFUSED", code:"OCCLUDED_BY_WINDOW", occluder:"Toast", recovery:[...]}
    else Pre-check passes
        E->>W: Dispatch semantic InvokePattern (or physical SendInput fallback)
        E->>W: Wait settle window (50-300ms) & capture EffectWitness (events + diff)
        W-->>E: PropertyChanged / WindowClosed / DirtyRect evidence
        E->>C: Compile minimal post-action delta (<= 350 tokens)
        C->>G: Redact delta
        G-->>A: {status:"OK", snap_id:"s8", witness:{verified:true, signals:[...]}, delta:[...]}
    end
```

### 3.4 Three Non-Negotiable Architectural Invariants `[REC]`

1. **Daemon Continuity with Zero-Config UX**: CLI/MCP automatically connects to `winperceptd` via Named Pipe and auto-starts it on demand with an idle auto-exit timeout (e.g., `10 min`). Users never manually manage services, yet repeated tool calls reuse warm UIA caches and event listeners.
2. **Tri-State Evidence Everywhere**: Inspired by `vercel-labs/agent-desktop`, every property from every channel is `Known(T) | Absent | Unknown(err)`. Downstream gates and the compiler never flatten `Unknown` into `false`.
3. **Opaque, Session-Scoped Handles**: Callers never hold raw `HWND` pointers or raw screen coordinates unless explicitly in escalated visual mode bound to a one-use `capture_id`. Every action references `(session_id, snap_id, ref_id)`, making replay, auditing, and staleness rejection trivial.

---

## 4. External Interface Design (MCP, CLI, SDK & Local IPC)

### 4.1 Design Principle: One Core Contract, Four Thin Surfaces `[REC]`

Every external interface is a thin adapter over one canonical **JSON-RPC 2.0** contract served by `winperceptd` on a per-user Windows Named Pipe (`\\.\pipe\winpercept-v1-<user_sid>`).

- **Why keep the tool surface small (8 verbs)?** Each MCP tool schema costs ~100–140 tokens on *every* LLM turn (`[EST]`). Exposing 40 narrow tools wastes 4,000+ tokens per turn before observation even starts. Keeping **8 orthogonal verbs** holds total schema overhead under ~950 tokens (`[EST]`).
- **Why support CLI alongside MCP?** Coding agents with shell tools can call `winpercept` CLI on demand with **zero** persistent MCP schema overhead, while GUI/chat agents plug in natively via MCP `stdio`.

### 4.2 The 8 Core Primitives `[REC]`

| Verb | Purpose | Default Budget Cap `[EST]` | Model Round-Trips Saved |
| :--- | :--- | :--- | :--- |
| `desktop_list` | Enumerate monitors, visible windows (`win_id`, process, title, focus, UIPI level, available channels). | `<= 250 tok` | Avoids blindly reading wrong windows. |
| `observe` | Observe active/target window, active popup surface, or drill-down `ref` subtree (`mode: summary \| interactive \| diff \| subtree`). Never returns screenshots by default. | `<= 1,200 tok` (full) / `<= 350 tok` (diff) | Replaces raw full-tree dumps & full screenshots. |
| `query` | Local structured lookup without dumping a tree (`role`, `text`, `automation_id`, `near_ref`, or `channel_query` for COM/CDP/File). Returns top-`K` (`K=5`) refs. | `<= 300 tok` | Skips full `observe` when the agent already knows what control it wants. |
| `act` | Fail-closed verified action on `(snap_id, ref)` or `(capture_id, mark_id)`: pre-check -> dispatch -> settle wait -> `EffectWitness` + post-action delta. | `<= 350 tok` | Collapses `act + sleep + re-observe` (3 turns -> **1 turn**). |
| `batch` | Execute an ordered list of local steps (`type`, `select`, `click`, `wait_for`) atomically with `stop_on_failure=true` and final diff. | `<= 500 tok` | Collapses multi-field form filling (`N` turns -> **1 turn**). |
| `wait_for` | Event-driven local wait (`window_open`, `control_appear`, `enabled`, `value_change`, `ui_idle`) with hard timeout. | `<= 150 tok` | Eliminates LLM polling loops. |
| `inspect_visual` | Explicit opt-in escalated visual perception on a scoped ROI (`ref` bbox or window): Stage 1 WinRT OCR text boxes (no image); Stage 2 SoM annotated crop + one-use `capture_id`. | `<= 400 tok` (OCR) / 1 cropped image (SoM) | Confines vision tokens to unobservable regions only. |
| `session_control` | Configure hard token budget, inspect channel health/permissions, pass human-consent approval tokens, or request/resume human takeover. | `<= 200 tok` | Clean lifecycle & safety governance. |

### 4.3 Token-Compact Output Format vs. Verbose JSON `[REC]`

All read/action verbs accept `format: "compact" | "json"` (default `"compact"` for MCP/CLI to save **55–65% tokens** vs. raw JSON `[EST]`, `"json"` default for programmatic SDKs).

**Example `observe` response (`format="compact"`, ~95 tokens `[EST]`):**

```text
snap: s7 | win: w3 (notepad.exe "Untitled - Notepad") | ch: uia | epoch: 42 | tok: 94/800 | complete: true
[e1] menubar "Application"
  [e2] menuitem "File" (expandable)
  [e3] menuitem "Edit" (expandable)
[e4] edit "Text Editor" (focused, editable) val="Hello world"
[e5] statusbar | text="Ln 1, Col 12 | 100% | Windows (CRLF) | UTF-8"
--- truncated: 0 | drilldown: observe(ref="e2")
```

**Example `act` response — Verified Success vs. Fail-Closed Refusal (`format="json"`):**

```json
// 1) Verified Success (single round-trip: act + witness + delta)
{
  "status": "OK",
  "action_id": "a19",
  "snap_id": "s8",
  "channel_used": "uia.invoke_pattern",
  "latency_ms": { "precheck": 14, "dispatch": 9, "settle": 65, "diff": 18 },
  "witness": {
    "verified": true,
    "confidence": "HIGH",
    "signals": ["window_opened:w4(Save As)", "focus_changed:w4:e2(File name)"]
  },
  "delta_compact": "+win w4 \"Save As\" (dialog)\n+ [e2] edit \"File name\" (focused) val=\"*.txt\"\n+ [e3] button \"Save\" (enabled)\n+ [e4] button \"Cancel\" (enabled)",
  "tokens_used": 112
}
```

```json
// 2) Fail-Closed Refusal (never guesses)
{
  "status": "REFUSED",
  "code": "OCCLUDED_BY_WINDOW",
  "ref": "s7:e14",
  "evidence": {
    "target_rect": [820, 510, 900, 542],
    "hit_window": "ShellExperienceHost.exe (Notification Toast)",
    "uipi_ok": true
  },
  "recovery_hints": [
    "dismiss_occluder(win_id='w9')",
    "act(ref='s7:e14', op='invoke_semantic_only')",
    "observe(scope='focused_window', mode='diff')"
  ]
}
```

### 4.4 Surface-by-Surface Integration Matrix `[REC]`

| Surface | Target Consumer | Transport | Invocation Example |
| :--- | :--- | :--- | :--- |
| **MCP Server** | Claude Desktop/Code, Cursor, Codex, VS Code, MCP-compatible agents | `stdio` (default) or localhost Streamable HTTP (`127.0.0.1` + bearer token) | `winpercept mcp --budget 1000 --policy standard` |
| **CLI (`winpercept`)** | Shell-capable coding agents, bash/PowerShell scripts, QA CI | Spawns/connects to `winperceptd` via Named Pipe | `winpercept observe --win active --diff --max-tokens 600`<br>`winpercept act s7:e3 click --expect dialog_close` |
| **Python & TS SDKs** | LangGraph, CrewAI, AutoGen, custom agent loops, benchmark harnesses | Typed wrapper over Named Pipe JSON-RPC (zero subprocess fork overhead) | `res = await wp.act("s7:e3", "click", expect="dialog_close")` |
| **C ABI (`winpercept.dll`)** | Rust, C#, C++, Go native apps embedding the runtime in-process | C FFI (`wp_session_open`, `wp_call_json`, `wp_free_str`) | Direct in-process call without pipe serialization |

### 4.5 Protocol Versioning & Model-Agnostic Guarantees `[REC]`

- **Capability Negotiation**: `session_control(op="handshake")` returns supported channels, Windows build, DPI mode, elevation status, and whether the caller model supports images (`caller_supports_vision: bool`). If `false`, `inspect_visual` automatically stays on OCR text boxes and never emits base64 images.
- **Idempotency Keys**: Every mutating `act` or `batch` accepts an optional `idempotency_key` (UUID) so retries after MCP transport drops do not double-click "Submit" or double-type text.
- **Explicit Token Accounting**: Every response includes `tokens_used`, `token_budget`, and `truncated_nodes_count`, allowing external agent frameworks to track exact runtime cost.

---

## 5. Perception Channel Priority & Routing Decision Table

### 5.1 Complete Perception Channel Catalog (Applicability, Cost & Failure Modes) `[FACT]` / `[EST]`

Every perception technique has a strict operating envelope. Channels are ordered from **lowest token/latency cost & highest determinism** (`P0`) to **highest cost fallback** (`P9`).

| Priority | Channel / Method | Applicable Conditions | Latency `[EST]` | Token Cost `[EST]` | Concrete Failure Modes `[FACT]` |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **P0** | **Event Stream + Local Cache / Diff** (`WinEventHook`, UIA Events, Snapshot Ring) | Repeated steps in the same window; waiting for state transitions. | `1–15 ms` | `80–350 tok` (delta only) | Missed events in buggy custom UIA providers; stale cache if app redraws via raw GDI/Direct2D without firing UIA events (mitigated by dirty-rect / TTL re-sync). |
| **P1** | **Files, Logs, Process, Clipboard & Shell Metadata** (`ch-sys`) | Reading command output, verifying file saves/downloads, checking running processes/window list, reading structured docs. | `1–20 ms` | `50–300 tok` | File locked by writer; log buffering delay; does not show visual UI layout or unsaved in-memory edits. |
| **P2** | **Native App API / COM** (`ch-com`: Office COM, Shell COM, App IPC) | Excel ranges/formulas, Word docs, Outlook mail, Explorer selected files, apps exposing Automation COM/IPC. | `5–40 ms` | `100–400 tok` | COM registration missing or 32/64-bit mismatch; target app busy inside a modal dialog (`RPC_E_CALL_REJECTED`); security/trust prompts; not available for third-party apps. |
| **P3** | **DOM / CDP** (`ch-cdp`: Chrome DevTools Protocol / WebView2) | Chrome, Edge, Electron, or WebView2 apps started with remote debugging or attached extension bridge. | `10–50 ms` | `200–900 tok` | Debugging port disabled by default in user browsers/corporate Electron apps; cross-origin `iframe` / closed Shadow DOM limits; canvas/WebGL content still opaque. |
| **P4** | **Windows UI Automation 3 (`UIA3` + `CacheRequest`)** (`ch-uia`) | WinUI 3, WPF, WinForms, modern Win32, UWP, Qt6, Chromium/Electron with a11y enabled (default general-purpose channel). | `15–120 ms` (batched) | `300–1,200 tok` (pruned) | Huge flat grids (10k+ rows) stall target process; Chromium deep anonymous wrapper chains; broken custom providers returning `Name=""` or wrong `BoundingRectangle`; hung UI thread causes COM timeout; blocked across UIPI boundary. |
| **P5** | **MSAA / IAccessible2 (`IA2`)** (`ch-uia` legacy bridge) | Legacy Win32/MFC/Delphi/VB6 controls, Firefox/Gecko or older Chromium/Electron builds where UIA bridge drops text runs. | `20–100 ms` | `300–1,000 tok` | 32-bit/64-bit marshaling quirks; incomplete state flags; lacks modern UIA patterns (`Toggle`, `Grid`, `Scroll`). |
| **P6** | **ROI WinRT OCR (`Windows.Media.Ocr` + WGC/DXGI)** (`ch-vis`) | Canvas, custom-drawn ERP/POS, RDP/VNC/Citrix, PDF viewer images, owner-drawn toolbars where UIA/MSAA returns empty/sparse nodes. | `40–150 ms` (CPU/NPU) | `150–450 tok` (text+bbox only, **0 image tokens**) | Misses icon-only buttons with no text; misreads low-contrast/tiny fonts; cannot tell `disabled` vs `enabled` or `checked` vs `unchecked` reliably. |
| **P7** | **Scoped Set-of-Marks (`SoM`) Overlay on ROI** (`ch-vis`) | Icon-only toolbars, mixed icon+text custom UIs, ambiguous regions where OCR alone fails; combines UIA/OCR/CV candidate boxes with numbered badges on a cropped region. | `60–180 ms` | `~250–650 img tok` (cropped ROI) | Badge occlusion on tiny dense icons; CV contour heuristics produce false boxes on noisy backgrounds; requires caller model to support vision. |
| **P8** | **Optional Local Small Model (ONNX / DirectML)** (`ch-vis` plugin) | Offline/privacy-strict environments needing icon detection/captioning (e.g., MIT-licensed detector weights) without sending pixels to cloud APIs. | `80–350 ms` (iGPU/dGPU) / `600–1,800 ms` (CPU) | `200–500 tok` (structured JSON) | Heavy binary/model download (`200MB–2GB`); slow on CPU-only office laptops; license risk if using AGPL YOLO code (must restrict to MIT/Apache-2.0 ONNX models). |
| **P9** | **Full-Window / Full-Screen Vision Fallback** (External VLM) | Games, CAD/3D viewports, creative canvases (Photoshop/Figma/Blender), CAPTCHAs/visual verification, or after P4–P7 fail. | `200 ms` local + `1–4 s` VLM | `1,000–2,500+ img tok` | High token cost & latency; coordinate drift on HiDPI scaling; privacy exposure of whole screen; cannot verify invisible OS state without re-capturing. |

---

### 5.2 Deterministic Channel Routing Decision Table `[REC]`

| Target Archetype / Detection Signal | Task Intent | Primary Channel | Fallback Sequence | Hard Escalation / Refusal Trigger |
| :--- | :--- | :--- | :--- | :--- |
| **Any app — file, log, clipboard, process check** | Verify file saved, read log/CSV/output | `P1 ch-sys` | `P4 ch-uia` | Never open Notepad/Explorer GUI just to read a file or log. |
| **Excel / Word / Outlook / Explorer** (`EXCEL.EXE`, `WINWORD.EXE`, `OUTLOOK.EXE`) | Read/write cells, text, mail, selected paths | `P2 ch-com` | `P4 ch-uia` -> `P6 OCR` | If COM returns `RPC_E_CALL_REJECTED` (modal dialog open), immediately switch to `P4 ch-uia` on the modal dialog! |
| **Chrome / Edge / Electron / WebView2** (`Chrome_WidgetWin_1`, `WebView2`) | Read/operate web DOM | `P3 ch-cdp` (if attached) **else** `P4 ch-uia` | `P5 IA2` -> `P6 OCR` -> `P7 SoM` | If `uia_quality_score < 0.25` (a11y renderer disabled or `<canvas>` app), escalate directly to `P6 OCR` / `P7 SoM`. |
| **WinUI 3 / WPF / WinForms / UWP / Standard Win32** | Standard buttons, forms, menus, tables | `P0 Cache/Diff` + `P4 ch-uia` | `P5 MSAA` -> `P6 OCR` -> `P7 SoM` | If target control has `Name=Absent` & `ControlType=Custom/Pane` covering >30% area, escalate ROI to `P6/P7`. |
| **Legacy Win32 / MFC / Delphi / Qt5 / Java** | Legacy ERP, industrial/finance tools | `P4 ch-uia` | `P5 MSAA/IA2` -> `P6 OCR` -> `P7 SoM` | Many Delphi/owner-drawn grids expose 1 giant `Pane`: trigger `P6 OCR` on that pane's bounding box only. |
| **RDP / VNC / Citrix / Game / DirectX / Canvas** (`mstsc.exe`, `CDViewer.exe`, D3D fullscreen) | Operate remote or pure-graphics UI | `P6 ROI OCR` | `P7 ROI SoM` -> `P8 Local ONNX` -> `P9 VLM` | Skip `P4 UIA` interior walk completely (known opaque client area) to save 100–500ms. |
| **Elevated Admin Window / UAC / Secure Desktop** (`target_integrity > runtime_integrity` or `OpenInputDesktop` fails) | Any read or action | **None (Fail-Closed)** | Request **Human Takeover** | Never fake success or blindly send `SendInput` (Windows UIPI silently drops it!). Return `REFUSED: UIPI_BLOCKED`. |

---

### 5.3 Directly Implementable Channel Router Algorithm (Pseudocode) `[REC]`

```python
def route_observe(req: ObserveRequest, win: WindowMeta, cap_cache: AppCapCache) -> ChannelPlan:
    # 1. Fail-closed security & privilege boundary check
    if win.is_secure_desktop or win.integrity_level > runtime.integrity_level:
        return ChannelPlan.refuse(
            code="UIPI_ELEVATION_REQUIRED",
            hint="Target window runs elevated; request human takeover or elevated helper."
        )

    # 2. Non-GUI data intents bypass GUI entirely (fastest & cheapest)
    if req.intent in ("read_file_state", "check_process", "read_clipboard", "tail_log"):
        return ChannelPlan(primary="ch-sys", fallbacks=[])

    # 3. Warm cache fast-path when OS event hooks confirm no structural dirty flag
    if req.mode == "diff" and cap_cache.is_clean(win.hwnd, req.since_snap_id):
        return ChannelPlan(primary="ch-cache-noop", fallbacks=[])

    # 4. Known opaque client windows skip deep UIA tree walking
    if win.process_name in OPAQUE_CLIENT_PROCS or win.has_directx_fullscreen:
        return ChannelPlan(primary="ch-vis:ocr_roi", fallbacks=["ch-vis:som_roi", "ch-vis:vlm_roi"])

    # 5. Structured channel selection by verified app capability
    caps = cap_cache.get_or_probe(win)  # TTL 60s
    plan = []

    if caps.com_available and req.intent in ("read_document", "edit_spreadsheet", "list_selection"):
        plan.append("ch-com")
    if caps.cdp_ws_url is not None and win.is_chromium_or_webview2:
        plan.append("ch-cdp")

    # UIA3 is the universal default unless previous probes proved UIA is dead/empty on this HWND
    if caps.uia_quality_score >= 0.25:
        plan.append("ch-uia")
    if caps.ia2_or_msaa_available:
        plan.append("ch-msaa")

    # Visual fallbacks are only executed if all earlier structured channels fail quality gates
    if req.allow_visual_escalation:
        plan.append("ch-vis:ocr_roi")
        if req.caller_supports_vision:
            plan.append("ch-vis:som_roi")

    return ChannelPlan(primary=plan[0], fallbacks=plan[1:])


def compute_uia_quality_score(win_rect: Rect, nodes: list[Node], timed_out: bool) -> float:
    """Detect silent UIA blindness (e.g., owner-drawn pane, disabled Chromium a11y, canvas)."""
    if timed_out and len(nodes) < 3:
        return 0.0
    interactive = [n for n in nodes if n.is_interactive and n.rect.area > 0]
    area_ratio = sum(n.rect.area for n in interactive) / max(win_rect.area, 1)
    # Heuristic thresholds [REC] to be calibrated on benchmark suite:
    if len(interactive) <= 2 and win_rect.area > 200_000:  # Large window with <=2 controls
        return 0.10
    if area_ratio < 0.02 and len(nodes) <= 5:
        return 0.15
    return min(1.0, 0.30 + 0.05 * len(interactive))
```

---

## 6. Snapshot Versioning, Stable Control Identity, Staleness & Ambiguity Handling

### 6.1 Snapshot Versioning & Epoch Invalidation Model `[REC]`

Every observation is stamped into an immutable `SnapshotRecord` stored in a per-session ring buffer (`MAX_SNAPSHOTS = 16`):

```text
SnapshotRecord {
  session_id:   string,          // Isolates all refs to one agent session
  snap_id:      "s1" | "s2" ..., // Monotonic per session; never recycled
  win_id:       string,          // Opaque handle mapped to (hwnd, pid, create_time)
  win_epoch:    u64,             // Increments on modal open, navigation, close, or major StructureChanged
  captured_at:  u64,             // Monotonic ms timestamp
  channel:      ChannelId,       // "com" | "cdp" | "uia" | "msaa" | "vis_ocr" | "vis_som"
  complete:     bool,            // False if walk hit time/node deadline
  content_hash: u64,             // Hash over interactive nodes' fingerprints
  refs:         Map<RefId, ElementFingerprint>
}
```

- **Never Recycle `RefId`s**: Within a session, `e14` is permanently bound to one logical control identity. Across incremental diffs (`s7 -> s8`), if the same control survives, it **keeps** `e14`. If `e14` disappears, `e14` is tombstoned and new controls start at `e15+`—preventing catastrophic misclicks on recycled IDs.
- **Visual `capture_id` One-Use Rule**: Borrowed from `trycua/cua` (`cua-driver`) and strengthened with pixel verification—any visual/SoM observation mints a one-use `capture_id` that expires immediately after one action, after `5,000 ms`, or on any window move/resize/focus/scroll event.

### 6.2 Five-Tier Control Fingerprint (Why `RuntimeId` Alone Fails) `[FACT]` / `[REC]`

Single identifiers fail across real Windows frameworks `[FACT]`:
- `UIA RuntimeId` changes when WPF `VirtualizingStackPanel`, Electron/React, or browser tabs re-render/recycle DOM nodes.
- `AutomationId` is often `Absent` in legacy Win32/web apps, or duplicated across identical table rows (e.g., 20 `"Delete"` buttons sharing `AutomationId="btnDelete"`).
- `Name` mutates dynamically (`"Inbox (3)" -> "Inbox (4)"`).
- Screen `(x, y)` shifts whenever windows move, scroll, or cross monitors with different DPI scales.

WinPercept stores a **5-tier `ElementFingerprint`** per `ref`:

| Tier | Stored Fields | Stability Property | Primary Role |
| :--- | :--- | :--- | :--- |
| **T1: Live Handle** | `(hwnd, pid, uia_runtime_id)` or `(cdp_frame_id, backend_node_id)` or `com_path` | Exact while object lives; `O(1)` lookup | Fast-path live verification |
| **T2: Developer & Ancestor Anchor** | `(automation_id, control_type, class_name)` + `ancestor_chain` (nearest 2 named/ID'd landmarks, e.g., `Dialog("Save As") > Row("invoice.pdf")`) | Survives React/WPF re-renders; distinguishes identical row buttons | Unique disambiguation & controlled re-bind |
| **T3: Semantic Signature** | `(canonical_role, name_raw, name_norm_no_digits, sibling_index_in_anchor)` | Survives dynamic counter suffix changes | Verification & drift detection |
| **T4: Relative Geometry** | `(rel_x, rel_y, rel_w, rel_h)` normalized `[0..1]` inside anchor/client rect + `dpi_scale` | Invariant to window move & DPI scaling | Detects unexpected layout shift (`drift > 0.08`) |
| **T5: Visual Binding (Visual Channel Only)** | `(capture_id, mark_id, roi_dhash_64, ocr_text)` | Exact pixel-patch guard before physical click | Prevents clicking stale visual coordinates |

### 6.3 Deterministic Resolution, Staleness & Ambiguity Algorithm `[REC]`

```python
def resolve_target(snap_id: str, ref_id: str, risk_tier: RiskTier) -> ResolveResult:
    snap = store.get_snapshot(session_id, snap_id)
    if snap is None:
        return Refuse("SNAPSHOT_EXPIRED", hint="Call observe() to get a fresh snap_id.")

    fp = snap.refs.get(ref_id)
    if fp is None:
        return Refuse("UNKNOWN_REF", hint="Ref does not exist in this snapshot.")

    win = os_windows.verify_window(snap.win_id)
    if not win.alive or win.pid != snap.pid:
        return Refuse("WINDOW_CLOSED_OR_REPLACED", hint="Call desktop_list() to inspect windows.")

    # Hard rule: visual/SoM targets use one-use capture_id + live dHash check
    if fp.channel.startswith("vis_"):
        return resolve_visual_target(snap, fp)  # Verifies unused capture_id + dHash dist <= 4

    # Stage 1: Exact Live Handle Check (Tier 1)
    live = adapter(fp.channel).fetch_by_live_handle(win, fp.tier1)
    if live.is_known() and live.role == fp.role:
        if live.name == fp.name_raw or (
            risk_tier != RiskTier.DESTRUCTIVE and normalize_digits(live.name) == fp.name_norm
        ):
            return Resolved(node=live, confidence="EXACT")
        # Same handle now holds a completely different label (recycled UI cell!)
        return Refuse("TARGET_MUTATED", evidence={"was": fp.name_raw, "now": live.name})

    # Stage 2: Epoch / High-Risk Guard — NEVER silently rebind destructive actions
    if risk_tier >= RiskTier.DESTRUCTIVE or win.current_epoch != snap.win_epoch:
        return Refuse(
            "STALE_REF",
            evidence={"snap_epoch": snap.win_epoch, "live_epoch": win.current_epoch},
            hint="UI changed since snapshot; call observe(mode='diff') before retrying."
        )

    # Stage 3: Scoped Re-bind Inside Recorded Ancestor Anchor (Tier 2 + Tier 3 + Tier 4)
    anchor = adapter(fp.channel).find_anchor(win, fp.ancestor_chain)
    if anchor.is_unknown_or_absent():
        return Refuse("ANCHOR_LOST", hint="Parent container changed; call observe(mode='diff').")

    candidates = adapter(fp.channel).search_within(anchor, role=fp.role, auto_id=fp.automation_id, name=fp.name_raw)
    scored = sorted(
        [(score_match(c, fp), c) for c in candidates],
        key=lambda x: x[0],
        reverse=True,
    )

    if len(scored) == 0 or scored[0][0] < 0.85:
        return Refuse("TARGET_NOT_FOUND", hint="Element vanished or changed; call observe(mode='diff').")

    # Ambiguity Guard: NEVER guess if runner-up is close
    if len(scored) >= 2 and (scored[0][0] - scored[1][0]) < 0.15:
        return Refuse(
            "AMBIGUOUS_TARGET",
            candidates=[compact_disambiguator(c) for _, c in scored[:5]],
            hint="Multiple matching controls found; select exact ref from candidates."
        )

    best_score, best_node = scored[0]
    if relative_center_drift(best_node.rel_rect, fp.rel_rect) > 0.08:
        return Refuse(
            "TARGET_MOVED_EXCESSIVELY",
            candidates=[compact_disambiguator(best_node)],
            hint="Control shifted position; confirm new ref before acting."
        )

    return Resolved(node=best_node, confidence="REBOUND_UNIQUE", score=best_score)
```

### 6.4 Staleness & Ambiguity Error Policy Matrix `[REC]`

| Refusal Code | Trigger Condition | Silent Guess Allowed? | Returned Payload to Agent (`<= 200 tok` `[EST]`) |
| :--- | :--- | :--- | :--- |
| `SNAPSHOT_EXPIRED` | `snap_id` evicted from ring buffer or unknown | **No** | Latest `snap_id` available + `observe()` hint |
| `STALE_REF` | Live handle gone AND (`win_epoch` changed OR `risk_tier >= DESTRUCTIVE`) | **No** | Epoch delta summary + `observe(mode="diff")` hint |
| `TARGET_MUTATED` | Live handle alive, but `role` or semantic `name` changed (e.g., virtualized row recycled) | **No** | `{was_name, now_name, ref}` so agent detects list shift immediately |
| `AMBIGUOUS_TARGET` | `>= 2` candidates match with score gap `< 0.15` (e.g., duplicate `"Delete"` buttons) | **No** | Top-5 disambiguated refs with parent row/landmark context |
| `TARGET_MOVED_EXCESSIVELY` | Rebound candidate shifted `> 8%` of container size | **No** | Candidate's new rect & ref for explicit confirmation |
| `VISUAL_CAPTURE_STALE` | One-use `capture_id` reused, expired (`>5s`), window moved, or ROI `dHash` distance `> 4` bits | **No** | Requires fresh `inspect_visual()` on ROI |

---

## 7. Control Tree Pruning, On-Demand Queries, Caching, Events & Diff Rules

### 7.1 Six-Stage Pruning & Local Hard Token-Budget Compiler `[REC]`

Token efficiency is enforced in **local deterministic code**—never delegated to LLM prompt politeness.

1. **Stage 1 — Batched Cross-Process Prefetch (`IUIAutomationCacheRequest`) `[FACT]`**:
   Fetch `RuntimeId`, `AutomationId`, `ControlType`, `Name`, `ClassName`, `BoundingRectangle`, `IsEnabled`, `IsOffscreen`, `HasKeyboardFocus`, and core patterns (`Value`, `Toggle`, `ExpandCollapse`, `SelectionItem`) in **one batched COM round-trip per subtree** instead of per-property IPC calls.
2. **Stage 2 — Walk Guard & Virtualized Container Clamping `[REC]`**:
   - Hard walk limits: `wall_clock <= 500 ms`, `visited_nodes <= 2,500`, `logical_depth <= 16`.
   - Drop `IsOffscreen == Known(true)` nodes by default (keep only if `include_offscreen=true` or node is a focused/selected item).
   - For `List`, `Table`, `DataGrid`, or `Tree` containers with `> 30` children, emit only **visible viewport rows (max 15) + focused/selected row + count stub** (`"+412 rows omitted"`).
3. **Stage 3 — Structural Denoising `[REC]`**:
   - **Transparent Wrapper Folding**: Collapse empty anonymous containers (`Pane`/`Group`/`Custom` with no `Name`, `AutomationId`, `Value`, or non-scroll action) on Chromium/Electron/WebView2 windows (`Chrome_WidgetWin_1`) so deep DOM wrappers do not burn logical depth.
   - **Text-Run Merging & Capping**: Merge contiguous static text runs into one node; truncate display text at `120 chars` in summary views (full value readable via `query(ref=..., field="value")`).
   - **Drop Non-Actionable Chrome**: Omit zero-area nodes, decorative `Image`/`Separator` nodes, and title-bar chrome (`Minimize`/`Maximize`) unless explicitly requested.
4. **Stage 4 — Deterministic Priority Scoring `[REC]`**:
   - `100`: Focused control, active modal dialog, open context menu / dropdown / popover surface.
   - `85`: Controls matching caller's optional `focus_hint` / keywords (local substring/BM25 match).
   - `75`: Visible enabled interactive controls (`button`, `edit`, `combobox`, `checkbox`, `switch`, `tabitem`, `menuitem`, `link`).
   - `55`: Semantic landmarks (`dialog`, `toolbar`, `navigation`, `form`, `statusbar`, `alert`).
   - `35`: Informative text, validation errors, selected table rows.
   - `10`: Disabled controls, repetitive unselected list siblings.
5. **Stage 5 — Exact Hard Token-Budget Packing (Pseudocode) `[REC]`**:

```python
def compile_under_budget(tree: PrunedTree, max_tokens: int, tokenizer: LocalTokenizer) -> CompiledView:
    # Reserve 12% of budget for header + truncation summary footer
    header = format_header(tree.meta, max_tokens)
    reserved = tokenizer.count(header) + 45
    remaining = max(64, max_tokens - reserved)

    # Sort candidate nodes by (priority DESC, tree_preorder ASC)
    ranked = sorted(tree.nodes, key=lambda n: (-n.priority, n.preorder_idx))
    kept_ids: set[NodeId] = set()
    used = 0

    for node in ranked:
        # Include minimal ancestor path if not yet kept so hierarchy stays clear
        chain = [a for a in node.ancestors_compact if a.id not in kept_ids] + [node]
        cost = sum(tokenizer.count(format_line(x)) for x in chain)
        if used + cost <= remaining:
            for x in chain:
                kept_ids.add(x.id)
            used += cost
        else:
            node.parent.omitted_child_count += 1  # Never truncate silently!

    # Reconstruct in original UI preorder with explicit omission stubs
    lines = render_preorder_with_omission_stubs(tree.root, kept_ids)
    payload = header + "\n" + "\n".join(lines) + format_footer(tree.omitted_total)
    assert tokenizer.count(payload) <= max_tokens  # Hard local invariant
    return CompiledView(text=payload, tokens=tokenizer.count(payload), complete=(tree.omitted_total == 0))
```

### 7.2 On-Demand Query & Drill-Down Rules `[REC]`

Instead of re-observing a full window on every step, agents use two cheap targeted verbs:
- **`query(...)`**: Runs locally against the warm cache (or native `IUIAutomation::FindAll` / CDP `querySelectorAll` / COM property read) and returns at most `K=5` ranked matching refs (`<= 300 tokens`). Example: `query(role="button", text="Export", within="w3")`.
- **`observe(ref="e9", mode="subtree")`**: Walks only the subtree under `e9` (e.g., an opened menu, specific tab panel, or table container), replacing only `e9`'s descendants in the snapshot map while keeping all sibling refs intact.

### 7.3 Event-Driven Caching & Invalidation Rules `[FACT]` / `[REC]`

> [!IMPORTANT]
> **Critical Windows UIA Rule `[FACT]`**: Never register `AddStructureChangedEventHandler` on the global Desktop root (`TreeScope_Descendants`)—it injects cross-process COM callbacks across every app on Windows and causes severe system lag. Always attach UIA handlers **only to the currently watched `hwnd`s (max 3 active windows)** and detach immediately when focus switches away!

| Event Source | Subscribed Events | Runtime Action |
| :--- | :--- | :--- |
| **`SetWinEventHook`** (lightweight out-of-context Win32 hook) | `EVENT_SYSTEM_FOREGROUND`, `EVENT_SYSTEM_DIALOGSTART`, `EVENT_SYSTEM_MENUPOPUPSTART`, `EVENT_OBJECT_DESTROY`, throttled `EVENT_OBJECT_LOCATIONCHANGE` | Updates active `win_id`; increments `win_epoch` on modal/menu/destroy; invalidates visual `capture_id`s on move/resize. |
| **Window-Scoped UIA3 Events** (active target `hwnd` only) | `StructureChanged`, `FocusChanged`, `PropertyChanged` (`Name`, `Value`, `IsEnabled`, `ToggleState`, `ExpandCollapseState`, `SelectionItemIsSelected`) | Marks exact `subtree_id` dirty in `state_store`; coalesces bursts in a `25 ms` debounce window; wakes any pending `wait_for` or `EffectWitness`. |
| **Silent-Redraw Safeguard** (lazy check on next call) | If `cache_age > 3,000 ms` OR target app is in `unreliable_uia_events` list | Runs cheap `dHash` check on client thumbnail (`~5 ms`) or quick shallow UIA probe before trusting cache. |

- **Lazy Re-Walk Policy**: Events **only flip dirty flags**; actual UIA traversal runs lazily on the next `observe` / `query` / `act` call so idle CPU usage stays near `0%`.

### 7.4 Deterministic Structural Diff Rules (`mode="diff"`) `[REC]`

When the caller passes `mode="diff"` (or receives the automatic post-action delta from `act`):
1. **Align Nodes**: Match `live_tree` against `base_snap` using Tier-1 live handle first, then unique Tier-2/Tier-3 anchor match.
2. **Emit Minimal Diff Operators**:
   - `+ [e31] button "Confirm" (enabled)` — newly appeared control
   - `- [e14]` — removed control (tombstoned, never reassigned)
   - `~ [e4] val="draft" -> "final" | state: -disabled +enabled` — only mutated fields of surviving controls
   - `= 52 controls unchanged` — single-line summary
3. **Auto-Reset Guard (Anti-Bloating Rule)**: If `diff_tokens > 0.70 * max_tokens` OR `> 60%` of nodes changed (e.g., full page navigation or tab switch), **automatically replace** the diff with a fresh compacted full snapshot (`mode_used: "full_replaced"`) so a diff never consumes more tokens than a clean snapshot.

---

## 8. Trigger Conditions for Screenshots, OCR, Set-of-Marks & Pure-Vision Fallback

### 8.1 Four-Stage Visual Escalation Ladder `[REC]`

WinPercept treats pixels as a **surgical fallback**, never a default feed. Visual escalation progresses strictly from cheapest (`V1`, zero image tokens) to heaviest (`V4`), and **always scopes to the smallest valid ROI (Region of Interest)** rather than capturing the full multi-monitor desktop.

| Stage | Technique | Sends Image to LLM? | Dependencies / License | Latency `[EST]` | Token Cost `[EST]` | When to Use |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **V1: Local ROI OCR** | WGC/DXGI window crop -> `Windows.Media.Ocr` (WinRT built-in) -> structured text+bbox list | **No (`0 img tok`)** | Built into Windows 10/11 (zero downloads, zero license risk) | `40–150 ms` | `150–450 text tok` | Opaque panes (`RDP`, legacy ERP grids, `<canvas>` text, owner-drawn menus) — works with **text-only LLMs**. |
| **V2: Scoped Hybrid SoM** | Merge unnamed UIA boxes + V1 OCR boxes + fast CV contour/edge proposals -> NMS dedup -> numbered badges `[m1..m25]` on cropped ROI (`<= 1024px`) | **Yes (cropped ROI)** | Pure Rust/WinRT (`imageproc` / MIT-Apache, **zero AGPL**) | `70–180 ms` | `250–650 img tok` | Icon-only toolbars, mixed icon+text panels, or V1 OCR ambiguity (requires `caller_supports_vision=true`). |
| **V3: Optional Local SLM Plugin** | Local ONNX Runtime (`DirectML` / CPU) icon detector + lightweight captioner | **No** (returns JSON labels+boxes) | Optional plugin; **strictly MIT/Apache-2.0 weights only** | `80–350 ms` (GPU) / `0.6–1.8 s` (CPU) | `200–500 text tok` | Air-gapped / strict-privacy enterprise hosts where cloud VLM images are banned and V1/V2 miss icons. |
| **V4: Full-Window Raw Vision** | Full client-area capture (`<= 1280px` WebP/JPEG Q75) with PII black-box masking + one-use `capture_id` | **Yes (window)** | Built-in WGC | `120–250 ms` local + VLM time | `1,000–2,000 img tok` | Creative canvases (CAD/Figma/Blender/games), explicit visual QA (`"check chart layout"`), or after V1/V2 fail twice. |

---

### 8.2 Exact Trigger Conditions Table `[REC]`

Every escalation must be triggered by a measurable signal (never random guessing):

| # | Concrete Trigger Condition (Checked Locally) | Target Stage | Hard Guard / Constraint |
| :--- | :--- | :--- | :--- |
| **T1** | `uia_quality_score < 0.25` (e.g., window area `> 200k px²` with `<= 2` interactive UIA controls) AND no CDP/COM available | `V1 (ROI OCR)` | Crop strictly to target window client rect; return text+bbox first. |
| **T2** | Target container is an opaque UIA `Custom`/`Pane`/`Image` covering `> 30%` of the window (e.g., `<canvas>`, PDF viewer, RDP client) | `V1 (ROI OCR)` on that pane's bbox | Do not capture surrounding desktop chrome or other windows. |
| **T3** | `query(text=...)` finds 0 UIA/MSAA hits on an active app **and** caller asks to locate visible text | `V1 (ROI OCR)` | Run WinRT OCR locally; mint `capture_id` + `[v1..vN]` text refs. |
| **T4** | UIA returns `>= 5` interactive controls with `Name == Absent` (icon-only toolbar) OR V1 OCR found 0 text inside target ROI | `V2 (Hybrid SoM)` (or `V3` if vision disabled) | Cap marks to `<= 25` per ROI; downscale ROI `max_edge <= 1024px`. |
| **T5** | Action dispatched via UIA/physical click produced **no UIA/COM event**, yet WGC dirty-rect diff shows `> 2%` pixel mutation inside window | `V1` on dirty-rect bbox | Reads toast/canvas feedback without capturing full window! |
| **T6** | Caller explicitly passes `intent="visual_verify"` or calls `inspect_visual(mode="som" \| "raw")` | `V2` or `V4` | Must obey `caller_supports_vision` and policy allowlist (blocks sensitive apps!). |
| **T7** | `V1` + `V2` both fail `2` consecutive attempts on the same task step | `V4` (if policy permits) else **Human Takeover** | Enforces visual circuit breaker (see 8.4). |

---

### 8.3 Scoped Capture, HiDPI Mapping & SoM Pipeline (Pseudocode) `[REC]`

```python
def inspect_visual_roi(
    win: WindowMeta,
    roi_logical: Rect | None,
    stage: Literal["v1_ocr", "v2_som", "v4_raw"],
    policy: PrivacyPolicy,
) -> VisualObservation:
    # 1. Policy gate: never capture blocked/sensitive windows (password managers, bank tabs)
    if policy.is_visual_blocked(win):
        return Refuse("VISUAL_CAPTURE_BLOCKED_BY_POLICY", hint="Request human takeover.")

    # 2. Capture ONLY target window via Windows Graphics Capture (excludes overlapping apps)
    frame_phys, dpi_scale = wgc_capture_window_client(win.hwnd)  # Physical pixels + Per-Monitor DPI v2
    roi_phys = clamp_to_frame(
        logical_to_physical(roi_logical, win.client_origin, dpi_scale) if roi_logical else frame_phys.rect
    )
    crop = frame_phys.crop(roi_phys)

    # 3. Mask sensitive regions BEFORE OCR/encoding (UIA password fields + policy masks)
    password_rects = ch_uia.get_password_and_secret_rects(win.hwnd)
    for pr in password_rects:
        crop.fill_black(to_crop_coords(pr, roi_phys, dpi_scale))

    # 4. Stage V1: Built-in WinRT OCR (0 image tokens!)
    ocr_boxes = winrt_ocr.recognize(crop)
    ocr_boxes = redact_pii_ocr_boxes(ocr_boxes, crop, policy)  # Masks tokens/cards in text & pixels
    capture_id = mint_one_use_capture_id(win, roi_phys, dpi_scale, ttl_ms=5000)

    if stage == "v1_ocr":
        marks = [
            VisualMark(id=f"v{i}", text=b.text, rect_phys=b.rect, dhash=compute_dhash(crop, b.rect))
            for i, b in enumerate(ocr_boxes[:40], start=1)
        ]
        store.save_capture(capture_id, marks)
        return VisualObservation(capture_id=capture_id, stage="v1_ocr", image_b64=None, marks=marks)

    # 5. Stage V2: Hybrid Set-of-Marks (UIA unnamed boxes + OCR + fast CV proposals)
    if stage == "v2_som":
        proposals = ch_uia.unnamed_interactive_boxes(win, roi_phys) + ocr_boxes + cv_button_proposals(crop)
        deduped = nms_dedup(proposals, iou_thresh=0.60)[:25]
        scaled_crop, scale_factor = resize_max_edge(crop, max_edge=1024)
        annotated_img = draw_high_contrast_som_badges(scaled_crop, deduped, scale_factor)
        marks = [
            VisualMark(id=f"m{i}", text=b.text, rect_phys=b.rect, dhash=compute_dhash(crop, b.rect))
            for i, b in enumerate(deduped, start=1)
        ]
        store.save_capture(capture_id, marks)
        return VisualObservation(
            capture_id=capture_id,
            stage="v2_som",
            image_b64=encode_webp(annotated_img, quality=75),
            marks=marks,
        )

    # 6. Stage V4: Raw window crop (last resort, max 1280px)
    scaled_crop, _ = resize_max_edge(crop, max_edge=1280)
    store.save_capture(capture_id, [])
    return VisualObservation(
        capture_id=capture_id,
        stage="v4_raw",
        image_b64=encode_webp(scaled_crop, quality=75),
        marks=[],
    )
```

### 8.4 Anti-Loop Vision Circuit Breaker `[REC]`

- **Hard Session Guard**: Maximum `3` consecutive visual-image calls (`V2`/`V4`) on the same window without a verified `EffectWitness` state change.
- **On Trip**: Runtime returns `REFUSED: VISUAL_LOOP_BREAKER` and recommends either switching to a file/COM/hotkey channel or triggering **Human Takeover**, preventing runaway VLM token burn on unresponsive canvases.

---

## 9. Pre-Action Clickability Check, Post-Action Verification, Idempotency & Failure Recovery

### 9.1 Seven-Gate Pre-Action Verifier (Fail-Closed) `[REC]`

No action is dispatched until all applicable gates pass. A failed gate aborts immediately and returns a structured `Refusal` + recovery hints.

| Gate | Check Performed | Semantic Action (`COM`/`CDP`/`UIA Pattern`) | Physical Input (`SendInput`) | Refusal Code on Failure |
| :--- | :--- | :---: | :---: | :--- |
| **G1. Identity & Freshness** | Section 6 `resolve_target` (live handle / unique re-bind / visual `dHash <= 4`) | Required | Required | `STALE_REF`, `TARGET_MUTATED`, `AMBIGUOUS_TARGET`, `VISUAL_CAPTURE_STALE` |
| **G2. Privilege & Desktop (UIPI)** | `target.integrity <= runtime.integrity` and active input desktop is user desktop | Required | Required | `UIPI_BLOCKED`, `SECURE_DESKTOP_ACTIVE` |
| **G3. State & Capability** | Tri-state `IsEnabled == Known(true)`; not read-only for text ops; pattern supported | Required | Required | `CONTROL_DISABLED`, `CONTROL_READONLY`, `STATE_UNKNOWN` |
| **G4. Bounds & Reachability** | Non-zero clipped rect (`w>=2, h>=2`). If `IsOffscreen`, try `ScrollIntoView` once (if allowed) | Optional (for pattern) | **Required** | `ZERO_BOUNDS`, `OFFSCREEN_UNREACHABLE` |
| **G5. Occlusion & Hit-Test** | Probe 5 points (center + 4 inset quadrants) via `WindowFromPoint` + `UIA::ElementFromPoint` | Skipped (works occluded!) | **Required** | `OCCLUDED_BY_WINDOW` (names occluder), `HIT_TEST_MISMATCH` |
| **G6. Geometry Stability** | 2 rect samples `40 ms` apart (skipped if 0 `LOCATIONCHANGE` events in last `200 ms`); drift `<= 2 px` | Skipped | **Required** | `TARGET_UNSTABLE_MOVING` |
| **G7. Policy & Risk Consent** | Check app allowlist + risk tier (`DESTRUCTIVE` / `AUTH` requires explicit consent token) | Required | Required | `POLICY_DENIED`, `CONSENT_REQUIRED` |

### 9.2 Semantic-First Action Dispatch & Known Windows Realities `[FACT]` / `[REC]`

Semantic dispatch is always preferred because it avoids hijacking the user's cursor and resists minor layout shifts, **except** where Windows frameworks have known quirks `[FACT]`:

- **Click**: `COM/CDP` -> `UIA InvokePattern` -> **Physical `SendInput` fallback** on the highest-scoring G5 hit-test point. *(Note: On Chromium/Electron React apps without CDP, `InvokePattern` sometimes fires without triggering synthetic JS mouse listeners; if `EffectWitness` reports zero effect on a non-destructive button, runtime may retry once via physical click if caller allows `fallback_physical=true`.)*
- **Text Input (`set_value` / `type`)**: Try `ValuePattern::SetValue` -> immediate readback check (`live.value == expected`). Many React/Electron/Qt inputs ignore `ValuePattern` (`[FACT]`); if readback fails, automatically focus control -> select existing (`Ctrl+A` when `mode="replace"`) -> `SendInput` (`KEYEVENTF_UNICODE`) -> verify readback.
- **Toggle / Select / Expand**: Use `TogglePattern` / `SelectionItemPattern` / `ExpandCollapsePattern` and immediately verify the new state via readback.

### 9.3 Post-Action `EffectWitness` & Early-Exit Settle Algorithm `[REC]`

Instead of fixed `sleep(1000ms)` hacks (slow!) or fire-and-forget clicks (blind!), `act` runs an **event-driven settle window** (`min=40ms`, `max=350ms` default) and collects multi-signal proof:

```python
def execute_and_witness(req: ActionRequest, target: ResolvedTarget) -> ActionResult:
    # 0. Idempotency short-circuit
    if req.idempotency_key and (cached := idempotency_ledger.get(req.idempotency_key)):
        return cached

    pre_state = capture_pre_snapshot(target)  # (value, toggle, enabled, win_epoch, roi_dhash)
    events_cursor = event_bus.cursor(target.hwnd)

    # 1. Dispatch (serialized mutex for physical input; window-scoped for semantic)
    dispatch_info = dispatch_action(req, target)

    # 2. Event-driven settle wait (exits early once expected signal or burst settles)
    signals = wait_and_collect_signals(
        target=target,
        events_cursor=events_cursor,
        expect=req.expect,
        min_ms=40,
        max_ms=req.settle_ms or 350,
        quiet_debounce_ms=40,
    )

    # 3. Direct property readback check
    post_prop = read_target_post_state(target)
    if post_prop.changed_from(pre_state):
        signals.append(f"prop_changed:{post_prop.diff_summary(pre_state)}")

    # 4. Visual dirty-rect check ONLY if zero structured signals observed
    confidence = "HIGH" if signals else "NONE"
    if not signals:
        dirty_ratio, dirty_rect = wgc_quick_dirty_check(target.hwnd, pre_state.frame_thumb)
        if dirty_ratio >= 0.015:
            signals.append(f"visual_dirty_rect:{dirty_rect}({dirty_ratio:.1%})")
            confidence = "LOW_VISUAL_ONLY"

    # 5. Compile minimal post-action delta (<= 350 tokens)
    new_snap, delta = state_store.compute_diff(base_snap=req.snap_id, hwnd=target.hwnd, max_tokens=350)
    verified = check_expectation(req.expect, signals, post_prop) if req.expect else bool(signals)

    status = "OK" if verified else "UNVERIFIED_NO_EFFECT"
    result = ActionResult(
        status=status,
        snap_id=new_snap.snap_id,
        channel_used=dispatch_info.channel,
        witness=EffectWitness(verified=verified, confidence=confidence, signals=signals),
        delta_compact=delta.text,
        tokens_used=delta.tokens,
    )
    if req.idempotency_key:
        idempotency_ledger.put(req.idempotency_key, result, ttl_sec=300)
    return result
```

### 9.4 Idempotency & Failure Recovery Matrix `[REC]`

| Failure Type | Risk Tier | Safe Local Auto-Recovery? | Exact Runtime Behavior |
| :--- | :--- | :--- | :--- |
| **MCP / Pipe disconnect retry with same `idempotency_key`** | Any | **Yes (Replay cached result)** | Returns stored `ActionResult` from 5-min ledger without re-executing OS action. |
| **`OFFSCREEN` before dispatch** | Any | **Yes (1× `ScrollIntoView`)** | Calls `ScrollItemPattern::ScrollIntoView()`, waits `80 ms`, re-runs G4–G6. Fails closed if still offscreen. |
| **Window not foreground (physical click needed)** | `READ` / `MUTATE` | **Yes (1× Focus restore)** | Calls `SetForegroundWindow` (verifies `GetForegroundWindow() == hwnd`), re-runs G5 hit-test. |
| **`ValuePattern::SetValue` ignored (readback unchanged)** | `MUTATE` (non-destructive) | **Yes (1× `SendInput` Unicode)** | Focuses input, replaces text via Unicode keystrokes, re-verifies readback. |
| **`UNVERIFIED_NO_EFFECT` or timeout mid-dispatch** | **`DESTRUCTIVE` / `AUTH`** | **NO — NEVER auto-retry!** | Returns `AMBIGUOUS_OUTCOME` + current state diff so agent/human verifies whether payment/delete/send already happened. |
| **Target app hung (`COM` timeout `> 150 ms`)** | Any | **No blind retry** | Cancels worker future, returns `TARGET_APP_UNRESPONSIVE` + process status (`IsHungAppWindow`). |

---

## 10. Local Preprocessing, Privacy Redaction, Security Policy, Permission Boundaries & Human Takeover

### 10.1 Local Preprocessing & Prompt-Injection Hygiene `[REC]`

All raw OS strings pass through a deterministic local preprocessor before tokenization:
- **Unicode Sanitization**: Strip invisible control & bidi-spoofing characters (`U+200B–U+200F`, `U+202A–U+202E`, `U+FEFF`), normalize line endings, and cap individual field text (default `120 chars` in tree view).
- **Untrusted UI Data Tagging**: Any text originating from web pages, emails, chat windows, or document editors is emitted inside escaped value slots (`val="..."`) with metadata `untrusted_source: true`, enabling external agent frameworks to isolate third-party UI text from system instructions.
- **No Built-In Arbitrary Shell / Registry Tool**: Unlike all-in-one desktop MCPs that bundle unrestricted `PowerShell` or `Registry` tools alongside perception, WinPercept intentionally excludes arbitrary OS shell execution from the perception runtime—blocking indirect prompt-injection RCE via malicious desktop content.

### 10.2 Three-Layer Local Privacy Redaction (Text & Pixels) `[REC]`

Redaction executes **synchronously inside `winperceptd`** before data reaches MCP/CLI/SDK or logs:

| Layer | Mechanism | Text Output Effect | Visual Capture Effect |
| :--- | :--- | :--- | :--- |
| **L1: Semantic Secret Controls** | Detects UIA `IsPassword == Known(true)`, CDP `<input type="password">`, `autocomplete="current-password\|cc-number\|one-time-code"` | Replaces value with `[REDACTED:PASSWORD]` | Paints opaque black rectangle over control bbox before OCR/encoding |
| **L2: Default App & URL Deny-List** | Blocks password managers (`1Password.exe`, `Bitwarden.exe`, `KeePass*.exe`), `CredentialUIBroker.exe`, `SecHealthUI.exe`, crypto wallets, and user-configured bank/auth URLs | Returns `REFUSED: PRIVACY_APP_BLOCKED` | Zero capture; WGC never opens frame |
| **L3: Local Regex + Luhn Secret Scrubber** | Scans extracted text & WinRT OCR boxes for API keys (`sk-`, `ghp_`, `AKIA`, JWTs), Luhn-valid payment cards, Bearer tokens, and user-defined regexes | Replaces token with `[REDACTED:SECRET]` | Black-boxes matching OCR bbox in V2/V4 images when `redact_visual=true` |

- **RAM-Only Default**: Raw frames and snapshots stay in memory only and are zeroed upon ring-buffer eviction. Disk tracing (`flight_recorder`) is **off by default** and writes strictly post-redaction artifacts.

### 10.3 Four-Tier Risk Classification & Policy Engine (`policy.toml`) `[REC]`

Three built-in profiles: `readonly` (observe/query only), `standard` (**default**), and `vm_sandbox` (for isolated test VMs only).

| Risk Tier | Examples | `readonly` | `standard` (Default) | `vm_sandbox` |
| :--- | :--- | :---: | :---: | :---: |
| **Tier 0 (`READ`)** | `desktop_list`, `observe`, `query`, `wait_for` on allowed apps | Allow | Allow | Allow |
| **Tier 1 (`MUTATE_SAFE`)** | Navigation clicks, form filling, scrolling, non-destructive toggles in allowlisted apps | Deny | Allow | Allow |
| **Tier 2 (`DESTRUCTIVE / EXTERNAL`)** | Controls matching risk lexicon (`Delete`, `Send`, `Submit`, `Pay`, `Publish`, `Overwrite`, `Uninstall`, `Grant`) or `Shift+Del` / `Win+R` | Deny | **Require Human Consent** (one-time approval token bound to `snap_id:ref:op`) | Allow (logged) |
| **Tier 3 (`BLOCKED / AUTH / SECURITY`)** | UAC, Defender/Security settings, Registry Editor, password managers, payment checkout, CAPTCHA / anti-bot gates | Deny | **Always Block -> Human Takeover** | Block (unless explicit test flag) |

### 10.4 OS-Level Permission Boundaries `[FACT]` / `[REC]`

- **Non-Admin Medium Integrity Default `[FACT]`**: `winperceptd` runs as a standard unprivileged user process. Windows UIPI naturally prevents it from injecting input into elevated (`High Integrity`) admin tools or Secure Desktop (UAC/Lock Screen).
- **Locked-Down Local IPC**:
  - Named Pipe `\\.\pipe\winpercept-v1-<sid>` uses a strict Windows `DACL` allowing **only the current user SID** (blocks network connections and other local accounts).
  - Optional localhost HTTP MCP binds strictly to `127.0.0.1`, requires a per-launch random 256-bit Bearer token, and validates the `Origin` header to block browser DNS-rebinding attacks.
- **Scoped Window Allowlist**: Users can lock a session to specific apps (`allowed_processes = ["EXCEL.EXE", "msedge.exe"]`), causing all other desktop windows to be invisible (`HIDDEN_BY_POLICY`) to the agent.

### 10.5 Human Takeover & Hardware Kill Switch Protocol `[REC]`

```text
State Machine:
  ACTIVE ──(Tier-3 / CAPTCHA / UIPI / Tier-2 Consent / Kill Switch)──> PAUSED_FOR_HUMAN
    │                                                                        │
    │<── Human completes step & clicks Tray "Resume" / session_control ──────┘
    │    (ALL prior snap_id & capture_id handles are immediately invalidated!)
    ▼
  REQUIRE_FRESH_OBSERVE
```

- **Instant Kill Switch**: Global hotkey `Ctrl+Alt+Pause` (configurable) immediately aborts any in-flight `batch` or `wait_for` and locks execution until resumed.
- **Physical Mouse Yield**: If the human intentionally moves the mouse `> 40 px` during an active physical `batch`, WinPercept immediately pauses (`PAUSED_USER_TAKEOVER`) instead of fighting the user for cursor control.
- **Visible Status Cue**: Lightweight system tray icon + optional subtle 2px active-window border indicates when an agent session is attached.

---

## 11. Token, Latency & Model-Call Budget Examples

> [!NOTE]
> All numbers in this section are **analytical engineering budgets (`[EST]`)**, not measured benchmark scores. Every estimate states its explicit assumptions so it can be audited and validated once the benchmark suite in Section 14 is built.

### 11.1 Explicit Estimation Assumptions `[EST]`

- **Host Machine**: Standard Windows 11 x64 laptop (8-core CPU, 16 GB RAM, `1920×1080` @ `125%` DPI, CPU-only—no discrete GPU assumed for the core runtime).
- **Model Call Overhead**:
  - Fast text-only LLM turn (tool-calling): `~1.0 s` network + inference round-trip.
  - Multimodal VLM turn with a `1920×1080` screenshot: `~2.5 s` round-trip, consuming `~1,500–1,800` image tokens per full-screen frame (typical tiled VLM tokenization) plus `~200` prompt/response tokens.
- **Perception Payload Sizes**:
  - Naive full-tree UIA JSON dump (300–500 controls in Office/Electron): `~4,500–8,000` tokens per observation.
  - WinPercept compact pruned snapshot: hard-capped `<= 1,200` tokens (typical `600–900` tokens).
  - WinPercept post-action `diff` + `EffectWitness`: hard-capped `<= 350` tokens (typical `150–280` tokens).
  - WinPercept V2 scoped SoM ROI crop (`<= 1024px`, e.g., `640×480` WebP): `~400–600` image tokens.
  - MCP tool schema overhead (8 core verbs): `~900` tokens/turn (or `~0` persistent schema overhead via CLI).

### 11.2 Local Runtime Latency Budgets (Excluding LLM Wait) `[EST]`

| Operation | Local Target P50 | Local Target P95 | Hard Timeout / Cutoff |
| :--- | :---: | :---: | :---: |
| `desktop_list` (`EnumWindows` + metadata) | `8 ms` | `25 ms` | `100 ms` |
| `observe(mode="diff")` (warm event cache) | `18 ms` | `60 ms` | `250 ms` |
| `observe(mode="interactive")` (cold UIA `CacheRequest`) | `75 ms` | `220 ms` | `500 ms` (returns partial with boundary stubs) |
| `query` (warm index / `FindAll` / COM / CDP) | `12 ms` | `55 ms` | `200 ms` |
| `act` (7-gate pre-check + dispatch + early-exit witness + diff) | `95 ms` | `380 ms` | `1,000 ms` |
| `inspect_visual(V1 WinRT OCR on ROI)` | `85 ms` | `180 ms` | `400 ms` |
| `inspect_visual(V2 Hybrid SoM on ROI)` | `130 ms` | `260 ms` | `600 ms` |

### 11.3 End-to-End Task Budget Comparisons (Three Concrete Scenarios) `[EST]`

*(Table counts **perception payload tokens** returned across all steps; excludes caller system prompt & chat history growth, which compounds the savings even further in multi-turn conversations.)*

| Scenario | Approach | LLM Turns | Perception Tokens `[EST]` | Local Time `[EST]` | Total Wall-Clock `[EST]` | Why the Difference? |
| :--- | :--- | :---: | :---: | :---: | :---: | :--- |
| **A. Fill 4-Field Native Form & Click Save** (WinForms / WPF / WinUI) | Pure-Vision Screenshot Loop | `9` | `~15,300` (9 full imgs) | `~1.8 s` | `~24.3 s` | Re-captures full 1080p screenshot after every field & click. |
| | Naive Full-UIA MCP | `7` | `~31,500` (7 × 4.5k JSON) | `~1.4 s` | `~8.4 s` | Dumps unpruned tree every turn; 1 turn per field. |
| | **WinPercept** (`observe` + `batch` + `act_and_verify`) | **`2`** | **`~1,010`** (`750 + 260`) | **`~0.5 s`** | **`~2.5 s`** | Turn 1: pruned observe; Turn 2: `batch` fills 4 fields + clicks Save + verifies dialog closed locally. |
| **B. Find Row `INV-2048` in Excel, Set Status=`Paid`, Save** | Pure-Vision Screenshot Loop | `6` | `~10,500` (6 full imgs) | `~1.2 s` | `~16.2 s` | Must visually scan cells, scroll, click cell, type, save, verify. |
| | **WinPercept** (`ch-com` Excel Adapter) | **`2`** | **`~320`** (`180 + 140`) | **`~0.1 s`** | **`~2.1 s`** | Turn 1: `query(com)` finds exact cell `F142`; Turn 2: `act(com)` sets value + saves + confirms readback. |
| **C. Custom-Drawn ERP Pane (No UIA) -> Click Icon-Only Export -> Verify CSV** | Pure-Vision Screenshot Loop | `5` | `~9,000` (5 full imgs) | `~1.0 s` | `~13.5 s` | Full screenshots for locating icon, clicking, and checking Explorer. |
| | **WinPercept** (`UIA probe` -> `V1 OCR` -> `V2 SoM ROI` -> `ch-sys`) | **`3`** | **`~1,020`** (`280 + 520 + 220`) | **`~0.6 s`** | **`~5.1 s`** | Only 1 VLM turn on a cropped SoM toolbar ROI; file arrival verified via `ch-sys` (0 screenshots). |

### 11.4 Hard Local Budget Guardrails (`budget.toml` Defaults) `[REC]`

```toml
[budgets]
default_observe_tokens = 1000
hard_max_observe_tokens = 2000
default_diff_tokens = 350
default_query_tokens = 300
default_batch_max_steps = 12

[visual]
default_screenshots_enabled = false
som_max_marks = 25
som_max_edge_px = 1024
raw_vlm_max_edge_px = 1280
max_consecutive_visual_noops = 3

[deadlines_ms]
uia_single_call = 150
uia_tree_walk = 500
com_call = 250
act_settle_max = 350
```

---

## 12. Technology Stack Selection & Packaging Strategy

### 12.1 Core Language Comparison on Windows `[FACT]` / `[REC]`

| Language | Windows UIA / COM / WinRT Ergonomics | Startup & Runtime Speed | Packaging UX (End User) | Ecosystem & Contributor Fit | Verdict |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Rust** (`windows-rs`) | Strong via Microsoft's official `windows` crate (explicit COM/MTA safety; steeper initial learning curve) | **Best**: `<15 ms` startup, zero GC pauses, native MTA thread pool | **Best**: Single `6–12 MB` native `.exe` + clean C ABI `.dll` | High momentum (`vercel-labs/agent-desktop`, `terminator`, `cua`, `screenpipe` all chose Rust `[FACT]`) | **Recommended Long-Term Core** |
| **C# / .NET 9–10** | **Best** native Windows COM/UIA/WinRT DX (`FlaUI`, `UIAutomationClient`) | Very fast; NativeAOT gives fast startup, but late-bound COM (`IDispatch`) conflicts with AOT trimming `[FACT]` | Good (`single-file` ~30–70 MB or requires .NET runtime) | Strong in Windows enterprise; smaller AI-agent open-source community | **Best Alternative MVP Core** if Rust COM slows early iteration |
| **Python** | Mature wrappers (`pywinauto`, `uiautomation`, `comtypes`), but fragile COM threading & GIL bottlenecks | Slowest (`150–400 ms` CLI startup, COM marshaling overhead) | Weak (`uv`/venv required; PyInstaller triggers Defender false positives) | **Best** for AI SDKs, benchmarks, eval harnesses & rapid spikes | **Use for SDK, Eval Harness & Spikes Only — NOT Core Daemon** |
| **Go** | Weak (manual `syscall`/`go-ole` boilerplate; no first-class WinRT bindings) | Fast | Single binary | Poor fit for complex Windows COM/WinRT UIA | **Not Recommended** |

### 12.2 Recommended Two-Track Stack `[REC]`

- **Track 1 — Core Runtime (`Rust` from Day 1, or `Python` 1-week throwaway spike -> `Rust` core)**:
  - If you want to test **UIA quality vs. WinRT OCR feasibility in 3 days**, run a small throwaway **Python spike** (see Section 17 "Single First Thing to Validate"), then build the real daemon in **Rust** so you never rewrite subtle COM MTA, `IUIAutomationCacheRequest`, and WinEvent hook edge cases twice.
  - **Core Rust Crates (100% MIT / Apache-2.0, zero AGPL)**:
    - **Windows OS / UIA3 / COM / WinRT OCR / WGC**: Microsoft official `windows` crate (direct `IUIAutomation`, `IUIAutomationCacheRequest`, `Windows.Media.Ocr`, `Windows.Graphics.Capture`, `SetWinEventHook`).
    - **Async Runtime & Named Pipe IPC**: `tokio` + `serde` / `serde_json`.
    - **MCP Transport**: Lightweight JSON-RPC 2.0 over `stdio` + optional `axum` localhost Streamable HTTP (`127.0.0.1` + Bearer token).
    - **CDP WebSocket Client**: `tokio-tungstenite` (raw lightweight CDP—no heavy Playwright/Chromium binary bundled).
    - **Local Token Counter**: `tiktoken-rs` (or ultra-fast calibrated BPE estimator `< 1 ms` per payload).
    - **Visual / SoM / dHash**: `image` + `imageproc` + `webp` (pure Rust, zero OpenCV/AGPL dependency).
    - **Optional V3 Local Model Plugin**: Separate out-of-process binary using `ort` (ONNX Runtime + DirectML), downloaded only on user opt-in.
- **Track 2 — Thin SDKs & Benchmark Harness (`Python` + `TypeScript`)**:
  - `python/winpercept`: Thin async Named-Pipe client + `pytest` evaluation harness + `WindowsAgentArena` adapter.
  - `ts/winpercept`: Thin Node/Bun client + `npx` launcher wrapper.

### 12.3 Packaging & Distribution Strategy `[REC]`

**One Single Binary, Multiple Entry Modes**: Ship one self-contained `winpercept.exe` (`~8–12 MB` `[EST]`) with subcommands:
- `winpercept mcp` — Runs MCP `stdio` server (auto-connects/auto-spawns `winpercept daemon` on Named Pipe).
- `winpercept observe|query|act|batch|wait|visual` — Sub-20ms CLI client talking to the warm daemon.
- `winpercept daemon` — Background per-user daemon (auto-exits after `10 min` idle).
- `winpercept.dll` — Optional C ABI shared library for in-process embedding.

**Zero-Friction Install Channels**:
1. **Windows Native**: `winget install WinPercept.WinPercept` and `scoop install winpercept`.
2. **Agent / MCP Developers**: `npx @winpercept/cli mcp` (npm wrapper fetching the matching signed Windows binary) and `uvx winpercept mcp` (Python wheel bundling `winpercept.exe`).
3. **Trust & Security on Windows `[FACT]`**: Sign release binaries with **Authenticode** (e.g., Azure Trusted Signing or OSS SignPath) to prevent Windows SmartScreen / Defender false-positive blocks during demos and enterprise adoption.

---

## 13. Repository Structure, Core Data Structures & Key APIs

### 13.1 Monorepo Structure `[REC]`

```text
winpercept/
├── Cargo.toml                     # Rust workspace manifest
├── config/
│   ├── budget.default.toml        # Local hard token & timeout defaults
│   └── policy.standard.toml       # Default privacy & 4-tier risk rules
├── crates/
│   ├── wp-protocol/               # Wire JSON-RPC schema, Evidence<T>, canonical roles/states, compact formatter
│   ├── wp-policy/                 # Risk classifier, allow/deny lists, PII regex/Luhn redactor, consent tokens
│   ├── wp-core/                   # Router, snapshot ring, 5-tier identity resolver, token compiler, diff, 7-gate verifier
│   ├── wp-win-uia/                # MTA COM worker pool, UIA3 CacheRequest, MSAA/IA2, WinEventHook, hit-test, SendInput
│   ├── wp-win-channels/           # ch-com (Office/Shell COM), ch-cdp (WebSocket CDP), ch-sys (File/Process/Clipboard/Log)
│   ├── wp-win-vision/             # WGC capture, Per-Monitor DPI v2 mapper, dirty-rect diff, WinRT OCR, SoM, dHash
│   ├── wp-daemon/                 # DACL-locked Named Pipe server, session store, tray/kill-switch, flight recorder
│   ├── wp-cli/                    # Unified winpercept.exe binary (mcp | daemon | observe | query | act | batch | wait | visual)
│   └── wp-ffi/                    # Optional C ABI (winpercept.dll)
├── sdks/
│   ├── python/                    # Thin async Named Pipe SDK + wheel packaging
│   └── typescript/                # Thin Node/Bun SDK + npx binary launcher
├── eval/
│   ├── fixtures/                  # Local test apps (WinForms form, virtualized grid, Electron/WebView2, Canvas pane)
│   ├── scenarios/                 # Declarative benchmark tasks + ground-truth verifiers
│   └── runner.py                  # Automated latency/token/accuracy benchmark & failure collector
└── docs/
    ├── architecture.md
    └── protocol-v1.md
```

### 13.2 Core Data Structures & Adapter Trait (Rust) `[REC]`

```rust
/// Never collapse "failed to read" into "false" or "empty".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Evidence<T> {
    Known(T),
    Absent,
    Unknown { reason: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UiNode {
    pub ref_id: String,                    // Session-unique, never recycled ("e14")
    pub role: CanonicalRole,               // Closed vocabulary: Button, Edit, Switch, ListItem, ...
    pub name: Evidence<String>,
    pub value: Evidence<String>,           // Redacted before leaving daemon
    pub enabled: Evidence<bool>,
    pub offscreen: Evidence<bool>,
    pub focused: Evidence<bool>,
    pub checked: Evidence<ToggleState>,
    pub is_password: Evidence<bool>,
    pub rect_logical: Evidence<Rect>,      // Per-Monitor DPI v2 normalized
    pub actions: Vec<SemanticOp>,          // Invoke, SetValue, Toggle, Select, ScrollIntoView
    pub fingerprint: ElementFingerprint,   // 5-tier stable identity (Section 6.2)
    pub priority: u8,                      // 0..100 for hard token-budget packing
    pub omitted_children: u32,             // Explicit boundary stub count
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ElementFingerprint {
    pub channel: ChannelId,                // Com | Cdp | Uia | Msaa | VisOcr | VisSom
    pub live_handle: Option<LiveHandle>,   // Tier 1: UIA RuntimeId / CDP backendNodeId / COM path
    pub automation_id: Option<String>,     // Tier 2: Developer ID
    pub ancestor_anchor: Vec<AnchorSlot>,  // Tier 2: Nearest 2 named/ID'd landmarks
    pub name_norm: Option<String>,         // Tier 3: Digit-stripped semantic name
    pub sibling_ordinal: u16,              // Tier 3: Index among identical siblings
    pub rel_rect: RelRect,                 // Tier 4: [0..1] coords inside anchor
    pub visual_binding: Option<VisualBind>,// Tier 5: (capture_id, mark_id, dhash_64)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ActionOutcome {
    Ok {
        snap_id: String,
        channel_used: String,
        witness: EffectWitness,
        delta: CompiledView,
    },
    UnverifiedNoEffect {
        snap_id: String,
        witness: EffectWitness,
        delta: CompiledView,
        hint: String,
    },
    Refused {
        code: RefusalCode,
        evidence: serde_json::Value,
        recovery_hints: Vec<String>,
    },
    PausedForHuman {
        reason: TakeoverReason,            // ConsentRequired | UipiBlocked | Captcha | UserInterrupt
        approval_challenge_id: Option<String>,
    },
}

/// Pluggable contract implemented by ch-com, ch-cdp, ch-uia, ch-sys, and ch-vis.
#[async_trait]
pub trait ChannelAdapter: Send + Sync {
    fn id(&self) -> ChannelId;
    async fn probe_window(&self, win: &WindowMeta) -> ChannelCapability;
    async fn observe(&self, req: &ObserveParams, deadline: Instant) -> Result<RawObservation, ChannelErr>;
    async fn query(&self, q: &QueryParams, deadline: Instant) -> Result<Vec<UiNode>, ChannelErr>;
    async fn resolve_live(&self, win: &WindowMeta, fp: &ElementFingerprint) -> Evidence<UiNode>;
    async fn dispatch(&self, target: &ResolvedTarget, op: &ActionOp) -> Result<DispatchReceipt, ChannelErr>;
}
```

### 13.3 Core Closed-Loop Action Orchestrator (Pseudocode) `[REC]`

```rust
pub async fn handle_act(&self, ctx: &SessionCtx, req: ActionRequest) -> ActionOutcome {
    // 1. Idempotency replay check
    if let Some(key) = &req.idempotency_key {
        if let Some(prev) = self.idempotency.get(ctx.session_id, key) {
            return prev;
        }
    }

    // 2. Kill-switch / paused state check
    if let Some(pause) = self.takeover.active_pause(ctx.session_id) {
        return ActionOutcome::PausedForHuman { reason: pause.reason, approval_challenge_id: None };
    }

    // 3. Gate 1 (Identity) + Gate 2..6 (UIPI, Enabled, Scroll, 5-pt Hit-Test, Stability)
    let target = match self.resolver.resolve_and_verify_gates(ctx, &req).await {
        Ok(t) => t,
        Err(refusal) => return refusal, // Fail-closed: never guess!
    };

    // 4. Gate 7: Policy & risk classification (Tier 0..3)
    match self.policy.authorize(ctx, &target, &req) {
        PolicyDecision::Deny(refusal) => return refusal,
        PolicyDecision::PauseForHuman(reason, challenge) => {
            self.takeover.enter_pause(ctx.session_id, reason.clone());
            return ActionOutcome::PausedForHuman { reason, approval_challenge_id: challenge };
        }
        PolicyDecision::Allow => {}
    }

    // 5. Execute semantic-first (COM/CDP/UIA Pattern) or verified physical SendInput
    let pre = self.capture_pre_state(&target).await;
    let receipt = match self.executor.dispatch_with_safe_fallback(&target, &req).await {
        Ok(r) => r,
        Err(refusal) => return refusal,
    };

    // 6. Early-exit EffectWitness + hard-budgeted diff + local PII redaction
    let witness = self.witness.collect(ctx, &target, &pre, &req.expect).await;
    let raw_diff = self.state_store.compile_diff(ctx, &req.snap_id, target.win_id, req.diff_budget).await;
    let safe_diff = self.policy.redact_view(raw_diff);

    let outcome = if witness.verified {
        ActionOutcome::Ok { snap_id: safe_diff.snap_id.clone(), channel_used: receipt.channel, witness, delta: safe_diff }
    } else {
        ActionOutcome::UnverifiedNoEffect {
            snap_id: safe_diff.snap_id.clone(), witness, delta: safe_diff,
            hint: "Action dispatched without observable state change; inspect delta before retrying.".into(),
        }
    };

    if let Some(key) = &req.idempotency_key {
        self.idempotency.insert(ctx.session_id, key, &outcome);
    }
    self.flight_recorder.record_step(ctx, &req, &outcome);
    outcome
}
```

---

## 14. Evaluation Metrics, Benchmark Scenarios & Failure Sample Collection

### 14.1 Two-Layer Evaluation Methodology `[REC]`

To avoid mixing LLM reasoning errors with runtime perception bugs, evaluation is strictly split into two layers:
1. **Layer A — Model-Free Runtime Micro-Benchmarks (100% Deterministic, CI-Runnable)**: Scripted clients drive WinPercept against local fixture apps and real Windows apps—testing latency, token cap compliance, identity resolution, occlusion refusal, and `EffectWitness` accuracy with **zero LLM variance**.
2. **Layer B — Model-Agnostic End-to-End Agent Benchmarks**: Runs identical Windows workflows across **3 model tiers** (frontier multimodal model, cheap fast **text-only** model, and local Ollama/vLLM model) comparing WinPercept against a pure-screenshot baseline and a naive full-UIA baseline.

*(Note: All target thresholds below are `[REC]` engineering targets—no benchmark scores are claimed before code execution.)*

### 14.2 Core Metrics Scorecard `[REC]`

| Metric | Exact Definition | Engineering Target `[REC]` | Why It Matters |
| :--- | :--- | :---: | :--- |
| **Hard Token Budget Compliance** | `count(actual_tokens <= max_tokens) / total_calls` | **`100.0%`** | Proves local compiler never leaks unbounded trees. |
| **Misclick / Wrong-Target Rate** | `wrong_target_executed / total_actions` | **`< 0.5%`** | Measures fail-closed safety (a safe refusal beats a wrong click). |
| **Adversarial Safe-Refusal Rate** | `correctly_refused / total_traps` (occluded, stale, ambiguous, UIPI, destructive) | **`>= 95%`** | Directly tests "refuse over guess" under stress. |
| **EffectWitness Accuracy** | `(TP + TN) / total_actions` vs. ground-truth app state | **`>= 95%`** | Ensures post-action verification does not hallucinate success. |
| **Zero-Image Resolution Rate** | `steps_solved_without_images / total_steps` (on standard desktop suites) | **`>= 85%`** | Tracks true token savings & text-only model compatibility. |
| **Local Latency (P50 / P95)** | `winperceptd` internal time for `observe`, `diff`, `act`, `V1 OCR` | Within Section 11.2 budgets | Keeps local runtime negligible vs. LLM latency. |
| **Total Task Tokens & LLM Turns** | Sum of perception tokens (text + image) and LLM round-trips per solved task | `>= 5×` token cut & `>= 2×` turn cut vs. screenshot baseline `[EST]` | End-to-end cost & speed proof. |
| **PII Leakage Count** | Password/secret/blocked-app substrings leaked in outputs or logs | **`0`** | Non-negotiable privacy gate. |

### 14.3 Five Benchmark Scenario Suites `[REC]`

| Suite | Scope & Apps | What It Specifically Stress-Tests |
| :--- | :--- | :--- |
| **S1: Synthetic Adversarial Fixtures** (`eval/fixtures/`, deterministic CI) | Custom WinForms/WPF/WebView2/Canvas test harnesses built inside repo | 10k-row virtualized grid clamping; duplicate `"Delete"` row disambiguation; toast-occluded click refusal; moving/animated button stability gate; React-like edit ignoring `ValuePattern`; `IsPassword` redaction; empty-UIA canvas auto-escalation. |
| **S2: Built-In Windows Apps** | Notepad, File Explorer, WinUI 3 Settings, Calculator, Windows Terminal | Everyday Win32 + WinUI 3 traversal, modal Save As dialogs, diff resets on navigation, file-arrival `ch-sys` verification. |
| **S3: Multi-Channel Productivity** | Excel, Word (`ch-com`), Edge / VS Code / Electron (`ch-cdp` vs `ch-uia` A/B) | Quantifies exact speed & token gains of COM and CDP over raw UIA; tests Chromium transparent-wrapper folding. |
| **S4: Hard Visual & Multi-DPI** | Opaque Canvas app, image-only PDF page, RDP window, mixed `100% + 150%` dual monitors | Tests `uia_quality_score` trigger, `V1` WinRT OCR accuracy, `V2` ROI SoM badge clarity, Per-Monitor DPI v2 coordinate alignment, and visual `dHash` staleness refusal. |
| **S5: Public Reproducible Benchmark** | Curated subset of [microsoft/WindowsAgentArena](https://github.com/microsoft/WindowsAgentArena) `[FACT]` in a clean Windows 11 VM | Independently reproducible third-party credibility (publish exact task IDs, git SHA, model version, raw traces, and failure cases). |

### 14.4 Automated Failure Sample Collection & Regression Flywheel `[REC]`

When `--record-failures` is enabled (opt-in, strictly post-redaction), `flight_recorder` writes a compact replay bundle (`eval/failures/<timestamp>_<code_id>.zip`) whenever a step hits `REFUSED`, `UNVERIFIED_NO_EFFECT`, `TIMEOUT`, or user Kill Switch:

1. **Bundle Contents**:
   - `trace.jsonl`: Request, channel routing plan, per-gate timings, refusal evidence, `EffectWitness` signals.
   - `tree_pair.json`: Post-redaction raw pruned tree + compiled budget output (lets engineers replay pruning/ranking/identity logic **offline** in unit tests!).
   - `env.json`: Windows build, monitor DPI map, target process name/version, window class, UIPI level.
   - `roi_redacted.webp` *(optional, only if visual channel fired and privacy policy allows)*.
2. **Six-Bucket Root-Cause Taxonomy**:
   - `F1_CHANNEL_BLIND` — UIA/COM empty or broken, router failed to escalate.
   - `F2_IDENTITY_DRIFT` — False stale refusal or bad re-bind after re-render.
   - `F3_BUDGET_DROPPED_TARGET` — Hard token compiler pruned the control the task needed.
   - `F4_ACTION_NOOP` — Dispatched action succeeded at API level but had no real app effect.
   - `F5_WITNESS_MISS` — Action worked, but `EffectWitness` missed the signal.
   - `F6_AGENT_REASONING` — Runtime provided accurate minimal state, yet external LLM chose the wrong action.
3. **Permanent Regression Rule**: Every fixed `F1–F5` sample is scrubbed and committed under `eval/regressions/` as a deterministic offline test so fixed Windows edge cases never regress.

---

## 15. Phased MVP Implementation Roadmap, Deliverables & Acceptance Criteria

Execution follows a **risk-first, verify-before-expanding** order. Each phase ships a runnable artifact with objective pass/fail gates.

| Phase | Target Version | Est. Effort `[EST]` (1 Dev) | Core Theme | Key Deliverables | Objective Acceptance Criteria (Pass/Fail Gate) |
| :--- | :---: | :---: | :--- | :--- | :--- |
| **Phase 0** | Spike | `3–5 days` | **Validate Core Assumption** | Throwaway UIA3 `CacheRequest` + `uia_quality_score` + token packer + 5-pt hit-test prototype tested on 5 real Windows apps (Notepad, WinUI Settings, Edge/VS Code, Excel, Canvas fixture). | 1. Cold UIA walk P95 `< 250 ms` on 4 structured apps.<br>2. `100%` outputs `<= 1,000 tokens`.<br>3. Correctly detects empty-UIA canvas (`score < 0.25`) and refuses `10/10` occluded-click traps. |
| **Phase 1** | `v0.1` (MVP) | `2–3 weeks` | **Thin Model-Agnostic Core** | Rust workspace (`wp-protocol`, `wp-core`, `wp-win-uia`, `wp-daemon`, `wp-cli`); Named Pipe + MCP `stdio` + CLI; `desktop_list`, `observe`, `query`, `act`; 5-tier identity; Suite S1 basic fixture. | 1. `cargo test --workspace` 100% pass (tri-state, budget cap, identity ambiguity).<br>2. A **text-only** LLM completes 5 tasks on Notepad, Settings & S1 form via `winpercept mcp` with `0` screenshots and `100%` budget compliance. |
| **Phase 2** | `v0.2` (Safe & Fast) | `2–3 weeks` | **Closed-Loop Safety, Diff & Privacy** | Window-scoped UIA/`WinEventHook` cache; structural `diff`; 7-gate pre-check (5-pt hit-test, 2-sample stability, UIPI); `EffectWitness`; `batch` & `wait_for`; `wp-policy` (3-layer PII redaction, 4-tier risk, Kill Switch); S1 adversarial traps. | 1. S1 adversarial traps: `>= 95%` safe refusal, `0` misclicks on stale/occluded/duplicate buttons, `0` leaked passwords/API keys.<br>2. Warm `observe(diff)` P50 `< 30 ms` and `>= 60%` smaller than cold observe.<br>3. 4-field form solved in `<= 2` LLM turns via `batch`. |
| **Phase 3** | `v0.3` (Multi-Channel) | `3–4 weeks` | **Fusion Beyond A11y Tree** | `wp-win-channels` (`ch-sys`, `ch-com` Excel/Explorer, `ch-cdp` Chromium/WebView2); `wp-win-vision` (WGC + Per-Monitor DPI v2 + `V1` WinRT OCR + `V2` Hybrid SoM + `capture_id`/`dHash` + loop breaker); thin Python SDK. | 1. Excel COM task completes in `<= 400` perception tokens & `< 150 ms` local time.<br>2. Opaque canvas auto-escalates to `V1` OCR (`0` img tok) -> `V2` ROI SoM and clicks accurately across `100%` + `150%` dual DPI.<br>3. Mutated canvas pixels trigger `VISUAL_CAPTURE_STALE` in `100%` of trials. |
| **Phase 4** | `v1.0` (Launch) | `2–3 weeks` | **Benchmarks, Packaging & Ecosystem** | `flight_recorder` redacted failure bundles; reproducible `WindowsAgentArena` subset benchmark across 3 model tiers; `sdks/typescript` + `npx`/`uvx`/`winget`/`scoop` installers; Authenticode signing; C ABI (`wp-ffi`); docs. | 1. Clean Windows 11 machine installs via `winget` or `npx` and runs MCP demo in `< 60 s`.<br>2. Single command `python eval/runner.py --suite waa-core` reproduces published latency/token/accuracy tables with raw traces attached. |

### Verification Commands Built Into Every Phase `[REC]`

```powershell
# Phase 1+: Deterministic unit & contract tests (model-free, CI-safe)
cargo test --workspace

# Phase 2+: Adversarial fixture suite (occlusion, stale ref, PII redaction, 10k grid)
python eval/runner.py --suite s1-adversarial --strict

# Phase 3+: Multi-channel + Multi-DPI visual escalation checks
python eval/runner.py --suite s3-multichannel,s4-visual-dpi

# Phase 4: Reproducible multi-model benchmark (WinPercept vs. screenshot vs. naive-UIA)
python eval/runner.py --suite waa-core --models text-fast,frontier-vlm,local-ollama --compare-baselines
```

---

## 16. Open-Source Strategy, Competition Showcase & Commercialization

### 16.1 Open-Source Launch & Growth Strategy `[REC]`

- **License**: **Apache-2.0** (or dual MIT / Apache-2.0). Avoid AGPL or custom source-available licenses in the core—Apache-2.0 includes an explicit patent grant and lets enterprises and agent frameworks embed `winpercept.exe` / `winpercept.dll` with zero legal friction.
- **Launch Differentiator (Proof Over Hype)**:
  1. Ship a **transparent, reproducible `eval/` repo** from Day 1 (publish both wins and failure bundles—instant credibility over README-only claims).
  2. Lead with the **text-only model hook**: *"Drive real Windows apps accurately using a fast text-only or local 7B model with 0 screenshots."*
  3. Zero-friction 1-line setup (`npx @winpercept/cli mcp` / `winget install`) with copy-paste snippets for major MCP clients and Python/TS agent frameworks.

### 16.2 High-Impact Competition / Demo Showcase Script (3 Minutes) `[REC]`

Judges have seen countless brittle "VLM clicks Notepad" demos. Structure the live showcase around **three verifiable moments**:

1. **Act 1 — Speed & Token HUD (`0–60 s`)**: Drive a real multi-field native form + Excel COM edit using a **text-only** LLM while displaying a live telemetry overlay (`Perception Tokens`, `Screenshots Sent: 0`, `Local Latency`, `LLM Turns`) side-by-side against a screenshot baseline.
2. **Act 2 — Adversarial Trap Refusal (`60–120 s`, Highest Technical Impact)**: Deliberately slide a popup toast over a `"Delete"` button (and show duplicate row buttons). Prove WinPercept **refuses safely** (`REFUSED: OCCLUDED_BY_WINDOW` / `AMBIGUOUS_TARGET`) instead of misclicking, then completes cleanly via semantic invoke or disambiguation.
3. **Act 3 — Surgical Visual Escalation + Live Privacy Masking (`120–180 s`)**: Switch to an opaque custom-drawn canvas containing a fake password and API key. Show auto-detection (`uia_quality < 0.25`), ROI WinRT OCR / SoM escalation, **live black-box PII masking**, and hardware Kill Switch (`Ctrl+Alt+Pause`) instant stop.

### 16.3 Realistic Commercialization Assessment `[REC]`

> [!NOTE]
> **Honest Reality Check**: A generic local MCP/CLI tool is very hard to monetize directly to solo developers because well-funded open-source repos (`vercel-labs/agent-desktop`, `CursorTouch/Windows-MCP`) keep the baseline free. Real revenue comes from **enterprise governance, painful legacy Windows software adapters, and OEM embedding**.

| Commercial Path | Target Buyer | Paid Value Beyond Free Apache-2.0 Core | Viability `[REC]` |
| :--- | :--- | :--- | :---: |
| **1. Legacy Enterprise App Channel Packs** | Enterprise RPA / Finance / Ops / Manufacturing teams | Certified deterministic adapters for **SAP GUI Scripting**, **ERP (Kingdee/Yonyou/Oracle Forms)**, **Citrix/VDI virtual channel**, legacy Delphi/Java/PowerBuilder apps where UIA fails. | **High** (clearest B2B willingness to pay) |
| **2. Enterprise Governance & Compliance Edition** | Security-regulated enterprises (finance, healthcare, legal) | Signed MSI/Intune fleet deployment, central `policy.toml` control, tamper-evident audit logs, compliance PII profiles (HIPAA/PCI), RBAC approval workflows, air-gapped local models. | **High** (standard Open-Core playbook) |
| **3. Embedded OEM SDK (`winpercept.dll`)** | AI agent startups, desktop QA vendors, IT-support automation platforms | Commercial support SLA, custom channel engineering, priority Windows Insider / OS-update compatibility guarantees. | **Medium–High** |
| **4. Hosted Windows Eval & Failure-Replay Cloud** | Teams building/fine-tuning desktop agents | Managed Windows 11 VM fleet running `eval/` suites + `flight_recorder` visual/tree diff replay dashboards. | **Medium** (competes with `trycua/cua` Spaces) |

---

## 17. Independent Viewpoint, Trade-Offs, What to Cut & First Validation

### 17.1 Independent Architectural Viewpoint `[REC]`

1. **Do NOT build "another plain Windows UIA MCP."** With `vercel-labs/agent-desktop` (29k★, Rust, Apache-2.0) and `CursorTouch/Windows-MCP` (13k★, Python, MIT) actively maintained in late 2026 (`[FACT]`), a basic UIA wrapper has zero differentiation. Your genuine edge is **Windows-deep multi-channel fusion + deterministic hard token-budget compilation + fail-closed action safety**.
2. **Post-action verification (`EffectWitness`) + `batch` matter more than tree aesthetics.** Most desktop agents burn 60%+ of their time and tokens on *extra LLM turns* checking whether a click worked or typing fields one-by-one. Collapsing `pre-check -> act -> settle -> witness -> diff` into one verified call is the biggest real-world speed multiplier.
3. **Stay ruthlessly Windows-first.** Going cross-platform forces lowest-common-denominator compromises and forfeits Windows' native superpowers (`IUIAutomationCacheRequest`, Office/Shell COM, built-in `Windows.Media.Ocr`, `Windows.Graphics.Capture`, Per-Monitor DPI v2, and UIPI integrity inspection).

### 17.2 Five Key Trade-Offs (With Recommended Calls) `[REC]`

| Trade-Off | Option A | Option B | Recommended Call & Why |
| :--- | :--- | :--- | :--- |
| **1. Core Language** | Python MVP -> rewrite in Rust later | 3-day throwaway spike -> **Rust core from `v0.1`** (or C#/.NET if you strongly prefer C#) | **Rust core from `v0.1`** (after a 3-day spike): avoids rewriting the hardest COM MTA / UIA / WinEvent edge cases twice. |
| **2. Process Model** | Stateless CLI (fresh process per command) | **Auto-spawned idle-exit local daemon (`winperceptd`)** | **Local daemon**: event-driven caching, warm `diff`, and `wait_for` are impossible in a stateless CLI. |
| **3. Local Vision ML (`V3`)** | Bundle ONNX icon detector/captioner in MVP | Rely on **built-in WinRT OCR (`V1`) + classical CV SoM (`V2`)** | **Defer `V3` post-v1.0**: saves 500MB–2GB downloads, GPU/CPU support headaches, and AGPL license traps. |
| **4. Click Strategy** | Always semantic (`InvokePattern`) OR always physical (`SendInput`) | **Semantic-first + readback verify -> Hit-tested physical fallback** | **Hybrid**: avoids cursor hijacking on native apps while still surviving React/Electron buttons that ignore `InvokePattern`. |
| **5. Default Security UX** | Strict process allowlist on Day 1 (blocks everything until configured) | **Sensitive-app deny-list + destructive-label consent** by default, allowlist opt-in | **Deny-list + Tier-2 consent default**: prevents painful first-run friction while protecting passwords, banking, and destructive actions. |

### 17.3 Top 6 Designs to Ruthlessly CUT From MVP (`YAGNI`) `[REC]`

1. **CUT Local ML Vision/Captioning Models (`V3` ONNX / YOLO / Florence-2)** — Built-in `Windows.Media.Ocr` + cropped SoM handles 90% of visual fallback cases with zero model weights.
2. **CUT Continuous Passive Screen Recording** — Never compete with `screenpipe`; only save opt-in redacted failure bundles.
3. **CUT Any Built-In LLM Planner, ReAct Loop, RAG, or Chat UI** — Staying strictly model-agnostic is your superpower.
4. **CUT Virtual Desktop / Picture-in-Picture (PiP) Execution in MVP** — High fragility across Windows 11 builds; delegate full VM isolation to Windows Sandbox or `trycua/cua`.
5. **CUT macOS / Linux Support & C ABI (`wp-ffi`) Until `v1.0`** — Nail Windows 10/11 + MCP + CLI + Python SDK first.
6. **CUT 20+ App-Specific COM Plugins in MVP** — Build **only Excel COM + generic CDP WebSocket** in `v0.3` to prove the multi-channel abstraction; expand only on real user pull.

### 17.4 If You Can Only Validate ONE Thing First — Validate THIS `[REC]`

> [!IMPORTANT]
> **Before writing any MCP server, CLI parser, or daemon plumbing, spend 3–5 days validating one core hypothesis on your own Windows machine:**
> **Can batched `UIA3 CacheRequest` + `<= 1,000`-token priority packing + 5-point HiDPI hit-testing + automatic `WinRT OCR` fallback stay fast (`< 250 ms`), accurate (0 silent misclicks), and self-diagnosing across 5 ugly real Windows apps?**

**Exact 5-App Validation Bench**:
1. **WinUI 3 Settings** (modern native UIA baseline)
2. **VS Code or Edge/Electron** (deep Chromium wrapper tree + pruning quality)
3. **Excel with a 500-row sheet** (virtualized grid explosion vs. COM shortcut)
4. **Adversarial WinForms/WPF fixture** (toast-occluded button + duplicate `"Delete"` rows + `125%/150%` DPI hit-test)
5. **Opaque Canvas / PDF-image / RDP pane** (`uia_quality_score < 0.25` detection + `Windows.Media.Ocr` latency & text-box accuracy)

**Why this single test comes first**: If `CacheRequest` still stalls on real Electron/Excel windows, if `<= 1,000`-token packing drops the target button, or if `ElementFromPoint` drifts under `125%/150%` Windows DPI scaling, discovering it on Day 3 saves 2 months of wasted architecture.

---

## User Decisions & Environment Verification (2026-12-16)

- **Target Scenario (Locked)**: **Scenario A — Coding / MCP Agent Desktop Control** (MCP `stdio` + CLI + zero-screenshot hard token budget + fail-closed click safety).
- **Phase 0 Spike (Locked)**: **Skipped** — proceed directly to `v0.1` MVP once project subfolder & execution track are confirmed.
- **Target Folder Check `[FACT]`**: Found existing folder `C:\Users\Lenovo\Desktop\GGGG` (contains `量路智巡队答辩PPT逐页修改清单.md`). Recommended clean project root: `C:\Users\Lenovo\Desktop\GGGG\winpercept`.
- **Local Toolchain Check `[FACT]`**:
  - Installed: `Python 3.12.10`, `uv 0.13.16`, `Node v26.14.0`, `git 2.56.1`.
  - Missing / Unavailable: `rustc`, `cargo`, `dotnet` SDK.

> [!IMPORTANT]
> **Ready to Execute — One Final Confirmation Needed**:
> 1. Confirm project subfolder: `C:\Users\Lenovo\Desktop\GGGG\winpercept` (keeps `GGGG` tidy alongside your existing PPT note)?
> 2. Choose how to start `v0.1` MVP (Scenario A):
>    - **Option 1 (Zero Install, Start Right Now)**: Build `v0.1` with **Python 3.12 + `uv`** (already installed; delivers working MCP + CLI + hard token compiler + 5-tier identity + S1 tests today, with the exact same JSON-RPC protocol so the core can later move to Rust).
>    - **Option 2 (Rust From Day 1)**: Install Rust (`rustup` / `cargo`) first with your approval, then scaffold the Rust workspace.
>    - **Option 3 (Design Doc Only)**: Export this full design to `C:\Users\Lenovo\Desktop\GGGG\winpercept\DESIGN.md` and stop before writing code.
