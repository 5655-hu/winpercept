//! Day-1 `serde`-serializable `WorkerRequest` / `WorkerResponse` boundary and public tool schemas.
//!
//! Locking this serializable boundary in `v0.1` allows `v0.3` to swap the
//! in-process worker for a killable `current_exe() --worker-mode` child process
//! without rewriting `wp-core`.

use crate::error::{ActionStatus, WpError};
use crate::evidence::Evidence;
use crate::identity::ElementFingerprint;
use crate::visual::{VisualMark, VisualStage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn absent_string_evidence() -> Evidence<String> {
    Evidence::Absent
}

fn default_true() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Optional fail-closed metadata allowing `WalkWindow` to skip UIA traversal when a watched
/// window is clean, recent, and unchanged in title/rect/DPI/foreground state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanWindowCheck {
    pub max_age_ms: u64,
    pub expected_title: String,
    pub expected_rect: Rect,
    pub expected_dpi: u32,
    pub expected_foreground: bool,
}

fn default_quiet_ms() -> u64 {
    200
}

/// Screen-space rectangle `[left, top, right, bottom]` in physical pixels (PMv2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn area(self) -> i64 {
        (self.width() as i64) * (self.height() as i64)
    }

    pub fn center(self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }
}

/// Hard budget configuration enforced locally by `wp-core`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetConfig {
    pub max_bytes: usize,
    pub max_nodes: usize,
    pub max_visited: usize,
    pub max_depth: usize,
    pub timeout_ms: u64,
    pub quality_threshold: f64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_bytes: 4096,
            max_nodes: 40,
            max_visited: 2500,
            max_depth: 16,
            timeout_ms: 1200,
            quality_threshold: 0.25,
        }
    }
}

/// Top-level window summary returned by `desktop_list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowSummary {
    pub hwnd: u64,
    pub pid: u32,
    #[serde(default)]
    pub process_name: String,
    pub title: String,
    pub class_name: String,
    pub dpi: u32,
    pub awareness: String,
    pub rect: Rect,
    #[serde(default)]
    pub is_foreground: bool,
}

/// Raw UIA tree node produced by a Windows worker and passed across the `WorkerResponse` boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawNode {
    pub runtime_id: Evidence<Vec<i32>>,
    pub role: String,
    pub name: Evidence<String>,
    pub automation_id: Evidence<String>,
    pub class_name: Evidence<String>,
    #[serde(default = "absent_string_evidence")]
    pub value: Evidence<String>,
    #[serde(default = "absent_string_evidence")]
    pub toggle_state: Evidence<String>,
    pub is_enabled: Evidence<bool>,
    pub is_offscreen: Evidence<bool>,
    pub is_focusable: Evidence<bool>,
    pub is_password: Evidence<bool>,
    pub rect: Rect,
    pub children: Vec<RawNode>,
}

/// Flattened, folded, identity-bearing node bound to a snapshot epoch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlatNode {
    pub ref_id: String,
    pub depth: usize,
    pub role: String,
    pub name: Evidence<String>,
    pub automation_id: Evidence<String>,
    pub class_name: Evidence<String>,
    #[serde(default = "absent_string_evidence")]
    pub value: Evidence<String>,
    #[serde(default = "absent_string_evidence")]
    pub toggle_state: Evidence<String>,
    pub is_enabled: bool,
    pub is_offscreen: bool,
    pub is_focusable: bool,
    pub is_password: bool,
    pub is_interactive: bool,
    pub rect: Rect,
    pub fingerprint: ElementFingerprint,
}

/// Mouse button used by `ActionKind::Drag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

/// 2D screen-space point in physical pixels (PMv2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// Window-level lifecycle actions that do not require an element `ref_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowActionKind {
    Close,
    CloseTab,
}

impl WindowActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::CloseTab => "close_tab",
        }
    }
}

/// Request payload for explicit window-level close / tab-close actions (`WP-032`/`WP-034`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowActionRequest {
    #[serde(default)]
    pub target: Option<WindowTarget>,
    #[serde(default)]
    pub ref_id: Option<String>,
    pub action: WindowActionKind,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub consent_token: Option<String>,
    #[serde(default)]
    pub settle_ms: Option<u64>,
    #[serde(default)]
    pub wait_closed_ms: Option<u64>,
}

/// Supported semantic and fallback actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    Click,
    DoubleClick,
    RightClick,
    MiddleClick,
    Focus,
    SetValue {
        text: String,
    },
    Toggle,
    Scroll {
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    TypeText {
        text: String,
        #[serde(default)]
        clear_first: bool,
    },
    Hotkey {
        hotkey: String,
    },
    Drag {
        points: Vec<Point>,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        step_ms: Option<u64>,
        #[serde(default)]
        hold_ms: Option<u64>,
        #[serde(default)]
        focus_first: bool,
    },
}

/// Observation mode (`full` snapshot or semantic `diff` against cached baseline).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserveMode {
    #[default]
    Full,
    Diff,
}

/// Optional postcondition verified by `EffectWitness`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExpectCondition {
    ValueEquals { expected: String },
    ValueChanged,
    ToggleState { expected: String },
    NameContains { substring: String },
    FocusGained,
    ControlEnabled { expected: bool },
    WindowTitleContains { substring: String },
    AnyUiChange,
}

/// Confidence level of post-action `EffectWitness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WitnessConfidence {
    High,
    Medium,
    LowVisualOnly,
    None,
}

/// Post-action observation evidence collected after `settle_ms` debounce.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectWitness {
    pub verified: bool,
    pub confidence: WitnessConfidence,
    #[serde(default)]
    pub signals: Vec<String>,
    pub settle_elapsed_ms: u64,
}

/// Bounded UIA / WinEvent record emitted by `WinEventHook` + UIA event cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiEventRecord {
    pub seq: u64,
    pub hwnd: u64,
    pub kind: String,
    #[serde(default)]
    pub detail: String,
    pub timestamp_ms: u64,
}

/// Target selector passed to `observe` / `query` / `wait_for` / `inspect_visual`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowTarget {
    Hwnd(u64),
    TitleContains(String),
    Foreground,
}

/// Phase 3/v2.0 routing channel identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    #[default]
    Auto,
    Uia,
    Sys,
    ExcelCom,
    OfficeCom,
    Cdp,
    BrowserExt,
    Visual,
}

/// `ch-sys` local non-GUI operations (processes, scoped files, clipboard).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SysOp {
    ListProcesses,
    FileStat {
        path: String,
    },
    ReadFileTail {
        path: String,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    ListDir {
        path: String,
        #[serde(default)]
        max_entries: Option<usize>,
    },
    WriteFileText {
        path: String,
        content: String,
        #[serde(default)]
        create_if_missing: bool,
    },
    CopyFile {
        src: String,
        dst: String,
        #[serde(default)]
        overwrite: bool,
    },
    MoveFile {
        src: String,
        dst: String,
        #[serde(default)]
        overwrite: bool,
    },
    GetClipboardText,
    SetClipboardText {
        text: String,
    },
}

/// `ch-com` Excel COM adapter operations executed on a dedicated `STA` thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ExcelOp {
    GetWorkbookStatus,
    ReadRange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workbook: Option<String>,
        #[serde(default)]
        sheet: Option<String>,
        range: String,
    },
    WriteCell {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workbook: Option<String>,
        #[serde(default)]
        sheet: Option<String>,
        cell: String,
        value: String,
    },
    WriteRange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workbook: Option<String>,
        #[serde(default)]
        sheet: Option<String>,
        range: String,
        values: Vec<Vec<String>>,
    },
}

/// Target desktop office suite application for `OfficeOp` (`v2.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfficeAppKind {
    #[default]
    Auto,
    Word,
    #[serde(rename = "powerpoint", alias = "power_point")]
    PowerPoint,
    WpsWriter,
    WpsPresentation,
}

impl OfficeAppKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Word => "word",
            Self::PowerPoint => "powerpoint",
            Self::WpsWriter => "wps_writer",
            Self::WpsPresentation => "wps_presentation",
        }
    }
}

/// `ch-com` Word / PowerPoint / WPS COM operations executed on a dedicated `STA` thread (`v2.0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum OfficeOp {
    GetDocumentStatus {
        #[serde(default)]
        app: OfficeAppKind,
    },
    ReadDocumentText {
        #[serde(default)]
        app: OfficeAppKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document: Option<String>,
        #[serde(default)]
        slide_index: Option<u32>,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    ReplaceText {
        #[serde(default)]
        app: OfficeAppKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document: Option<String>,
        find: String,
        replace: String,
        #[serde(default)]
        match_case: bool,
    },
    SetSlideText {
        #[serde(default)]
        app: OfficeAppKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document: Option<String>,
        slide_index: u32,
        shape_index: u32,
        text: String,
    },
}

/// Input dispatch mode for mutating `ch-cdp` actions (`v2.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CdpInputMode {
    /// Browser-level `Input.dispatchMouseEvent` / `Input.dispatchKeyEvent` (`isTrusted === true`).
    #[default]
    TrustedInput,
    /// Legacy synthetic DOM `el.click()` / setter (`isTrusted === false`).
    SyntheticDom,
}

/// `ch-cdp` Chromium/Edge DevTools Protocol operations over WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CdpOp {
    ListTargets {
        #[serde(default)]
        port: Option<u16>,
    },
    ListFrames {
        #[serde(default)]
        port: Option<u16>,
        target_id: String,
    },
    ObserveDom {
        #[serde(default)]
        port: Option<u16>,
        target_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    ClickSelector {
        #[serde(default)]
        port: Option<u16>,
        target_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
        selector: String,
        #[serde(default)]
        input_mode: CdpInputMode,
    },
    SetValueSelector {
        #[serde(default)]
        port: Option<u16>,
        target_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<String>,
        selector: String,
        value: String,
        #[serde(default)]
        input_mode: CdpInputMode,
    },
}

/// Everyday Edge/Chrome MV3 WebExtension Native Messaging bridge operations (`v2.0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BrowserExtOp {
    ListApprovedTabs,
    ObserveDom {
        tab_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<i64>,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    ClickSelector {
        tab_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<i64>,
        selector: String,
    },
    SetValueSelector {
        tab_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_id: Option<i64>,
        selector: String,
        value: String,
    },
}

/// Unified channel operation envelope (`ch-sys` / `Excel` / `Office` / `CDP` / `BrowserExt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "channel", content = "op", rename_all = "snake_case")]
pub enum ChannelRequest {
    Sys(SysOp),
    Excel(ExcelOp),
    Office(OfficeOp),
    Cdp(CdpOp),
    BrowserExt(BrowserExtOp),
}

/// Structured channel execution receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelResponse {
    pub channel: ChannelKind,
    pub ok: bool,
    pub summary: String,
    pub data: serde_json::Value,
    pub elapsed_ms: f64,
}

/// Request payload for `inspect_visual`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectVisualRequest {
    pub target: WindowTarget,
    #[serde(default)]
    pub stage: VisualStage,
    #[serde(default)]
    pub roi: Option<Rect>,
    #[serde(default)]
    pub caller_supports_vision: bool,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

/// Receipt returned by `inspect_visual`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectVisualReceipt {
    pub capture_id: String,
    pub hwnd: u64,
    pub stage: VisualStage,
    pub dpi: u32,
    pub roi: Rect,
    pub marks: Vec<VisualMark>,
    pub compact_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_mime: Option<String>,
    pub bytes_used: usize,
    pub elapsed_ms: f64,
}

/// Normalized coordinate `(0.0..=1.0)` inside an existing `V2Som` / `V4Raw` capture ROI (`v2.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RelativePoint {
    pub x_norm: f32,
    pub y_norm: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_px: Option<u32>,
}

/// Visual action request bound to a one-use `capture_id` and either `mark_id` OR `rel_point`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualActRequest {
    pub capture_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_point: Option<RelativePoint>,
    pub action: ActionKind,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub settle_ms: Option<u64>,
    #[serde(default)]
    pub expect: Option<ExpectCondition>,
    #[serde(default)]
    pub consent_token: Option<String>,
}

fn default_onnx_timeout_ms() -> u64 {
    1500
}

/// Worker-level visual capture request (receives pre-computed password rects from daemon).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualCaptureRequest {
    pub hwnd: u64,
    pub stage: VisualStage,
    #[serde(default)]
    pub roi: Option<Rect>,
    #[serde(default)]
    pub password_rects: Vec<Rect>,
    pub som_max_edge: u32,
    pub raw_max_edge: u32,
    pub som_max_marks: usize,
    pub caller_supports_vision: bool,
    #[serde(default)]
    pub onnx_sidecar_enabled: bool,
    #[serde(default)]
    pub onnx_sidecar_pipe: String,
    #[serde(default = "default_onnx_timeout_ms")]
    pub onnx_timeout_ms: u64,
}

/// Raw capture output returned from the `--worker-mode` process before `capture_id` minting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualCaptureData {
    pub hwnd: u64,
    pub stage: VisualStage,
    pub dpi: u32,
    pub roi_phys: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub win_rect: Option<Rect>,
    pub roi_dhash: u64,
    pub marks: Vec<VisualMark>,
    #[serde(default)]
    pub password_rects_phys: Vec<Rect>,
    #[serde(default)]
    pub roi_tile_dhashes: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_mime: Option<String>,
    pub elapsed_ms: f64,
}

/// Worker-level action dispatched on a `VisualMark` after `dHash` staleness verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualActionRequest {
    pub hwnd: u64,
    pub rect: Rect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dhash_rect: Option<Rect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_win_rect: Option<Rect>,
    pub expected_dhash: u64,
    pub max_dhash_distance: u32,
    pub action: ActionKind,
    #[serde(default)]
    pub settle_ms: Option<u64>,
    #[serde(default)]
    pub expect: Option<ExpectCondition>,
}

/// Framing envelope sent over `stdin` to the `--worker-mode` child process.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum WorkerFrame {
    Request { id: u64, req: WorkerRequest },
    SetTakeover { frozen: bool },
    Shutdown,
}

/// Framing envelope emitted over `stdout` by the `--worker-mode` child process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerReplyFrame {
    pub id: u64,
    pub resp: WorkerResponse,
}

/// Worker-side `ch-cdp` page binding passed alongside `WorkerRequest::Channel` so the
/// worker re-verifies `origin`, `loaderId`, full `url` (`pushState`/`#hash`), frame ID, and target
/// element DOM fingerprint on the same WebSocket right before execution (`WP-047`, `v2.0`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdpPageGuard {
    pub origin: String,
    pub loader_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub dom_fingerprint: String,
    #[serde(default)]
    pub frame_id: String,
}

/// Worker-side `ch-sys` read boundary passed alongside `WorkerRequest::Channel` so the
/// worker can re-verify the opened Windows file handle path against TOCTOU swaps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysReadGuard {
    #[serde(default)]
    pub allowed_read_roots: Vec<String>,
    #[serde(default)]
    pub denied_path_patterns: Vec<String>,
}

/// Worker-side `ch-sys` write boundary passed alongside `WorkerRequest::Channel` so the
/// worker re-verifies destination handle roots against `allowed_write_roots` + denylist (`v2.0`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysWriteGuard {
    #[serde(default)]
    pub allowed_write_roots: Vec<String>,
    #[serde(default)]
    pub denied_path_patterns: Vec<String>,
}

/// Serializable request sent from daemon/core to the UIA/COM/OCR worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkerRequest {
    ListWindows,
    WalkWindow {
        target: WindowTarget,
        max_visited: usize,
        max_depth: usize,
        timeout_ms: u64,
        #[serde(default = "default_true")]
        enable_msaa_fallback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clean_check: Option<CleanWindowCheck>,
    },
    HitTest5Pt {
        hwnd: u64,
        rect: Rect,
        expected_name: Option<String>,
    },
    ExecuteAction {
        hwnd: u64,
        fingerprint: ElementFingerprint,
        action: ActionKind,
        allow_pointer_fallback: bool,
        #[serde(default)]
        settle_ms: Option<u64>,
        #[serde(default)]
        expect: Option<ExpectCondition>,
        #[serde(default)]
        force_pointer: bool,
    },
    WatchWindow {
        hwnd: u64,
    },
    UnwatchWindow {
        hwnd: u64,
    },
    WaitForEvents {
        hwnd: u64,
        since_seq: u64,
        timeout_ms: u64,
    },
    CheckWindowGates {
        hwnd: u64,
    },
    Ping,
    CaptureVisual(VisualCaptureRequest),
    ExecuteVisualAction(VisualActionRequest),
    WindowAction {
        hwnd: u64,
        action: WindowActionKind,
        #[serde(default)]
        settle_ms: Option<u64>,
        #[serde(default)]
        wait_closed_ms: Option<u64>,
    },
    Channel {
        req: ChannelRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sys_guard: Option<SysReadGuard>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sys_write_guard: Option<SysWriteGuard>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cdp_guard: Option<CdpPageGuard>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excel_guard: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        office_guard: Option<String>,
    },
}

/// Serializable response returned by the worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkerResponse {
    Windows {
        windows: Vec<WindowSummary>,
    },
    WindowTree {
        window: WindowSummary,
        root: RawNode,
        visited: usize,
        timed_out: bool,
        elapsed_ms: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        a11y_backend: Option<String>,
    },
    WindowTreeUnchanged {
        window: WindowSummary,
        elapsed_ms: f64,
    },
    HitTestResult {
        hwnd_matches: usize,
        uia_matches: usize,
        occluder_title: Option<String>,
        max_drift_x: i32,
        max_drift_y: i32,
    },
    ActionExecuted {
        channel: String,
        verified_by_readback: bool,
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        witness: Option<EffectWitness>,
    },
    WatchUpdated {
        watched_hwnds: Vec<u64>,
    },
    Events {
        events: Vec<UiEventRecord>,
        latest_seq: u64,
        dirty: bool,
        #[serde(default)]
        last_location_change_ms: Option<u64>,
        #[serde(default)]
        aborted_by_takeover: bool,
    },
    WindowGatesChecked {
        uipi_ok: bool,
        desktop_name: String,
        process_name: String,
        detail: String,
    },
    Pong {
        pid: u32,
    },
    VisualCaptured(VisualCaptureData),
    Channel(ChannelResponse),
    Error(WpError),
}

/// Observe result returned by `observe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObserveReceipt {
    pub snapshot_id: String,
    pub epoch: u64,
    pub window: WindowSummary,
    pub raw_nodes: usize,
    pub folded_nodes: usize,
    pub nodes_emitted: usize,
    pub nodes_truncated: usize,
    pub bytes_used: usize,
    pub max_bytes: usize,
    pub quality_score: f64,
    pub escalate_ocr: bool,
    pub timed_out: bool,
    pub elapsed_ms: f64,
    #[serde(default)]
    pub mode_used: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_change_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y_backend: Option<String>,
    pub compact_text: String,
}

/// Query filter parameters for `query`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryFilter {
    pub role: Option<String>,
    pub name_contains: Option<String>,
    pub automation_id: Option<String>,
    pub interactive_only: bool,
    pub limit: Option<usize>,
}

/// Query response returned by `query`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryReceipt {
    pub snapshot_id: String,
    pub epoch: u64,
    pub total_matches: usize,
    pub compact_text: String,
    pub ref_ids: Vec<String>,
}

/// Request payload for `act`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActRequest {
    pub ref_id: String,
    pub action: ActionKind,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub allow_pointer_fallback: bool,
    #[serde(default)]
    pub expect: Option<ExpectCondition>,
    #[serde(default)]
    pub settle_ms: Option<u64>,
    #[serde(default)]
    pub consent_token: Option<String>,
    #[serde(default)]
    pub force_pointer: bool,
}

/// Structured receipt returned by `act`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionReceipt {
    pub status: ActionStatus,
    pub ref_id: String,
    pub epoch: u64,
    pub channel: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WpError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<EffectWitness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_compact: Option<String>,
}

/// Condition evaluated by `wait_for`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitCondition {
    WindowOpen {
        target: WindowTarget,
    },
    WindowClosed {
        target: WindowTarget,
    },
    ControlAppear {
        filter: QueryFilter,
    },
    ControlDisappear {
        #[serde(default)]
        ref_id: Option<String>,
        #[serde(default)]
        filter: Option<QueryFilter>,
    },
    ControlEnabled {
        ref_id: String,
    },
    ValueChanged {
        ref_id: String,
        #[serde(default)]
        expected: Option<String>,
    },
    UiIdle {
        #[serde(default = "default_quiet_ms")]
        quiet_ms: u64,
    },
}

/// Request payload for `wait_for`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForRequest {
    #[serde(default)]
    pub target: Option<WindowTarget>,
    pub condition: WaitCondition,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Receipt returned by `wait_for`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitForReceipt {
    pub satisfied: bool,
    pub elapsed_ms: u64,
    pub condition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_ref_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeze_latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WpError>,
}

/// Single step in a sequential stop-on-error `batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BatchStep {
    Act(ActRequest),
    WaitFor(WaitForRequest),
}

/// Request payload for `batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchRequest {
    pub steps: Vec<BatchStep>,
    #[serde(default = "default_true")]
    pub stop_on_error: bool,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub skip_delta: bool,
}

/// Per-step result inside `BatchReceipt`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "step_kind", rename_all = "snake_case")]
pub enum BatchStepResult {
    Act(ActionReceipt),
    WaitFor(WaitForReceipt),
}

/// Structured receipt returned by `batch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchReceipt {
    pub status: ActionStatus,
    pub total_steps: usize,
    pub completed_steps: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_index: Option<usize>,
    pub step_results: Vec<BatchStepResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WpError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeze_latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_compact: Option<String>,
}

/// Envelope for `DaemonRequest::ChannelOp` carrying optional per-operation `consent_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelOpRequest {
    #[serde(flatten)]
    pub request: ChannelRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_token: Option<String>,
}

impl ChannelOpRequest {
    pub fn new(request: ChannelRequest) -> Self {
        Self {
            request,
            consent_token: None,
        }
    }

    pub fn with_consent_token(mut self, token: Option<String>) -> Self {
        self.consent_token = token;
        self
    }
}

impl From<ChannelRequest> for ChannelOpRequest {
    fn from(request: ChannelRequest) -> Self {
        Self::new(request)
    }
}

/// Daemon / Pipe RPC envelope shared between `wp-cli` clients and `wp-daemon`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum DaemonRequest {
    DesktopList,
    Observe {
        target: WindowTarget,
        #[serde(default)]
        max_bytes: Option<usize>,
        #[serde(default)]
        max_nodes: Option<usize>,
        #[serde(default)]
        mode: ObserveMode,
    },
    Query {
        #[serde(default)]
        snapshot_id: Option<String>,
        filter: QueryFilter,
    },
    Act(ActRequest),
    Batch(BatchRequest),
    WaitFor(WaitForRequest),
    SessionControl {
        action: SessionAction,
    },
    InspectVisual(InspectVisualRequest),
    VisualAct(VisualActRequest),
    WindowAction(WindowActionRequest),
    ChannelOp(ChannelOpRequest),
    FlightRecord {
        action: FlightRecordAction,
        #[serde(default)]
        out_path: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlightRecordAction {
    Status,
    Enable,
    Disable,
    Export,
    Clear,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlightRecordReceipt {
    pub enabled: bool,
    pub events_count: usize,
    #[serde(default)]
    pub taxonomy_counts: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_path: Option<String>,
    pub bytes_written: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction {
    Status,
    Pause,
    Resume,
    Shutdown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionStatus {
    pub daemon_pid: u32,
    pub paused: bool,
    pub active_epoch: u64,
    pub active_snapshot_id: Option<String>,
    pub live_refs: usize,
    pub tombstoned_refs: usize,
    pub journal_entries: usize,
    #[serde(default)]
    pub takeover_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_reason: Option<String>,
    #[serde(default)]
    pub takeover_events_count: u64,
    #[serde(default)]
    pub takeover_episode_count: u64,
    #[serde(default)]
    pub takeover_events_in_episode: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_mouse_telemetry: Option<crate::takeover::TakeoverMouseTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_freeze_latency_ms: Option<f64>,
    #[serde(default)]
    pub watched_hwnds: usize,
    #[serde(default)]
    pub policy_profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_pid: Option<u32>,
    #[serde(default)]
    pub worker_restarts: u64,
    #[serde(default)]
    pub worker_exhausted: bool,
    #[serde(default)]
    pub flight_recorder_enabled: bool,
    #[serde(default)]
    pub flight_events_count: usize,
    #[serde(default)]
    pub hud_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal_path: Option<String>,
    #[serde(default)]
    pub consent_mode: String,
    #[serde(default)]
    pub active_session_rules: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum DaemonResponse {
    DesktopList(Vec<WindowSummary>),
    Observe(ObserveReceipt),
    Query(QueryReceipt),
    Act(ActionReceipt),
    Batch(BatchReceipt),
    WaitFor(WaitForReceipt),
    SessionStatus(SessionStatus),
    InspectVisual(InspectVisualReceipt),
    ChannelOp(ChannelResponse),
    FlightRecord(FlightRecordReceipt),
    Error(WpError),
}
