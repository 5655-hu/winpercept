//! Day-1 `serde`-serializable `WorkerRequest` / `WorkerResponse` boundary and public tool schemas.
//!
//! Locking this serializable boundary in `v0.1` allows `v0.3` to swap the
//! in-process worker for a killable `current_exe() --worker-mode` child process
//! without rewriting `wp-core`.

use crate::error::{ActionStatus, WpError};
use crate::evidence::Evidence;
use crate::identity::ElementFingerprint;
use serde::{Deserialize, Serialize};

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
            timeout_ms: 500,
            quality_threshold: 0.25,
        }
    }
}

/// Top-level window summary returned by `desktop_list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowSummary {
    pub hwnd: u64,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    pub dpi: u32,
    pub awareness: String,
    pub rect: Rect,
}

/// Raw UIA tree node produced by a Windows worker and passed across the `WorkerResponse` boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawNode {
    pub runtime_id: Evidence<Vec<i32>>,
    pub role: String,
    pub name: Evidence<String>,
    pub automation_id: Evidence<String>,
    pub class_name: Evidence<String>,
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
    pub is_enabled: bool,
    pub is_offscreen: bool,
    pub is_focusable: bool,
    pub is_password: bool,
    pub is_interactive: bool,
    pub rect: Rect,
    pub fingerprint: ElementFingerprint,
}

/// Supported semantic and fallback actions in `v0.1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    Click,
    DoubleClick,
    Focus,
    SetValue { text: String },
    Toggle,
}

/// Target selector passed to `observe` / `query`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowTarget {
    Hwnd(u64),
    TitleContains(String),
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
    },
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
    pub compact_text: String,
}

/// Query filter parameters for `query`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActRequest {
    pub ref_id: String,
    pub action: ActionKind,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub allow_pointer_fallback: bool,
}

/// Structured receipt returned by `act`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionReceipt {
    pub status: ActionStatus,
    pub ref_id: String,
    pub epoch: u64,
    pub channel: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<WpError>,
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
    },
    Query {
        #[serde(default)]
        snapshot_id: Option<String>,
        filter: QueryFilter,
    },
    Act(ActRequest),
    SessionControl {
        action: SessionAction,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction {
    Status,
    Pause,
    Resume,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatus {
    pub daemon_pid: u32,
    pub paused: bool,
    pub active_epoch: u64,
    pub active_snapshot_id: Option<String>,
    pub live_refs: usize,
    pub tombstoned_refs: usize,
    pub journal_entries: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum DaemonResponse {
    DesktopList(Vec<WindowSummary>),
    Observe(ObserveReceipt),
    Query(QueryReceipt),
    Act(ActionReceipt),
    SessionStatus(SessionStatus),
    Error(WpError),
}
