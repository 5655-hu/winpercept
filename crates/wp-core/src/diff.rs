//! Semantic tree `diff` with 1-to-1 bijection alignment, preserved `ref_id`s,
//! compact `+`/`-`/`~`/`=` formatting, and `>60%` / budget auto-reset guard.

use crate::config::DiffBudgetConfig;
use crate::identity::{fingerprint_score, RefRegistry};
use crate::pack::{fold_raw_nodes, format_compact_line, pack_compact, sanitize_label};
use crate::protocol::{BudgetConfig, FlatNode, RawNode};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffOpKind {
    Added,
    Removed,
    Modified,
    Unchanged,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffResult {
    /// `"diff"` or `"full_replaced"`.
    pub mode_used: String,
    pub change_ratio: f64,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub unchanged: usize,
    pub compact_text: String,
    pub bytes_used: usize,
    pub nodes_emitted: usize,
    pub nodes_truncated: usize,
    pub committed_nodes: Vec<FlatNode>,
    pub removed_ref_ids: Vec<String>,
}

fn align_nodes(base_nodes: &[FlatNode], fresh_nodes: &[FlatNode]) -> Vec<Option<usize>> {
    // Returns mapping: fresh_idx -> Option<base_idx>, strict 1-to-1 bijection.
    let mut fresh_to_base = vec![None; fresh_nodes.len()];
    let mut base_used = vec![false; base_nodes.len()];

    // Pass 1: Tier 1 exact RuntimeId bijection (only when unique in both slices).
    let mut base_rid_counts: HashMap<&[i32], Vec<usize>> = HashMap::new();
    for (bi, b) in base_nodes.iter().enumerate() {
        if let Some(rid) = b.fingerprint.runtime_id.as_known() {
            if !rid.is_empty() {
                base_rid_counts.entry(rid.as_slice()).or_default().push(bi);
            }
        }
    }
    let mut fresh_rid_counts: HashMap<&[i32], Vec<usize>> = HashMap::new();
    for (fi, f) in fresh_nodes.iter().enumerate() {
        if let Some(rid) = f.fingerprint.runtime_id.as_known() {
            if !rid.is_empty() {
                fresh_rid_counts.entry(rid.as_slice()).or_default().push(fi);
            }
        }
    }
    for (rid, fresh_idxs) in &fresh_rid_counts {
        if fresh_idxs.len() == 1 {
            if let Some(base_idxs) = base_rid_counts.get(rid) {
                if base_idxs.len() == 1 {
                    let fi = fresh_idxs[0];
                    let bi = base_idxs[0];
                    fresh_to_base[fi] = Some(bi);
                    base_used[bi] = true;
                }
            }
        }
    }

    // Pass 2: Tier 2-5 fingerprint_score >= 75 with >= 15 margin.
    let mut candidates: Vec<(u32, usize, usize)> = Vec::new();
    for (fi, f) in fresh_nodes.iter().enumerate() {
        if fresh_to_base[fi].is_some() {
            continue;
        }
        let mut scored: Vec<(u32, usize)> = base_nodes
            .iter()
            .enumerate()
            .filter(|(bi, _)| !base_used[*bi])
            .filter_map(|(bi, b)| {
                let s = fingerprint_score(&b.fingerprint, &f.fingerprint);
                if s >= 75 {
                    Some((s, bi))
                } else {
                    None
                }
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        match scored.as_slice() {
            [(top, bi)] => candidates.push((*top, fi, *bi)),
            [(top, bi), (second, _), ..] if *top >= *second + 15 => {
                candidates.push((*top, fi, *bi));
            }
            _ => {}
        }
    }

    // Ensure greedy 1-to-1 bijection by descending score, rejecting ties on the same base node.
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut base_claims: HashMap<usize, Vec<(u32, usize)>> = HashMap::new();
    for &(score, fi, bi) in &candidates {
        base_claims.entry(bi).or_default().push((score, fi));
    }

    for (score, fi, bi) in candidates {
        if fresh_to_base[fi].is_some() || base_used[bi] {
            continue;
        }
        let claims = &base_claims[&bi];
        let unique_for_base = match claims.as_slice() {
            [(_, only_fi)] => *only_fi == fi,
            [(top, top_fi), (second, _), ..] => {
                *top_fi == fi && *top >= *second + 15 && score == *top
            }
            _ => false,
        };
        if unique_for_base {
            fresh_to_base[fi] = Some(bi);
            base_used[bi] = true;
        }
    }

    fresh_to_base
}

fn describe_modifications(base: &FlatNode, fresh: &FlatNode) -> Vec<String> {
    let mut changes = Vec::new();
    if base.name != fresh.name {
        let s = if fresh.is_password {
            "[REDACTED:PASSWORD]".to_string()
        } else {
            sanitize_label(fresh.name.as_str(), 40)
        };
        changes.push(format!("name=\"{s}\""));
    }
    if base.value != fresh.value {
        let s = if fresh.is_password {
            "[REDACTED:PASSWORD]".to_string()
        } else {
            sanitize_label(fresh.value.as_str(), 40)
        };
        changes.push(format!("val=\"{s}\""));
    }
    if base.toggle_state != fresh.toggle_state {
        let s = sanitize_label(fresh.toggle_state.as_str(), 16);
        changes.push(format!(
            "toggle={}",
            if s.is_empty() { "absent" } else { &s }
        ));
    }
    if base.is_enabled != fresh.is_enabled {
        changes.push(format!("enabled={}", fresh.is_enabled));
    }
    if base.is_offscreen != fresh.is_offscreen {
        changes.push(format!("offscreen={}", fresh.is_offscreen));
    }
    if base.rect != fresh.rect {
        changes.push(format!(
            "@{},{},{}x{}",
            fresh.rect.left,
            fresh.rect.top,
            fresh.rect.width(),
            fresh.rect.height()
        ));
    }
    changes
}

fn format_removed_line(n: &FlatNode) -> String {
    let safe_name = if n.is_password {
        "[REDACTED:PASSWORD]".to_string()
    } else {
        sanitize_label(n.name.as_str(), 40)
    };
    if safe_name.is_empty() {
        format!("- [{}] {}\n", n.ref_id, n.role)
    } else {
        format!("- [{}] {} \"{}\"\n", n.ref_id, n.role, safe_name)
    }
}

fn format_modified_line(n: &FlatNode, changes: &[String]) -> String {
    let safe_name = if n.is_password {
        "[REDACTED:PASSWORD]".to_string()
    } else {
        sanitize_label(n.name.as_str(), 40)
    };
    if safe_name.is_empty() {
        format!("~ [{}] {} ({})\n", n.ref_id, n.role, changes.join(", "))
    } else {
        format!(
            "~ [{}] {} \"{}\" ({})\n",
            n.ref_id,
            n.role,
            safe_name,
            changes.join(", ")
        )
    }
}

/// Compute a semantic diff between `base_nodes` and unassigned `fresh_nodes`,
/// enforcing the `>60%` / budget auto-reset guard.
pub fn compute_diff(
    header: &str,
    base_nodes: &[FlatNode],
    mut fresh_nodes: Vec<FlatNode>,
    registry: &mut RefRegistry,
    diff_budget: &DiffBudgetConfig,
    observe_budget: &BudgetConfig,
) -> DiffResult {
    let mapping = align_nodes(base_nodes, &fresh_nodes);
    let mut matched_base: HashSet<usize> = HashSet::new();
    let mut added_indices = Vec::new();
    let mut modified_entries: Vec<(usize, Vec<String>)> = Vec::new();
    let mut unchanged = 0usize;

    let mut provisional_next = registry.peek_next_id();
    for (fi, opt_bi) in mapping.iter().enumerate() {
        match opt_bi {
            Some(bi) => {
                matched_base.insert(*bi);
                fresh_nodes[fi].ref_id = base_nodes[*bi].ref_id.clone();
                let changes = describe_modifications(&base_nodes[*bi], &fresh_nodes[fi]);
                if changes.is_empty() {
                    unchanged += 1;
                } else {
                    modified_entries.push((fi, changes));
                }
            }
            None => {
                provisional_next += 1;
                fresh_nodes[fi].ref_id = format!("e{}", provisional_next);
                added_indices.push(fi);
            }
        }
    }

    let removed_nodes: Vec<&FlatNode> = base_nodes
        .iter()
        .enumerate()
        .filter(|(bi, _)| !matched_base.contains(bi))
        .map(|(_, b)| b)
        .collect();

    let added = added_indices.len();
    let removed = removed_nodes.len();
    let modified = modified_entries.len();
    let changed = added + removed + modified;
    let total = base_nodes.len().max(fresh_nodes.len()).max(1);
    let change_ratio = (changed as f64) / (total as f64);

    let mut diff_text = String::new();
    diff_text.push_str(header.trim_end_matches('\n'));
    diff_text.push('\n');

    for &fi in &added_indices {
        diff_text.push_str("+ ");
        diff_text.push_str(format_compact_line(&fresh_nodes[fi]).trim_start());
    }
    for (fi, changes) in &modified_entries {
        diff_text.push_str(&format_modified_line(&fresh_nodes[*fi], changes));
    }
    for base in &removed_nodes {
        diff_text.push_str(&format_removed_line(base));
    }
    diff_text.push_str(&format!("= {} controls unchanged\n", unchanged));

    let diff_bytes = diff_text.len();
    let diff_ops = changed;
    let observe_70_pct = (observe_budget.max_bytes * 70) / 100;

    let should_auto_reset = changed * 100 > total * 60
        || diff_bytes > diff_budget.max_bytes
        || diff_ops > diff_budget.max_nodes
        || diff_bytes > observe_70_pct;

    if should_auto_reset {
        for node in &mut fresh_nodes {
            node.ref_id = registry.alloc_ref_id();
        }
        let packed = pack_compact(header, &fresh_nodes, observe_budget);
        let all_removed: Vec<String> = base_nodes.iter().map(|b| b.ref_id.clone()).collect();
        return DiffResult {
            mode_used: "full_replaced".to_string(),
            change_ratio,
            added,
            removed,
            modified,
            unchanged,
            compact_text: packed.text,
            bytes_used: packed.bytes_used,
            nodes_emitted: packed.nodes_emitted,
            nodes_truncated: packed.nodes_truncated,
            committed_nodes: fresh_nodes,
            removed_ref_ids: all_removed,
        };
    }

    // Commit allocations for added nodes matching the provisional eN IDs already formatted.
    for _ in 0..added {
        let _ = registry.alloc_ref_id();
    }
    let removed_ref_ids: Vec<String> = removed_nodes.iter().map(|b| b.ref_id.clone()).collect();

    DiffResult {
        mode_used: "diff".to_string(),
        change_ratio,
        added,
        removed,
        modified,
        unchanged,
        bytes_used: diff_text.len(),
        compact_text: diff_text,
        nodes_emitted: diff_ops,
        nodes_truncated: 0,
        committed_nodes: fresh_nodes,
        removed_ref_ids,
    }
}

/// Fold a pre-redacted `RawNode` tree, compute semantic `diff` against `hwnd`'s
/// cached baseline (or fall back to `"full_replaced"` if no baseline exists or
/// the `>60%`/budget guard triggers), and commit the resulting epoch to `registry`.
pub fn compute_and_commit_diff(
    hwnd: u64,
    header: &str,
    root: &RawNode,
    registry: &mut RefRegistry,
    diff_budget: &DiffBudgetConfig,
    observe_budget: &BudgetConfig,
    destructive_keywords: &[String],
) -> (u64, String, DiffResult) {
    let mut fresh_nodes = fold_raw_nodes(root);
    let Some(base_nodes) = registry.baseline_nodes(hwnd).map(|s| s.to_vec()) else {
        for node in &mut fresh_nodes {
            node.ref_id = registry.alloc_ref_id();
        }
        let packed = pack_compact(header, &fresh_nodes, observe_budget);
        let (epoch, snap_id) =
            registry.commit_snapshot_with_keywords(hwnd, fresh_nodes.clone(), destructive_keywords);
        let res = DiffResult {
            mode_used: "full_replaced".to_string(),
            change_ratio: 1.0,
            added: fresh_nodes.len(),
            removed: 0,
            modified: 0,
            unchanged: 0,
            compact_text: packed.text,
            bytes_used: packed.bytes_used,
            nodes_emitted: packed.nodes_emitted,
            nodes_truncated: packed.nodes_truncated,
            committed_nodes: fresh_nodes,
            removed_ref_ids: Vec::new(),
        };
        return (epoch, snap_id, res);
    };

    let diff_res = compute_diff(
        header,
        &base_nodes,
        fresh_nodes,
        registry,
        diff_budget,
        observe_budget,
    );

    let (epoch, snap_id) = if diff_res.mode_used == "diff" {
        registry.commit_diff_with_keywords(
            hwnd,
            diff_res.committed_nodes.clone(),
            &diff_res.removed_ref_ids,
            destructive_keywords,
        )
    } else {
        registry.commit_snapshot_with_keywords(
            hwnd,
            diff_res.committed_nodes.clone(),
            destructive_keywords,
        )
    };

    (epoch, snap_id, diff_res)
}
