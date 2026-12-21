//! 5-tier `ElementFingerprint`, destructive-action detector, and tombstoned non-recycled `RefRegistry`
//! with LRU-bounded per-HWND snapshot baselines (max 3 HWNDs).

use crate::error::{ErrorCode, WpError};
use crate::evidence::Evidence;
use crate::protocol::{FlatNode, Rect};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Maximum number of per-HWND snapshot baselines retained simultaneously in `RefRegistry`.
pub const MAX_CACHED_HWNDS: usize = 3;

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
    #[serde(default)]
    pub snapshot_id: String,
    pub fingerprint: ElementFingerprint,
    pub is_password: bool,
    pub is_destructive: bool,
}

#[derive(Debug, Clone)]
struct HwndBaseline {
    hwnd: u64,
    snapshot_id: String,
    nodes: Vec<FlatNode>,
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

/// Returns true if a control matches either built-in or configured destructive keywords.
pub fn is_destructive_with_keywords(
    name: &Evidence<String>,
    automation_id: &Evidence<String>,
    keywords: &[String],
) -> bool {
    if is_destructive_label(name, automation_id) {
        return true;
    }
    let n = name.as_str().to_lowercase();
    let id = automation_id.as_str().to_lowercase();
    keywords.iter().any(|kw| {
        let lower = kw.to_lowercase();
        !lower.is_empty() && (n.contains(&lower) || id.contains(&lower))
    })
}

/// Monotonic, non-recycling `ref_id` registry with explicit tombstones and
/// LRU-bounded per-HWND snapshot baselines (max 3 HWNDs).
///
/// Whenever a full snapshot replaces an old epoch for a window (or a 4th HWND
/// evicts the oldest HWND), old refs are moved to `tombstones` and NEVER reused.
/// Stale refs fail closed with `REF_TOMBSTONED`.
#[derive(Debug, Default)]
pub struct RefRegistry {
    next_id: u64,
    current_epoch: u64,
    current_snapshot_id: Option<String>,
    live: HashMap<String, BoundRef>,
    tombstones: HashSet<String>,
    baselines: Vec<HwndBaseline>,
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

    pub fn cached_hwnd_count(&self) -> usize {
        self.baselines.len()
    }

    pub fn cached_hwnds(&self) -> Vec<u64> {
        self.baselines.iter().map(|b| b.hwnd).collect()
    }

    pub fn last_nodes(&self) -> &[FlatNode] {
        &self.last_nodes
    }

    pub fn last_hwnd(&self) -> Option<u64> {
        self.last_hwnd
    }

    /// Return the baseline nodes cached for `hwnd`, if any.
    pub fn baseline_nodes(&self, hwnd: u64) -> Option<&[FlatNode]> {
        self.baselines
            .iter()
            .find(|b| b.hwnd == hwnd)
            .map(|b| b.nodes.as_slice())
    }

    /// Return the active `snapshot_id` associated with `hwnd`, if cached.
    pub fn snapshot_id_for_hwnd(&self, hwnd: u64) -> Option<&str> {
        self.baselines
            .iter()
            .find(|b| b.hwnd == hwnd)
            .map(|b| b.snapshot_id.as_str())
    }

    /// Resolve nodes for `query`, matching an explicit `snapshot_id` against any
    /// cached HWND baseline or falling back to the most recent snapshot.
    pub fn nodes_for_snapshot(
        &self,
        snapshot_id: Option<&str>,
    ) -> Option<(u64, &str, &[FlatNode])> {
        match snapshot_id {
            Some(id) => self
                .baselines
                .iter()
                .find(|b| b.snapshot_id == id)
                .map(|b| (b.hwnd, b.snapshot_id.as_str(), b.nodes.as_slice())),
            None => self
                .baselines
                .last()
                .map(|b| (b.hwnd, b.snapshot_id.as_str(), b.nodes.as_slice())),
        }
    }

    /// Inspect the next numeric ID without incrementing the counter.
    pub fn peek_next_id(&self) -> u64 {
        self.next_id
    }

    /// Allocate the next globally unique, never-recycled `ref_id` (`e1`, `e2`, ...).
    pub fn alloc_ref_id(&mut self) -> String {
        self.next_id += 1;
        format!("e{}", self.next_id)
    }

    fn tombstone_hwnd_refs(&mut self, hwnd: u64) {
        let doomed: Vec<String> = self
            .live
            .iter()
            .filter(|(_, bound)| bound.hwnd == hwnd)
            .map(|(k, _)| k.clone())
            .collect();
        for ref_id in doomed {
            self.live.remove(&ref_id);
            self.tombstones.insert(ref_id);
        }
    }

    fn ensure_lru_capacity_for(&mut self, hwnd: u64) {
        if let Some(pos) = self.baselines.iter().position(|b| b.hwnd == hwnd) {
            self.baselines.remove(pos);
            return;
        }
        while self.baselines.len() >= MAX_CACHED_HWNDS {
            let oldest = self.baselines.remove(0);
            self.tombstone_hwnd_refs(oldest.hwnd);
        }
    }

    /// Commit a full snapshot epoch for `hwnd`: tombstones all previous live refs
    /// for `hwnd` (and any LRU-evicted 4th HWND) and binds all newly assigned refs.
    pub fn commit_snapshot(&mut self, hwnd: u64, nodes: Vec<FlatNode>) -> (u64, String) {
        self.commit_snapshot_with_keywords(hwnd, nodes, &[])
    }

    /// Same as `commit_snapshot`, also honoring custom destructive keywords from `RuntimeConfig`.
    pub fn commit_snapshot_with_keywords(
        &mut self,
        hwnd: u64,
        nodes: Vec<FlatNode>,
        keywords: &[String],
    ) -> (u64, String) {
        self.current_epoch += 1;
        self.tombstone_hwnd_refs(hwnd);
        self.ensure_lru_capacity_for(hwnd);

        let snap_id = format!("snap_{}_{:x}", self.current_epoch, hwnd);
        for node in &nodes {
            let destructive =
                is_destructive_with_keywords(&node.name, &node.automation_id, keywords);
            self.live.insert(
                node.ref_id.clone(),
                BoundRef {
                    ref_id: node.ref_id.clone(),
                    epoch: self.current_epoch,
                    hwnd,
                    snapshot_id: snap_id.clone(),
                    fingerprint: node.fingerprint.clone(),
                    is_password: node.is_password,
                    is_destructive: destructive,
                },
            );
        }

        self.baselines.push(HwndBaseline {
            hwnd,
            snapshot_id: snap_id.clone(),
            nodes: nodes.clone(),
        });
        self.current_snapshot_id = Some(snap_id.clone());
        self.last_nodes = nodes;
        self.last_hwnd = Some(hwnd);
        (self.current_epoch, snap_id)
    }

    /// Commit a semantic diff epoch for `hwnd`:
    /// - Preserves existing `ref_id`s for matched controls (updating fingerprint/epoch/snapshot_id).
    /// - Tombstones ONLY `removed_ref_ids` (plus any LRU-evicted 4th HWND).
    /// - Binds brand-new `ref_id`s for added controls.
    pub fn commit_diff(
        &mut self,
        hwnd: u64,
        nodes: Vec<FlatNode>,
        removed_ref_ids: &[String],
    ) -> (u64, String) {
        self.commit_diff_with_keywords(hwnd, nodes, removed_ref_ids, &[])
    }

    /// Same as `commit_diff`, also honoring custom destructive keywords from `RuntimeConfig`.
    pub fn commit_diff_with_keywords(
        &mut self,
        hwnd: u64,
        nodes: Vec<FlatNode>,
        removed_ref_ids: &[String],
        keywords: &[String],
    ) -> (u64, String) {
        self.current_epoch += 1;
        for old_id in removed_ref_ids {
            self.live.remove(old_id);
            self.tombstones.insert(old_id.clone());
        }
        self.ensure_lru_capacity_for(hwnd);

        let snap_id = format!("snap_{}_{:x}", self.current_epoch, hwnd);
        let retained_ids: HashSet<&str> = nodes.iter().map(|n| n.ref_id.as_str()).collect();
        let orphaned: Vec<String> = self
            .live
            .iter()
            .filter(|(k, b)| b.hwnd == hwnd && !retained_ids.contains(k.as_str()))
            .map(|(k, _)| k.clone())
            .collect();
        for ref_id in orphaned {
            self.live.remove(&ref_id);
            self.tombstones.insert(ref_id);
        }

        for node in &nodes {
            let destructive =
                is_destructive_with_keywords(&node.name, &node.automation_id, keywords);
            self.live.insert(
                node.ref_id.clone(),
                BoundRef {
                    ref_id: node.ref_id.clone(),
                    epoch: self.current_epoch,
                    hwnd,
                    snapshot_id: snap_id.clone(),
                    fingerprint: node.fingerprint.clone(),
                    is_password: node.is_password,
                    is_destructive: destructive,
                },
            );
        }

        self.baselines.push(HwndBaseline {
            hwnd,
            snapshot_id: snap_id.clone(),
            nodes: nodes.clone(),
        });
        self.current_snapshot_id = Some(snap_id.clone());
        self.last_nodes = nodes;
        self.last_hwnd = Some(hwnd);
        (self.current_epoch, snap_id)
    }

    /// Tombstone all live refs across all cached HWNDs and clear snapshot baselines
    /// (called on `session_control(Resume)` after takeover or manual pause).
    pub fn invalidate_all(&mut self) {
        self.current_epoch += 1;
        for old_id in self.live.keys() {
            self.tombstones.insert(old_id.clone());
        }
        self.live.clear();
        self.baselines.clear();
        self.last_nodes.clear();
        self.last_hwnd = None;
        self.current_snapshot_id = None;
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
                        format!(
                            "multiple fresh nodes matched runtime_id for '{}'",
                            target.ref_id
                        ),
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
