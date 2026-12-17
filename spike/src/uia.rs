//! UIA3 `IUIAutomationCacheRequest` bounded walker and 5-point DPI hit-tester.

use crate::pack::{FlatNode, PruneConfig, RawNode, Rect};
use std::time::Instant;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, TreeScope_Children, TreeScope_Element, UIA_AppBarControlTypeId,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId,
    UIA_CalendarControlTypeId, UIA_CheckBoxControlTypeId, UIA_ClassNamePropertyId,
    UIA_ComboBoxControlTypeId, UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId,
    UIA_CustomControlTypeId, UIA_DataGridControlTypeId, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_GroupControlTypeId,
    UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_ImageControlTypeId, UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
    UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_SemanticZoomControlTypeId, UIA_SeparatorControlTypeId, UIA_SliderControlTypeId,
    UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TableControlTypeId, UIA_TextControlTypeId,
    UIA_ThumbControlTypeId, UIA_TitleBarControlTypeId, UIA_ToolBarControlTypeId,
    UIA_ToolTipControlTypeId, UIA_TreeControlTypeId, UIA_TreeItemControlTypeId,
    UIA_WindowControlTypeId,
};
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetWindowDpiAwarenessContext,
    LogicalToPhysicalPointForPerMonitorDPI, PhysicalToLogicalPointForPerMonitorDPI,
    DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, WindowFromPoint,
    GA_ROOT,
};

#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub hwnd: HWND,
    pub pid: u32,
    pub title: String,
    pub class_name: String,
    pub dpi: u32,
    pub awareness: &'static str,
    pub rect: Rect,
}

pub struct WalkResult {
    pub root: RawNode,
    pub visited: usize,
    pub timed_out: bool,
    pub elapsed_ms: f64,
}

pub struct HitTestReport {
    pub target_role: String,
    pub target_name: String,
    pub target_rect: Rect,
    pub hwnd_matches: usize,
    pub uia_matches: usize,
    pub max_drift_x: i32,
    pub max_drift_y: i32,
}

pub fn inspect_hwnd(hwnd: HWND) -> Result<WindowInfo, String> {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        let mut title_buf = vec![0u16; (len.max(0) as usize) + 2];
        let copied = GetWindowTextW(hwnd, &mut title_buf);
        let title = String::from_utf16_lossy(&title_buf[..copied.max(0) as usize]);

        let mut class_buf = [0u16; 256];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        let class_name = String::from_utf16_lossy(&class_buf[..class_len.max(0) as usize]);

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));

        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).map_err(|e| format!("GetWindowRect failed: {e:?}"))?;

        let dpi = GetDpiForWindow(hwnd);
        let ctx = GetWindowDpiAwarenessContext(hwnd);
        let awareness = match GetAwarenessFromDpiAwarenessContext(ctx) {
            DPI_AWARENESS_UNAWARE => "DPI_UNAWARE",
            DPI_AWARENESS_SYSTEM_AWARE => "SYSTEM_AWARE",
            DPI_AWARENESS_PER_MONITOR_AWARE => "PM_AWARE",
            _ => "UNKNOWN",
        };

        Ok(WindowInfo {
            hwnd,
            pid,
            title,
            class_name,
            dpi,
            awareness,
            rect: Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            },
        })
    }
}

pub fn list_visible_windows() -> Result<Vec<WindowInfo>, String> {
    let mut list: Vec<WindowInfo> = Vec::new();
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return BOOL(1);
        }
        if let Ok(info) = inspect_hwnd(hwnd) {
            if info.rect.width() > 50 && info.rect.height() > 50 {
                let vec = &mut *(lparam.0 as *mut Vec<WindowInfo>);
                vec.push(info);
            }
        }
        BOOL(1)
    }

    unsafe {
        EnumWindows(Some(enum_cb), LPARAM(&mut list as *mut _ as isize))
            .map_err(|e| format!("EnumWindows failed: {e:?}"))?;
    }
    Ok(list)
}

pub fn walk_uia_cached(hwnd: HWND, cfg: &PruneConfig) -> Result<WalkResult, String> {
    let start = Instant::now();
    let automation: IUIAutomation = unsafe {
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(CUIAutomation) failed: {e:?}"))?
    };

    let cache_req = unsafe {
        automation
            .CreateCacheRequest()
            .map_err(|e| format!("CreateCacheRequest failed: {e:?}"))?
    };
    let ctrl_cond = unsafe {
        automation
            .ControlViewCondition()
            .map_err(|e| format!("ControlViewCondition failed: {e:?}"))?
    };

    unsafe {
        for prop in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ClassNamePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsKeyboardFocusablePropertyId,
            UIA_IsPasswordPropertyId,
            UIA_BoundingRectanglePropertyId,
        ] {
            cache_req
                .AddProperty(prop)
                .map_err(|e| format!("AddProperty({prop:?}) failed: {e:?}"))?;
        }
        cache_req
            .SetTreeScope(TreeScope_Element)
            .map_err(|e| format!("SetTreeScope failed: {e:?}"))?;
        cache_req
            .SetTreeFilter(&ctrl_cond)
            .map_err(|e| format!("SetTreeFilter failed: {e:?}"))?;
    }

    let root_elem = unsafe {
        automation
            .ElementFromHandleBuildCache(hwnd, &cache_req)
            .map_err(|e| format!("ElementFromHandleBuildCache failed: {e:?}"))?
    };

    let mut visited = 0usize;
    let mut timed_out = false;
    let root = build_subtree(
        &automation,
        &root_elem,
        &ctrl_cond,
        &cache_req,
        0,
        cfg,
        start,
        &mut visited,
        &mut timed_out,
    );

    Ok(WalkResult {
        root,
        visited,
        timed_out,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_subtree(
    automation: &IUIAutomation,
    elem: &IUIAutomationElement,
    ctrl_cond: &IUIAutomationCondition,
    cache_req: &IUIAutomationCacheRequest,
    depth: usize,
    cfg: &PruneConfig,
    start: Instant,
    visited: &mut usize,
    timed_out: &mut bool,
) -> RawNode {
    *visited += 1;
    let mut node = read_cached_node(elem);

    if depth >= cfg.max_depth || *visited >= cfg.max_visited {
        return node;
    }
    if start.elapsed().as_millis() as u64 >= cfg.timeout_ms {
        *timed_out = true;
        return node;
    }

    let mut children: Vec<IUIAutomationElement> = Vec::new();
    if let Ok(children_arr) =
        unsafe { elem.FindAllBuildCache(TreeScope_Children, ctrl_cond, cache_req) }
    {
        if let Ok(len) = unsafe { children_arr.Length() } {
            for i in 0..len {
                if let Ok(c) = unsafe { children_arr.GetElement(i) } {
                    children.push(c);
                }
            }
        }
    }

    // Fallback for cross-process UWP/WinUI host bridges (e.g., ApplicationFrameWindow -> CoreWindow)
    // where FindAllBuildCache(TreeScope_Children) can return 0 children.
    if children.is_empty() && depth <= 2 {
        if let Ok(walker) = unsafe { automation.ControlViewWalker() } {
            if let Ok(mut cur) = unsafe { walker.GetFirstChildElementBuildCache(elem, cache_req) } {
                loop {
                    children.push(cur.clone());
                    if children.len() >= 128 || start.elapsed().as_millis() as u64 >= cfg.timeout_ms
                    {
                        break;
                    }
                    match unsafe { walker.GetNextSiblingElementBuildCache(&cur, cache_req) } {
                        Ok(next) => cur = next,
                        Err(_) => break,
                    }
                }
            }
        }
    }

    for child in children {
        if *visited >= cfg.max_visited {
            break;
        }
        if start.elapsed().as_millis() as u64 >= cfg.timeout_ms {
            *timed_out = true;
            break;
        }
        node.children.push(build_subtree(
            automation,
            &child,
            ctrl_cond,
            cache_req,
            depth + 1,
            cfg,
            start,
            visited,
            timed_out,
        ));
    }
    node
}

fn read_cached_node(elem: &IUIAutomationElement) -> RawNode {
    unsafe {
        let ct = elem
            .CachedControlType()
            .unwrap_or(UIA_CustomControlTypeId);
        let name = elem.CachedName().map(|b| b.to_string()).unwrap_or_default();
        let automation_id = elem
            .CachedAutomationId()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let class_name = elem
            .CachedClassName()
            .map(|b| b.to_string())
            .unwrap_or_default();
        let is_enabled = elem.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
        let is_offscreen = elem
            .CachedIsOffscreen()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let is_focusable = elem
            .CachedIsKeyboardFocusable()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let is_password = elem
            .CachedIsPassword()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let r = elem.CachedBoundingRectangle().unwrap_or_default();

        RawNode {
            role: control_type_name(ct).to_string(),
            name,
            automation_id,
            class_name,
            is_enabled,
            is_offscreen,
            is_focusable,
            is_password,
            rect: Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            },
            children: Vec::new(),
        }
    }
}

#[allow(non_upper_case_globals)]
fn control_type_name(id: UIA_CONTROLTYPE_ID) -> &'static str {
    match id {
        UIA_ButtonControlTypeId => "button",
        UIA_CalendarControlTypeId => "calendar",
        UIA_CheckBoxControlTypeId => "checkbox",
        UIA_ComboBoxControlTypeId => "combobox",
        UIA_EditControlTypeId => "edit",
        UIA_HyperlinkControlTypeId => "hyperlink",
        UIA_ImageControlTypeId => "image",
        UIA_ListItemControlTypeId => "listitem",
        UIA_ListControlTypeId => "list",
        UIA_MenuControlTypeId => "menu",
        UIA_MenuBarControlTypeId => "menubar",
        UIA_MenuItemControlTypeId => "menuitem",
        UIA_ProgressBarControlTypeId => "progressbar",
        UIA_RadioButtonControlTypeId => "radiobutton",
        UIA_ScrollBarControlTypeId => "scrollbar",
        UIA_SliderControlTypeId => "slider",
        UIA_SpinnerControlTypeId => "spinner",
        UIA_StatusBarControlTypeId => "statusbar",
        UIA_TabControlTypeId => "tab",
        UIA_TabItemControlTypeId => "tabitem",
        UIA_TextControlTypeId => "text",
        UIA_ToolBarControlTypeId => "toolbar",
        UIA_ToolTipControlTypeId => "tooltip",
        UIA_TreeControlTypeId => "tree",
        UIA_TreeItemControlTypeId => "treeitem",
        UIA_CustomControlTypeId => "custom",
        UIA_GroupControlTypeId => "group",
        UIA_ThumbControlTypeId => "thumb",
        UIA_DataGridControlTypeId => "datagrid",
        UIA_DataItemControlTypeId => "dataitem",
        UIA_DocumentControlTypeId => "document",
        UIA_SplitButtonControlTypeId => "button",
        UIA_WindowControlTypeId => "window",
        UIA_PaneControlTypeId => "pane",
        UIA_HeaderControlTypeId => "header",
        UIA_HeaderItemControlTypeId => "headeritem",
        UIA_TableControlTypeId => "table",
        UIA_TitleBarControlTypeId => "titlebar",
        UIA_SeparatorControlTypeId => "separator",
        UIA_SemanticZoomControlTypeId => "semanticzoom",
        UIA_AppBarControlTypeId => "appbar",
        _ => "unknown",
    }
}

/// Probe 5 points inside the first visible interactive element (center + 4 inset quadrants)
/// using `WindowFromPoint` + `IUIAutomation::ElementFromPoint` and measure Per-Monitor DPI roundtrip drift.
pub fn run_five_point_hittest(
    target_hwnd: HWND,
    nodes: &[FlatNode],
) -> Result<Option<HitTestReport>, String> {
    let Some(candidate) = nodes
        .iter()
        .find(|n| {
            n.is_interactive
                && !n.is_offscreen
                && n.rect.width() >= 12
                && n.rect.height() >= 12
        })
        .or_else(|| {
            nodes
                .iter()
                .find(|n| !n.is_offscreen && n.rect.width() >= 20 && n.rect.height() >= 20)
        })
    else {
        return Ok(None);
    };

    let automation: IUIAutomation = unsafe {
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(CUIAutomation) failed: {e:?}"))?
    };

    let r = candidate.rect;
    let w = r.width();
    let h = r.height();
    let pts = [
        POINT {
            x: r.left + w / 2,
            y: r.top + h / 2,
        },
        POINT {
            x: r.left + w / 4,
            y: r.top + h / 4,
        },
        POINT {
            x: r.left + (3 * w) / 4,
            y: r.top + h / 4,
        },
        POINT {
            x: r.left + w / 4,
            y: r.top + (3 * h) / 4,
        },
        POINT {
            x: r.left + (3 * w) / 4,
            y: r.top + (3 * h) / 4,
        },
    ];

    let mut hwnd_matches = 0usize;
    let mut uia_matches = 0usize;
    let mut max_drift_x = 0i32;
    let mut max_drift_y = 0i32;

    unsafe {
        let target_root = GetAncestor(target_hwnd, GA_ROOT);
        for &pt in &pts {
            let hit_hwnd = WindowFromPoint(pt);
            let hit_root = GetAncestor(hit_hwnd, GA_ROOT);
            if hit_hwnd == target_hwnd || hit_root == target_root {
                hwnd_matches += 1;
            }

            // Verify whether `ElementFromPoint` lands inside the target bounding box / same name.
            if let Ok(el) = automation.ElementFromPoint(pt) {
                let hit_rect = el.CurrentBoundingRectangle().unwrap_or_default();
                let hit_name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                let non_empty_rect =
                    hit_rect.right > hit_rect.left && hit_rect.bottom > hit_rect.top;
                let inside = non_empty_rect
                    && hit_rect.left >= r.left - 2
                    && hit_rect.top >= r.top - 2
                    && hit_rect.right <= r.right + 2
                    && hit_rect.bottom <= r.bottom + 2;
                if (!candidate.name.is_empty() && hit_name == candidate.name) || inside {
                    uia_matches += 1;
                }
            }

            // Measure logical <-> physical roundtrip delta on the target HWND (key check for DPI-Unaware fixtures).
            let mut logical = pt;
            if PhysicalToLogicalPointForPerMonitorDPI(target_hwnd, &mut logical).as_bool() {
                let mut back = logical;
                if LogicalToPhysicalPointForPerMonitorDPI(target_hwnd, &mut back).as_bool() {
                    max_drift_x = max_drift_x.max((back.x - pt.x).abs());
                    max_drift_y = max_drift_y.max((back.y - pt.y).abs());
                }
            }
        }
    }

    Ok(Some(HitTestReport {
        target_role: candidate.role.clone(),
        target_name: candidate.name.clone(),
        target_rect: candidate.rect,
        hwnd_matches,
        uia_matches,
        max_drift_x,
        max_drift_y,
    }))
}
