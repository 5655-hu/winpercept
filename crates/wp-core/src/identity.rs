//! 5-tier `ElementFingerprint`, destructive-action detector, and tombstoned non-recycled `RefRegistry`.

use crate::error::{ErrorCode, WpError};
use crate::evidence::Evidence;
use crate::protocol::{FlatNode, Rect};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// 5-tier multi-factor fingerprint matching `MASTER_PLAN.md` / `DESIGN.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementFingerprint {
    /// Tier 1: UIA RuntimeId (unique within process lifetime).
    pub runtime_id: Evidence<Vec<i32>>,
    /// Tier 2: Developer-assigned AutomationId.
    pub automation_id: Evidence<String>,
    /// Tier 3: Semantic role + visible name.
    pub role: String,
    pub name: Evidence<String>,
    /// Tier 4: Structural path from root (`role[idx]/...`).
    pub path: String,
    /// Tier 5: Last observed physical screen bounding rectangle.
    pub rect: Rect,
}

/// Live entry stored in `RefRegistry` for the active snapshot epoch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundRef {
    pub ref_id: String,
    pub epoch: u64,
    pub hwnd: u64,
    pub fingerprint: ElementFingerprint,
    pub is_password: bool,
    pub is_destructive: bool,
}

/// Destructive label keywords that forbid silent re-binding across epochs.
const DESTRUCTIVE_KEYWORDS: &[&str] = &[
    "delete", "remove", "pay", "purchase", "send", "transfer", "format", "erase", "destroy",
    "删除", "支付", "付款", "转账", "发送", "清空", "销毁",
];

/// Returns true if a control's name or automation ID indicates a destructive/non-idempotent action.
pub fn is_destructive_label(name: &Evidence<String>, automation_id: &Evidence<String>) -> bool {
    let n = name.as_str().to_lowercase();
    let id = automation_id.as_str().to_lowercase();
    DESTRUCTIVE_KEYWORDS
        .iter()
        .any(|kw| n.contains(kw) || id.contains(kw))
}

/// Monotonic, non-recycling `ref_id` registry with explicit tombstones.
///
/// Whenever a new snapshot replaces an old epoch for a window, old refs are
/// moved to `tombstones` and NEVER reused. Stale refs fail closed with `REF_TOMBSTONED`.
#[derive(Debug, Default)]
pub struct RefRegistry {
    next_id: u64,
    current_epoch: u64,
    current_snapshot_id: Option<String>,
    live: HashMap<String, BoundRef>,
    tombstones: HashSet<String>,
    last_nodes: Vec<FlatNode>,
    last_hwnd: Option<u64>,
}

impl RefRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_epoch(&self) -> u64 {
        self.current_epoch
    }

    pub fn current_snapshot_id(&self) -> Option<&str> {
        self.current_snapshot_id.as_deref()
    }

    pub fn live_count(&self) -> usize {
        self.live.len()
    }

    pub fn tombstone_count(&self) -> usize {
        self.tombstones.len()
    }

    pub fn last_nodes(&self) -> &[FlatNode] {
        &self.last_nodes
    }

    /// Allocate the next globally unique, never-recycled `ref_id` (`e1`, `e2`, ...).
    pub fn alloc_ref_id(&mut self) -> String {
        self.next_id += 1;
        format!("e{}", self.next_id)
    }

    /// Commit a newly observed snapshot epoch: tombstones all previous live refs
    /// and binds all newly assigned refs.
    pub fn commit_snapshot(&mut self, hwnd: u64, nodes: Vec<FlatNode>) -> (u64, String) {
        self.current_epoch += 1;
        for old_id in self.live.keys() {
            self.tombstones.insert(old_id.clone());
        }
        self.live.clear();

        for node in &nodes {
            let destructive = is_destructive_label(&node.name, &node.automation_id);
            self.live.insert(
                node.ref_id.clone(),
                BoundRef {
                    ref_id: node.ref_id.clone(),
                    epoch: self.current_epoch,
                    hwnd,
                    fingerprint: node.fingerprint.clone(),
                    is_password: node.is_password,
                    is_destructive: destructive,
                },
            );
        }

        let snap_id = format!("snap_{}_{:x}", self.current_epoch, hwnd);
        self.current_snapshot_id = Some(snap_id.clone());
        self.last_nodes = nodes;
        self.last_hwnd = Some(hwnd);
        (self.current_epoch, snap_id)
    }

    /// Look up a `ref_id` strictly: refuses tombstoned or unknown refs.
    pub fn resolve(&self, ref_id: &str) -> Result<&BoundRef, WpError> {
        if let Some(bound) = self.live.get(ref_id) {
            return Ok(bound);
        }
        if self.tombstones.contains(ref_id) {
            return Err(WpError::new(
                ErrorCode::RefTombstoned,
                format!("ref '{ref_id}' belongs to a stale snapshot epoch and was tombstoned"),
            ));
        }
        Err(WpError::new(
            ErrorCode::RefNotFound,
            format!("ref '{ref_id}' does not exist in this session"),
        ))
    }

    /// Attempt to match a target fingerprint against fresh nodes from a re-walk.
    ///
    /// Rules (fail-closed):
    /// - Tier 1 exact `runtime_id` match wins immediately if unique.
    /// - Destructive controls NEVER silently re-bind when `runtime_id` changed
    ///   (returns `DESTRUCTIVE_REBIND_FORBIDDEN`).
    /// - Duplicate top-scoring candidates (e.g., two `"Delete"` buttons with equal score)
    ///   return `TARGET_AMBIGUOUS`.
    pub fn match_fresh<'a>(
        target: &BoundRef,
        fresh_nodes: &'a [FlatNode],
    ) -> Result<&'a FlatNode, WpError> {
        // Tier 1: exact RuntimeId match.
        if let Some(target_rid) = target.fingerprint.runtime_id.as_known() {
            if !target_rid.is_empty() {
                let exact: Vec<&FlatNode> = fresh_nodes
                    .iter()
                    .filter(|n| n.fingerprint.runtime_id.as_known() == Some(target_rid))
                    .collect();
                if exact.len() == 1 {
                    return Ok(exact[0]);
                }
                if exact.len() > 1 {
                    return Err(WpError::new(
                        ErrorCode::TargetAmbiguous,
                        format!("multiple fresh nodes matched runtime_id for '{}'", target.ref_id),
                    ));
                }
            }
        }

        // No exact RuntimeId match: forbid silent re-bind on destructive controls!
        if target.is_destructive {
            return Err(WpError::new(
                ErrorCode::DestructiveRebindForbidden,
                format!(
                    "ref '{}' is destructive ('{}'); silent re-binding without exact RuntimeId is forbidden",
                    target.ref_id,
                    target.fingerprint.name.as_str()
                ),
            ));
        }

        // Score candidates on Tiers 2–5.
        let mut scored: Vec<(u32, &FlatNode)> = fresh_nodes
            .iter()
            .filter_map(|n| {
                let s = fingerprint_score(&target.fingerprint, &n.fingerprint);
                if s >= 75 {
                    Some((s, n))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0));
        match scored.as_slice() {
            [] => Err(WpError::new(
                ErrorCode::RefNotFound,
                format!("no fresh node matched fingerprint for '{}'", target.ref_id),
            )),
            [(_, single)] => Ok(single),
            [(top, first), (second, _), ..] if *top >= *second + 15 => Ok(first),
            _ => Err(WpError::new(
                ErrorCode::TargetAmbiguous,
                format!(
                    "ambiguous fingerprint match for '{}' ({} close candidates)",
                    target.ref_id,
                    scored.len()
                ),
            )),
        }
    }
}

/// Compute a 0..=100 similarity score across Tiers 2–5.
pub fn fingerprint_score(a: &ElementFingerprint, b: &ElementFingerprint) -> u32 {
    if a.role != b.role {
        return 0;
    }
    let mut score = 20u32; // matching role

    // Tier 2: AutomationId (strongest non-RuntimeId signal).
    if let (Some(aid), Some(bid)) = (a.automation_id.as_known(), b.automation_id.as_known()) {
        if aid == bid {
            score += 45;
        }
    }

    // Tier 3: Name match.
    if let (Some(an), Some(bn)) = (a.name.as_known(), b.name.as_known()) {
        if an == bn {
            score += 25;
        }
    }

    // Tier 4: Structural path match.
    if !a.path.is_empty() && a.path == b.path {
        score += 10;
    }

    // Tier 5: Geometry proximity bonus (within 16px center distance).
    let (ax, ay) = a.rect.center();
    let (bx, by) = b.rect.center();
    let dist = (ax - bx).abs() + (ay - by).abs();
    if dist <= 16 {
        score = (score + 10).min(100);
    }

    score.min(100)
}
