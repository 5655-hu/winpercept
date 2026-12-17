//! Tri-state `Evidence<T>` prevents collapsing "failed to read" into "absent/empty".

use serde::{Deserialize, Serialize};

/// Tri-state attribute representation required by WinPercept's truth hygiene rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum Evidence<T> {
    /// Attribute was read and carries a concrete value.
    Known(T),
    /// Attribute was queried cleanly and confirmed absent/empty.
    Absent,
    /// Attribute could not be read (e.g., COM error, timeout, UIPI boundary).
    Unknown { reason: String },
}

impl<T> Evidence<T> {
    pub fn known(val: T) -> Self {
        Self::Known(val)
    }

    pub fn unknown(reason: impl Into<String>) -> Self {
        Self::Unknown {
            reason: reason.into(),
        }
    }

    pub fn as_known(&self) -> Option<&T> {
        match self {
            Self::Known(v) => Some(v),
            _ => None,
        }
    }

    pub fn is_known(&self) -> bool {
        matches!(self, Self::Known(_))
    }

    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown { .. })
    }
}

impl Evidence<String> {
    /// Convert a non-empty string into `Known`, or an empty/whitespace string into `Absent`.
    pub fn from_string(raw: String) -> Self {
        if raw.trim().is_empty() {
            Self::Absent
        } else {
            Self::Known(raw)
        }
    }

    /// Borrow inner text if `Known`, else `""`.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Known(s) => s.as_str(),
            _ => "",
        }
    }
}
