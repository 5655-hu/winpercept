//! Optional `--hud` always-on-top click-through demo overlay (`WinPerceptHudOverlay`).
//!
//! Renders a compact top-right corner status pill (`ACTIVE` / `PAUSED` / `TAKEOVER`)
//! on a dedicated `wp-hud` Win32 message thread without stealing focus or occluding
//! pointer hit-testing (`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW`).

use super::takeover_win32::TakeoverController;
use super::StatusSnapshot;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, Once};
use std::thread::JoinHandle;
use windows::core::w;
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    InvalidateRect, SelectObject, SetBkMode, SetTextColor, UpdateWindow, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, FW_BOLD, HBRUSH, HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SystemParametersInfoW, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, LWA_ALPHA, MSG,
    SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_NCCREATE, WM_PAINT, WM_TIMER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

const HUD_WIDTH: i32 = 320;
const HUD_HEIGHT: i32 = 44;
const HUD_MARGIN: i32 = 12;
const HUD_TIMER_ID: usize = 1;
const HUD_SYNC_MS: u32 = 150;
const WM_HUD_SYNC: u32 = WM_APP + 1;

static HUD_CLASS_ONCE: Once = Once::new();

#[inline]
pub(crate) const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

pub(crate) fn hud_ex_style_flags() -> u32 {
    WS_EX_NOACTIVATE.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_TOOLWINDOW.0
        | WS_EX_TOPMOST.0
        | WS_EX_LAYERED.0
}

pub(crate) fn hud_state_badge(
    paused: bool,
    takeover_active: bool,
    reason: Option<&str>,
    epoch: u64,
) -> (&'static str, u32, String) {
    if takeover_active {
        (
            "TAKEOVER",
            rgb(220, 38, 38),
            format!("WinPercept | TAKEOVER ({})", reason.unwrap_or("human")),
        )
    } else if paused {
        (
            "PAUSED",
            rgb(180, 83, 9),
            format!("WinPercept | PAUSED | e{epoch}"),
        )
    } else {
        (
            "ACTIVE",
            rgb(16, 110, 56),
            format!("WinPercept | ACTIVE | e{epoch}"),
        )
    }
}

fn env_flag_true(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub(crate) fn hud_env_enabled() -> bool {
    env_flag_true("WINPERCEPT_HUD")
}

#[derive(Clone)]
pub struct HudStateSource {
    pub takeover: Arc<TakeoverController>,
    pub manual_paused: Arc<AtomicBool>,
    pub status_cache: Arc<Mutex<StatusSnapshot>>,
}

#[derive(Clone)]
pub struct HudNotifier {
    hwnd_raw: Arc<AtomicIsize>,
}

impl HudNotifier {
    pub fn notify(&self) {
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(HWND(raw as *mut c_void), WM_HUD_SYNC, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub struct HudHandle {
    hwnd_raw: Arc<AtomicIsize>,
    join: Option<JoinHandle<()>>,
}

impl HudHandle {
    pub fn notifier(&self) -> HudNotifier {
        HudNotifier {
            hwnd_raw: Arc::clone(&self.hwnd_raw),
        }
    }

    #[allow(dead_code)]
    pub fn notify(&self) {
        self.notifier().notify();
    }

    pub fn shutdown(&mut self) {
        let raw = self.hwnd_raw.swap(0, Ordering::AcqRel);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(HWND(raw as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for HudHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct HudWindowState {
    source: HudStateSource,
    font: HFONT,
    last_key: Option<(bool, bool, Option<String>, u64)>,
}

impl HudWindowState {
    fn current_key(&self) -> (bool, bool, Option<String>, u64) {
        let (takeover_active, reason, _, _) = self.source.takeover.snapshot_status();
        let paused = self.source.manual_paused.load(Ordering::Acquire) || takeover_active;
        let epoch = self
            .source
            .status_cache
            .lock()
            .map(|g| g.active_epoch)
            .unwrap_or(0);
        (paused, takeover_active, reason, epoch)
    }
}

pub fn spawn_hud_thread(source: HudStateSource) -> Result<HudHandle, String> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);
    let hwnd_raw = Arc::new(AtomicIsize::new(0));
    let hwnd_store = Arc::clone(&hwnd_raw);

    let join = std::thread::Builder::new()
        .name("wp-hud".into())
        .spawn(move || unsafe {
            let hinstance = match GetModuleHandleW(None) {
                Ok(h) => h.into(),
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("GetModuleHandleW failed: {e:?}")));
                    return;
                }
            };

            let class_name = w!("WinPerceptHudOverlay");
            let mut reg_err: Option<String> = None;
            HUD_CLASS_ONCE.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(hud_wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                if RegisterClassExW(&wc) == 0 {
                    let err = GetLastError();
                    if err != ERROR_CLASS_ALREADY_EXISTS {
                        reg_err = Some(format!("RegisterClassExW(HUD) failed: {err:?}"));
                    }
                }
            });
            if let Some(err) = reg_err {
                let _ = ready_tx.send(Err(err));
                return;
            }

            let mut wa = RECT {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 720,
            };
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut wa as *mut RECT as *mut c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            let x = (wa.right - HUD_WIDTH - HUD_MARGIN).max(wa.left);
            let y = wa.top + HUD_MARGIN;

            let font = CreateFontW(
                -16,
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                DEFAULT_PITCH.0 as u32,
                w!("Segoe UI"),
            );

            let state = Box::new(HudWindowState {
                source,
                font,
                last_key: None,
            });
            let state_ptr = Box::into_raw(state);

            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(hud_ex_style_flags()),
                class_name,
                w!("WinPercept HUD"),
                WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0),
                x,
                y,
                HUD_WIDTH,
                HUD_HEIGHT,
                None,
                None,
                hinstance,
                Some(state_ptr as *const c_void),
            ) {
                Ok(h) => h,
                Err(e) => {
                    if !font.is_invalid() {
                        let _ = DeleteObject(font);
                    }
                    drop(Box::from_raw(state_ptr));
                    let _ = ready_tx.send(Err(format!("CreateWindowExW(HUD) failed: {e:?}")));
                    return;
                }
            };

            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 224, LWA_ALPHA);
            if env_flag_true("WINPERCEPT_HUD_EXCLUDE_CAPTURE") {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            let _ = SetTimer(hwnd, HUD_TIMER_ID, HUD_SYNC_MS, None);
            let _ = InvalidateRect(hwnd, None, false);
            let _ = UpdateWindow(hwnd);

            hwnd_store.store(hwnd.0 as isize, Ordering::Release);
            let _ = ready_tx.send(Ok(hwnd.0 as isize));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            hwnd_store.store(0, Ordering::Release);
        })
        .map_err(|e| format!("failed to spawn wp-hud thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok(_)) => Ok(HudHandle {
            hwnd_raw,
            join: Some(join),
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            let _ = join.join();
            Err("wp-hud thread exited before initialization".into())
        }
    }
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER | WM_HUD_SYNC => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HudWindowState;
            if !ptr.is_null() {
                let key = (*ptr).current_key();
                if msg == WM_HUD_SYNC || (*ptr).last_key.as_ref() != Some(&key) {
                    (*ptr).last_key = Some(key);
                    let _ = InvalidateRect(hwnd, None, false);
                    let _ = UpdateWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HudWindowState;
            let (paused, takeover_active, reason, epoch) = if !ptr.is_null() {
                let key = (*ptr).current_key();
                (*ptr).last_key = Some(key.clone());
                key
            } else {
                (false, false, None, 0)
            };
            let (_, bg_rgb, text) =
                hud_state_badge(paused, takeover_active, reason.as_deref(), epoch);
            let brush: HBRUSH = CreateSolidBrush(COLORREF(bg_rgb));
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(brush);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(rgb(255, 255, 255)));
            let old_font = if !ptr.is_null() && !(*ptr).font.is_invalid() {
                Some(SelectObject(hdc, (*ptr).font))
            } else {
                None
            };
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let _ = DrawTextW(
                hdc,
                &mut wide,
                &mut rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if let Some(old) = old_font {
                SelectObject(hdc, old);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, HUD_TIMER_ID);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HudWindowState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let state = Box::from_raw(ptr);
                if !state.font.is_invalid() {
                    let _ = DeleteObject(state.font);
                }
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_ex_style_includes_noactivate_transparent_toolwindow() {
        let flags = hud_ex_style_flags();
        assert_ne!(flags & WS_EX_NOACTIVATE.0, 0);
        assert_ne!(flags & WS_EX_TRANSPARENT.0, 0);
        assert_ne!(flags & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(flags & WS_EX_TOPMOST.0, 0);
        assert_ne!(flags & WS_EX_LAYERED.0, 0);
    }

    #[test]
    fn hud_state_badge_reflects_active_paused_takeover() {
        let (lbl_a, col_a, txt_a) = hud_state_badge(false, false, None, 4);
        assert_eq!(lbl_a, "ACTIVE");
        assert_eq!(col_a, rgb(16, 110, 56));
        assert_eq!(txt_a, "WinPercept | ACTIVE | e4");

        let (lbl_p, col_p, txt_p) = hud_state_badge(true, false, None, 7);
        assert_eq!(lbl_p, "PAUSED");
        assert_eq!(col_p, rgb(180, 83, 9));
        assert_eq!(txt_p, "WinPercept | PAUSED | e7");

        let (lbl_t, col_t, txt_t) = hud_state_badge(true, true, Some("kill_switch"), 7);
        assert_eq!(lbl_t, "TAKEOVER");
        assert_eq!(col_t, rgb(220, 38, 38));
        assert_eq!(txt_t, "WinPercept | TAKEOVER (kill_switch)");
    }
}
