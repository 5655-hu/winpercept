//! Windows UIA3 `CacheRequest` walker, 5-point Per-Monitor DPI v2 hit-tester,
//! and semantic-first (`InvokePattern` / `ValuePattern` / `TogglePattern`) executor.

use std::time::Instant;
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, TreeScope_Children, TreeScope_Element, UIA_AppBarControlTypeId,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId,
    UIA_CalendarControlTypeId, UIA_CheckBoxControlTypeId, UIA_ClassNamePropertyId,
    UIA_ComboBoxControlTypeId, UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId,
    UIA_CustomControlTypeId, UIA_DataGridControlTypeId, UIA_DataItemControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_GroupControlTypeId,
    UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_ImageControlTypeId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId,
    UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_SemanticZoomControlTypeId, UIA_SeparatorControlTypeId, UIA_SliderControlTypeId,
    UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TableControlTypeId, UIA_TextControlTypeId,
    UIA_ThumbControlTypeId, UIA_TitleBarControlTypeId, UIA_TogglePatternId,
    UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetWindowDpiAwarenessContext,
    LogicalToPhysicalPointForPerMonitorDPI, PhysicalToLogicalPointForPerMonitorDPI,
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetSystemMetrics, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    WindowFromPoint, GA_ROOT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::evidence::Evidence;
use wp_core::identity::{fingerprint_score, is_destructive_label, ElementFingerprint};
use wp_core::protocol::{ActionKind, RawNode, Rect, WindowSummary, WindowTarget};

pub struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn init_process_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn init_com_mta() -> Result<ComGuard, WpError> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(WpError::new(
                ErrorCode::InternalError,
                format!("CoInitializeEx(COINIT_MULTITHREADED) failed: {hr:?}"),
            ));
        }
    }
    Ok(ComGuard)
}

pub fn inspect_hwnd(hwnd: HWND) -> Result<WindowSummary, WpError> {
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
        GetWindowRect(hwnd, &mut r).map_err(|e| {
            WpError::new(
                ErrorCode::WindowNotFound,
                format!("GetWindowRect failed for hwnd 0x{:X}: {e:?}", hwnd.0 as usize),
            )
        })?;

        let dpi = GetDpiForWindow(hwnd);
        let ctx = GetWindowDpiAwarenessContext(hwnd);
        let awareness = match GetAwarenessFromDpiAwarenessContext(ctx) {
            DPI_AWARENESS_UNAWARE => "DPI_UNAWARE",
            DPI_AWARENESS_SYSTEM_AWARE => "SYSTEM_AWARE",
            DPI_AWARENESS_PER_MONITOR_AWARE => "PM_AWARE",
            _ => "UNKNOWN",
        };

        Ok(WindowSummary {
            hwnd: hwnd.0 as usize as u64,
            pid,
            title,
            class_name,
            dpi,
            awareness: awareness.to_string(),
            rect: Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            },
        })
    }
}

pub fn list_visible_windows() -> Result<Vec<WindowSummary>, WpError> {
    let mut list: Vec<WindowSummary> = Vec::new();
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
                let vec = &mut *(lparam.0 as *mut Vec<WindowSummary>);
                vec.push(info);
            }
        }
        BOOL(1)
    }

    unsafe {
        EnumWindows(Some(enum_cb), LPARAM(&mut list as *mut _ as isize)).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("EnumWindows failed: {e:?}"),
            )
        })?;
    }
    Ok(list)
}

pub fn resolve_window_target(target: &WindowTarget) -> Result<WindowSummary, WpError> {
    match target {
        WindowTarget::Hwnd(h) => inspect_hwnd(HWND(*h as usize as *mut _)),
        WindowTarget::TitleContains(needle) => {
            let needle_l = needle.to_lowercase();
            let list = list_visible_windows()?;
            list.into_iter()
                .find(|w| {
                    w.title.to_lowercase().contains(&needle_l)
                        || w.class_name.to_lowercase().contains(&needle_l)
                })
                .ok_or_else(|| {
                    WpError::new(
                        ErrorCode::WindowNotFound,
                        format!("no visible window matched '{needle}'"),
                    )
                })
        }
    }
}

fn create_automation() -> Result<IUIAutomation, WpError> {
    unsafe {
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("CoCreateInstance(CUIAutomation) failed: {e:?}"),
            )
        })
    }
}

fn build_cache_request(
    automation: &IUIAutomation,
) -> Result<(IUIAutomationCacheRequest, IUIAutomationCondition), WpError> {
    unsafe {
        let cache_req = automation.CreateCacheRequest().map_err(|e| {
            WpError::new(ErrorCode::InternalError, format!("CreateCacheRequest failed: {e:?}"))
        })?;
        let ctrl_cond = automation.ControlViewCondition().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("ControlViewCondition failed: {e:?}"),
            )
        })?;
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
            cache_req.AddProperty(prop).map_err(|e| {
                WpError::new(ErrorCode::InternalError, format!("AddProperty failed: {e:?}"))
            })?;
        }
        cache_req.SetTreeScope(TreeScope_Element).map_err(|e| {
            WpError::new(ErrorCode::InternalError, format!("SetTreeScope failed: {e:?}"))
        })?;
        cache_req.SetTreeFilter(&ctrl_cond).map_err(|e| {
            WpError::new(ErrorCode::InternalError, format!("SetTreeFilter failed: {e:?}"))
        })?;
        Ok((cache_req, ctrl_cond))
    }
}

pub fn walk_window(
    target: &WindowTarget,
    max_visited: usize,
    max_depth: usize,
    timeout_ms: u64,
) -> Result<(WindowSummary, RawNode, usize, bool, f64), WpError> {
    let start = Instant::now();
    let window = resolve_window_target(target)?;
    let hwnd = HWND(window.hwnd as usize as *mut _);
    let automation = create_automation()?;
    let (cache_req, ctrl_cond) = build_cache_request(&automation)?;

    let root_elem = unsafe {
        automation
            .ElementFromHandleBuildCache(hwnd, &cache_req)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::WindowNotFound,
                    format!("ElementFromHandleBuildCache failed: {e:?}"),
                )
            })?
    };

    let mut visited = 0usize;
    let mut timed_out = false;
    let root = build_subtree(
        &automation,
        &root_elem,
        &ctrl_cond,
        &cache_req,
        0,
        max_visited,
        max_depth,
        timeout_ms,
        start,
        &mut visited,
        &mut timed_out,
    );

    Ok((
        window,
        root,
        visited,
        timed_out,
        start.elapsed().as_secs_f64() * 1000.0,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_subtree(
    automation: &IUIAutomation,
    elem: &IUIAutomationElement,
    ctrl_cond: &IUIAutomationCondition,
    cache_req: &IUIAutomationCacheRequest,
    depth: usize,
    max_visited: usize,
    max_depth: usize,
    timeout_ms: u64,
    start: Instant,
    visited: &mut usize,
    timed_out: &mut bool,
) -> RawNode {
    *visited += 1;
    let mut node = read_cached_node(elem);

    if depth >= max_depth || *visited >= max_visited {
        return node;
    }
    if start.elapsed().as_millis() as u64 >= timeout_ms {
        *timed_out = true;
        return node;
    }

    let children = fetch_children(automation, elem, ctrl_cond, cache_req, depth, timeout_ms, start);
    for child in children {
        if *visited >= max_visited {
            break;
        }
        if start.elapsed().as_millis() as u64 >= timeout_ms {
            *timed_out = true;
            break;
        }
        node.children.push(build_subtree(
            automation,
            &child,
            ctrl_cond,
            cache_req,
            depth + 1,
            max_visited,
            max_depth,
            timeout_ms,
            start,
            visited,
            timed_out,
        ));
    }
    node
}

fn fetch_children(
    automation: &IUIAutomation,
    elem: &IUIAutomationElement,
    ctrl_cond: &IUIAutomationCondition,
    cache_req: &IUIAutomationCacheRequest,
    depth: usize,
    timeout_ms: u64,
    start: Instant,
) -> Vec<IUIAutomationElement> {
    let mut children = Vec::new();
    if let Ok(arr) = unsafe { elem.FindAllBuildCache(TreeScope_Children, ctrl_cond, cache_req) } {
        if let Ok(len) = unsafe { arr.Length() } {
            for i in 0..len {
                if let Ok(c) = unsafe { arr.GetElement(i) } {
                    children.push(c);
                }
            }
        }
    }
    if children.is_empty() && depth <= 2 {
        if let Ok(walker) = unsafe { automation.ControlViewWalker() } {
            if let Ok(mut cur) = unsafe { walker.GetFirstChildElementBuildCache(elem, cache_req) } {
                loop {
                    children.push(cur.clone());
                    if children.len() >= 128 || start.elapsed().as_millis() as u64 >= timeout_ms {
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
    children
}

fn read_runtime_id(elem: &IUIAutomationElement) -> Evidence<Vec<i32>> {
    unsafe {
        match elem.GetRuntimeId() {
            Ok(psa) => {
                if psa.is_null() {
                    return Evidence::Absent;
                }
                let res = read_i32_safearray(psa);
                let _ = SafeArrayDestroy(psa);
                match res {
                    Some(v) if !v.is_empty() => Evidence::Known(v),
                    Some(_) => Evidence::Absent,
                    None => Evidence::unknown("safearray_read_failed"),
                }
            }
            Err(e) => Evidence::unknown(format!("GetRuntimeId: {:?}", e.code())),
        }
    }
}

unsafe fn read_i32_safearray(psa: *mut SAFEARRAY) -> Option<Vec<i32>> {
    let lbound = SafeArrayGetLBound(psa, 1).ok()?;
    let ubound = SafeArrayGetUBound(psa, 1).ok()?;
    if ubound < lbound {
        return Some(Vec::new());
    }
    let count = (ubound - lbound + 1) as usize;
    let mut data_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    SafeArrayAccessData(psa, &mut data_ptr).ok()?;
    let slice = std::slice::from_raw_parts(data_ptr as *const i32, count);
    let out = slice.to_vec();
    let _ = SafeArrayUnaccessData(psa);
    Some(out)
}

fn read_cached_node(elem: &IUIAutomationElement) -> RawNode {
    unsafe {
        let ct = elem.CachedControlType().unwrap_or(UIA_CustomControlTypeId);
        let name = match elem.CachedName() {
            Ok(b) => Evidence::from_string(b.to_string()),
            Err(e) => Evidence::unknown(format!("CachedName: {:?}", e.code())),
        };
        let automation_id = match elem.CachedAutomationId() {
            Ok(b) => Evidence::from_string(b.to_string()),
            Err(e) => Evidence::unknown(format!("CachedAutomationId: {:?}", e.code())),
        };
        let class_name = match elem.CachedClassName() {
            Ok(b) => Evidence::from_string(b.to_string()),
            Err(e) => Evidence::unknown(format!("CachedClassName: {:?}", e.code())),
        };
        let is_enabled = match elem.CachedIsEnabled() {
            Ok(b) => Evidence::Known(b.as_bool()),
            Err(e) => Evidence::unknown(format!("CachedIsEnabled: {:?}", e.code())),
        };
        let is_offscreen = match elem.CachedIsOffscreen() {
            Ok(b) => Evidence::Known(b.as_bool()),
            Err(e) => Evidence::unknown(format!("CachedIsOffscreen: {:?}", e.code())),
        };
        let is_focusable = match elem.CachedIsKeyboardFocusable() {
            Ok(b) => Evidence::Known(b.as_bool()),
            Err(e) => Evidence::unknown(format!("CachedIsKeyboardFocusable: {:?}", e.code())),
        };
        let is_password = match elem.CachedIsPassword() {
            Ok(b) => Evidence::Known(b.as_bool()),
            Err(e) => Evidence::unknown(format!("CachedIsPassword: {:?}", e.code())),
        };
        let r = elem.CachedBoundingRectangle().unwrap_or_default();
        let runtime_id = read_runtime_id(elem);

        RawNode {
            runtime_id,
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

pub fn hit_test_5pt(
    target_hwnd_raw: u64,
    r: Rect,
    expected_name: Option<&str>,
) -> Result<(usize, usize, Option<String>, i32, i32), WpError> {
    let target_hwnd = HWND(target_hwnd_raw as usize as *mut _);
    let automation = create_automation()?;
    let w = r.width().max(1);
    let h = r.height().max(1);
    let pts = [
        POINT { x: r.left + w / 2, y: r.top + h / 2 },
        POINT { x: r.left + w / 4, y: r.top + h / 4 },
        POINT { x: r.left + (3 * w) / 4, y: r.top + h / 4 },
        POINT { x: r.left + w / 4, y: r.top + (3 * h) / 4 },
        POINT { x: r.left + (3 * w) / 4, y: r.top + (3 * h) / 4 },
    ];

    let mut hwnd_matches = 0usize;
    let mut uia_matches = 0usize;
    let mut occluder_title: Option<String> = None;
    let mut max_drift_x = 0i32;
    let mut max_drift_y = 0i32;

    unsafe {
        let target_root = GetAncestor(target_hwnd, GA_ROOT);
        for &pt in &pts {
            let hit_hwnd = WindowFromPoint(pt);
            let hit_root = GetAncestor(hit_hwnd, GA_ROOT);
            if hit_hwnd == target_hwnd || hit_root == target_root {
                hwnd_matches += 1;
            } else if occluder_title.is_none() {
                if let Ok(occ) = inspect_hwnd(hit_root) {
                    occluder_title = Some(occ.title);
                }
            }

            if let Ok(el) = automation.ElementFromPoint(pt) {
                let hit_rect = el.CurrentBoundingRectangle().unwrap_or_default();
                let hit_name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                let non_empty = hit_rect.right > hit_rect.left && hit_rect.bottom > hit_rect.top;
                let inside = non_empty
                    && hit_rect.left >= r.left - 2
                    && hit_rect.top >= r.top - 2
                    && hit_rect.right <= r.right + 2
                    && hit_rect.bottom <= r.bottom + 2;
                let name_ok = expected_name
                    .map(|en| !en.is_empty() && hit_name == en)
                    .unwrap_or(false);
                if name_ok || inside {
                    uia_matches += 1;
                }
            }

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

    Ok((hwnd_matches, uia_matches, occluder_title, max_drift_x, max_drift_y))
}

struct LiveCandidate {
    elem: IUIAutomationElement,
    fp: ElementFingerprint,
}

fn collect_live_candidates(
    automation: &IUIAutomation,
    elem: &IUIAutomationElement,
    ctrl_cond: &IUIAutomationCondition,
    cache_req: &IUIAutomationCacheRequest,
    depth: usize,
    path: &str,
    start: Instant,
    out: &mut Vec<LiveCandidate>,
) {
    if depth > 14 || out.len() >= 1500 || start.elapsed().as_millis() >= 450 {
        return;
    }
    let raw = read_cached_node(elem);
    out.push(LiveCandidate {
        elem: elem.clone(),
        fp: ElementFingerprint {
            runtime_id: raw.runtime_id,
            automation_id: raw.automation_id,
            role: raw.role,
            name: raw.name,
            path: path.to_string(),
            rect: raw.rect,
        },
    });
    let children = fetch_children(automation, elem, ctrl_cond, cache_req, depth, 450, start);
    for (i, c) in children.into_iter().enumerate() {
        let c_role = unsafe { c.CachedControlType().unwrap_or(UIA_CustomControlTypeId) };
        let child_path = format!("{path}/{}[{i}]", control_type_name(c_role));
        collect_live_candidates(automation, &c, ctrl_cond, cache_req, depth + 1, &child_path, start, out);
    }
}

fn find_live_element(
    hwnd_raw: u64,
    target_fp: &ElementFingerprint,
) -> Result<(IUIAutomationElement, Rect), WpError> {
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    let automation = create_automation()?;
    let (cache_req, ctrl_cond) = build_cache_request(&automation)?;
    let root_elem = unsafe {
        automation
            .ElementFromHandleBuildCache(hwnd, &cache_req)
            .map_err(|e| {
                WpError::new(
                    ErrorCode::WindowNotFound,
                    format!("window 0x{hwnd_raw:X} is no longer accessible: {e:?}"),
                )
            })?
    };

    let mut candidates = Vec::new();
    collect_live_candidates(
        &automation,
        &root_elem,
        &ctrl_cond,
        &cache_req,
        0,
        "0",
        Instant::now(),
        &mut candidates,
    );

    // Tier 1: exact RuntimeId match.
    if let Some(target_rid) = target_fp.runtime_id.as_known() {
        if !target_rid.is_empty() {
            let exact: Vec<&LiveCandidate> = candidates
                .iter()
                .filter(|c| c.fp.runtime_id.as_known() == Some(target_rid))
                .collect();
            if exact.len() == 1 {
                return Ok((exact[0].elem.clone(), exact[0].fp.rect));
            }
            if exact.len() > 1 {
                return Err(WpError::new(
                    ErrorCode::TargetAmbiguous,
                    "multiple live elements shared the same RuntimeId",
                ));
            }
        }
    }

    // Fail-closed: never silently re-bind destructive controls when RuntimeId changed.
    if is_destructive_label(&target_fp.name, &target_fp.automation_id) {
        return Err(WpError::new(
            ErrorCode::DestructiveRebindForbidden,
            format!(
                "destructive control '{}' cannot silently re-bind without exact RuntimeId",
                target_fp.name.as_str()
            ),
        ));
    }

    let mut scored: Vec<(u32, &LiveCandidate)> = candidates
        .iter()
        .filter_map(|c| {
            let s = fingerprint_score(target_fp, &c.fp);
            if s >= 75 {
                Some((s, c))
            } else {
                None
            }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));

    match scored.as_slice() {
        [] => Err(WpError::new(
            ErrorCode::RefNotFound,
            "target control no longer exists in live window",
        )),
        [(_, c)] => Ok((c.elem.clone(), c.fp.rect)),
        [(top, first), (second, _), ..] if *top >= *second + 15 => {
            Ok((first.elem.clone(), first.fp.rect))
        }
        _ => Err(WpError::new(
            ErrorCode::TargetAmbiguous,
            format!("ambiguous live control match ({} close candidates)", scored.len()),
        )),
    }
}

fn send_physical_click(x: i32, y: i32, double: bool) -> Result<(), WpError> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        let norm_x = (((x - vx) as f64 * 65535.0) / (vw - 1).max(1) as f64).round() as i32;
        let norm_y = (((y - vy) as f64 * 65535.0) / (vh - 1).max(1) as f64).round() as i32;

        let make_mouse = |flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: norm_x,
                    dy: norm_y,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        let mut inputs = vec![
            make_mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
            make_mouse(MOUSEEVENTF_LEFTDOWN | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
            make_mouse(MOUSEEVENTF_LEFTUP | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
        ];
        if double {
            inputs.push(make_mouse(
                MOUSEEVENTF_LEFTDOWN | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ));
            inputs.push(make_mouse(
                MOUSEEVENTF_LEFTUP | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ));
        }

        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if sent != inputs.len() as u32 {
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                format!("SendInput injected {sent}/{} events (possible UIPI block)", inputs.len()),
            ));
        }
    }
    Ok(())
}

pub fn execute_action(
    hwnd_raw: u64,
    fingerprint: &ElementFingerprint,
    action: &ActionKind,
    allow_pointer_fallback: bool,
) -> Result<(String, bool, String), WpError> {
    let (elem, live_rect) = find_live_element(hwnd_raw, fingerprint)?;

    unsafe {
        if let Ok(enabled) = elem.CurrentIsEnabled() {
            if !enabled.as_bool() {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "target control is disabled",
                ));
            }
        }
    }

    match action {
        ActionKind::Focus => unsafe {
            elem.SetFocus().map_err(|e| {
                WpError::new(ErrorCode::ActionUnsupported, format!("SetFocus failed: {e:?}"))
            })?;
            Ok(("uia_focus".into(), true, "SetFocus succeeded".into()))
        },
        ActionKind::Click => {
            // Semantic UIA InvokePattern FIRST (works without moving cursor).
            if let Ok(unk) = unsafe { elem.GetCurrentPattern(UIA_InvokePatternId) } {
                if let Ok(invoke) = unk.cast::<IUIAutomationInvokePattern>() {
                    unsafe {
                        invoke.Invoke().map_err(|e| {
                            WpError::new(
                                ErrorCode::ActionUnsupported,
                                format!("InvokePattern::Invoke failed: {e:?}"),
                            )
                        })?;
                    }
                    return Ok((
                        "uia_invoke".into(),
                        false,
                        "UIA InvokePattern invoked semantically".into(),
                    ));
                }
            }
            if !allow_pointer_fallback {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "control does not expose InvokePattern and allow_pointer_fallback=false",
                ));
            }
            // Mandatory 5-point occlusion guard before physical pointer click.
            let (hwnd_m, uia_m, occ, _, _) =
                hit_test_5pt(hwnd_raw, live_rect, fingerprint.name.as_known().map(|s| s.as_str()))?;
            if hwnd_m < 5 || uia_m < 3 {
                return Err(WpError::new(
                    ErrorCode::TargetOccluded,
                    format!(
                        "pointer click refused: 5-pt hit-test failed (hwnd={hwnd_m}/5, uia={uia_m}/5, occluder={occ:?})"
                    ),
                ));
            }
            let (cx, cy) = live_rect.center();
            send_physical_click(cx, cy, false)?;
            Ok((
                "send_input_click".into(),
                false,
                format!("pointer click sent at ({cx},{cy}) after 5-pt verification"),
            ))
        }
        ActionKind::DoubleClick => {
            if !allow_pointer_fallback {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "double_click requires allow_pointer_fallback=true",
                ));
            }
            let (hwnd_m, uia_m, occ, _, _) =
                hit_test_5pt(hwnd_raw, live_rect, fingerprint.name.as_known().map(|s| s.as_str()))?;
            if hwnd_m < 5 || uia_m < 3 {
                return Err(WpError::new(
                    ErrorCode::TargetOccluded,
                    format!(
                        "double_click refused: 5-pt hit-test failed (hwnd={hwnd_m}/5, uia={uia_m}/5, occluder={occ:?})"
                    ),
                ));
            }
            let (cx, cy) = live_rect.center();
            send_physical_click(cx, cy, true)?;
            Ok((
                "send_input_double_click".into(),
                false,
                format!("pointer double_click sent at ({cx},{cy})"),
            ))
        }
        ActionKind::Toggle => {
            let unk = unsafe { elem.GetCurrentPattern(UIA_TogglePatternId) }.map_err(|_| {
                WpError::new(ErrorCode::ActionUnsupported, "control lacks TogglePattern")
            })?;
            let toggle = unk.cast::<IUIAutomationTogglePattern>().map_err(|_| {
                WpError::new(ErrorCode::ActionUnsupported, "cast to TogglePattern failed")
            })?;
            let before = unsafe { toggle.CurrentToggleState().ok() };
            unsafe {
                toggle.Toggle().map_err(|e| {
                    WpError::new(ErrorCode::ActionUnsupported, format!("Toggle failed: {e:?}"))
                })?;
            }
            let after = unsafe { toggle.CurrentToggleState().ok() };
            let verified = before.is_some() && after.is_some() && before != after;
            Ok((
                "uia_toggle".into(),
                verified,
                format!("TogglePattern state {before:?} -> {after:?}"),
            ))
        }
        ActionKind::SetValue { text } => {
            let unk = unsafe { elem.GetCurrentPattern(UIA_ValuePatternId) }.map_err(|_| {
                WpError::new(ErrorCode::ActionUnsupported, "control lacks ValuePattern")
            })?;
            let val = unk.cast::<IUIAutomationValuePattern>().map_err(|_| {
                WpError::new(ErrorCode::ActionUnsupported, "cast to ValuePattern failed")
            })?;
            unsafe {
                val.SetValue(&BSTR::from(text.as_str())).map_err(|e| {
                    WpError::new(ErrorCode::ActionUnsupported, format!("SetValue failed: {e:?}"))
                })?;
            }
            let readback = unsafe { val.CurrentValue().map(|b| b.to_string()).ok() };
            let verified = readback.as_deref() == Some(text.as_str());
            Ok((
                "uia_value".into(),
                verified,
                format!("ValuePattern::SetValue verified={verified}"),
            ))
        }
    }
}
