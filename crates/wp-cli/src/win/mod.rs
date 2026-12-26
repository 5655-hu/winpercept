//! Windows UIA3 `CacheRequest` walker, window-scoped event cache (`events`),
//! full G1–G6 safety gates (`gates`), and semantic-first + `EffectWitness` executor.

pub(crate) mod capture;
pub mod events;
pub mod gates;
pub mod input;
pub mod msaa;
pub mod onnx;
pub(crate) mod som;
pub mod visual;

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows::core::{IUnknown, Interface, BSTR, VARIANT};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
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
    IUIAutomationValuePattern, ToggleState_Indeterminate, ToggleState_Off, ToggleState_On,
    TreeScope_Children, TreeScope_Element, UIA_AppBarControlTypeId, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CalendarControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ClassNamePropertyId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataGridControlTypeId,
    UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_GroupControlTypeId, UIA_HasKeyboardFocusPropertyId, UIA_HeaderControlTypeId,
    UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
    UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId, UIA_RuntimeIdPropertyId,
    UIA_ScrollBarControlTypeId, UIA_SemanticZoomControlTypeId, UIA_SeparatorControlTypeId,
    UIA_SliderControlTypeId, UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId,
    UIA_StatusBarControlTypeId, UIA_TabControlTypeId, UIA_TabItemControlTypeId,
    UIA_TableControlTypeId, UIA_TextControlTypeId, UIA_ThumbControlTypeId,
    UIA_TitleBarControlTypeId, UIA_TogglePatternId, UIA_ToggleToggleStatePropertyId,
    UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
    UIA_WindowControlTypeId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetWindowDpiAwarenessContext,
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE, DPI_AWARENESS_UNAWARE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, GA_ROOT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::evidence::Evidence;
use wp_core::identity::{is_destructive_label, ElementFingerprint};
use wp_core::protocol::{
    ActionKind, EffectWitness, ExpectCondition, MouseButton, RawNode, Rect, WindowSummary,
    WindowTarget, WitnessConfidence,
};
use wp_core::takeover::{ModifierTracker, MOD_LCTRL, VK_LCONTROL};

pub use gates::hit_test_5pt;

pub struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        clear_thread_caches();
        capture::clear_thread_caches();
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
        if !IsWindow(hwnd).as_bool() {
            return Err(WpError::new(
                ErrorCode::WindowNotFound,
                format!("hwnd 0x{:X} is not a valid window", hwnd.0 as usize),
            ));
        }

        let len = GetWindowTextLengthW(hwnd);
        let mut title_buf = vec![0u16; (len.max(0) as usize) + 2];
        let copied = GetWindowTextW(hwnd, &mut title_buf);
        let title = String::from_utf16_lossy(&title_buf[..copied.max(0) as usize]);

        let mut class_buf = [0u16; 256];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        let class_name = String::from_utf16_lossy(&class_buf[..class_len.max(0) as usize]);

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process_name = gates::resolve_process_name(pid);

        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).map_err(|e| {
            WpError::new(
                ErrorCode::WindowNotFound,
                format!(
                    "GetWindowRect failed for hwnd 0x{:X}: {e:?}",
                    hwnd.0 as usize
                ),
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

        let fg = GetForegroundWindow();
        let fg_root = if fg.0.is_null() {
            HWND::default()
        } else {
            GetAncestor(fg, GA_ROOT)
        };
        let is_foreground =
            !fg.0.is_null() && (hwnd == fg || (!fg_root.0.is_null() && hwnd == fg_root));

        Ok(WindowSummary {
            hwnd: hwnd.0 as usize as u64,
            pid,
            process_name,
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
            is_foreground,
        })
    }
}

pub(crate) fn should_exclude_self_window(pid: u32, self_pid: u32, class_name: &str) -> bool {
    pid == self_pid
        || class_name == "WinPerceptHudOverlay"
        || class_name == crate::daemon::consent_ui::CONSENT_DIALOG_CLASS
        || class_name == "WinPerceptRawInputMsgWindow"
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
            if should_exclude_self_window(info.pid, std::process::id(), &info.class_name) {
                return BOOL(1);
            }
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
        WindowTarget::Hwnd(h) => {
            let info = inspect_hwnd(HWND(*h as usize as *mut _))?;
            if should_exclude_self_window(info.pid, std::process::id(), &info.class_name) {
                return Err(WpError::new(
                    ErrorCode::WindowNotFound,
                    format!("hwnd 0x{h:X} belongs to WinPercept internal/HUD window"),
                ));
            }
            Ok(info)
        }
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
        WindowTarget::Foreground => {
            let fg = unsafe { GetForegroundWindow() };
            if fg.0.is_null() {
                return Err(WpError::new(
                    ErrorCode::WindowNotFound,
                    "no foreground window found",
                ));
            }
            let fg_root = unsafe { GetAncestor(fg, GA_ROOT) };
            let target_hwnd = if !fg_root.0.is_null() { fg_root } else { fg };
            let info = inspect_hwnd(target_hwnd)?;
            if should_exclude_self_window(info.pid, std::process::id(), &info.class_name) {
                return Err(WpError::new(
                    ErrorCode::WindowNotFound,
                    "foreground window belongs to WinPercept internal/HUD window",
                ));
            }
            Ok(info)
        }
    }
}

pub(crate) struct UiaSession {
    pub(crate) automation: IUIAutomation,
    pub(crate) walk_cache_req: IUIAutomationCacheRequest,
    pub(crate) ctrl_cond: IUIAutomationCondition,
    pub(crate) state_cache_req: IUIAutomationCacheRequest,
    pub(crate) g5_cache_req: IUIAutomationCacheRequest,
}

thread_local! {
    static CACHED_UIA_SESSION: RefCell<Option<UiaSession>> = const { RefCell::new(None) };
}

/// Release all thread-local UIA COM references strictly before `CoUninitialize()`.
pub(crate) fn clear_thread_caches() {
    let _ = CACHED_UIA_SESSION.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
}

fn build_state_cache_request(
    automation: &IUIAutomation,
) -> Result<IUIAutomationCacheRequest, WpError> {
    unsafe {
        let req = automation.CreateCacheRequest().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("CreateCacheRequest(state) failed: {e:?}"),
            )
        })?;
        for prop in [
            UIA_ValueValuePropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_NamePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_ControlTypePropertyId,
        ] {
            req.AddProperty(prop).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("AddProperty(state) failed: {e:?}"),
                )
            })?;
        }
        req.SetTreeScope(TreeScope_Element).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("SetTreeScope(state) failed: {e:?}"),
            )
        })?;
        Ok(req)
    }
}

fn build_g5_cache_request(
    automation: &IUIAutomation,
) -> Result<IUIAutomationCacheRequest, WpError> {
    unsafe {
        let req = automation.CreateCacheRequest().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("CreateCacheRequest(g5) failed: {e:?}"),
            )
        })?;
        for prop in [
            UIA_RuntimeIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ClassNamePropertyId,
            UIA_BoundingRectanglePropertyId,
        ] {
            req.AddProperty(prop).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("AddProperty(g5) failed: {e:?}"),
                )
            })?;
        }
        req.SetTreeScope(TreeScope_Element).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("SetTreeScope(g5) failed: {e:?}"),
            )
        })?;
        Ok(req)
    }
}

pub(crate) fn get_uia_session() -> Result<UiaSession, WpError> {
    CACHED_UIA_SESSION.with(|cell| {
        if let Some(s) = cell.borrow().as_ref() {
            return Ok(UiaSession {
                automation: s.automation.clone(),
                walk_cache_req: s.walk_cache_req.clone(),
                ctrl_cond: s.ctrl_cond.clone(),
                state_cache_req: s.state_cache_req.clone(),
                g5_cache_req: s.g5_cache_req.clone(),
            });
        }
        let automation = unsafe {
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("CoCreateInstance(CUIAutomation) failed: {e:?}"),
                )
            })?
        };
        let (walk_cache_req, ctrl_cond) = build_cache_request(&automation)?;
        let state_cache_req = build_state_cache_request(&automation)?;
        let g5_cache_req = build_g5_cache_request(&automation)?;
        let session = UiaSession {
            automation: automation.clone(),
            walk_cache_req: walk_cache_req.clone(),
            ctrl_cond: ctrl_cond.clone(),
            state_cache_req: state_cache_req.clone(),
            g5_cache_req: g5_cache_req.clone(),
        };
        *cell.borrow_mut() = Some(UiaSession {
            automation,
            walk_cache_req,
            ctrl_cond,
            state_cache_req,
            g5_cache_req,
        });
        Ok(session)
    })
}

pub(crate) fn create_automation() -> Result<IUIAutomation, WpError> {
    get_uia_session().map(|s| s.automation)
}

pub(crate) fn build_cache_request(
    automation: &IUIAutomation,
) -> Result<(IUIAutomationCacheRequest, IUIAutomationCondition), WpError> {
    unsafe {
        let cache_req = automation.CreateCacheRequest().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("CreateCacheRequest failed: {e:?}"),
            )
        })?;
        let ctrl_cond = automation.ControlViewCondition().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("ControlViewCondition failed: {e:?}"),
            )
        })?;
        for prop in [
            UIA_RuntimeIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ClassNamePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsKeyboardFocusablePropertyId,
            UIA_IsPasswordPropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_ValueValuePropertyId,
            UIA_ToggleToggleStatePropertyId,
        ] {
            cache_req.AddProperty(prop).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("AddProperty failed: {e:?}"),
                )
            })?;
        }
        cache_req.SetTreeScope(TreeScope_Element).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("SetTreeScope failed: {e:?}"),
            )
        })?;
        cache_req.SetTreeFilter(&ctrl_cond).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("SetTreeFilter failed: {e:?}"),
            )
        })?;
        Ok((cache_req, ctrl_cond))
    }
}

#[allow(dead_code)]
pub fn walk_window(
    target: &WindowTarget,
    max_visited: usize,
    max_depth: usize,
    timeout_ms: u64,
) -> Result<(WindowSummary, RawNode, usize, bool, f64), WpError> {
    let never = AtomicBool::new(false);
    let (win, root, visited, timed_out, elapsed_ms, _backend) =
        walk_window_with_cancel_and_backend(
            target,
            max_visited,
            max_depth,
            timeout_ms,
            &never,
            false,
        )?;
    Ok((win, root, visited, timed_out, elapsed_ms))
}

#[allow(dead_code)]
pub fn walk_window_with_cancel(
    target: &WindowTarget,
    max_visited: usize,
    max_depth: usize,
    timeout_ms: u64,
    takeover_flag: &AtomicBool,
) -> Result<(WindowSummary, RawNode, usize, bool, f64), WpError> {
    let (win, root, visited, timed_out, elapsed_ms, _backend) =
        walk_window_with_cancel_and_backend(
            target,
            max_visited,
            max_depth,
            timeout_ms,
            takeover_flag,
            false,
        )?;
    Ok((win, root, visited, timed_out, elapsed_ms))
}

pub fn walk_window_with_cancel_and_backend(
    target: &WindowTarget,
    max_visited: usize,
    max_depth: usize,
    timeout_ms: u64,
    takeover_flag: &AtomicBool,
    enable_msaa_fallback: bool,
) -> Result<(WindowSummary, RawNode, usize, bool, f64, &'static str), WpError> {
    if takeover_flag.load(Ordering::Acquire) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "walk aborted by user takeover",
        ));
    }
    let start = Instant::now();
    let window = resolve_window_target(target)?;
    let hwnd = HWND(window.hwnd as usize as *mut _);
    let uia_res = (|| -> Result<(RawNode, usize, bool), WpError> {
        let session = get_uia_session()?;
        let root_elem = unsafe {
            session
                .automation
                .ElementFromHandleBuildCache(hwnd, &session.walk_cache_req)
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
            &session.automation,
            &root_elem,
            &session.ctrl_cond,
            &session.walk_cache_req,
            0,
            max_visited,
            max_depth,
            timeout_ms,
            start,
            &mut visited,
            &mut timed_out,
            takeover_flag,
        )?;
        Ok((root, visited, timed_out))
    })();

    let (root, visited, timed_out, backend) = match uia_res {
        Ok((uia_root, uia_visited, uia_to)) => {
            if enable_msaa_fallback && uia_visited <= 3 && !takeover_flag.load(Ordering::Acquire) {
                let remain_ms = timeout_ms.saturating_sub(start.elapsed().as_millis() as u64);
                if remain_ms >= 50 {
                    if let Ok((msaa_root, msaa_visited, msaa_to)) = msaa::walk_window_msaa(
                        hwnd,
                        max_visited,
                        max_depth,
                        remain_ms,
                        takeover_flag,
                    ) {
                        if msaa_visited > uia_visited {
                            (msaa_root, msaa_visited, uia_to || msaa_to, "msaa")
                        } else {
                            (uia_root, uia_visited, uia_to, "uia3")
                        }
                    } else {
                        (uia_root, uia_visited, uia_to, "uia3")
                    }
                } else {
                    (uia_root, uia_visited, uia_to, "uia3")
                }
            } else {
                (uia_root, uia_visited, uia_to, "uia3")
            }
        }
        Err(e) if e.code == ErrorCode::UserTakeoverActive => return Err(e),
        Err(uia_err) => {
            if enable_msaa_fallback && !takeover_flag.load(Ordering::Acquire) {
                let remain_ms = timeout_ms
                    .saturating_sub(start.elapsed().as_millis() as u64)
                    .max(50);
                if let Ok((msaa_root, msaa_visited, msaa_to)) =
                    msaa::walk_window_msaa(hwnd, max_visited, max_depth, remain_ms, takeover_flag)
                {
                    (msaa_root, msaa_visited, msaa_to, "msaa")
                } else {
                    return Err(uia_err);
                }
            } else {
                return Err(uia_err);
            }
        }
    };

    Ok((
        window,
        root,
        visited,
        timed_out,
        start.elapsed().as_secs_f64() * 1000.0,
        backend,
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
    takeover_flag: &AtomicBool,
) -> Result<RawNode, WpError> {
    if takeover_flag.load(Ordering::Acquire) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "walk aborted by user takeover",
        ));
    }
    *visited += 1;
    let mut node = read_cached_node(elem);

    if depth >= max_depth || *visited >= max_visited {
        return Ok(node);
    }
    if start.elapsed().as_millis() as u64 >= timeout_ms {
        *timed_out = true;
        return Ok(node);
    }

    let parent_ct = unsafe { elem.CachedControlType().unwrap_or(UIA_CustomControlTypeId) };
    let children = fetch_children_for_type(
        automation, elem, ctrl_cond, cache_req, parent_ct, depth, timeout_ms, start,
    );
    for child in children {
        if takeover_flag.load(Ordering::Acquire) {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "walk aborted by user takeover",
            ));
        }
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
            takeover_flag,
        )?);
    }
    Ok(node)
}

#[allow(non_upper_case_globals)]
fn is_atomic_leaf_control_type(ct: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        ct,
        UIA_ButtonControlTypeId
            | UIA_TextControlTypeId
            | UIA_EditControlTypeId
            | UIA_CheckBoxControlTypeId
            | UIA_RadioButtonControlTypeId
            | UIA_ImageControlTypeId
            | UIA_SeparatorControlTypeId
            | UIA_ProgressBarControlTypeId
            | UIA_SliderControlTypeId
            | UIA_ThumbControlTypeId
            | UIA_ToolTipControlTypeId
            | UIA_StatusBarControlTypeId
            | UIA_HyperlinkControlTypeId
    )
}

#[allow(dead_code)]
pub(crate) fn fetch_children(
    automation: &IUIAutomation,
    elem: &IUIAutomationElement,
    ctrl_cond: &IUIAutomationCondition,
    cache_req: &IUIAutomationCacheRequest,
    depth: usize,
    timeout_ms: u64,
    start: Instant,
) -> Vec<IUIAutomationElement> {
    fetch_children_for_type(
        automation,
        elem,
        ctrl_cond,
        cache_req,
        UIA_CustomControlTypeId,
        depth,
        timeout_ms,
        start,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_children_for_type(
    automation: &IUIAutomation,
    elem: &IUIAutomationElement,
    ctrl_cond: &IUIAutomationCondition,
    cache_req: &IUIAutomationCacheRequest,
    parent_ct: UIA_CONTROLTYPE_ID,
    depth: usize,
    timeout_ms: u64,
    start: Instant,
) -> Vec<IUIAutomationElement> {
    let mut children = Vec::new();
    let find_ok = if let Ok(arr) =
        unsafe { elem.FindAllBuildCache(TreeScope_Children, ctrl_cond, cache_req) }
    {
        if let Ok(len) = unsafe { arr.Length() } {
            children.reserve(len.max(0) as usize);
            for i in 0..len {
                if let Ok(c) = unsafe { arr.GetElement(i) } {
                    children.push(c);
                }
            }
        }
        true
    } else {
        false
    };
    if children.is_empty() && depth <= 2 && !(find_ok && is_atomic_leaf_control_type(parent_ct)) {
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

pub(crate) fn read_cached_runtime_id(elem: &IUIAutomationElement) -> Evidence<Vec<i32>> {
    unsafe {
        if let Ok(var) = elem.GetCachedPropertyValueEx(UIA_RuntimeIdPropertyId, true) {
            if !var.is_empty() && IUnknown::try_from(&var).is_err() {
                let raw = var.as_raw();
                // VT_ARRAY | VT_I4 (0x2003)
                if raw.Anonymous.Anonymous.vt == (0x2000 | 0x0003) {
                    let psa = raw.Anonymous.Anonymous.Anonymous.parray as *mut SAFEARRAY;
                    if !psa.is_null() {
                        if let Some(v) = read_i32_safearray(psa) {
                            if !v.is_empty() {
                                return Evidence::Known(v);
                            }
                        }
                    }
                }
            }
        }
    }
    read_runtime_id(elem)
}

pub(crate) fn read_runtime_id(elem: &IUIAutomationElement) -> Evidence<Vec<i32>> {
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

fn read_value_variant(var: &VARIANT) -> Evidence<String> {
    if var.is_empty() || IUnknown::try_from(var).is_ok() {
        return Evidence::Absent;
    }
    match BSTR::try_from(var) {
        Ok(b) => Evidence::from_string(b.to_string()),
        Err(_) => Evidence::Absent,
    }
}

fn read_toggle_variant(var: &VARIANT) -> Evidence<String> {
    if var.is_empty() || IUnknown::try_from(var).is_ok() {
        return Evidence::Absent;
    }
    match i32::try_from(var) {
        Ok(v) if v == ToggleState_Off.0 => Evidence::Known("off".into()),
        Ok(v) if v == ToggleState_On.0 => Evidence::Known("on".into()),
        Ok(v) if v == ToggleState_Indeterminate.0 => Evidence::Known("indeterminate".into()),
        _ => Evidence::Absent,
    }
}

pub(crate) fn read_cached_node(elem: &IUIAutomationElement) -> RawNode {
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
        let value = match elem.GetCachedPropertyValueEx(UIA_ValueValuePropertyId, true) {
            Ok(v) => read_value_variant(&v),
            Err(e) => Evidence::unknown(format!("CachedValue: {:?}", e.code())),
        };
        let toggle_state =
            match elem.GetCachedPropertyValueEx(UIA_ToggleToggleStatePropertyId, true) {
                Ok(v) => read_toggle_variant(&v),
                Err(e) => Evidence::unknown(format!("CachedToggleState: {:?}", e.code())),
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
        let runtime_id = read_cached_runtime_id(elem);

        RawNode {
            runtime_id,
            role: control_type_name(ct).to_string(),
            name,
            automation_id,
            class_name,
            value,
            toggle_state,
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
pub(crate) fn control_type_name(id: UIA_CONTROLTYPE_ID) -> &'static str {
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

pub(crate) fn send_physical_click(
    x: i32,
    y: i32,
    double: bool,
    takeover_flag: &AtomicBool,
) -> Result<(), WpError> {
    send_physical_mouse_button_click(x, y, MouseButton::Left, double, takeover_flag)
}

pub(crate) fn send_physical_mouse_button_click(
    x: i32,
    y: i32,
    button: MouseButton,
    double: bool,
    takeover_flag: &AtomicBool,
) -> Result<(), WpError> {
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before SendInput click: user takeover active",
        ));
    }
    let (down_flag, up_flag) = match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    };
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
            make_mouse(down_flag | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
            make_mouse(up_flag | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
        ];
        if double {
            inputs.push(make_mouse(
                down_flag | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ));
            inputs.push(make_mouse(
                up_flag | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ));
        }

        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if sent != inputs.len() as u32 {
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                format!(
                    "SendInput injected {sent}/{} events (possible UIPI block)",
                    inputs.len()
                ),
            ));
        }
    }
    Ok(())
}

pub(crate) fn send_physical_scroll(
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    takeover_flag: &AtomicBool,
) -> Result<(), WpError> {
    if dx == 0 && dy == 0 {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "scroll requires non-zero dx or dy (120 units = 1 wheel notch)",
        ));
    }
    if dx.abs() > 2400 || dy.abs() > 2400 {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("scroll delta out of bounds (-2400..=2400): dx={dx}, dy={dy}"),
        ));
    }
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before SendInput scroll: user takeover active",
        ));
    }
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let norm_x = (((x - vx) as f64 * 65535.0) / (vw - 1).max(1) as f64).round() as i32;
        let norm_y = (((y - vy) as f64 * 65535.0) / (vh - 1).max(1) as f64).round() as i32;

        let make_mouse = |flags, mouse_data: i32| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: norm_x,
                    dy: norm_y,
                    mouseData: mouse_data as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        let mut inputs = vec![make_mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            0,
        )];
        if dy != 0 {
            inputs.push(make_mouse(MOUSEEVENTF_WHEEL, dy));
        }
        if dx != 0 {
            inputs.push(make_mouse(MOUSEEVENTF_HWHEEL, dx));
        }
        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if sent != inputs.len() as u32 {
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                format!(
                    "SendInput scroll injected {sent}/{} events (possible UIPI block)",
                    inputs.len()
                ),
            ));
        }
    }
    Ok(())
}

fn make_vk_input(vk: u16, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_vk_key(vk: u16, key_up: bool) {
    let inp = [make_vk_input(vk, key_up)];
    unsafe {
        let _ = SendInput(&inp, std::mem::size_of::<INPUT>() as i32);
    }
}

pub(crate) fn send_ctrl_a_and_unicode(
    text: &str,
    takeover_flag: &AtomicBool,
    modifier_tracker: &ModifierTracker,
) -> Result<(), WpError> {
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before Ctrl+A SendInput: user takeover active",
        ));
    }

    // Track Ctrl via ModifierTracker::scoped_with_release so M2B's ModifierGuard
    // can also release stuck Ctrl on asynchronous takeover.
    let mod_guard = modifier_tracker.scoped_with_release(MOD_LCTRL, |bits| {
        if (bits & MOD_LCTRL) != 0 {
            send_vk_key(VK_LCONTROL, true);
        }
    });

    const VK_A: u16 = 0x41;
    const VK_BACK: u16 = 0x08;
    let ctrl_a = [
        make_vk_input(VK_LCONTROL, false),
        make_vk_input(VK_A, false),
        make_vk_input(VK_A, true),
        make_vk_input(VK_LCONTROL, true),
    ];

    let sent_ctrl_a = unsafe { SendInput(&ctrl_a, std::mem::size_of::<INPUT>() as i32) };
    if sent_ctrl_a != ctrl_a.len() as u32 {
        return Err(WpError::new(
            ErrorCode::UipiAccessDenied,
            format!(
                "SendInput Ctrl+A injected {sent_ctrl_a}/{} events (possible UIPI block)",
                ctrl_a.len()
            ),
        ));
    }
    mod_guard.disarm();

    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before Unicode text injection: user takeover active",
        ));
    }

    if text.is_empty() {
        let clear = [make_vk_input(VK_BACK, false), make_vk_input(VK_BACK, true)];
        let sent = unsafe { SendInput(&clear, std::mem::size_of::<INPUT>() as i32) };
        if sent != clear.len() as u32 {
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                "SendInput Backspace failed (possible UIPI block)",
            ));
        }
        return Ok(());
    }

    let units: Vec<u16> = text.encode_utf16().collect();
    for chunk in units.chunks(32) {
        if takeover_flag.load(Ordering::SeqCst) {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "aborted mid-typing: user takeover active",
            ));
        }
        let mut inputs = Vec::with_capacity(chunk.len() * 2);
        for &code_unit in chunk {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent != inputs.len() as u32 {
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                format!(
                    "SendInput KEYEVENTF_UNICODE injected {sent}/{} events (possible UIPI block)",
                    inputs.len()
                ),
            ));
        }
    }

    Ok(())
}

fn has_invoke_pattern(elem: &IUIAutomationElement) -> bool {
    unsafe {
        elem.GetCurrentPattern(UIA_InvokePatternId)
            .and_then(|u| u.cast::<IUIAutomationInvokePattern>())
            .is_ok()
    }
}

fn has_toggle_pattern(elem: &IUIAutomationElement) -> bool {
    unsafe {
        elem.GetCurrentPattern(UIA_TogglePatternId)
            .and_then(|u| u.cast::<IUIAutomationTogglePattern>())
            .is_ok()
    }
}

fn has_value_pattern(elem: &IUIAutomationElement) -> bool {
    unsafe {
        elem.GetCurrentPattern(UIA_ValuePatternId)
            .and_then(|u| u.cast::<IUIAutomationValuePattern>())
            .is_ok()
    }
}

pub(crate) fn read_window_title(hwnd_raw: u64) -> String {
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return String::new();
        }
        let len = GetWindowTextLengthW(hwnd);
        let mut buf = vec![0u16; (len.max(0) as usize) + 2];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

#[derive(Debug, Clone, Default)]
struct LiveElementState {
    value: Option<String>,
    toggle_state: Option<String>,
    name: Option<String>,
    is_enabled: Option<bool>,
    has_focus: Option<bool>,
    window_title: String,
    accessible: bool,
}

#[allow(non_upper_case_globals)]
fn read_live_state(elem: &IUIAutomationElement, hwnd_raw: u64) -> LiveElementState {
    if let Ok(session) = get_uia_session() {
        if let Ok(cached_elem) = unsafe { elem.BuildUpdatedCache(&session.state_cache_req) } {
            unsafe {
                let mut accessible = false;
                let mut value =
                    match cached_elem.GetCachedPropertyValueEx(UIA_ValueValuePropertyId, true) {
                        Ok(v) => match read_value_variant(&v) {
                            Evidence::Known(s) => {
                                accessible = true;
                                Some(s)
                            }
                            _ => None,
                        },
                        Err(_) => None,
                    };
                let ct = cached_elem
                    .CachedControlType()
                    .unwrap_or(UIA_CustomControlTypeId);
                if value.is_none()
                    && matches!(ct, UIA_EditControlTypeId | UIA_DocumentControlTypeId)
                {
                    if let Ok(unk) = cached_elem.GetCurrentPattern(UIA_ValuePatternId) {
                        if let Ok(vp) = unk.cast::<IUIAutomationValuePattern>() {
                            if let Ok(b) = vp.CurrentValue() {
                                accessible = true;
                                value = Some(b.to_string());
                            }
                        }
                    }
                }
                let toggle_state = match cached_elem
                    .GetCachedPropertyValueEx(UIA_ToggleToggleStatePropertyId, true)
                {
                    Ok(v) => match read_toggle_variant(&v) {
                        Evidence::Known(s) => {
                            accessible = true;
                            Some(s)
                        }
                        _ => None,
                    },
                    Err(_) => None,
                };
                let name = cached_elem.CachedName().ok().map(|b| {
                    accessible = true;
                    b.to_string()
                });
                let is_enabled = cached_elem.CachedIsEnabled().ok().map(|b| {
                    accessible = true;
                    b.as_bool()
                });
                let has_focus = cached_elem.CachedHasKeyboardFocus().ok().map(|b| {
                    accessible = true;
                    b.as_bool()
                });
                let window_title = read_window_title(hwnd_raw);
                return LiveElementState {
                    value,
                    toggle_state,
                    name,
                    is_enabled,
                    has_focus,
                    window_title,
                    accessible,
                };
            }
        }
    }
    LiveElementState {
        value: None,
        toggle_state: None,
        name: None,
        is_enabled: None,
        has_focus: None,
        window_title: read_window_title(hwnd_raw),
        accessible: false,
    }
}

fn expect_already_satisfied(
    expect: Option<&ExpectCondition>,
    pre: &LiveElementState,
    post: &LiveElementState,
    has_direct_signal: bool,
) -> bool {
    match expect {
        None => true,
        Some(ExpectCondition::ValueEquals { expected }) => {
            post.value.as_deref() == Some(expected.as_str())
        }
        Some(ExpectCondition::ValueChanged) => post.value != pre.value && post.value.is_some(),
        Some(ExpectCondition::ToggleState { expected }) => post
            .toggle_state
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case(expected))
            .unwrap_or(false),
        Some(ExpectCondition::NameContains { substring }) => post
            .name
            .as_deref()
            .map(|s| s.contains(substring.as_str()))
            .unwrap_or(false),
        Some(ExpectCondition::FocusGained) => post.has_focus == Some(true),
        Some(ExpectCondition::ControlEnabled { expected }) => post.is_enabled == Some(*expected),
        Some(ExpectCondition::WindowTitleContains { substring }) => {
            post.window_title.contains(substring.as_str())
        }
        Some(ExpectCondition::AnyUiChange) => has_direct_signal,
    }
}

/// Output of `execute_action` including `EffectWitness` readback evidence.
pub struct ActionExecResult {
    pub channel: String,
    pub verified_by_readback: bool,
    pub detail: String,
    pub witness: EffectWitness,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TypeTextReadback {
    Match,
    Mismatch {
        expected_chars: usize,
        actual_chars: usize,
    },
    Unavailable,
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// Returns `true` when `actual` and `expected` differ after newline normalization
/// yet contain the exact same multiset of Unicode scalar values (pure transposition/reordering).
pub(crate) fn is_pure_reordering(actual: &str, expected: &str) -> bool {
    let norm_actual = normalize_newlines(actual);
    let norm_expected = normalize_newlines(expected);
    if norm_actual == norm_expected || norm_actual.chars().count() != norm_expected.chars().count()
    {
        return false;
    }
    let mut a: Vec<char> = norm_actual.chars().collect();
    let mut b: Vec<char> = norm_expected.chars().collect();
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

/// Attempt a fail-closed `ValuePattern::SetValue` repair after `type_text` (`clear_first=true`)
/// observes pure character reordering (e.g., Win11 Notepad async `KEYEVENTF_UNICODE` reordering).
fn try_recover_type_text_via_set_value(
    elem: &IUIAutomationElement,
    text: &str,
    hwnd_raw: u64,
    takeover_flag: &AtomicBool,
) -> Option<LiveElementState> {
    if takeover_flag.load(Ordering::SeqCst) {
        return None;
    }
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    if !unsafe { IsWindow(hwnd).as_bool() } {
        return None;
    }
    let vp = unsafe {
        elem.GetCurrentPattern(UIA_ValuePatternId)
            .ok()?
            .cast::<IUIAutomationValuePattern>()
            .ok()?
    };
    let is_ro = unsafe { vp.CurrentIsReadOnly().ok()?.as_bool() };
    if is_ro || takeover_flag.load(Ordering::SeqCst) {
        return None;
    }
    unsafe {
        vp.SetValue(&BSTR::from(text)).ok()?;
    }
    std::thread::sleep(std::time::Duration::from_millis(40));
    if takeover_flag.load(Ordering::SeqCst) {
        return None;
    }
    Some(read_live_state(elem, hwnd_raw))
}

/// Compare post-action control text against expected `type_text` input after normalizing CRLF/CR.
/// Never embeds raw user text in its return value.
pub(crate) fn evaluate_type_text_readback(
    pre_value: Option<&str>,
    post_value: Option<&str>,
    expected_text: &str,
    clear_first: bool,
) -> TypeTextReadback {
    let Some(actual) = post_value else {
        return TypeTextReadback::Unavailable;
    };
    let norm_actual = normalize_newlines(actual);
    let norm_expected = normalize_newlines(expected_text);
    let matched = if clear_first || pre_value.unwrap_or("").is_empty() {
        norm_actual == norm_expected
    } else {
        norm_actual.contains(&norm_expected)
    };
    if matched {
        TypeTextReadback::Match
    } else {
        TypeTextReadback::Mismatch {
            expected_chars: norm_expected.chars().count(),
            actual_chars: norm_actual.chars().count(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn execute_action(
    hwnd_raw: u64,
    fingerprint: &ElementFingerprint,
    action: &ActionKind,
    allow_pointer_fallback: bool,
    settle_ms: Option<u64>,
    expect: Option<&ExpectCondition>,
    force_pointer: bool,
    watch_cache: &mut events::WatchCache,
    takeover_flag: &AtomicBool,
    modifier_tracker: &ModifierTracker,
) -> Result<ActionExecResult, WpError> {
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before execution: user takeover active",
        ));
    }

    let automation = create_automation()?;
    let needs_g6_stability = watch_cache.needs_stability_check(hwnd_raw);
    let _ = watch_cache.watch_window(hwnd_raw);

    // G1: Identity & freshness (+ DestructiveRebindForbidden + TargetMutated)
    let live = gates::find_live_element_g1(&automation, hwnd_raw, fingerprint)?;

    // G3: Enabled & ReadOnly checks
    gates::check_gate_g3(&live.elem, action)?;

    let will_use_pointer = match action {
        ActionKind::Focus => false,
        ActionKind::Click => {
            if force_pointer {
                true
            } else if has_invoke_pattern(&live.elem) {
                false
            } else if allow_pointer_fallback {
                true
            } else {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "control does not expose InvokePattern and allow_pointer_fallback=false",
                ));
            }
        }
        ActionKind::DoubleClick => {
            if !allow_pointer_fallback && !force_pointer {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "double_click requires allow_pointer_fallback=true or force_pointer=true",
                ));
            }
            true
        }
        ActionKind::RightClick => {
            if !allow_pointer_fallback && !force_pointer {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "right_click requires allow_pointer_fallback=true or force_pointer=true",
                ));
            }
            true
        }
        ActionKind::MiddleClick => {
            if !allow_pointer_fallback && !force_pointer {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "middle_click requires allow_pointer_fallback=true or force_pointer=true",
                ));
            }
            true
        }
        ActionKind::Scroll { dx, dy } => {
            if *dx == 0 && *dy == 0 {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    "scroll requires non-zero dx or dy (120 units = 1 wheel notch)",
                ));
            }
            if dx.abs() > 2400 || dy.abs() > 2400 {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("scroll delta out of bounds (-2400..=2400): dx={dx}, dy={dy}"),
                ));
            }
            if !allow_pointer_fallback && !force_pointer {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "scroll requires allow_pointer_fallback=true or force_pointer=true",
                ));
            }
            true
        }
        ActionKind::Toggle => {
            if force_pointer {
                true
            } else if has_toggle_pattern(&live.elem) {
                false
            } else if allow_pointer_fallback {
                true
            } else {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "control lacks TogglePattern and allow_pointer_fallback=false",
                ));
            }
        }
        ActionKind::SetValue { .. } => {
            if force_pointer || !has_value_pattern(&live.elem) {
                if !allow_pointer_fallback && !force_pointer {
                    return Err(WpError::new(
                        ErrorCode::ActionUnsupported,
                        "control lacks ValuePattern and allow_pointer_fallback=false",
                    ));
                }
                if is_destructive_label(&fingerprint.name, &fingerprint.automation_id) {
                    return Err(WpError::new(
                        ErrorCode::DestructiveRebindForbidden,
                        "pointer fallback SetValue is forbidden on destructive controls",
                    ));
                }
                true
            } else {
                false
            }
        }
        ActionKind::TypeText { .. } | ActionKind::Hotkey { .. } => force_pointer,
        ActionKind::Drag { points, .. } => {
            if points.len() < 2 || points.len() > 256 {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("drag requires 2..=256 points (got {})", points.len()),
                ));
            }
            if !allow_pointer_fallback && !force_pointer {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "drag requires allow_pointer_fallback=true or force_pointer=true",
                ));
            }
            true
        }
    };

    // G4: Bounds & Reachability (ScrollIntoView once + 80ms wait if offscreen)
    let live_rect = gates::check_gate_g4(&live.elem, will_use_pointer, takeover_flag)?;

    // Capture pre-action state & WatchCache cursor
    let pre_state = read_live_state(&live.elem, hwnd_raw);
    let events_cursor = watch_cache.latest_seq();

    // Helper for physical pointer G5 + G6 verification.
    // Re-check WatchCache after G1/G3/G4/G5 so LOCATIONCHANGE events arriving mid-action still trigger G6.
    let run_pointer_gates = || -> Result<Rect, WpError> {
        gates::check_gate_g5(&automation, hwnd_raw, fingerprint, live_rect)?;
        let needs_now = needs_g6_stability || watch_cache.needs_stability_check(hwnd_raw);
        gates::check_gate_g6(&live.elem, live_rect, needs_now, takeover_flag)
    };

    let (mut channel, mut detail) = match action {
        ActionKind::Focus => {
            unsafe {
                live.elem.SetFocus().map_err(|e| {
                    WpError::new(
                        ErrorCode::ActionUnsupported,
                        format!("SetFocus failed: {e:?}"),
                    )
                })?;
            }
            ("uia_focus".to_string(), "SetFocus succeeded".to_string())
        }
        ActionKind::Click => {
            if !force_pointer && has_invoke_pattern(&live.elem) {
                let unk =
                    unsafe { live.elem.GetCurrentPattern(UIA_InvokePatternId) }.map_err(|e| {
                        WpError::new(
                            ErrorCode::ActionUnsupported,
                            format!("GetCurrentPattern(Invoke) failed: {e:?}"),
                        )
                    })?;
                let invoke = unk.cast::<IUIAutomationInvokePattern>().map_err(|e| {
                    WpError::new(
                        ErrorCode::ActionUnsupported,
                        format!("cast IUIAutomationInvokePattern failed: {e:?}"),
                    )
                })?;
                unsafe {
                    invoke.Invoke().map_err(|e| {
                        WpError::new(
                            ErrorCode::ActionUnsupported,
                            format!("InvokePattern::Invoke failed: {e:?}"),
                        )
                    })?;
                }
                (
                    "uia_invoke".to_string(),
                    "UIA InvokePattern invoked semantically".to_string(),
                )
            } else {
                let stable_rect = run_pointer_gates()?;
                let (cx, cy) = stable_rect.center();
                send_physical_click(cx, cy, false, takeover_flag)?;
                (
                    "send_input_click".to_string(),
                    format!("pointer click sent at ({cx},{cy}) after G5/G6 verification"),
                )
            }
        }
        ActionKind::DoubleClick => {
            let stable_rect = run_pointer_gates()?;
            let (cx, cy) = stable_rect.center();
            send_physical_click(cx, cy, true, takeover_flag)?;
            (
                "send_input_double_click".to_string(),
                format!("pointer double_click sent at ({cx},{cy}) after G5/G6 verification"),
            )
        }
        ActionKind::RightClick => {
            let stable_rect = run_pointer_gates()?;
            let (cx, cy) = stable_rect.center();
            send_physical_mouse_button_click(cx, cy, MouseButton::Right, false, takeover_flag)?;
            (
                "send_input_right_click".to_string(),
                format!("pointer right_click sent at ({cx},{cy}) after G5/G6 verification"),
            )
        }
        ActionKind::MiddleClick => {
            let stable_rect = run_pointer_gates()?;
            let (cx, cy) = stable_rect.center();
            send_physical_mouse_button_click(cx, cy, MouseButton::Middle, false, takeover_flag)?;
            (
                "send_input_middle_click".to_string(),
                format!("pointer middle_click sent at ({cx},{cy}) after G5/G6 verification"),
            )
        }
        ActionKind::Scroll { dx, dy } => {
            let stable_rect = run_pointer_gates()?;
            let (cx, cy) = stable_rect.center();
            send_physical_scroll(cx, cy, *dx, *dy, takeover_flag)?;
            (
                "send_input_scroll".to_string(),
                format!("pointer scroll ({dx},{dy}) sent at ({cx},{cy}) after G5/G6 verification"),
            )
        }
        ActionKind::Toggle => {
            if !force_pointer && has_toggle_pattern(&live.elem) {
                let unk =
                    unsafe { live.elem.GetCurrentPattern(UIA_TogglePatternId) }.map_err(|_| {
                        WpError::new(ErrorCode::ActionUnsupported, "control lacks TogglePattern")
                    })?;
                let toggle = unk.cast::<IUIAutomationTogglePattern>().map_err(|_| {
                    WpError::new(ErrorCode::ActionUnsupported, "cast to TogglePattern failed")
                })?;
                unsafe {
                    toggle.Toggle().map_err(|e| {
                        WpError::new(
                            ErrorCode::ActionUnsupported,
                            format!("Toggle failed: {e:?}"),
                        )
                    })?;
                }
                (
                    "uia_toggle".to_string(),
                    "UIA TogglePattern toggled semantically".to_string(),
                )
            } else {
                let stable_rect = run_pointer_gates()?;
                let (cx, cy) = stable_rect.center();
                send_physical_click(cx, cy, false, takeover_flag)?;
                (
                    "send_input_toggle".to_string(),
                    format!("pointer toggle click sent at ({cx},{cy}) after G5/G6 verification"),
                )
            }
        }
        ActionKind::SetValue { text } => {
            let mut semantic_done = false;
            let mut semantic_ok = false;

            if !force_pointer && has_value_pattern(&live.elem) {
                if let Ok(unk) = unsafe { live.elem.GetCurrentPattern(UIA_ValuePatternId) } {
                    if let Ok(val) = unk.cast::<IUIAutomationValuePattern>() {
                        unsafe {
                            val.SetValue(&BSTR::from(text.as_str())).map_err(|e| {
                                WpError::new(
                                    ErrorCode::ActionUnsupported,
                                    format!("SetValue failed: {e:?}"),
                                )
                            })?;
                        }
                        let immediate_rb =
                            unsafe { val.CurrentValue().map(|b| b.to_string()).ok() };
                        semantic_done = true;
                        semantic_ok = immediate_rb.as_deref() == Some(text.as_str());
                    }
                }
            }

            if semantic_done && (semantic_ok || !allow_pointer_fallback) {
                (
                    "uia_value".to_string(),
                    format!("ValuePattern::SetValue immediate_readback_match={semantic_ok}"),
                )
            } else {
                if !allow_pointer_fallback && !force_pointer {
                    return Err(WpError::new(
                        ErrorCode::ActionUnsupported,
                        "SetValue could not be applied via ValuePattern and allow_pointer_fallback=false",
                    ));
                }
                if is_destructive_label(&fingerprint.name, &fingerprint.automation_id) {
                    return Err(WpError::new(
                        ErrorCode::DestructiveRebindForbidden,
                        "pointer fallback SetValue is forbidden on destructive controls",
                    ));
                }
                let focus_ok = unsafe { live.elem.SetFocus().is_ok() }
                    && unsafe {
                        live.elem
                            .CurrentHasKeyboardFocus()
                            .map(|b| b.as_bool())
                            .unwrap_or(false)
                    };
                if !focus_ok {
                    let stable_rect = run_pointer_gates()?;
                    let (cx, cy) = stable_rect.center();
                    send_physical_click(cx, cy, false, takeover_flag)?;
                }
                send_ctrl_a_and_unicode(text, takeover_flag, modifier_tracker)?;
                (
                    "send_input_unicode".to_string(),
                    "Ctrl+A + KEYEVENTF_UNICODE input sent".to_string(),
                )
            }
        }
        ActionKind::TypeText { text, clear_first } => {
            let mut focused = false;
            if !force_pointer {
                focused = unsafe { live.elem.SetFocus().is_ok() }
                    && unsafe {
                        live.elem
                            .CurrentHasKeyboardFocus()
                            .map(|b| b.as_bool())
                            .unwrap_or(false)
                    };
            }
            if !focused {
                if !allow_pointer_fallback && !force_pointer {
                    return Err(WpError::new(
                        ErrorCode::ActionUnsupported,
                        "type_text could not focus target element and allow_pointer_fallback=false",
                    ));
                }
                if is_destructive_label(&fingerprint.name, &fingerprint.automation_id) {
                    return Err(WpError::new(
                        ErrorCode::DestructiveRebindForbidden,
                        "pointer click-to-focus type_text is forbidden on destructive controls",
                    ));
                }
                let stable_rect = run_pointer_gates()?;
                let (cx, cy) = stable_rect.center();
                send_physical_click(cx, cy, false, takeover_flag)?;
            }
            input::ensure_window_foreground(hwnd_raw, true)?;
            input::send_unicode_text(text, *clear_first, takeover_flag, modifier_tracker)?;
            (
                "send_input_type_text".to_string(),
                format!(
                    "KEYEVENTF_UNICODE sent (chars={}, clear_first={clear_first})",
                    text.chars().count()
                ),
            )
        }
        ActionKind::Hotkey { hotkey } => {
            let parsed = wp_core::hotkey::parse_hotkey(hotkey)?;
            if parsed.is_kill_switch() {
                return Err(WpError::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "hotkey '{}' is reserved as the WinPercept kill-switch",
                        parsed.canonical
                    ),
                ));
            }
            let mut focused = false;
            if !force_pointer {
                focused = unsafe { live.elem.SetFocus().is_ok() }
                    && unsafe {
                        live.elem
                            .CurrentHasKeyboardFocus()
                            .map(|b| b.as_bool())
                            .unwrap_or(false)
                    };
            }
            if !focused && (allow_pointer_fallback || force_pointer) {
                let stable_rect = run_pointer_gates()?;
                let (cx, cy) = stable_rect.center();
                send_physical_click(cx, cy, false, takeover_flag)?;
            }
            input::ensure_window_foreground(hwnd_raw, true)?;
            input::send_hotkey(&parsed, takeover_flag, modifier_tracker)?;
            (
                "send_input_hotkey".to_string(),
                format!("hotkey '{}' sent", parsed.canonical),
            )
        }
        ActionKind::Drag {
            points,
            button,
            step_ms,
            hold_ms,
            focus_first,
        } => {
            let needs_now = needs_g6_stability || watch_cache.needs_stability_check(hwnd_raw);
            let _ = gates::check_gate_g6(&live.elem, live_rect, needs_now, takeover_flag)?;
            let activated = input::send_drag_path(
                hwnd_raw,
                points,
                *button,
                *step_ms,
                *hold_ms,
                *focus_first,
                takeover_flag,
            )?;
            let p0 = points[0];
            let pn = points[points.len() - 1];
            (
                "send_input_drag".to_string(),
                format!(
                    "drag {} pts ({},{})->({},{}) btn={} focus_activated={activated}",
                    points.len(),
                    p0.x,
                    p0.y,
                    pn.x,
                    pn.y,
                    button.as_str()
                ),
            )
        }
    };

    // Immediate verified-readback early-exit for semantic SetValue/Toggle/Focus:
    // skip post-action settle sleep ONLY when direct readback already proves the effect AND any `expect`.
    let immediate_post = match (action, channel.as_str()) {
        (ActionKind::SetValue { text }, "uia_value") => {
            let post = read_live_state(&live.elem, hwnd_raw);
            let matched = post
                .value
                .as_deref()
                .is_some_and(|a| normalize_newlines(a) == normalize_newlines(text));
            if matched && expect_already_satisfied(expect, &pre_state, &post, true) {
                Some(post)
            } else {
                None
            }
        }
        (ActionKind::Toggle, "uia_toggle") => {
            let post = read_live_state(&live.elem, hwnd_raw);
            let changed =
                post.toggle_state != pre_state.toggle_state && post.toggle_state.is_some();
            if changed && expect_already_satisfied(expect, &pre_state, &post, true) {
                Some(post)
            } else {
                None
            }
        }
        (ActionKind::Focus, "uia_focus") => {
            let post = read_live_state(&live.elem, hwnd_raw);
            let gained = post.has_focus == Some(true);
            if gained && expect_already_satisfied(expect, &pre_state, &post, true) {
                Some(post)
            } else {
                None
            }
        }
        _ => None,
    };

    let (settle, mut post_state) = if let Some(post) = immediate_post {
        let s = watch_cache.snapshot_since(hwnd_raw, events_cursor, takeover_flag);
        if s.aborted_by_takeover {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "post-action settle aborted by user takeover",
            ));
        }
        (s, post)
    } else {
        // Keep full 40ms/40ms settle floor & debounce for 100% verified-event parity
        // and WP-048 Notepad reordering checks; per-HWND non-location tracking prevents starvation.
        let clamped_settle = settle_ms.unwrap_or(350).clamp(40, 2000);
        let s = watch_cache.wait_for_settle(
            hwnd_raw,
            events_cursor,
            40,
            clamped_settle,
            40,
            takeover_flag,
        );
        if s.aborted_by_takeover {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "post-action settle aborted by user takeover",
            ));
        }
        (s, read_live_state(&live.elem, hwnd_raw))
    };

    let mut signals: Vec<String> = Vec::new();
    let mut has_direct_readback_signal = false;
    let mut type_text_mismatch = false;

    if post_state.value != pre_state.value && post_state.value.is_some() {
        signals.push("value_changed".into());
        has_direct_readback_signal = true;
    }
    match action {
        ActionKind::SetValue { text } => {
            if let Some(actual) = post_state.value.as_deref() {
                if normalize_newlines(actual) == normalize_newlines(text) {
                    signals.push("value_readback_match".into());
                    has_direct_readback_signal = true;
                }
            }
        }
        ActionKind::TypeText { text, clear_first } => {
            match evaluate_type_text_readback(
                pre_state.value.as_deref(),
                post_state.value.as_deref(),
                text,
                *clear_first,
            ) {
                TypeTextReadback::Match => {
                    signals.push("value_readback_match".into());
                    has_direct_readback_signal = true;
                }
                TypeTextReadback::Mismatch {
                    expected_chars,
                    actual_chars,
                } => {
                    let recovered = if *clear_first
                        && !force_pointer
                        && !takeover_flag.load(Ordering::SeqCst)
                        && post_state
                            .value
                            .as_deref()
                            .is_some_and(|actual| is_pure_reordering(actual, text))
                    {
                        try_recover_type_text_via_set_value(
                            &live.elem,
                            text,
                            hwnd_raw,
                            takeover_flag,
                        )
                    } else {
                        None
                    };
                    if let Some(recovered_state) = recovered {
                        if evaluate_type_text_readback(
                            pre_state.value.as_deref(),
                            recovered_state.value.as_deref(),
                            text,
                            *clear_first,
                        ) == TypeTextReadback::Match
                        {
                            post_state = recovered_state;
                            channel = "send_input_type_text+uia_value_recovery".to_string();
                            signals.push("type_text_reordered_recovered".into());
                            signals.push("value_readback_match".into());
                            has_direct_readback_signal = true;
                            detail.push_str(&format!(
                                "; pure reordering detected (chars={expected_chars}) -> recovered via ValuePattern::SetValue; readback_match=true"
                            ));
                        } else {
                            signals.push("value_readback_mismatch".into());
                            has_direct_readback_signal = false;
                            type_text_mismatch = true;
                            detail.push_str(&format!(
                                "; readback_match=false (expected_chars={expected_chars}, actual_chars={actual_chars}, recovery_match=false)"
                            ));
                        }
                    } else {
                        signals.push("value_readback_mismatch".into());
                        has_direct_readback_signal = false;
                        type_text_mismatch = true;
                        detail.push_str(&format!(
                            "; readback_match=false (expected_chars={expected_chars}, actual_chars={actual_chars})"
                        ));
                    }
                }
                TypeTextReadback::Unavailable => {
                    signals.push("value_readback_unavailable".into());
                    has_direct_readback_signal = false;
                }
            }
        }
        _ => {}
    }
    if post_state.toggle_state != pre_state.toggle_state && post_state.toggle_state.is_some() {
        signals.push(format!(
            "toggle_state:{}",
            post_state.toggle_state.as_deref().unwrap_or("")
        ));
        has_direct_readback_signal = true;
    }
    if post_state.name != pre_state.name && post_state.name.is_some() {
        signals.push("name_changed".into());
        has_direct_readback_signal = true;
    }
    if post_state.is_enabled != pre_state.is_enabled {
        signals.push("enabled_changed".into());
        has_direct_readback_signal = true;
    }
    if post_state.has_focus == Some(true)
        && (pre_state.has_focus != Some(true) || matches!(action, ActionKind::Focus))
    {
        signals.push("focus_gained".into());
        has_direct_readback_signal = true;
    }
    if post_state.window_title != pre_state.window_title {
        signals.push("window_title_changed".into());
        has_direct_readback_signal = true;
    }
    if !settle.events.is_empty() {
        signals.push(format!("uia_events:{}", settle.events.len()));
    }
    let window_closed = unsafe {
        !windows::Win32::UI::WindowsAndMessaging::IsWindow(HWND(hwnd_raw as usize as *mut _))
            .as_bool()
    };
    if window_closed {
        signals.push("window_closed".into());
        has_direct_readback_signal = true;
    } else if !post_state.accessible && (!settle.events.is_empty() || channel == "uia_invoke") {
        signals.push("element_closed_or_navigated".into());
    }
    if detail == "ValuePattern::SetValue immediate_readback_match=false"
        && signals
            .iter()
            .any(|s| s == "element_closed_or_navigated" || s == "window_closed")
    {
        detail =
            "ValuePattern::SetValue submitted (element closed/navigated before immediate readback)"
                .to_string();
    }

    let (verified, confidence) = if let Some(cond) = expect {
        let met = match cond {
            ExpectCondition::ValueEquals { expected } => {
                post_state.value.as_deref() == Some(expected.as_str())
            }
            ExpectCondition::ValueChanged => {
                post_state.value != pre_state.value
                    || settle
                        .events
                        .iter()
                        .any(|e| e.kind == "property_changed" && e.detail == "Value")
            }
            ExpectCondition::ToggleState { expected } => post_state
                .toggle_state
                .as_deref()
                .map(|s| s.eq_ignore_ascii_case(expected))
                .unwrap_or(false),
            ExpectCondition::NameContains { substring } => post_state
                .name
                .as_deref()
                .map(|s| s.contains(substring.as_str()))
                .unwrap_or(false),
            ExpectCondition::FocusGained => post_state.has_focus == Some(true),
            ExpectCondition::ControlEnabled { expected } => {
                post_state.is_enabled == Some(*expected)
            }
            ExpectCondition::WindowTitleContains { substring } => {
                post_state.window_title.contains(substring.as_str())
            }
            ExpectCondition::AnyUiChange => !signals.is_empty(),
        };

        if !met {
            signals.push("expect_unmet".into());
            detail.push_str(" (expect condition unmet)");
            (false, WitnessConfidence::None)
        } else if type_text_mismatch {
            (false, WitnessConfidence::LowVisualOnly)
        } else {
            (true, WitnessConfidence::High)
        }
    } else if type_text_mismatch {
        (false, WitnessConfidence::LowVisualOnly)
    } else if !signals.is_empty() {
        let conf = if has_direct_readback_signal {
            WitnessConfidence::High
        } else {
            WitnessConfidence::Medium
        };
        (true, conf)
    } else {
        let conf = if channel.starts_with("send_input") {
            WitnessConfidence::LowVisualOnly
        } else {
            WitnessConfidence::None
        };
        (false, conf)
    };

    let witness = EffectWitness {
        verified,
        confidence,
        signals,
        settle_elapsed_ms: settle.settle_elapsed_ms,
    };

    Ok(ActionExecResult {
        channel,
        verified_by_readback: verified,
        detail,
        witness,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        evaluate_type_text_readback, is_pure_reordering, should_exclude_self_window,
        TypeTextReadback,
    };

    #[test]
    fn win_self_pid_and_hud_class_are_filtered() {
        let self_pid = 1001;
        assert!(should_exclude_self_window(self_pid, self_pid, "AnyClass"));
        assert!(should_exclude_self_window(
            2002,
            self_pid,
            "WinPerceptHudOverlay"
        ));
        assert!(should_exclude_self_window(
            2002,
            self_pid,
            "WinPerceptRawInputMsgWindow"
        ));
        assert!(!should_exclude_self_window(2002, self_pid, "TrapFixture"));
        assert!(!should_exclude_self_window(2002, self_pid, "Button"));
    }

    #[test]
    fn type_text_readback_detects_reordering_and_normalizes_newlines() {
        assert_eq!(
            evaluate_type_text_readback(Some(""), Some("a\r\nb"), "a\nb", true),
            TypeTextReadback::Match
        );
        // Reordered sample from WP-048 / OBS-019 must be flagged as Mismatch.
        assert_eq!(
            evaluate_type_text_readback(
                Some(""),
                Some("WP_TYPE_A_202612211-74350"),
                "WP_TYPE_A_20261221-174350",
                true
            ),
            TypeTextReadback::Mismatch {
                expected_chars: 25,
                actual_chars: 25,
            }
        );
        assert_eq!(
            evaluate_type_text_readback(Some("prefix "), Some("prefix hello"), "hello", false),
            TypeTextReadback::Match
        );
        assert_eq!(
            evaluate_type_text_readback(Some("prefix "), Some("prefix helol"), "hello", false),
            TypeTextReadback::Mismatch {
                expected_chars: 5,
                actual_chars: 12,
            }
        );
        assert_eq!(
            evaluate_type_text_readback(None, None, "hello", true),
            TypeTextReadback::Unavailable
        );
    }

    #[test]
    fn pure_reordering_detects_transposition_and_rejects_edits() {
        // Real Win11 Notepad reordering samples (WP-048)
        assert!(is_pure_reordering(
            "02-0123456789-GHABCDEFIJKLMNOP",
            "02-0123456789-ABCDEFGHIJKLMNOP"
        ));
        assert!(is_pure_reordering(
            "00-0123456789-BACDEFGHIJKLMNOPQRSTUVWXYZ",
            "00-0123456789-ABCDEFGHIJKLMNOPQRSTUVWXYZ"
        ));
        // CRLF normalization counts as exact match, not reordering
        assert!(!is_pure_reordering("a\r\nb", "a\nb"));
        // Exact match is not reordering
        assert!(!is_pure_reordering("hello", "hello"));
        // Missing/extra/substituted chars must NOT trigger SetValue overwrite
        assert!(!is_pure_reordering("hell", "hello"));
        assert!(!is_pure_reordering("helloo", "hello"));
        assert!(!is_pure_reordering("hellx", "hello"));
    }
}
