//! Native Win32 keyboard (`type_text`, `hotkey`), drag/stroke (`drag`), and window-level
//! close (`window_close`, `close_tab`) execution helpers with RAII modifier/button cleanup
//! and fail-closed foreground/occlusion/takeover guards.

use super::{events, read_window_title, ActionExecResult};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Accessibility::{IUIAutomationWindowPattern, UIA_WindowPatternId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    IsWindowEnabled, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetLastActivePopup, GetSystemMetrics, IsWindow, PostMessageW,
    SetForegroundWindow, WindowFromPoint, GA_ROOT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_CLOSE,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::hotkey::{parse_hotkey, ParsedHotkey};
use wp_core::protocol::{EffectWitness, MouseButton, Point, WindowActionKind, WitnessConfidence};
use wp_core::takeover::{
    ModifierTracker, MOD_LALT, MOD_LCTRL, MOD_LSHIFT, MOD_LWIN, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
};

const VK_LWIN: u16 = 0x5B;
const VK_RETURN: u16 = 0x0D;
const VK_TAB: u16 = 0x09;
const VK_BACK: u16 = 0x08;
const VK_A: u16 = 0x41;

fn make_vk_ext_input(vk: u16, extended: bool, key_up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_vk_ext(vk: u16, extended: bool, key_up: bool) {
    let inp = [make_vk_ext_input(vk, extended, key_up)];
    unsafe {
        let _ = SendInput(&inp, std::mem::size_of::<INPUT>() as i32);
    }
}

fn normalize_virtual_point(x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let norm_x = (((x - vx) as f64 * 65535.0) / (vw - 1).max(1) as f64).round() as i32;
        let norm_y = (((y - vy) as f64 * 65535.0) / (vh - 1).max(1) as f64).round() as i32;
        (norm_x, norm_y)
    }
}

fn make_mouse_abs(
    norm_x: i32,
    norm_y: i32,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: norm_x,
                dy: norm_y,
                mouseData: 0,
                dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn sleep_takeover_aware(ms: u64, takeover_flag: &AtomicBool) -> Result<(), WpError> {
    if ms == 0 {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        if takeover_flag.load(Ordering::SeqCst) {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "aborted mid-action: user takeover active",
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
            "aborted mid-action: user takeover active",
        ));
    }
    Ok(())
}

/// Ensure `hwnd_raw` is the foreground root window before sending keyboard or focus-sensitive input.
/// Returns `Ok(true)` if `SetForegroundWindow` was called to activate it, `Ok(false)` if already active.
pub(crate) fn ensure_window_foreground(
    hwnd_raw: u64,
    allow_activate: bool,
) -> Result<bool, WpError> {
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return Err(WpError::new(
                ErrorCode::WindowNotFound,
                format!("target window 0x{hwnd_raw:x} no longer exists"),
            ));
        }
        let target_root = GetAncestor(hwnd, GA_ROOT);
        let fg_root = GetAncestor(GetForegroundWindow(), GA_ROOT);
        if fg_root == target_root {
            return Ok(false);
        }
        if !allow_activate {
            return Err(WpError::new(
                ErrorCode::TargetOccluded,
                "target window is not foreground; activate it before keyboard/drag input",
            ));
        }
        let _ = SetForegroundWindow(target_root);
        std::thread::sleep(Duration::from_millis(30));
        let fg_after = GetAncestor(GetForegroundWindow(), GA_ROOT);
        if fg_after != target_root {
            return Err(WpError::new(
                ErrorCode::TargetOccluded,
                "failed to bring target window to foreground before input",
            ));
        }
        Ok(true)
    }
}

/// Verify a screen coordinate hits `hwnd_raw` (its root window or WinPercept HUD overlay).
pub(crate) fn check_point_belongs_to_window(hwnd_raw: u64, pt: Point) -> Result<(), WpError> {
    let target_hwnd = HWND(hwnd_raw as usize as *mut _);
    unsafe {
        if !IsWindow(target_hwnd).as_bool() {
            return Err(WpError::new(
                ErrorCode::WindowNotFound,
                format!("target window 0x{hwnd_raw:x} no longer exists"),
            ));
        }
        let target_root = GetAncestor(target_hwnd, GA_ROOT);
        let hit = WindowFromPoint(POINT { x: pt.x, y: pt.y });
        let hit_root = GetAncestor(hit, GA_ROOT);
        if hit == target_hwnd
            || hit_root == target_root
            || super::gates::is_hud_overlay_hwnd(hit)
            || super::gates::is_hud_overlay_hwnd(hit_root)
        {
            return Ok(());
        }
        let occ = super::inspect_hwnd(hit_root)
            .map(|w| format!("window \"{}\" ({})", w.title, w.process_name))
            .unwrap_or_else(|_| format!("hwnd=0x{:X}", hit_root.0 as usize));
        Err(WpError::new(
            ErrorCode::TargetOccluded,
            format!("drag start point ({},{}) is occluded by {occ}", pt.x, pt.y),
        ))
    }
}

/// Inject Unicode text via `KEYEVENTF_UNICODE` (translating `\r\n`/`\n` -> `VK_RETURN`, `\t` -> `VK_TAB`).
/// Never echoes typed text into error messages or logs.
pub(crate) fn send_unicode_text(
    text: &str,
    clear_first: bool,
    takeover_flag: &AtomicBool,
    modifier_tracker: &ModifierTracker,
) -> Result<(), WpError> {
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before type_text SendInput: user takeover active",
        ));
    }

    if clear_first {
        let mod_guard = modifier_tracker.scoped_with_release(MOD_LCTRL, |bits| {
            if (bits & MOD_LCTRL) != 0 {
                send_vk_ext(VK_LCONTROL, false, true);
            }
        });
        let ctrl_a = [
            make_vk_ext_input(VK_LCONTROL, false, false),
            make_vk_ext_input(VK_A, false, false),
            make_vk_ext_input(VK_A, false, true),
            make_vk_ext_input(VK_LCONTROL, false, true),
        ];
        let sent = unsafe { SendInput(&ctrl_a, std::mem::size_of::<INPUT>() as i32) };
        if sent != ctrl_a.len() as u32 {
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                format!(
                    "SendInput Ctrl+A injected {sent}/{} events (possible UIPI block)",
                    ctrl_a.len()
                ),
            ));
        }
        mod_guard.disarm();
        // Give modern WinUI3 / RichEdit editors a brief moment to apply selection before replacement text.
        sleep_takeover_aware(15, takeover_flag)?;

        if text.is_empty() {
            if takeover_flag.load(Ordering::SeqCst) {
                return Err(WpError::new(
                    ErrorCode::UserTakeoverActive,
                    "aborted before Backspace SendInput: user takeover active",
                ));
            }
            let clear = [
                make_vk_ext_input(VK_BACK, false, false),
                make_vk_ext_input(VK_BACK, false, true),
            ];
            let sent = unsafe { SendInput(&clear, std::mem::size_of::<INPUT>() as i32) };
            if sent != clear.len() as u32 {
                return Err(WpError::new(
                    ErrorCode::UipiAccessDenied,
                    "SendInput Backspace failed (possible UIPI block)",
                ));
            }
            return Ok(());
        }
    }

    if text.is_empty() {
        return Ok(());
    }

    // Build chunks of at most 64 INPUT events (~32 chars) while normalizing newlines/tabs.
    let mut chunk: Vec<INPUT> = Vec::with_capacity(64);
    let flush = |buf: &mut Vec<INPUT>, flag: &AtomicBool| -> Result<(), WpError> {
        if buf.is_empty() {
            return Ok(());
        }
        if flag.load(Ordering::SeqCst) {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "aborted mid-typing: user takeover active",
            ));
        }
        let sent = unsafe { SendInput(buf, std::mem::size_of::<INPUT>() as i32) };
        if sent != buf.len() as u32 {
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                format!(
                    "SendInput type_text injected {sent}/{} events (possible UIPI block)",
                    buf.len()
                ),
            ));
        }
        buf.clear();
        Ok(())
    };

    let mut chars = text.chars().peekable();
    let mut utf16_buf = [0u16; 2];
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            chunk.push(make_vk_ext_input(VK_RETURN, false, false));
            chunk.push(make_vk_ext_input(VK_RETURN, false, true));
        } else if ch == '\n' {
            chunk.push(make_vk_ext_input(VK_RETURN, false, false));
            chunk.push(make_vk_ext_input(VK_RETURN, false, true));
        } else if ch == '\t' {
            chunk.push(make_vk_ext_input(VK_TAB, false, false));
            chunk.push(make_vk_ext_input(VK_TAB, false, true));
        } else {
            for unit in ch.encode_utf16(&mut utf16_buf).iter().copied() {
                chunk.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
                chunk.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
        }
        if chunk.len() >= 60 {
            flush(&mut chunk, takeover_flag)?;
        }
    }
    flush(&mut chunk, takeover_flag)?;
    Ok(())
}

/// Send a validated keyboard chord atomically with RAII modifier release protection.
pub(crate) fn send_hotkey(
    parsed: &ParsedHotkey,
    takeover_flag: &AtomicBool,
    modifier_tracker: &ModifierTracker,
) -> Result<(), WpError> {
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before hotkey SendInput: user takeover active",
        ));
    }

    let mut mods: Vec<(u32, u16, bool)> = Vec::with_capacity(4);
    let mut mod_mask = 0u32;
    if parsed.ctrl {
        mods.push((MOD_LCTRL, VK_LCONTROL, false));
        mod_mask |= MOD_LCTRL;
    }
    if parsed.alt {
        mods.push((MOD_LALT, VK_LMENU, false));
        mod_mask |= MOD_LALT;
    }
    if parsed.shift {
        mods.push((MOD_LSHIFT, VK_LSHIFT, false));
        mod_mask |= MOD_LSHIFT;
    }
    if parsed.win {
        mods.push((MOD_LWIN, VK_LWIN, true));
        mod_mask |= MOD_LWIN;
    }

    let mod_guard = modifier_tracker.scoped_with_release(mod_mask, |bits| {
        for &(bit, vk, ext) in mods.iter().rev() {
            if (bits & bit) != 0 {
                send_vk_ext(vk, ext, true);
            }
        }
    });

    let mut inputs: Vec<INPUT> = Vec::with_capacity(mods.len() * 2 + 2);
    for &(_, vk, ext) in &mods {
        inputs.push(make_vk_ext_input(vk, ext, false));
    }
    inputs.push(make_vk_ext_input(parsed.key.vk, parsed.key.extended, false));
    inputs.push(make_vk_ext_input(parsed.key.vk, parsed.key.extended, true));
    for &(_, vk, ext) in mods.iter().rev() {
        inputs.push(make_vk_ext_input(vk, ext, true));
    }

    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        return Err(WpError::new(
            ErrorCode::UipiAccessDenied,
            format!(
                "SendInput hotkey '{}' injected {sent}/{} events (possible UIPI block)",
                parsed.canonical,
                inputs.len()
            ),
        ));
    }
    mod_guard.disarm();
    Ok(())
}

struct MouseButtonGuard {
    down_sent: bool,
    up_sent: bool,
    last_norm_x: i32,
    last_norm_y: i32,
    up_flag: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
}

impl MouseButtonGuard {
    fn release(&mut self) -> Result<(), WpError> {
        if self.down_sent && !self.up_sent {
            self.up_sent = true;
            let inp = [make_mouse_abs(
                self.last_norm_x,
                self.last_norm_y,
                self.up_flag,
            )];
            let sent = unsafe { SendInput(&inp, std::mem::size_of::<INPUT>() as i32) };
            if sent != 1 {
                return Err(WpError::new(
                    ErrorCode::UipiAccessDenied,
                    "SendInput mouse-up failed (possible UIPI block)",
                ));
            }
        }
        Ok(())
    }
}

impl Drop for MouseButtonGuard {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// Execute a multi-point physical mouse drag/stroke with guaranteed button release on abort/error.
pub(crate) fn send_drag_path(
    hwnd_raw: u64,
    points: &[Point],
    button: MouseButton,
    step_ms: Option<u64>,
    hold_ms: Option<u64>,
    focus_first: bool,
    takeover_flag: &AtomicBool,
) -> Result<bool, WpError> {
    if points.len() < 2 || points.len() > 256 {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("drag requires 2..=256 points (got {})", points.len()),
        ));
    }
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before drag SendInput: user takeover active",
        ));
    }

    let focus_activated = if focus_first {
        ensure_window_foreground(hwnd_raw, true)?
    } else {
        false
    };

    check_point_belongs_to_window(hwnd_raw, points[0])?;

    let (down_flag, up_flag) = match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    };

    let (nx0, ny0) = normalize_virtual_point(points[0].x, points[0].y);
    let mut guard = MouseButtonGuard {
        down_sent: false,
        up_sent: false,
        last_norm_x: nx0,
        last_norm_y: ny0,
        up_flag,
    };

    let start_inputs = [
        make_mouse_abs(nx0, ny0, MOUSEEVENTF_MOVE),
        make_mouse_abs(nx0, ny0, down_flag),
    ];
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before drag mouse-down: user takeover active",
        ));
    }
    let sent_start = unsafe { SendInput(&start_inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent_start != start_inputs.len() as u32 {
        return Err(WpError::new(
            ErrorCode::UipiAccessDenied,
            format!(
                "SendInput drag start injected {sent_start}/{} events (possible UIPI block)",
                start_inputs.len()
            ),
        ));
    }
    guard.down_sent = true;

    let hold = hold_ms.unwrap_or(0).clamp(0, 500);
    sleep_takeover_aware(hold, takeover_flag)?;

    let step_delay = step_ms.unwrap_or(12).clamp(0, 200);
    for (idx, pt) in points[1..].iter().enumerate() {
        if takeover_flag.load(Ordering::SeqCst) {
            let _ = guard.release();
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "aborted mid-drag: user takeover active (mouse button released)",
            ));
        }
        let (nx, ny) = normalize_virtual_point(pt.x, pt.y);
        guard.last_norm_x = nx;
        guard.last_norm_y = ny;
        let mv = [make_mouse_abs(nx, ny, MOUSEEVENTF_MOVE)];
        let sent_mv = unsafe { SendInput(&mv, std::mem::size_of::<INPUT>() as i32) };
        if sent_mv != 1 {
            let _ = guard.release();
            return Err(WpError::new(
                ErrorCode::UipiAccessDenied,
                "SendInput drag move failed (possible UIPI block)",
            ));
        }
        if idx + 1 < points.len() - 1 && step_delay > 0 {
            sleep_takeover_aware(step_delay, takeover_flag)?;
        }
    }

    guard.release()?;
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "drag finished as user takeover became active (mouse button released)",
        ));
    }
    Ok(focus_activated)
}

fn try_uia_window_close(hwnd: HWND) -> bool {
    let Ok(automation) = super::create_automation() else {
        return false;
    };
    let Ok(elem) = (unsafe { automation.ElementFromHandle(hwnd) }) else {
        return false;
    };
    let Ok(unk) = (unsafe { elem.GetCurrentPattern(UIA_WindowPatternId) }) else {
        return false;
    };
    let Ok(wp) = unk.cast::<IUIAutomationWindowPattern>() else {
        return false;
    };
    unsafe { wp.Close().is_ok() }
}

/// Execute explicit window-level close (`WindowPattern::Close` / `WM_CLOSE`) or `close_tab` (`Ctrl+W`).
/// Never calls `TerminateProcess`.
pub fn execute_window_action(
    hwnd_raw: u64,
    action: WindowActionKind,
    settle_ms: Option<u64>,
    wait_closed_ms: Option<u64>,
    watch_cache: &mut events::WatchCache,
    takeover_flag: &AtomicBool,
    modifier_tracker: &ModifierTracker,
) -> Result<ActionExecResult, WpError> {
    if takeover_flag.load(Ordering::SeqCst) {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "aborted before window action: user takeover active",
        ));
    }
    let hwnd = HWND(hwnd_raw as usize as *mut _);
    if !unsafe { IsWindow(hwnd).as_bool() } {
        return Err(WpError::new(
            ErrorCode::WindowNotFound,
            format!("target window 0x{hwnd_raw:x} no longer exists"),
        ));
    }

    let _ = watch_cache.watch_window(hwnd_raw);
    let events_cursor = watch_cache.latest_seq();
    let pre_title = read_window_title(hwnd_raw);
    let start = Instant::now();

    let (channel, scope, base_detail, default_wait) = match action {
        WindowActionKind::Close => {
            if try_uia_window_close(hwnd) {
                (
                    "uia_window_close".to_string(),
                    "window",
                    "WindowPattern::Close requested (never force-killed)",
                    800u64,
                )
            } else {
                unsafe {
                    PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)).map_err(|e| {
                        WpError::new(
                            ErrorCode::UipiAccessDenied,
                            format!("PostMessageW(WM_CLOSE) failed: {e:?}"),
                        )
                    })?;
                }
                (
                    "win32_wm_close".to_string(),
                    "window",
                    "PostMessageW(WM_CLOSE) sent (never force-killed)",
                    800u64,
                )
            }
        }
        WindowActionKind::CloseTab => {
            ensure_window_foreground(hwnd_raw, true)?;
            let chord = parse_hotkey("ctrl+w")?;
            send_hotkey(&chord, takeover_flag, modifier_tracker)?;
            (
                "send_input_close_tab".to_string(),
                "tab",
                "Ctrl+W sent to active foreground tab",
                400u64,
            )
        }
    };

    let poll_ms = wait_closed_ms.unwrap_or(default_wait).clamp(40, 3000);
    let deadline = start + Duration::from_millis(poll_ms);
    let mut window_closed = false;
    let mut dialog_opened = false;
    let mut title_changed = false;

    while Instant::now() < deadline {
        if takeover_flag.load(Ordering::SeqCst) {
            return Err(WpError::new(
                ErrorCode::UserTakeoverActive,
                "post-close wait aborted by user takeover",
            ));
        }
        if !unsafe { IsWindow(hwnd).as_bool() } {
            window_closed = true;
            break;
        }
        let popup = unsafe { GetLastActivePopup(hwnd) };
        let disabled = !unsafe { IsWindowEnabled(hwnd).as_bool() };
        if (popup != hwnd && !popup.0.is_null()) || disabled {
            dialog_opened = true;
            break;
        }
        if read_window_title(hwnd_raw) != pre_title {
            title_changed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if !window_closed && !unsafe { IsWindow(hwnd).as_bool() } {
        window_closed = true;
    }

    let clamped_settle = settle_ms.unwrap_or(120).clamp(40, 2000);
    let settle = if !window_closed {
        watch_cache.wait_for_settle(
            hwnd_raw,
            events_cursor,
            40,
            clamped_settle,
            40,
            takeover_flag,
        )
    } else {
        events::SettleOutcome {
            events: Vec::new(),
            settle_elapsed_ms: start.elapsed().as_millis() as u64,
            aborted_by_takeover: false,
        }
    };
    if settle.aborted_by_takeover {
        return Err(WpError::new(
            ErrorCode::UserTakeoverActive,
            "post-close settle aborted by user takeover",
        ));
    }

    let mut signals = Vec::new();
    let mut direct = false;
    if window_closed {
        signals.push("window_closed".into());
        direct = true;
    }
    if dialog_opened {
        signals.push("dialog_opened".into());
        direct = true;
    }
    if !window_closed && (title_changed || read_window_title(hwnd_raw) != pre_title) {
        signals.push("window_title_changed".into());
        direct = true;
    }
    if !settle.events.is_empty() {
        signals.push(format!("uia_events:{}", settle.events.len()));
    }

    let detail = if window_closed {
        format!("{base_detail}; scope={scope}; window_closed=true")
    } else if dialog_opened {
        format!("{base_detail}; scope={scope}; modal/save dialog detected — observe target to handle Save/Don't Save/Cancel")
    } else {
        format!("{base_detail}; scope={scope}; window still open — re-observe to inspect tab/save dialog")
    };

    let (verified, confidence) = if direct {
        (true, WitnessConfidence::High)
    } else if !signals.is_empty() {
        (true, WitnessConfidence::Medium)
    } else {
        (false, WitnessConfidence::None)
    };

    Ok(ActionExecResult {
        channel,
        verified_by_readback: verified,
        detail,
        witness: EffectWitness {
            verified,
            confidence,
            signals,
            settle_elapsed_ms: start.elapsed().as_millis() as u64,
        },
    })
}
