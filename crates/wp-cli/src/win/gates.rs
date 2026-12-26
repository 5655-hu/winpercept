//! Pre-flight window gates (`UIPI` + input desktop `"Default"`, process name resolution)
//! and full **G1–G6** live target gates (identity/mutation, enabled/read-only, bounds/offscreen,
//! 5-point occlusion with Same-Window Overlay Guard + 4-level parent walk, and 2-sample stability).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
    DESKTOP_READOBJECTS, UOI_NAME,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCondition, IUIAutomationElement, IUIAutomationScrollItemPattern,
    IUIAutomationValuePattern, UIA_CustomControlTypeId, UIA_ScrollItemPatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::HiDpi::{
    LogicalToPhysicalPointForPerMonitorDPI, PhysicalToLogicalPointForPerMonitorDPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetWindowThreadProcessId, IsWindow, WindowFromPoint, GA_ROOT,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::evidence::Evidence;
use wp_core::identity::{fingerprint_score, is_destructive_label, ElementFingerprint};
use wp_core::protocol::{ActionKind, Rect};

/// G1 traversal ceilings kept >= `BudgetConfig::default()` (`16` / `2500` / `1200ms`) so
/// deep shadow-DOM controls seen by `observe` (e.g. `edge://extensions`) do not fail G1.
const G1_MAX_DEPTH: usize = 16;
const G1_MAX_CANDIDATES: usize = 2500;
const G1_TIMEOUT_MS: u64 = 1200;

/// Resolve the lowercase executable basename (e.g. `"notepad.exe"`) for `pid`.
/// Returns `""` on failure (e.g., `pid == 0` or `ERROR_ACCESS_DENIED` on elevated/PPL targets).
pub fn resolve_process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc_handle);
        if !ok || len == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        base.to_ascii_lowercase()
    }
}

unsafe fn query_process_integrity_rid(proc_handle: HANDLE) -> Result<u32, String> {
    let mut token = HANDLE::default();
    OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token)
        .map_err(|e| format!("OpenProcessToken failed: {e:?}"))?;

    let mut needed = 0u32;
    let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed);
    if needed == 0 {
        let _ = CloseHandle(token);
        return Err("GetTokenInformation(TokenIntegrityLevel) size=0".into());
    }

    let mut buf = vec![0u8; needed as usize];
    let res = GetTokenInformation(
        token,
        TokenIntegrityLevel,
        Some(buf.as_mut_ptr() as *mut _),
        needed,
        &mut needed,
    );
    let _ = CloseHandle(token);
    res.map_err(|e| format!("GetTokenInformation failed: {e:?}"))?;

    let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
    let sid = label.Label.Sid;
    let count_ptr = GetSidSubAuthorityCount(sid);
    if count_ptr.is_null() || *count_ptr == 0 {
        return Err("invalid integrity SID subauthority count".into());
    }
    let idx = (*count_ptr - 1) as u32;
    let rid_ptr = GetSidSubAuthority(sid, idx);
    if rid_ptr.is_null() {
        return Err("null integrity SID subauthority pointer".into());
    }
    Ok(*rid_ptr)
}

fn active_input_desktop_name() -> Result<String, String> {
    unsafe {
        let hdesk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
            .map_err(|e| format!("OpenInputDesktop failed: {e:?}"))?;

        let mut buf = [0u16; 256];
        let mut needed = 0u32;
        let res = GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut _),
            (buf.len() * std::mem::size_of::<u16>()) as u32,
            Some(&mut needed),
        );
        let _ = CloseDesktop(hdesk);
        res.map_err(|e| format!("GetUserObjectInformationW(UOI_NAME) failed: {e:?}"))?;

        let nul_pos = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..nul_pos]))
    }
}

/// Window-level **G2** gate: verifies active input desktop is `"Default"`, resolves `process_name`,
/// and checks target process integrity RID `<=` current process integrity RID (UIPI check).
/// Returns `(uipi_ok, desktop_name, process_name, detail)`.
pub fn check_window_gates(hwnd_raw: u64) -> Result<(bool, String, String, String), WpError> {
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return Err(WpError::new(
                ErrorCode::WindowNotFound,
                format!("window 0x{hwnd_raw:X} does not exist"),
            ));
        }
    }

    let (desktop_name, desktop_ok, desktop_detail) = match active_input_desktop_name() {
        Ok(name) => {
            let ok = name.eq_ignore_ascii_case("Default");
            let msg = if ok {
                "desktop=Default".to_string()
            } else {
                format!("active input desktop is '{name}' (expected 'Default')")
            };
            (name, ok, msg)
        }
        Err(err) => (
            "unknown".to_string(),
            false,
            format!("unable to inspect active input desktop (secure desktop/UAC?): {err}"),
        ),
    };

    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    let process_name = resolve_process_name(pid);

    let self_rid = unsafe { query_process_integrity_rid(GetCurrentProcess()) };
    let target_rid = if pid == 0 {
        Err("window pid is 0".to_string())
    } else {
        unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(proc_handle) => {
                    let r = query_process_integrity_rid(proc_handle);
                    let _ = CloseHandle(proc_handle);
                    r
                }
                Err(e) => Err(format!("OpenProcess(pid={pid}) denied: {e:?}")),
            }
        }
    };

    let (integrity_ok, integrity_detail) = match (self_rid, target_rid) {
        (Ok(s_rid), Ok(t_rid)) => {
            if t_rid <= s_rid {
                (
                    true,
                    format!("integrity_ok (target=0x{t_rid:X} <= self=0x{s_rid:X})"),
                )
            } else {
                (
                    false,
                    format!(
                        "UIPI elevation mismatch: target integrity 0x{t_rid:X} > self 0x{s_rid:X}"
                    ),
                )
            }
        }
        (_, Err(e)) => (false, format!("UIPI integrity check failed closed: {e}")),
        (Err(e), _) => (false, format!("self integrity query failed closed: {e}")),
    };

    let uipi_ok = desktop_ok && integrity_ok;
    let detail = format!("{desktop_detail}; {integrity_detail}");
    Ok((uipi_ok, desktop_name, process_name, detail))
}

struct LiveCandidate {
    elem: IUIAutomationElement,
    fp: ElementFingerprint,
    is_password: bool,
}

pub(crate) struct LiveTarget {
    pub elem: IUIAutomationElement,
}

fn collect_live_candidates(
    automation: &IUIAutomation,
    elem: &IUIAutomationElement,
    ctrl_cond: &IUIAutomationCondition,
    cache_req: &windows::Win32::UI::Accessibility::IUIAutomationCacheRequest,
    depth: usize,
    path: &str,
    start: Instant,
    out: &mut Vec<LiveCandidate>,
) {
    if depth > G1_MAX_DEPTH
        || out.len() >= G1_MAX_CANDIDATES
        || start.elapsed().as_millis() >= G1_TIMEOUT_MS as u128
    {
        return;
    }
    let raw = crate::win::read_cached_node(elem);
    let is_password = raw.is_password.as_known().copied().unwrap_or(false);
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
        is_password,
    });
    let c_role = unsafe { elem.CachedControlType().unwrap_or(UIA_CustomControlTypeId) };
    let children = crate::win::fetch_children_for_type(
        automation,
        elem,
        ctrl_cond,
        cache_req,
        c_role,
        depth,
        G1_TIMEOUT_MS,
        start,
    );
    for (i, c) in children.into_iter().enumerate() {
        let c_role = unsafe { c.CachedControlType().unwrap_or(UIA_CustomControlTypeId) };
        let child_path = format!("{path}/{}[{i}]", crate::win::control_type_name(c_role));
        collect_live_candidates(
            automation,
            &c,
            ctrl_cond,
            cache_req,
            depth + 1,
            &child_path,
            start,
            out,
        );
    }
}

/// **G1 (Identity & Freshness)**: resolves live UIA element from `target_fp`,
/// enforcing `DestructiveRebindForbidden` and `TargetMutated` checks.
pub(crate) fn find_live_element_g1(
    automation: &IUIAutomation,
    hwnd_raw: u64,
    target_fp: &ElementFingerprint,
) -> Result<LiveTarget, WpError> {
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    let session = crate::win::get_uia_session()?;
    let (cache_req, ctrl_cond) = (session.walk_cache_req, session.ctrl_cond);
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

    // Tier 1 fast-path: O(1) hit-test at the cached rect center for deep/large shadow-DOM trees
    // (e.g. `edge://extensions`) when `RuntimeId` matches exactly and belongs to `hwnd_raw`.
    let mut fast_hit: Option<LiveCandidate> = None;
    if let Some(target_rid) = target_fp.runtime_id.as_known() {
        if !target_rid.is_empty() && target_fp.rect.width() > 0 && target_fp.rect.height() > 0 {
            let (cx, cy) = target_fp.rect.center();
            let pt = POINT { x: cx, y: cy };
            let root_at_pt = unsafe {
                let w = WindowFromPoint(pt);
                if w.0.is_null() {
                    HWND(std::ptr::null_mut())
                } else {
                    GetAncestor(w, GA_ROOT)
                }
            };
            if root_at_pt.0 as usize as u64 == hwnd_raw {
                if let Ok(pt_elem) =
                    unsafe { automation.ElementFromPointBuildCache(pt, &cache_req) }
                {
                    let raw = crate::win::read_cached_node(&pt_elem);
                    if raw.runtime_id.as_known() == Some(target_rid) {
                        let is_password = raw.is_password.as_known().copied().unwrap_or(false);
                        fast_hit = Some(LiveCandidate {
                            elem: pt_elem,
                            fp: ElementFingerprint {
                                runtime_id: raw.runtime_id,
                                automation_id: raw.automation_id,
                                role: raw.role,
                                name: raw.name,
                                path: target_fp.path.clone(),
                                rect: raw.rect,
                            },
                            is_password,
                        });
                    }
                }
            }
        }
    }

    let mut candidates = Vec::new();
    let mut matched: Option<&LiveCandidate> = if fast_hit.is_some() {
        fast_hit.as_ref()
    } else {
        collect_live_candidates(
            automation,
            &root_elem,
            &ctrl_cond,
            &cache_req,
            0,
            "0",
            Instant::now(),
            &mut candidates,
        );
        None
    };

    // Tier 1: exact RuntimeId match.
    if matched.is_none() {
        if let Some(target_rid) = target_fp.runtime_id.as_known() {
            if !target_rid.is_empty() {
                let exact: Vec<&LiveCandidate> = candidates
                    .iter()
                    .filter(|c| c.fp.runtime_id.as_known() == Some(target_rid))
                    .collect();
                if exact.len() == 1 {
                    matched = Some(exact[0]);
                } else if exact.len() > 1 {
                    return Err(WpError::new(
                        ErrorCode::TargetAmbiguous,
                        "multiple live elements shared the same RuntimeId",
                    ));
                }
            }
        }
    }

    if matched.is_none() {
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

        matched = match scored.as_slice() {
            [] => {
                return Err(WpError::new(
                    ErrorCode::RefNotFound,
                    "target control no longer exists in live window",
                ));
            }
            [(_, c)] => Some(*c),
            [(top, first), (second, _), ..] if *top >= *second + 15 => Some(*first),
            _ => {
                return Err(WpError::new(
                    ErrorCode::TargetAmbiguous,
                    format!(
                        "ambiguous live control match ({} close candidates)",
                        scored.len()
                    ),
                ));
            }
        };
    }

    let c = matched.expect("matched candidate");

    // G1 TargetMutated check: role must not mutate; non-password name on non-text-entry
    // controls must not mutate unexpectedly.
    if c.fp.role != target_fp.role {
        return Err(WpError::new(
            ErrorCode::TargetMutated,
            format!(
                "target control role mutated from '{}' to '{}'",
                target_fp.role, c.fp.role
            ),
        ));
    }

    let is_text_entry_role = matches!(c.fp.role.as_str(), "edit" | "document");
    if !c.is_password && !is_text_entry_role {
        if let Some(expected_name) = target_fp.name.as_known() {
            let actual_name = c.fp.name.as_str();
            if expected_name != actual_name {
                return Err(WpError::new(
                    ErrorCode::TargetMutated,
                    format!(
                        "target control name mutated from '{}' to '{}'",
                        expected_name, actual_name
                    ),
                ));
            }
        }
    }

    Ok(LiveTarget {
        elem: c.elem.clone(),
    })
}

/// **G3 (State & Capability)**: verifies `CurrentIsEnabled` and `ValuePattern::CurrentIsReadOnly` (for `SetValue`).
pub(crate) fn check_gate_g3(
    elem: &IUIAutomationElement,
    action: &ActionKind,
) -> Result<(), WpError> {
    unsafe {
        if let Ok(enabled) = elem.CurrentIsEnabled() {
            if !enabled.as_bool() {
                return Err(WpError::new(
                    ErrorCode::ControlDisabled,
                    "target control is disabled (IsEnabled=false)",
                ));
            }
        }

        if matches!(
            action,
            ActionKind::SetValue { .. } | ActionKind::TypeText { .. }
        ) {
            if let Ok(unk) = elem.GetCurrentPattern(UIA_ValuePatternId) {
                if let Ok(val) = unk.cast::<IUIAutomationValuePattern>() {
                    if let Ok(ro) = val.CurrentIsReadOnly() {
                        if ro.as_bool() {
                            return Err(WpError::new(
                                ErrorCode::ControlReadOnly,
                                "target control is read-only (ValuePattern.IsReadOnly=true)",
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn sleep_check_takeover(ms: u64, takeover_flag: &AtomicBool) -> Result<(), WpError> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        if takeover_flag.load(Ordering::SeqCst) {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "aborted during gate wait: user takeover active",
            ));
        }
        let step = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(10));
        std::thread::sleep(step);
    }
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted during gate wait: user takeover active",
        ));
    }
    Ok(())
}

/// **G4 (Bounds & Reachability)**: checks `width >= 2 && height >= 2` (`ZeroBounds`);
/// if `IsOffscreen == true`, tries `ScrollItemPattern::ScrollIntoView()` once + `80ms` wait.
pub(crate) fn check_gate_g4(
    elem: &IUIAutomationElement,
    requires_pointer: bool,
    takeover_flag: &AtomicBool,
) -> Result<Rect, WpError> {
    let read_rect = || -> Rect {
        let r = unsafe { elem.CurrentBoundingRectangle().unwrap_or_default() };
        Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    };

    let mut rect = read_rect();
    if rect.width() < 2 || rect.height() < 2 {
        return Err(WpError::new(
            ErrorCode::ZeroBounds,
            format!(
                "target control has zero/degenerate bounds ({}x{})",
                rect.width(),
                rect.height()
            ),
        ));
    }

    let is_offscreen = unsafe {
        elem.CurrentIsOffscreen()
            .map(|b| b.as_bool())
            .unwrap_or(false)
    };
    if is_offscreen {
        if let Ok(unk) = unsafe { elem.GetCurrentPattern(UIA_ScrollItemPatternId) } {
            if let Ok(scroll_item) = unk.cast::<IUIAutomationScrollItemPattern>() {
                if unsafe { scroll_item.ScrollIntoView() }.is_ok() {
                    sleep_check_takeover(80, takeover_flag)?;
                    rect = read_rect();
                }
            }
        }
        if rect.width() < 2 || rect.height() < 2 {
            return Err(WpError::new(
                ErrorCode::ZeroBounds,
                "target control has zero bounds after ScrollIntoView",
            ));
        }
        let still_offscreen = unsafe {
            elem.CurrentIsOffscreen()
                .map(|b| b.as_bool())
                .unwrap_or(false)
        };
        if still_offscreen && requires_pointer {
            return Err(WpError::new(
                ErrorCode::TargetOccluded,
                "target control remains offscreen after ScrollIntoView",
            ));
        }
    }

    Ok(rect)
}

fn rect_within_tol(a: RECT, b: Rect, tol: i32) -> bool {
    (a.left - b.left).abs() <= tol
        && (a.top - b.top).abs() <= tol
        && (a.right - b.right).abs() <= tol
        && (a.bottom - b.bottom).abs() <= tol
}

unsafe fn elem_matches_fingerprint_cached(
    automation: &IUIAutomation,
    el: &IUIAutomationElement,
    cache_req: &windows::Win32::UI::Accessibility::IUIAutomationCacheRequest,
    target_fp: &ElementFingerprint,
    live_rect: Rect,
) -> bool {
    if let Some(target_rid) = target_fp.runtime_id.as_known() {
        if !target_rid.is_empty() {
            // Walk up to 4 parent levels via ControlViewWalker::GetParentElementBuildCache
            // so child labels/icons inside composite controls match the parent target.
            let walker = automation.ControlViewWalker().ok();
            let mut cur = el.clone();
            for level in 0..=4 {
                if let Evidence::Known(hit_rid) = crate::win::read_cached_runtime_id(&cur) {
                    if hit_rid == *target_rid {
                        return true;
                    }
                }
                if level == 4 {
                    break;
                }
                let Some(ref w) = walker else {
                    break;
                };
                match w.GetParentElementBuildCache(&cur, cache_req) {
                    Ok(parent) => cur = parent,
                    Err(_) => break,
                }
            }
            return false;
        }
    }

    // Fallback when RuntimeId is absent: require matching role, matching name/automation_id,
    // AND rect within ±4px of live_rect (never accept a smaller same-window occluding overlay).
    let hit_ct = el.CachedControlType().unwrap_or(UIA_CustomControlTypeId);
    let hit_role = crate::win::control_type_name(hit_ct);
    if hit_role != target_fp.role {
        return false;
    }

    let hit_rect = el.CachedBoundingRectangle().unwrap_or_default();
    if !rect_within_tol(hit_rect, live_rect, 4) {
        return false;
    }

    if let Some(expected_name) = target_fp.name.as_known() {
        let hit_name = el.CachedName().map(|b| b.to_string()).unwrap_or_default();
        if hit_name != *expected_name {
            return false;
        }
    }
    if let Some(expected_aid) = target_fp.automation_id.as_known() {
        let hit_aid = el
            .CachedAutomationId()
            .map(|b| b.to_string())
            .unwrap_or_default();
        if hit_aid != *expected_aid {
            return false;
        }
    }
    true
}

pub(crate) unsafe fn is_hud_overlay_hwnd(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut buf = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut buf);
    if len <= 0 {
        return false;
    }
    let cls = String::from_utf16_lossy(&buf[..len as usize]);
    cls == "WinPerceptHudOverlay"
}

unsafe fn is_hud_overlay_element_cached(
    automation: &IUIAutomation,
    el: &IUIAutomationElement,
    cache_req: &windows::Win32::UI::Accessibility::IUIAutomationCacheRequest,
) -> bool {
    let walker = automation.ControlViewWalker().ok();
    let mut cur = el.clone();
    for level in 0..=4 {
        if let Ok(cls) = cur.CachedClassName() {
            if cls.to_string() == "WinPerceptHudOverlay" {
                return true;
            }
        }
        if level == 4 {
            break;
        }
        let Some(ref w) = walker else {
            break;
        };
        match w.GetParentElementBuildCache(&cur, cache_req) {
            Ok(parent) => cur = parent,
            Err(_) => break,
        }
    }
    false
}

/// **G5 (Occlusion & 5-pt Hit-Test + Same-Window Overlay Guard)** with full `ElementFingerprint`.
pub(crate) fn check_gate_g5(
    automation: &IUIAutomation,
    target_hwnd_raw: u64,
    target_fp: &ElementFingerprint,
    live_rect: Rect,
) -> Result<(), WpError> {
    let target_hwnd = HWND(target_hwnd_raw as usize as *mut _);
    let w = live_rect.width().max(1);
    let h = live_rect.height().max(1);
    let pts = [
        POINT {
            x: live_rect.left + w / 2,
            y: live_rect.top + h / 2,
        },
        POINT {
            x: live_rect.left + w / 4,
            y: live_rect.top + h / 4,
        },
        POINT {
            x: live_rect.left + (3 * w) / 4,
            y: live_rect.top + h / 4,
        },
        POINT {
            x: live_rect.left + w / 4,
            y: live_rect.top + (3 * h) / 4,
        },
        POINT {
            x: live_rect.left + (3 * w) / 4,
            y: live_rect.top + (3 * h) / 4,
        },
    ];

    let g5_cache_req = crate::win::get_uia_session()?.g5_cache_req;
    let mut hwnd_matches = 0usize;
    let mut uia_matches = 0usize;
    let mut center_hwnd_ok = false;
    let mut center_uia_ok = false;
    let mut occluder_desc: Option<String> = None;

    unsafe {
        let target_root = GetAncestor(target_hwnd, GA_ROOT);
        for (idx, &pt) in pts.iter().enumerate() {
            let hit_hwnd = WindowFromPoint(pt);
            let hit_root = GetAncestor(hit_hwnd, GA_ROOT);
            let hwnd_ok = hit_hwnd == target_hwnd
                || hit_root == target_root
                || is_hud_overlay_hwnd(hit_hwnd)
                || is_hud_overlay_hwnd(hit_root);
            if hwnd_ok {
                hwnd_matches += 1;
                if idx == 0 {
                    center_hwnd_ok = true;
                }
            } else if occluder_desc.is_none() {
                if let Ok(occ) = crate::win::inspect_hwnd(hit_root) {
                    occluder_desc =
                        Some(format!("window \"{}\" ({})", occ.title, occ.process_name));
                }
            }

            let mut uia_ok = false;
            if let Ok(el) = automation.ElementFromPointBuildCache(pt, &g5_cache_req) {
                if is_hud_overlay_element_cached(automation, &el, &g5_cache_req)
                    || elem_matches_fingerprint_cached(
                        automation,
                        &el,
                        &g5_cache_req,
                        target_fp,
                        live_rect,
                    )
                {
                    uia_ok = true;
                } else if occluder_desc.is_none() {
                    let hit_ct = el.CachedControlType().unwrap_or(UIA_CustomControlTypeId);
                    let hit_role = crate::win::control_type_name(hit_ct);
                    let hit_name = el.CachedName().map(|b| b.to_string()).unwrap_or_default();
                    let hit_aid = el
                        .CachedAutomationId()
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    occluder_desc = Some(format!(
                        "same_window_occluder {hit_role} name=\"{hit_name}\" id={hit_aid}"
                    ));
                }
            }
            if uia_ok {
                uia_matches += 1;
                if idx == 0 {
                    center_uia_ok = true;
                }
            }
        }
    }

    if !center_hwnd_ok || !center_uia_ok || hwnd_matches < 5 || uia_matches < 4 {
        return Err(WpError::new(
            ErrorCode::TargetOccluded,
            format!(
                "5-pt G5 occlusion check failed (center_hwnd={center_hwnd_ok}, center_uia={center_uia_ok}, hwnd={hwnd_matches}/5, uia={uia_matches}/5, occluder={occluder_desc:?})"
            ),
        ));
    }
    Ok(())
}

/// Public 5-point hit-test helper for `WorkerRequest::HitTest5Pt` with Same-Window Overlay Guard.
pub fn hit_test_5pt(
    target_hwnd_raw: u64,
    r: Rect,
    expected_name: Option<&str>,
) -> Result<(usize, usize, Option<String>, i32, i32), WpError> {
    let target_hwnd = HWND(target_hwnd_raw as usize as *mut _);
    let session = crate::win::get_uia_session()?;
    let automation = session.automation;
    let g5_cache_req = session.g5_cache_req;
    let w = r.width().max(1);
    let h = r.height().max(1);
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
    let mut occluder_title: Option<String> = None;
    let mut max_drift_x = 0i32;
    let mut max_drift_y = 0i32;

    unsafe {
        let target_root = GetAncestor(target_hwnd, GA_ROOT);
        for &pt in &pts {
            let hit_hwnd = WindowFromPoint(pt);
            let hit_root = GetAncestor(hit_hwnd, GA_ROOT);
            if hit_hwnd == target_hwnd
                || hit_root == target_root
                || is_hud_overlay_hwnd(hit_hwnd)
                || is_hud_overlay_hwnd(hit_root)
            {
                hwnd_matches += 1;
            } else if occluder_title.is_none() {
                if let Ok(occ) = crate::win::inspect_hwnd(hit_root) {
                    occluder_title = Some(occ.title);
                }
            }

            if let Ok(el) = automation.ElementFromPointBuildCache(pt, &g5_cache_req) {
                if is_hud_overlay_element_cached(&automation, &el, &g5_cache_req) {
                    uia_matches += 1;
                } else {
                    let hit_rect = el.CachedBoundingRectangle().unwrap_or_default();
                    let hit_name = el.CachedName().map(|b| b.to_string()).unwrap_or_default();
                    let same_bounds = rect_within_tol(hit_rect, r, 4);
                    let name_ok = expected_name
                        .map(|en| !en.is_empty() && hit_name == en)
                        .unwrap_or(false);
                    if same_bounds && (expected_name.is_none() || name_ok || hit_name.is_empty())
                        || (name_ok && hit_rect.right > hit_rect.left)
                    {
                        uia_matches += 1;
                    } else if occluder_title.is_none() && !hit_name.is_empty() {
                        occluder_title = Some(hit_name);
                    }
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

    Ok((
        hwnd_matches,
        uia_matches,
        occluder_title,
        max_drift_x,
        max_drift_y,
    ))
}

const G6_SAMPLE_INTERVAL_MS: u64 = 20;
const G6_SAMPLE_STEPS: usize = 3;
const G6_MAX_DRIFT_PX: i32 = 2;

fn max_rect_drift(a: Rect, b: Rect) -> i32 {
    (a.left - b.left)
        .abs()
        .max((a.top - b.top).abs())
        .max((a.right - b.right).abs())
        .max((a.bottom - b.bottom).abs())
}

fn verify_g6_stability_with<S, F>(
    initial_rect: Rect,
    mut sleep_fn: S,
    mut sample_fn: F,
) -> Result<Rect, WpError>
where
    S: FnMut(u64) -> Result<(), WpError>,
    F: FnMut() -> Rect,
{
    let total_ms = G6_SAMPLE_INTERVAL_MS * G6_SAMPLE_STEPS as u64;
    let check_sample = |rect: Rect, elapsed_ms: u64| -> Result<(), WpError> {
        let max_drift = max_rect_drift(rect, initial_rect);
        if max_drift > G6_MAX_DRIFT_PX {
            return Err(WpError::new(
                ErrorCode::TargetUnstable,
                format!(
                    "target control geometry drifted {max_drift}px (>{G6_MAX_DRIFT_PX}px) within {elapsed_ms}ms/{total_ms}ms stability window"
                ),
            ));
        }
        Ok(())
    };

    // Sample immediately (catches drift that occurred during G5 with zero extra sleep).
    let mut latest = sample_fn();
    check_sample(latest, 0)?;

    // Multi-sample across 60ms (3x20ms) so timer jitter (>40ms tick) or fast oscillations
    // that wrap back to initial_rect cannot bypass G6.
    for step in 1..=G6_SAMPLE_STEPS {
        sleep_fn(G6_SAMPLE_INTERVAL_MS)?;
        latest = sample_fn();
        check_sample(latest, G6_SAMPLE_INTERVAL_MS * step as u64)?;
    }

    Ok(latest)
}

/// **G6 (Multi-Sample Geometry Stability)**: if watched HWND saw `LOCATIONCHANGE` within `200ms`
/// OR is unwatched, samples `CurrentBoundingRectangle` immediately and every `20ms` over a `60ms`
/// window; refuses `> 2px` drift with `TargetUnstable`.
pub(crate) fn check_gate_g6(
    elem: &IUIAutomationElement,
    initial_rect: Rect,
    needs_stability_check: bool,
    takeover_flag: &AtomicBool,
) -> Result<Rect, WpError> {
    if !needs_stability_check {
        return Ok(initial_rect);
    }

    verify_g6_stability_with(
        initial_rect,
        |ms| sleep_check_takeover(ms, takeover_flag),
        || {
            let r = unsafe { elem.CurrentBoundingRectangle().unwrap_or_default() };
            Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_at(left: i32) -> Rect {
        Rect {
            left,
            top: 70,
            right: left + 150,
            bottom: 108,
        }
    }

    #[test]
    fn g6_accepts_stable_and_small_jitter() {
        let mut samples = [rect_at(635), rect_at(636), rect_at(637), rect_at(635)].into_iter();
        let mut sleeps = Vec::new();
        let got = verify_g6_stability_with(
            rect_at(635),
            |ms| {
                sleeps.push(ms);
                Ok(())
            },
            || samples.next().expect("sample"),
        )
        .expect("<=2px drift should pass");
        assert_eq!(got, rect_at(635));
        assert_eq!(sleeps, vec![20, 20, 20]);
    }

    #[test]
    fn g6_rejects_immediate_drift_without_sleeping() {
        let mut slept = false;
        let err = verify_g6_stability_with(
            rect_at(635),
            |_| {
                slept = true;
                Ok(())
            },
            || rect_at(647),
        )
        .expect_err("drift before sleep must refuse");
        assert_eq!(err.code, ErrorCode::TargetUnstable);
        assert!(!slept);
    }

    #[test]
    fn g6_rejects_midpoint_oscillation_that_returns_to_start() {
        let mut samples = [rect_at(635), rect_at(647), rect_at(635), rect_at(635)].into_iter();
        let mut sleeps = Vec::new();
        let err = verify_g6_stability_with(
            rect_at(635),
            |ms| {
                sleeps.push(ms);
                Ok(())
            },
            || samples.next().expect("sample"),
        )
        .expect_err("midpoint drift must refuse even if endpoint matches");
        assert_eq!(err.code, ErrorCode::TargetUnstable);
        assert_eq!(sleeps, vec![20]);
    }

    #[test]
    fn g6_rejects_late_drift_on_final_sample() {
        let mut samples = [rect_at(635), rect_at(635), rect_at(635), rect_at(645)].into_iter();
        let mut sleeps = Vec::new();
        let err = verify_g6_stability_with(
            rect_at(635),
            |ms| {
                sleeps.push(ms);
                Ok(())
            },
            || samples.next().expect("sample"),
        )
        .expect_err("late drift at 60ms must refuse");
        assert_eq!(err.code, ErrorCode::TargetUnstable);
        assert_eq!(sleeps, vec![20, 20, 20]);
    }

    #[test]
    fn g1_limits_cover_default_observe_budget() {
        let budget = wp_core::protocol::BudgetConfig::default();
        assert!(G1_MAX_DEPTH >= budget.max_depth);
        assert!(G1_MAX_CANDIDATES >= budget.max_visited);
        assert!(G1_TIMEOUT_MS >= budget.timeout_ms);
    }
}
