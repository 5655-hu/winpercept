//! Machine-readable error codes, dispositions, and verified/unverified action statuses.

use serde::{Deserialize, Serialize};

/// Actionable hint telling external LLM/MCP callers how to react to an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorDisposition {
    SafeRetry,
    ReobserveRequired,
    InspectBeforeRetry,
    NeedUserApproval,
    UserTakeover,
    FallbackVisual,
    Fatal,
}

/// Stable machine-readable error taxonomy across CLI, daemon, worker, and MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    WindowNotFound,
    RefNotFound,
    RefTombstoned,
    TargetAmbiguous,
    TargetOccluded,
    DestructiveRebindForbidden,
    IdempotencyKeyConflict,
    WorkerTimeout,
    UipiAccessDenied,
    UserTakeoverActive,
    ActionUnsupported,
    InvalidRequest,
    InternalError,
}

impl ErrorCode {
    pub fn default_disposition(self) -> ErrorDisposition {
        match self {
            Self::WindowNotFound | Self::RefNotFound | Self::RefTombstoned => {
                ErrorDisposition::ReobserveRequired
            }
            Self::TargetAmbiguous | Self::DestructiveRebindForbidden => {
                ErrorDisposition::InspectBeforeRetry
            }
            Self::TargetOccluded => ErrorDisposition::ReobserveRequired,
            Self::IdempotencyKeyConflict => ErrorDisposition::InspectBeforeRetry,
            Self::WorkerTimeout => ErrorDisposition::SafeRetry,
            Self::UipiAccessDenied => ErrorDisposition::NeedUserApproval,
            Self::UserTakeoverActive => ErrorDisposition::UserTakeover,
            Self::ActionUnsupported => ErrorDisposition::FallbackVisual,
            Self::InvalidRequest | Self::InternalError => ErrorDisposition::Fatal,
        }
    }
}

/// Structured error returned by all WinPercept endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WpError {
    pub code: ErrorCode,
    pub disposition: ErrorDisposition,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

impl WpError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            disposition: code.default_disposition(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = Some(details.into());
        self
    }
}

impl std::fmt::Display for WpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} ({:?}): {}", self.code, self.disposition, self.message)
    }
}

impl std::error::Error for WpError {}

/// Explicit outcome triad (`verified` / `accepted_unverified` / `unknown`) plus replay/refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    Verified,
    AcceptedUnverified,
    IdempotentReplay,
    Refused,
    Unknown,
    NeedsHuman,
}
