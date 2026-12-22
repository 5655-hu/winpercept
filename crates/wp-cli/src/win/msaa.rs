//! Stage 4 legacy `MSAA` (`IAccessible`) fallback tree walker.
//!
//! Triggered automatically only when `enable_msaa_fallback = true` and UIA3 either fails
//! or returns a very sparse tree (`visited <= 3`). Maps `ROLE_SYSTEM_*` IDs to canonical
//! UIA role names, redacts `STATE_SYSTEM_PROTECTED` password values, and enforces hard
//! node/depth/timeout/takeover budgets.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows::core::{Interface, BSTR, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{
    AccessibleChildren, AccessibleObjectFromWindow, IAccessible,
};
use windows::Win32::UI::WindowsAndMessaging::OBJID_CLIENT;
use wp_core::error::{ErrorCode, WpError};
use wp_core::evidence::Evidence;
use wp_core::protocol::{RawNode, Rect};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

const CHILDID_SELF: i32 = 0;
const STATE_SYSTEM_UNAVAILABLE: i32 = 0x0000_0001;
const STATE_SYSTEM_INVISIBLE: i32 = 0x0000_8000;
const STATE_SYSTEM_OFFSCREEN: i32 = 0x0001_0000;
const STATE_SYSTEM_FOCUSABLE: i32 = 0x0010_0000;
const STATE_SYSTEM_PROTECTED: i32 = 0x2000_0000;

/// Map Win32 MSAA `ROLE_SYSTEM_*` constants to canonical lowercase UIA role names.
pub fn map_msaa_role(role_id: i32) -> &'static str {
    match role_id {
        0x02 => "titlebar",
        0x03 => "scrollbar",
        0x09 => "window",
        0x0A => "pane",
        0x0B => "menubar",
        0x0C => "menuitem",
        0x0E => "tooltip",
        0x0F => "document",
        0x10 => "pane",
        0x12 => "dialog",
        0x14 => "group",
        0x16 => "toolbar",
        0x17 => "statusbar",
        0x18 => "table",
        0x19 => "header",
        0x1A => "headeritem",
        0x1C => "dataitem",
        0x1E => "hyperlink",
        0x21 => "list",
        0x22 => "listitem",
        0x23 => "tree",
        0x24 => "treeitem",
        0x25 => "tabitem",
        0x28 => "image",
        0x29 => "text",
        0x2A => "edit",
        0x2B => "button",
        0x2C => "checkbox",
        0x2D => "radiobutton",
        0x2E => "combobox",
        0x30 => "progressbar",
        0x33 => "slider",
        0x3C => "tab",
        _ => "custom",
    }
}

fn child_var(child_id: i32) -> VARIANT {
    VARIANT::from(child_id)
}

fn var_as_i32(v: &VARIANT) -> Option<i32> {
    i32::try_from(v).ok()
}

fn sanitize_msaa_text(raw: &str) -> String {
    scrub_secrets(&strip_invisible_chars(raw.trim()))
}

unsafe fn read_msaa_node(acc: &IAccessible, child_id: i32) -> RawNode {
    let cid = child_var(child_id);
    let role_id = acc
        .get_accRole(&cid)
        .ok()
        .and_then(|v| var_as_i32(&v))
        .unwrap_or(0);
    let role = map_msaa_role(role_id).to_string();

    let state = acc
        .get_accState(&cid)
        .ok()
        .and_then(|v| var_as_i32(&v))
        .unwrap_or(0);
    let is_password = (state & STATE_SYSTEM_PROTECTED) != 0;
    let is_enabled = (state & STATE_SYSTEM_UNAVAILABLE) == 0;
    let is_offscreen = (state & (STATE_SYSTEM_INVISIBLE | STATE_SYSTEM_OFFSCREEN)) != 0;
    let is_focusable = (state & STATE_SYSTEM_FOCUSABLE) != 0;

    let name = acc
        .get_accName(&cid)
        .ok()
        .map(|b: BSTR| sanitize_msaa_text(&b.to_string()))
        .filter(|s| !s.is_empty())
        .map(Evidence::from_string)
        .unwrap_or(Evidence::Absent);

    let value = if is_password {
        Evidence::Absent
    } else {
        acc.get_accValue(&cid)
            .ok()
            .map(|b: BSTR| sanitize_msaa_text(&b.to_string()))
            .filter(|s| !s.is_empty())
            .map(Evidence::from_string)
            .unwrap_or(Evidence::Absent)
    };

    let (mut left, mut top, mut width, mut height) = (0i32, 0i32, 0i32, 0i32);
    let rect = if acc
        .accLocation(&mut left, &mut top, &mut width, &mut height, &cid)
        .is_ok()
        && width > 0
        && height > 0
    {
        Rect {
            left,
            top,
            right: left.saturating_add(width),
            bottom: top.saturating_add(height),
        }
    } else {
        Rect::default()
    };

    RawNode {
        runtime_id: Evidence::Absent,
        role,
        name,
        automation_id: Evidence::Absent,
        class_name: Evidence::Absent,
        value,
        toggle_state: Evidence::Absent,
        is_enabled: Evidence::known(is_enabled),
        is_offscreen: Evidence::known(is_offscreen),
        is_focusable: Evidence::known(is_focusable),
        is_password: Evidence::known(is_password),
        rect,
        children: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn walk_msaa_subtree(
    acc: &IAccessible,
    child_id: i32,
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
            "MSAA walk aborted by user takeover",
        ));
    }
    *visited += 1;
    let mut node = read_msaa_node(acc, child_id);
    if child_id != CHILDID_SELF || depth >= max_depth || *visited >= max_visited {
        return Ok(node);
    }
    if start.elapsed().as_millis() as u64 >= timeout_ms {
        *timed_out = true;
        return Ok(node);
    }

    let count = acc.accChildCount().unwrap_or(0).clamp(0, 200);
    if count <= 0 {
        return Ok(node);
    }
    let mut children = vec![VARIANT::default(); count as usize];
    let mut obtained = 0i32;
    if AccessibleChildren(acc, 0, &mut children, &mut obtained).is_err() {
        return Ok(node);
    }

    for item in children.into_iter().take(obtained.max(0) as usize) {
        if takeover_flag.load(Ordering::Acquire) {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "MSAA walk aborted by user takeover",
            ));
        }
        if *visited >= max_visited {
            break;
        }
        if start.elapsed().as_millis() as u64 >= timeout_ms {
            *timed_out = true;
            break;
        }
        if let Ok(child_disp) = windows::Win32::System::Com::IDispatch::try_from(&item) {
            if let Ok(child_acc) = child_disp.cast::<IAccessible>() {
                node.children.push(walk_msaa_subtree(
                    &child_acc,
                    CHILDID_SELF,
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
        } else if let Some(cid) = var_as_i32(&item) {
            if cid > 0 {
                *visited += 1;
                node.children.push(read_msaa_node(acc, cid));
            }
        }
    }
    Ok(node)
}

/// Walk `hwnd`'s legacy `MSAA` (`OBJID_CLIENT`) accessibility tree within hard budgets.
pub fn walk_window_msaa(
    hwnd: HWND,
    max_visited: usize,
    max_depth: usize,
    timeout_ms: u64,
    takeover_flag: &AtomicBool,
) -> Result<(RawNode, usize, bool), WpError> {
    if takeover_flag.load(Ordering::Acquire) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "MSAA walk aborted by user takeover",
        ));
    }
    let start = Instant::now();
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        AccessibleObjectFromWindow(hwnd, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut ptr)
    };
    if hr.is_err() || ptr.is_null() {
        return Err(WpError::new(
            ErrorCode::WindowNotFound,
            format!("AccessibleObjectFromWindow(OBJID_CLIENT) failed: {hr:?}"),
        ));
    }
    let acc: IAccessible = unsafe { IAccessible::from_raw(ptr) };
    let mut visited = 0usize;
    let mut timed_out = false;
    let root = unsafe {
        walk_msaa_subtree(
            &acc,
            CHILDID_SELF,
            0,
            max_visited.max(1),
            max_depth.min(12),
            timeout_ms.max(50),
            start,
            &mut visited,
            &mut timed_out,
            takeover_flag,
        )?
    };
    Ok((root, visited, timed_out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msaa_role_mapping_and_secret_scrubbing() {
        assert_eq!(map_msaa_role(0x2B), "button");
        assert_eq!(map_msaa_role(0x2A), "edit");
        assert_eq!(map_msaa_role(0x22), "listitem");
        assert_eq!(map_msaa_role(0x24), "treeitem");
        assert_eq!(map_msaa_role(0x999), "custom");
        assert_eq!(
            sanitize_msaa_text("  token=sk-test1234567890abcdefghijklmnop  "),
            "token=[REDACTED:SECRET]"
        );
    }
}
