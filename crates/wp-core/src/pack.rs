//! Pure-Rust wrapper folding, titlebar-aware quality scoring, hard UTF-8 byte/node
//! compiler, password redaction, and on-demand `query` filtering.

use crate::evidence::Evidence;
use crate::identity::{ElementFingerprint, RefRegistry};
use crate::protocol::{BudgetConfig, FlatNode, QueryFilter, RawNode, Rect};

/// Result of compiling folded nodes into a hard-bounded compact text snapshot.
#[derive(Debug, Clone)]
pub struct PackedText {
    pub text: String,
    pub bytes_used: usize,
    pub nodes_emitted: usize,
    pub nodes_truncated: usize,
}

/// Returns true if a control role is typically directly interactive.
pub fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "checkbox"
            | "combobox"
            | "edit"
            | "hyperlink"
            | "listitem"
            | "menuitem"
            | "radiobutton"
            | "slider"
            | "spinner"
            | "tabitem"
            | "treeitem"
            | "dataitem"
    )
}

/// Returns true if a role is a structural container or non-client chrome that
/// must never count as an interactive client control even when focusable.
pub fn is_container_role(role: &str) -> bool {
    matches!(
        role,
        "window" | "pane" | "group" | "custom" | "document" | "titlebar" | "menubar"
    )
}

/// Returns true if a node is an anonymous structural wrapper that can be folded.
pub fn is_anonymous_wrapper(node: &RawNode) -> bool {
    let is_foldable = matches!(node.role.as_str(), "pane" | "group" | "custom" | "document");
    is_foldable
        && node.name.as_str().trim().is_empty()
        && node.automation_id.as_str().trim().is_empty()
        && node.value.as_str().trim().is_empty()
        && !node.is_focusable.as_known().copied().unwrap_or(false)
        && !is_interactive_role(&node.role)
}

/// Count all nodes in a `RawNode` tree (including root).
pub fn count_raw_nodes(node: &RawNode) -> usize {
    1 + node.children.iter().map(count_raw_nodes).sum::<usize>()
}

/// Fold anonymous structural wrappers without allocating `ref_id`s yet (used by `diff`).
pub fn fold_raw_nodes(root: &RawNode) -> Vec<FlatNode> {
    let mut out = Vec::new();
    fold_walk(root, 0, true, false, "0", None, &mut out);
    out
}

/// Fold anonymous structural wrappers, exclude titlebar chrome from interactive
/// scoring, and allocate monotonic non-recycled `ref_id`s from `registry`.
pub fn fold_and_assign_refs(root: &RawNode, registry: &mut RefRegistry) -> Vec<FlatNode> {
    let mut out = Vec::new();
    fold_walk(root, 0, true, false, "0", Some(registry), &mut out);
    out
}

fn fold_walk(
    node: &RawNode,
    depth: usize,
    is_root: bool,
    in_titlebar: bool,
    path: &str,
    mut registry: Option<&mut RefRegistry>,
    out: &mut Vec<FlatNode>,
) {
    let is_titlebar = in_titlebar || node.role == "titlebar";

    if !is_root && is_anonymous_wrapper(node) {
        for (i, child) in node.children.iter().enumerate() {
            let child_path = format!("{path}/{role}[{i}]", role = child.role);
            fold_walk(
                child,
                depth,
                false,
                is_titlebar,
                &child_path,
                registry.as_deref_mut(),
                out,
            );
        }
        return;
    }

    let is_offscreen = node.is_offscreen.as_known().copied().unwrap_or(false);
    if !is_root && is_offscreen && node.rect.area() == 0 && node.children.is_empty() {
        return;
    }

    let is_enabled = node.is_enabled.as_known().copied().unwrap_or(true);
    let is_focusable = node.is_focusable.as_known().copied().unwrap_or(false);
    let is_password = node.is_password.as_known().copied().unwrap_or(false);

    let interactive = !is_titlebar
        && (is_interactive_role(&node.role)
            || (is_focusable && !is_container_role(&node.role)));

    let ref_id = match registry.as_deref_mut() {
        Some(reg) => reg.alloc_ref_id(),
        None => String::new(),
    };
    let safe_name = if is_password {
        Evidence::Known("[REDACTED:PASSWORD]".into())
    } else {
        node.name.clone()
    };
    let safe_value = if is_password {
        Evidence::Known("[REDACTED:PASSWORD]".into())
    } else {
        node.value.clone()
    };
    let fingerprint = ElementFingerprint {
        runtime_id: node.runtime_id.clone(),
        automation_id: node.automation_id.clone(),
        role: node.role.clone(),
        name: safe_name.clone(),
        path: path.to_string(),
        rect: node.rect,
    };

    out.push(FlatNode {
        ref_id,
        depth,
        role: node.role.clone(),
        name: safe_name,
        automation_id: node.automation_id.clone(),
        class_name: node.class_name.clone(),
        value: safe_value,
        toggle_state: node.toggle_state.clone(),
        is_enabled,
        is_offscreen,
        is_focusable,
        is_password,
        is_interactive: interactive,
        rect: node.rect,
        fingerprint,
    });

    for (i, child) in node.children.iter().enumerate() {
        let child_path = format!("{path}/{role}[{i}]", role = child.role);
        fold_walk(
            child,
            depth + 1,
            false,
            is_titlebar,
            &child_path,
            registry.as_deref_mut(),
            out,
        );
    }
}

/// Heuristic quality score in `[0.0, 1.0]` to detect UIA blindness
/// (verified in Phase 0 on Weixin 4.2.1.11 Qt and Opaque Canvas fixtures).
pub fn compute_uia_quality_score(win_rect: Rect, nodes: &[FlatNode], timed_out: bool) -> f64 {
    if timed_out && nodes.len() < 3 {
        return 0.0;
    }
    let interactive: Vec<&FlatNode> = nodes
        .iter()
        .filter(|n| {
            n.is_interactive
                && !is_container_role(&n.role)
                && !n.is_offscreen
                && n.rect.area() > 0
        })
        .collect();
    let win_area = win_rect.area().max(1) as f64;
    let interactive_area: f64 = interactive.iter().map(|n| n.rect.area() as f64).sum();
    let area_ratio = interactive_area / win_area;

    if interactive.len() <= 2 && win_rect.area() > 200_000 {
        return 0.10;
    }
    if area_ratio < 0.02 && nodes.len() <= 5 {
        return 0.15;
    }
    (0.30 + 0.05 * (interactive.len() as f64)).min(1.0)
}

/// Pack folded nodes into a compact text representation strictly bounded by
/// `config.max_bytes` (UTF-8 bytes) and `config.max_nodes`.
pub fn pack_compact(header: &str, nodes: &[FlatNode], config: &BudgetConfig) -> PackedText {
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&idx| {
        let n = &nodes[idx];
        let bucket = if n.is_interactive && !n.is_offscreen {
            0u8
        } else if !n.is_offscreen && !n.name.as_str().trim().is_empty() {
            1u8
        } else if n.is_interactive {
            2u8
        } else {
            3u8
        };
        (bucket, idx)
    });

    let footer_reserve = 64usize;
    let body_limit = config.max_bytes.saturating_sub(footer_reserve);

    let mut buf = String::new();
    buf.push_str(truncate_utf8(header, body_limit));
    if !buf.ends_with('\n') && buf.len() < body_limit {
        buf.push('\n');
    }

    let mut emitted = 0usize;
    for &node_idx in &order {
        if emitted >= config.max_nodes {
            break;
        }
        let line = format_compact_line(&nodes[node_idx]);
        if buf.len() + line.len() > body_limit {
            break;
        }
        buf.push_str(&line);
        emitted += 1;
    }

    let truncated = nodes.len().saturating_sub(emitted);
    let footer = format!("--- emitted: {} | truncated: {}\n", emitted, truncated);
    if buf.len() + footer.len() <= config.max_bytes {
        buf.push_str(&footer);
    }

    let bytes_used = buf.len();
    PackedText {
        text: buf,
        bytes_used,
        nodes_emitted: emitted,
        nodes_truncated: truncated,
    }
}

/// Filter nodes on demand for the `query` tool without re-sending the whole tree.
pub fn filter_nodes<'a>(nodes: &'a [FlatNode], filter: &QueryFilter) -> Vec<&'a FlatNode> {
    let role_needle = filter
        .role
        .as_deref()
        .map(|r| r.trim().to_lowercase())
        .filter(|r| !r.is_empty());
    let name_needle = filter.name_contains.as_deref().map(|n| n.to_lowercase());
    let aid_needle = filter.automation_id.as_deref().map(|a| a.to_lowercase());
    let limit = filter.limit.unwrap_or(20).max(1);

    nodes
        .iter()
        .filter(|n| {
            if filter.interactive_only && !n.is_interactive {
                return false;
            }
            if let Some(ref r) = role_needle {
                if n.role.to_lowercase() != *r {
                    return false;
                }
            }
            if let Some(ref nm) = name_needle {
                if !n.name.as_str().to_lowercase().contains(nm) {
                    return false;
                }
            }
            if let Some(ref aid) = aid_needle {
                if n.automation_id.as_str().to_lowercase() != *aid {
                    return false;
                }
            }
            true
        })
        .take(limit)
        .collect()
}

/// Summarize the top distinct roles in a snapshot (sorted by count desc, role asc).
pub fn summarize_snapshot_roles(nodes: &[FlatNode], max_roles: usize) -> String {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for n in nodes {
        let key = n.role.trim().to_lowercase();
        if !key.is_empty() {
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    let mut pairs: Vec<(String, usize)> = counts.into_iter().collect();
    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    pairs
        .into_iter()
        .take(max_roles)
        .map(|(role, count)| format!("{role}:{count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn format_compact_line(n: &FlatNode) -> String {
    let indent = "  ".repeat(n.depth.min(4));
    let safe_name = if n.is_password {
        "[REDACTED:PASSWORD]".to_string()
    } else {
        sanitize_label(n.name.as_str(), 60)
    };

    let mut flags = Vec::new();
    if !n.is_enabled {
        flags.push("disabled");
    }
    if n.is_offscreen {
        flags.push("offscreen");
    }
    if n.is_focusable {
        flags.push("focusable");
    }

    let mut line = format!("{}[{}] {}", indent, n.ref_id, n.role);
    if !safe_name.is_empty() {
        line.push_str(&format!(" \"{}\"", safe_name));
    }
    if let Some(aid) = n.automation_id.as_known() {
        if !aid.is_empty() {
            line.push_str(&format!(" id={}", sanitize_label(aid, 32)));
        }
    }
    if let Some(val) = n.value.as_known() {
        if !val.trim().is_empty() {
            let safe_val = if n.is_password {
                "[REDACTED:PASSWORD]".to_string()
            } else {
                sanitize_label(val, 40)
            };
            if !safe_val.is_empty() {
                line.push_str(&format!(" val=\"{}\"", safe_val));
            }
        }
    }
    if let Some(toggle) = n.toggle_state.as_known() {
        if !toggle.trim().is_empty() {
            line.push_str(&format!(" toggle={}", sanitize_label(toggle, 16)));
        }
    }
    if !flags.is_empty() {
        line.push_str(&format!(" ({})", flags.join(",")));
    }
    line.push_str(&format!(
        " @{},{},{}x{}\n",
        n.rect.left,
        n.rect.top,
        n.rect.width(),
        n.rect.height()
    ));
    line
}

pub fn sanitize_label(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Truncate a string cleanly on a UTF-8 character boundary to at most `max_bytes`.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
