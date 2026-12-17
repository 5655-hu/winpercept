//! Pure-Rust pruning, wrapper folding, quality scoring, hard byte/node packing,
//! and sliding-window Raw Input math.
//!
//! No `unsafe` or Win32 calls live here—this module is also the primary target
//! for the Phase 0 Maintainability Gate (`cargo test`).

use std::collections::VecDeque;

/// Tunable limits for Phase 0 UIA tree walking and hard-budget packing.
#[derive(Debug, Clone)]
pub struct PruneConfig {
    /// Hard UTF-8 byte ceiling for packed output (default: 4096 bytes).
    pub max_bytes: usize,
    /// Hard emitted node ceiling for packed output (default: 40 nodes).
    pub max_nodes: usize,
    /// Max raw UIA nodes visited before cutting off a walk (default: 2500).
    pub max_visited: usize,
    /// Max tree depth to expand during a walk (default: 16).
    pub max_depth: usize,
    /// Hard wall-clock deadline per UIA walk in milliseconds (default: 500ms).
    pub timeout_ms: u64,
    /// Below this score, runtime recommends escalating ROI to WinRT OCR.
    pub quality_threshold: f64,
}

impl Default for PruneConfig {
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

/// Rectangle in screen coordinates `[left, top, right, bottom]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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
}

/// Raw UIA tree node captured from `IUIAutomationCacheRequest`.
#[derive(Debug, Clone)]
pub struct RawNode {
    pub role: String,
    pub name: String,
    pub automation_id: String,
    pub class_name: String,
    pub is_enabled: bool,
    pub is_offscreen: bool,
    pub is_focusable: bool,
    pub is_password: bool,
    pub rect: Rect,
    pub children: Vec<RawNode>,
}

/// Flattened node produced after anonymous-wrapper folding.
#[derive(Debug, Clone)]
pub struct FlatNode {
    pub depth: usize,
    pub role: String,
    pub name: String,
    pub automation_id: String,
    pub is_enabled: bool,
    pub is_offscreen: bool,
    pub is_focusable: bool,
    pub is_password: bool,
    pub is_interactive: bool,
    pub rect: Rect,
}

/// Output of the hard UTF-8 byte + node packer.
#[derive(Debug, Clone)]
pub struct PackedSnapshot {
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

/// Returns true if a role is a structural container or non-client window chrome
/// that should not count as an interactive client control even when focusable.
pub fn is_container_role(role: &str) -> bool {
    matches!(
        role,
        "window" | "pane" | "group" | "custom" | "document" | "titlebar" | "menubar"
    )
}

/// Returns true if a node is an anonymous structural wrapper that can be folded.
pub fn is_anonymous_wrapper(node: &RawNode) -> bool {
    let is_foldable_container = matches!(
        node.role.as_str(),
        "pane" | "group" | "custom" | "document"
    );
    is_foldable_container
        && node.name.trim().is_empty()
        && node.automation_id.trim().is_empty()
        && !node.is_focusable
        && !is_interactive_role(&node.role)
}

/// Count all nodes in a `RawNode` tree (including root).
pub fn count_raw_nodes(node: &RawNode) -> usize {
    1 + node.children.iter().map(count_raw_nodes).sum::<usize>()
}

/// Fold anonymous structural wrappers (`pane`/`group`/`custom` with no name/id
/// and not focusable) by promoting their children up one level.
pub fn fold_wrappers(root: &RawNode) -> Vec<FlatNode> {
    let mut out = Vec::new();
    fold_walk(root, 0, true, false, &mut out);
    out
}

fn fold_walk(
    node: &RawNode,
    depth: usize,
    is_root: bool,
    in_titlebar: bool,
    out: &mut Vec<FlatNode>,
) {
    let is_titlebar = in_titlebar || node.role == "titlebar";

    if !is_root && is_anonymous_wrapper(node) {
        for child in &node.children {
            fold_walk(child, depth, false, is_titlebar, out);
        }
        return;
    }

    // Drop completely invisible zero-area non-root leaves that have no children.
    if !is_root && node.is_offscreen && node.rect.area() == 0 && node.children.is_empty() {
        return;
    }

    // Only real client-area controls count as interactive; exclude window chrome
    // (`titlebar` subtrees) and focusable containers (`window`/`pane`/`group`).
    let interactive = !is_titlebar
        && (is_interactive_role(&node.role)
            || (node.is_focusable && !is_container_role(&node.role)));
    out.push(FlatNode {
        depth,
        role: node.role.clone(),
        name: node.name.clone(),
        automation_id: node.automation_id.clone(),
        is_enabled: node.is_enabled,
        is_offscreen: node.is_offscreen,
        is_focusable: node.is_focusable,
        is_password: node.is_password,
        is_interactive: interactive,
        rect: node.rect,
    });

    for child in &node.children {
        fold_walk(child, depth + 1, false, is_titlebar, out);
    }
}

/// Heuristic quality score in `[0.0, 1.0]` to detect UIA blindness
/// (e.g., owner-drawn panes, Canvas, Qt/Weixin opaque areas).
/// Matches the formula in `MASTER_PLAN.md` / `DESIGN.md`.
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

/// Pack folded nodes into a compact text snapshot strictly bounded by
/// `config.max_bytes` (UTF-8 bytes) and `config.max_nodes`.
/// Interactive on-screen controls are prioritized over static labels.
pub fn pack_compact(header: &str, nodes: &[FlatNode], config: &PruneConfig) -> PackedSnapshot {
    // Priority sort indices: interactive visible nodes first, then non-offscreen,
    // preserving original tree order within each bucket.
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&idx| {
        let n = &nodes[idx];
        let bucket = if n.is_interactive && !n.is_offscreen {
            0u8
        } else if !n.is_offscreen && !n.name.trim().is_empty() {
            1u8
        } else if n.is_interactive {
            2u8
        } else {
            3u8
        };
        (bucket, idx)
    });

    // Reserve footer budget so the final string NEVER exceeds `max_bytes`.
    let footer_reserve = 64usize;
    let body_limit = config.max_bytes.saturating_sub(footer_reserve);

    let mut buf = String::new();
    let trimmed_header = truncate_utf8(header, body_limit);
    buf.push_str(trimmed_header);
    if !buf.ends_with('\n') && buf.len() < body_limit {
        buf.push('\n');
    }

    let mut emitted = 0usize;
    for (ref_idx, &node_idx) in order.iter().enumerate() {
        if emitted >= config.max_nodes {
            break;
        }
        let n = &nodes[node_idx];
        let line = format_compact_line(ref_idx + 1, n);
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
    PackedSnapshot {
        text: buf,
        bytes_used,
        nodes_emitted: emitted,
        nodes_truncated: truncated,
    }
}

fn format_compact_line(ref_num: usize, n: &FlatNode) -> String {
    let indent = "  ".repeat(n.depth.min(4));
    let safe_name = if n.is_password {
        "[REDACTED:PASSWORD]".to_string()
    } else {
        sanitize_label(&n.name, 60)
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

    let mut line = format!("{}[e{}] {}", indent, ref_num, n.role);
    if !safe_name.is_empty() {
        line.push_str(&format!(" \"{}\"", safe_name));
    }
    if !n.automation_id.is_empty() {
        let safe_id = sanitize_label(&n.automation_id, 32);
        line.push_str(&format!(" id={}", safe_id));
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

fn sanitize_label(raw: &str, max_chars: usize) -> String {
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

/// Sliding-window physical mouse displacement tracker for `Raw Input` takeover.
/// Avoids false pauses from single-unit laptop touchpad micro-drift.
#[derive(Debug, Clone)]
pub struct SlidingMouseWindow {
    window_ms: u64,
    threshold_units: i64,
    samples: VecDeque<(u64, i64)>,
    running_sum: i64,
}

impl SlidingMouseWindow {
    pub fn new(window_ms: u64, threshold_units: i64) -> Self {
        Self {
            window_ms,
            threshold_units,
            samples: VecDeque::new(),
            running_sum: 0,
        }
    }

    /// Record a physical relative mouse delta `(dx, dy)` at timestamp `now_ms`.
    /// Returns `(triggered, current_window_sum)`.
    pub fn push(&mut self, now_ms: u64, dx: i32, dy: i32) -> (bool, i64) {
        let dist = (dx as i64).abs() + (dy as i64).abs();
        self.evict_expired(now_ms);
        if dist > 0 {
            self.samples.push_back((now_ms, dist));
            self.running_sum += dist;
        }
        (self.running_sum > self.threshold_units, self.running_sum)
    }

    fn evict_expired(&mut self, now_ms: u64) {
        while let Some(&(ts, dist)) = self.samples.front() {
            if now_ms.saturating_sub(ts) > self.window_ms {
                self.samples.pop_front();
                self.running_sum -= dist;
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_button(name: &str, x: i32) -> RawNode {
        RawNode {
            role: "button".into(),
            name: name.into(),
            automation_id: format!("btn_{}", name),
            class_name: "Button".into(),
            is_enabled: true,
            is_offscreen: false,
            is_focusable: true,
            is_password: false,
            rect: Rect {
                left: x,
                top: 100,
                right: x + 80,
                bottom: 132,
            },
            children: vec![],
        }
    }

    #[test]
    fn folds_anonymous_wrappers_and_promotes_children() {
        let root = RawNode {
            role: "window".into(),
            name: "Settings".into(),
            automation_id: String::new(),
            class_name: "ApplicationFrameWindow".into(),
            is_enabled: true,
            is_offscreen: false,
            is_focusable: false,
            is_password: false,
            rect: Rect {
                left: 0,
                top: 0,
                right: 1200,
                bottom: 800,
            },
            children: vec![RawNode {
                role: "pane".into(),
                name: String::new(),
                automation_id: String::new(),
                class_name: "Wrapper".into(),
                is_enabled: true,
                is_offscreen: false,
                is_focusable: false,
                is_password: false,
                rect: Rect {
                    left: 0,
                    top: 0,
                    right: 1200,
                    bottom: 800,
                },
                children: vec![sample_button("Save", 20), sample_button("Cancel", 120)],
            }],
        };

        assert_eq!(count_raw_nodes(&root), 4);
        let folded = fold_wrappers(&root);
        assert_eq!(folded.len(), 3);
        assert_eq!(folded[1].name, "Save");
        assert_eq!(folded[1].depth, 1);
    }

    #[test]
    fn enforces_hard_utf8_byte_and_node_caps() {
        let mut nodes = Vec::new();
        for i in 0..120 {
            nodes.push(FlatNode {
                depth: 1,
                role: "button".into(),
                name: format!("中文按钮名称测试编号_{}", i),
                automation_id: format!("id_{}", i),
                is_enabled: true,
                is_offscreen: false,
                is_focusable: true,
                is_password: false,
                is_interactive: true,
                rect: Rect {
                    left: 10,
                    top: i * 30,
                    right: 210,
                    bottom: i * 30 + 28,
                },
            });
        }

        let cfg = PruneConfig {
            max_bytes: 1024,
            max_nodes: 40,
            ..PruneConfig::default()
        };
        let packed = pack_compact("win: TestWindow", &nodes, &cfg);
        assert!(packed.bytes_used <= cfg.max_bytes);
        assert!(packed.nodes_emitted <= cfg.max_nodes);
        assert!(packed.nodes_truncated > 0);
    }

    #[test]
    fn redacts_password_fields_during_packing() {
        let nodes = vec![FlatNode {
            depth: 1,
            role: "edit".into(),
            name: "MySuperSecret123!".into(),
            automation_id: "pwd".into(),
            is_enabled: true,
            is_offscreen: false,
            is_focusable: true,
            is_password: true,
            is_interactive: true,
            rect: Rect {
                left: 10,
                top: 10,
                right: 200,
                bottom: 40,
            },
        }];
        let packed = pack_compact("win: Login", &nodes, &PruneConfig::default());
        assert!(!packed.text.contains("MySuperSecret123!"));
        assert!(packed.text.contains("[REDACTED:PASSWORD]"));
    }

    #[test]
    fn flags_low_uia_quality_score_for_opaque_large_window() {
        let win_rect = Rect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 700,
        };
        let sparse = vec![FlatNode {
            depth: 0,
            role: "window".into(),
            name: "Canvas".into(),
            automation_id: String::new(),
            is_enabled: true,
            is_offscreen: false,
            is_focusable: false,
            is_password: false,
            is_interactive: false,
            rect: win_rect,
        }];
        let score = compute_uia_quality_score(win_rect, &sparse, false);
        assert!(score < PruneConfig::default().quality_threshold);
    }

    #[test]
    fn flags_weixin_qt_focusable_panes_as_low_quality() {
        // Mirrors real Weixin 4.2.1.11 (Qt51514QWindowIcon): window + 2 focusable panes, 0 real controls.
        let win_rect = Rect {
            left: 616,
            top: 328,
            right: 2054,
            bottom: 1406,
        };
        let root = RawNode {
            role: "window".into(),
            name: "微信".into(),
            automation_id: String::new(),
            class_name: "Qt51514QWindowIcon".into(),
            is_enabled: true,
            is_offscreen: false,
            is_focusable: true,
            is_password: false,
            rect: win_rect,
            children: vec![
                RawNode {
                    role: "pane".into(),
                    name: "MMUIRenderSubWindowHW".into(),
                    automation_id: String::new(),
                    class_name: "Qt51514QWindowIcon".into(),
                    is_enabled: true,
                    is_offscreen: false,
                    is_focusable: true,
                    is_password: false,
                    rect: Rect {
                        left: 627,
                        top: 328,
                        right: 2043,
                        bottom: 1395,
                    },
                    children: vec![],
                },
                RawNode {
                    role: "pane".into(),
                    name: String::new(),
                    automation_id: String::new(),
                    class_name: "Qt51514QWindowIcon".into(),
                    is_enabled: true,
                    is_offscreen: false,
                    is_focusable: true,
                    is_password: false,
                    rect: Rect {
                        left: 2042,
                        top: 1393,
                        right: 2044,
                        bottom: 1395,
                    },
                    children: vec![],
                },
            ],
        };

        let folded = fold_wrappers(&root);
        let score = compute_uia_quality_score(win_rect, &folded, false);
        assert!(score < PruneConfig::default().quality_threshold);
    }

    #[test]
    fn excludes_titlebar_chrome_from_opaque_canvas_quality_score() {
        // Mirrors WinPercept Opaque Canvas Fixture: titlebar min/max/close buttons + empty canvas pane.
        let win_rect = Rect {
            left: 160,
            top: 140,
            right: 942,
            bottom: 716,
        };
        let root = RawNode {
            role: "window".into(),
            name: "Opaque Canvas".into(),
            automation_id: String::new(),
            class_name: "WinForms".into(),
            is_enabled: true,
            is_offscreen: false,
            is_focusable: true,
            is_password: false,
            rect: win_rect,
            children: vec![
                RawNode {
                    role: "pane".into(),
                    name: String::new(),
                    automation_id: "opaqueCanvas".into(),
                    class_name: "Panel".into(),
                    is_enabled: true,
                    is_offscreen: false,
                    is_focusable: true,
                    is_password: false,
                    rect: Rect {
                        left: 191,
                        top: 205,
                        right: 911,
                        bottom: 685,
                    },
                    children: vec![],
                },
                RawNode {
                    role: "titlebar".into(),
                    name: String::new(),
                    automation_id: String::new(),
                    class_name: String::new(),
                    is_enabled: true,
                    is_offscreen: false,
                    is_focusable: true,
                    is_password: false,
                    rect: Rect {
                        left: 195,
                        top: 143,
                        right: 931,
                        bottom: 185,
                    },
                    children: vec![
                        sample_button("最小化", 720),
                        sample_button("最大化", 791),
                        sample_button("关闭", 861),
                    ],
                },
            ],
        };

        let folded = fold_wrappers(&root);
        let score = compute_uia_quality_score(win_rect, &folded, false);
        assert!(score < PruneConfig::default().quality_threshold);
    }

    #[test]
    fn sliding_mouse_window_ignores_slow_drift_and_catches_real_move() {
        let mut win = SlidingMouseWindow::new(250, 40);
        // Slow 2-unit micro-drift every 300ms should never accumulate past 40.
        for step in 0..100 {
            let (triggered, _) = win.push(step * 300, 2, 0);
            assert!(!triggered);
        }
        // Intentional 45-unit move within 50ms triggers takeover immediately.
        let (t1, _) = win.push(50_000, 20, 0);
        assert!(!t1);
        let (t2, sum) = win.push(50_040, 25, 0);
        assert!(t2);
        assert_eq!(sum, 45);
    }
}
