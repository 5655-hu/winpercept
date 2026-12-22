//! Native Win32 topmost approval dialog (`WinPerceptConsentDialog`) & OS CSPRNG (`BCryptGenRandom`).
//!
//! Security guarantees:
//! - Excluded from `inspect_visual` / screen capture via `WDA_EXCLUDEFROMCAPTURE`.
//! - Excluded from `desktop_list` / `observe` via `should_exclude_self_window()`.
//! - Verifies physical hardware input (`Raw Input` without `LLMHF_INJECTED`) before accepting
//!   `Approve Once` or `Approve Similar (10 min)`, rejecting synthetic `SendInput` self-clicks.
//! - Zero third-party dependencies (uses OS `bcrypt.dll` + Win32 controls).

use crate::daemon::takeover_win32::TakeoverController;
use std::ffi::c_void;
use std::sync::{Arc, Once};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, KillTimer, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CREATESTRUCTW, CW_USEDEFAULT, GWLP_USERDATA,
    HWND_TOPMOST, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WDA_EXCLUDEFROMCAPTURE, WM_CLOSE,
    WM_COMMAND, WM_DESTROY, WM_NCCREATE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_CHILD,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_SYSMENU, WS_VISIBLE,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

pub const CONSENT_DIALOG_CLASS: &str = "WinPerceptConsentDialog";
const ID_APPROVE_ONCE: usize = 1001;
const ID_APPROVE_SESSION_10M: usize = 1002;
const ID_DENY: usize = 1003;
const TIMER_TIMEOUT_ID: usize = 1;
const PHYSICAL_APPROVAL_WINDOW_MS: u64 = 1500;

static DIALOG_CLASS_ONCE: Once = Once::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentPromptDecision {
    ApproveOnce,
    ApproveSessionRule,
    Deny,
    RejectedInjectedClick,
    Timeout,
}

#[derive(Debug, Clone)]
pub struct ConsentPromptRequest {
    pub op_label: String,
    pub target: String,
    pub summary: String,
    pub allow_session_rule: bool,
    pub timeout_ms: u64,
}

/// Fill 32 cryptographically strong random bytes via Windows `BCryptGenRandom`.
pub fn generate_random_bytes_32() -> Result<[u8; 32], WpError> {
    let mut buf = [0u8; 32];
    let status = unsafe { BCryptGenRandom(None, &mut buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.is_err() {
        return Err(WpError::new(
            ErrorCode::InternalError,
            format!("BCryptGenRandom failed: {status:?}"),
        ));
    }
    Ok(buf)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct DialogState {
    takeover: Arc<TakeoverController>,
    allow_session_rule: bool,
    decision: ConsentPromptDecision,
}

/// Open a blocking topmost Win32 consent dialog and return the human decision.
/// Runs on a dedicated short-lived thread so the caller thread stays clean.
pub fn prompt_native_consent(
    req: ConsentPromptRequest,
    takeover: Arc<TakeoverController>,
) -> Result<ConsentPromptDecision, WpError> {
    let clean_op = scrub_secrets(&strip_invisible_chars(&req.op_label));
    let clean_target = scrub_secrets(&strip_invisible_chars(&req.target));
    let clean_summary = scrub_secrets(&strip_invisible_chars(&req.summary));
    let timeout_ms = req.timeout_ms.clamp(5_000, 300_000);
    let allow_session = req.allow_session_rule;

    // Mark consent dialog active so clicking Approve does not permanently freeze the session.
    takeover.set_consent_dialog_active(true);
    let res = std::thread::Builder::new()
        .name("wp-consent-ui".into())
        .spawn(move || unsafe {
            run_dialog_loop(
                &clean_op,
                &clean_target,
                &clean_summary,
                allow_session,
                timeout_ms,
                takeover,
            )
        })
        .map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("failed to spawn consent dialog thread: {e}"),
            )
        })
        .and_then(|jh| {
            jh.join().map_err(|_| {
                WpError::new(ErrorCode::InternalError, "consent dialog thread panicked")
            })
        });

    res
}

unsafe fn run_dialog_loop(
    op_label: &str,
    target: &str,
    summary: &str,
    allow_session: bool,
    timeout_ms: u64,
    takeover: Arc<TakeoverController>,
) -> ConsentPromptDecision {
    let _reset = DialogActiveGuard(Arc::clone(&takeover));
    let hinstance = match GetModuleHandleW(None) {
        Ok(h) => h.into(),
        Err(_) => return ConsentPromptDecision::Deny,
    };

    let mut reg_err = false;
    DIALOG_CLASS_ONCE.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(consent_wnd_proc),
            hInstance: hinstance,
            lpszClassName: w!("WinPerceptConsentDialog"),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            let err = windows::Win32::Foundation::GetLastError();
            if err != ERROR_CLASS_ALREADY_EXISTS {
                reg_err = true;
            }
        }
    });
    if reg_err {
        return ConsentPromptDecision::Deny;
    }

    let width = 520;
    let height = 250;
    let screen_w = GetSystemMetrics(SM_CXSCREEN).max(width);
    let screen_h = GetSystemMetrics(SM_CYSCREEN).max(height);
    let x = (screen_w - width) / 2;
    let y = (screen_h - height) / 2;

    let state = Box::into_raw(Box::new(DialogState {
        takeover,
        allow_session_rule: allow_session,
        decision: ConsentPromptDecision::Deny,
    }));

    let hwnd = match CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        w!("WinPerceptConsentDialog"),
        w!("WinPercept — Action Approval Required"),
        WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
        if x >= 0 { x } else { CW_USEDEFAULT },
        if y >= 0 { y } else { CW_USEDEFAULT },
        width,
        height,
        None,
        None,
        hinstance,
        Some(state as *const c_void),
    ) {
        Ok(h) => h,
        Err(_) => {
            drop(Box::from_raw(state));
            return ConsentPromptDecision::Deny;
        }
    };

    // Hide from WGC/screenshots and prevent inspection by agents.
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

    let body = format!(
        "Operation: {op_label}\r\nTarget: {target}\r\nDetail: {summary}\r\n\r\nApprove only with a real mouse click or keypress."
    );
    let body_w = to_wide_null(&body);
    let _ = CreateWindowExW(
        Default::default(),
        w!("STATIC"),
        PCWSTR(body_w.as_ptr()),
        WS_CHILD | WS_VISIBLE | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0),
        18,
        16,
        472,
        125,
        hwnd,
        None,
        hinstance,
        None,
    );

    let b1 = CreateWindowExW(
        Default::default(),
        w!("BUTTON"),
        w!("Approve Once"),
        WS_CHILD
            | WS_VISIBLE
            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
        18,
        158,
        130,
        36,
        hwnd,
        windows::Win32::UI::WindowsAndMessaging::HMENU(ID_APPROVE_ONCE as *mut c_void),
        hinstance,
        None,
    );
    let _ = b1;

    let b2 = CreateWindowExW(
        Default::default(),
        w!("BUTTON"),
        w!("Approve Similar (10 min)"),
        WS_CHILD
            | WS_VISIBLE
            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
        160,
        158,
        195,
        36,
        hwnd,
        windows::Win32::UI::WindowsAndMessaging::HMENU(ID_APPROVE_SESSION_10M as *mut c_void),
        hinstance,
        None,
    );
    if let Ok(bh) = b2 {
        if !allow_session {
            let _ = EnableWindow(bh, false);
        }
    }

    let _ = CreateWindowExW(
        Default::default(),
        w!("BUTTON"),
        w!("Deny"),
        WS_CHILD
            | WS_VISIBLE
            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
        367,
        158,
        120,
        36,
        hwnd,
        windows::Win32::UI::WindowsAndMessaging::HMENU(ID_DENY as *mut c_void),
        hinstance,
        None,
    );

    let _ = SetTimer(hwnd, TIMER_TIMEOUT_ID, timeout_ms as u32, None);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        0,
        0,
        0,
        0,
        windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
            | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
    );

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let boxed = Box::from_raw(state);
    boxed.decision
}

struct DialogActiveGuard(Arc<TakeoverController>);
impl Drop for DialogActiveGuard {
    fn drop(&mut self) {
        self.0.set_consent_dialog_active(false);
    }
}

unsafe extern "system" fn consent_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            match id {
                ID_APPROVE_ONCE => {
                    if state
                        .takeover
                        .had_recent_physical_input(PHYSICAL_APPROVAL_WINDOW_MS)
                    {
                        state.decision = ConsentPromptDecision::ApproveOnce;
                    } else {
                        state.decision = ConsentPromptDecision::RejectedInjectedClick;
                    }
                    let _ = KillTimer(hwnd, TIMER_TIMEOUT_ID);
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                ID_APPROVE_SESSION_10M => {
                    if !state.allow_session_rule {
                        state.decision = ConsentPromptDecision::Deny;
                    } else if state
                        .takeover
                        .had_recent_physical_input(PHYSICAL_APPROVAL_WINDOW_MS)
                    {
                        state.decision = ConsentPromptDecision::ApproveSessionRule;
                    } else {
                        state.decision = ConsentPromptDecision::RejectedInjectedClick;
                    }
                    let _ = KillTimer(hwnd, TIMER_TIMEOUT_ID);
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                ID_DENY => {
                    state.decision = ConsentPromptDecision::Deny;
                    let _ = KillTimer(hwnd, TIMER_TIMEOUT_ID);
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_TIMER if wparam.0 == TIMER_TIMEOUT_ID => {
            state.decision = ConsentPromptDecision::Timeout;
            let _ = KillTimer(hwnd, TIMER_TIMEOUT_ID);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            state.decision = ConsentPromptDecision::Deny;
            let _ = KillTimer(hwnd, TIMER_TIMEOUT_ID);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
