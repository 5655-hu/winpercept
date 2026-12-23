//! Always-on-top, click-through WinPercept activity overlay (`WinPerceptHudOverlay`).
//!
//! Renders a compact top-right status pill plus a thin 4-edge work-area highlight border
//! during active calls, pauses, and human takeovers on a dedicated `wp-hud` Win32 message
//! thread without stealing focus or occluding pointer hit-testing
//! (`WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED`).

use super::takeover_win32::TakeoverController;
use super::StatusSnapshot;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, InvalidateRect, Rectangle, SelectObject, SetBkMode, SetTextColor, UpdateWindow,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FW_BOLD, FW_NORMAL, HBRUSH, HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, ShowWindow,
    SystemParametersInfoW, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, LWA_ALPHA, MSG,
    SPI_GETWORKAREA, SW_HIDE, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_ERASEBKGND, WM_NCCREATE, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};
use wp_core::protocol::{
    ActionKind, CdpOp, ChannelRequest, DaemonRequest, ExcelOp, SessionAction, SysOp,
    WindowActionKind,
};

const HUD_WIDTH: i32 = 360;
const HUD_HEIGHT: i32 = 54;
const HUD_MARGIN: i32 = 12;
const HUD_ACCENT_WIDTH: i32 = 6;
const HUD_BORDER_THICKNESS: i32 = 4;
const HUD_TIMER_ID: usize = 1;
const HUD_SYNC_MS: u32 = 150;
const HUD_PULSE_DURATION: Duration = Duration::from_millis(1600);
const HUD_ALPHA_IDLE: u8 = 195;
const HUD_ALPHA_ACTIVE: u8 = 242;
const HUD_ALPHA_BORDER: u8 = 215;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HudRenderState {
    pub label: &'static str,
    pub accent_rgb: u32,
    pub title_line: String,
    pub detail_line: String,
    pub show_border: bool,
    pub pill_alpha: u8,
}

#[cfg(test)]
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

pub(crate) fn hud_render_state(
    paused: bool,
    takeover_active: bool,
    reason: Option<&str>,
    epoch: u64,
    active_op: Option<&str>,
    recent_op: bool,
) -> HudRenderState {
    if takeover_active {
        HudRenderState {
            label: "TAKEOVER",
            accent_rgb: rgb(220, 38, 38),
            title_line: "WinPercept  •  TAKEOVER".to_string(),
            detail_line: format!("{}  •  paused for human", reason.unwrap_or("human")),
            show_border: true,
            pill_alpha: HUD_ALPHA_ACTIVE,
        }
    } else if paused {
        HudRenderState {
            label: "PAUSED",
            accent_rgb: rgb(217, 119, 6),
            title_line: "WinPercept  •  PAUSED".to_string(),
            detail_line: format!("e{epoch}  •  resume to continue"),
            show_border: true,
            pill_alpha: HUD_ALPHA_ACTIVE,
        }
    } else if let Some(op) = active_op {
        HudRenderState {
            label: "RUNNING",
            accent_rgb: rgb(14, 165, 233),
            title_line: "WinPercept  •  RUNNING".to_string(),
            detail_line: format!("{op}  •  Ctrl+Alt+Pause stop"),
            show_border: true,
            pill_alpha: HUD_ALPHA_ACTIVE,
        }
    } else if recent_op {
        HudRenderState {
            label: "ACTIVE",
            accent_rgb: rgb(22, 163, 74),
            title_line: "WinPercept  •  ACTIVE".to_string(),
            detail_line: format!("e{epoch}  •  Ctrl+Alt+Pause stop"),
            show_border: true,
            pill_alpha: HUD_ALPHA_ACTIVE,
        }
    } else {
        HudRenderState {
            label: "ACTIVE",
            accent_rgb: rgb(22, 163, 74),
            title_line: "WinPercept  •  ACTIVE".to_string(),
            detail_line: format!("e{epoch}  •  Ctrl+Alt+Pause stop"),
            show_border: false,
            pill_alpha: HUD_ALPHA_IDLE,
        }
    }
}

/// Return a static, PII-safe operation label for the HUD indicator.
/// Never includes typed text, window titles, file paths, selectors, tokens, or values.
pub(crate) fn hud_op_tag(req: &DaemonRequest) -> Option<&'static str> {
    match req {
        DaemonRequest::DesktopList => Some("desktop_list"),
        DaemonRequest::Observe { .. } => Some("observe"),
        DaemonRequest::Query { .. } => Some("query"),
        DaemonRequest::InspectVisual(_) => Some("inspect_visual"),
        DaemonRequest::VisualAct(_) => Some("visual_act"),
        DaemonRequest::Batch(_) => Some("batch"),
        DaemonRequest::WaitFor(_) => Some("wait_for"),
        DaemonRequest::FlightRecord { .. } => Some("flight_record"),
        DaemonRequest::Act(act_req) => Some(match act_req.action {
            ActionKind::Click => "act:click",
            ActionKind::DoubleClick => "act:double_click",
            ActionKind::RightClick => "act:right_click",
            ActionKind::MiddleClick => "act:middle_click",
            ActionKind::Focus => "act:focus",
            ActionKind::Toggle => "act:toggle",
            ActionKind::Scroll { .. } => "act:scroll",
            ActionKind::SetValue { .. } => "act:set_value",
            ActionKind::TypeText { .. } => "act:type_text",
            ActionKind::Hotkey { .. } => "act:hotkey",
            ActionKind::Drag { .. } => "act:drag",
        }),
        DaemonRequest::WindowAction(win_req) => Some(match win_req.action {
            WindowActionKind::Close => "window_close",
            WindowActionKind::CloseTab => "close_tab",
        }),
        DaemonRequest::ChannelOp(ch_req) => Some(match &ch_req.request {
            ChannelRequest::Sys(SysOp::ListProcesses) => "channel:sys:procs",
            ChannelRequest::Sys(SysOp::FileStat { .. }) => "channel:sys:stat",
            ChannelRequest::Sys(SysOp::ReadFileTail { .. }) => "channel:sys:tail",
            ChannelRequest::Sys(SysOp::ListDir { .. }) => "channel:sys:list_dir",
            ChannelRequest::Sys(SysOp::WriteFileText { .. }) => "channel:sys:write_file",
            ChannelRequest::Sys(SysOp::CopyFile { .. }) => "channel:sys:copy_file",
            ChannelRequest::Sys(SysOp::MoveFile { .. }) => "channel:sys:move_file",
            ChannelRequest::Sys(SysOp::GetClipboardText) => "channel:sys:clip_read",
            ChannelRequest::Sys(SysOp::SetClipboardText { .. }) => "channel:sys:clip_write",
            ChannelRequest::Excel(ExcelOp::GetWorkbookStatus) => "channel:excel:status",
            ChannelRequest::Excel(ExcelOp::ReadRange { .. }) => "channel:excel:read",
            ChannelRequest::Excel(ExcelOp::WriteCell { .. }) => "channel:excel:write",
            ChannelRequest::Excel(ExcelOp::WriteRange { .. }) => "channel:excel:write_range",
            ChannelRequest::Office(_) => "channel:office",
            ChannelRequest::Cdp(CdpOp::ListTargets { .. }) => "channel:cdp:targets",
            ChannelRequest::Cdp(CdpOp::ListFrames { .. }) => "channel:cdp:frames",
            ChannelRequest::Cdp(CdpOp::ObserveDom { .. }) => "channel:cdp:observe",
            ChannelRequest::Cdp(CdpOp::ClickSelector { .. }) => "channel:cdp:click",
            ChannelRequest::Cdp(CdpOp::SetValueSelector { .. }) => "channel:cdp:set_value",
            ChannelRequest::BrowserExt(_) => "channel:browser_ext",
        }),
        DaemonRequest::SessionControl { action } => match action {
            SessionAction::Status => None,
            SessionAction::Pause => Some("session:pause"),
            SessionAction::Resume => Some("session:resume"),
            SessionAction::Shutdown => Some("session:shutdown"),
        },
    }
}

fn parse_env_bool(raw: Option<&str>) -> Option<bool> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn env_flag_true(name: &str) -> bool {
    parse_env_bool(std::env::var(name).ok().as_deref()).unwrap_or(false)
}

pub(crate) fn resolve_hud_enabled(
    flag_hud: bool,
    flag_no_hud: bool,
    env_hud: Option<&str>,
    is_ci: bool,
) -> bool {
    if flag_no_hud {
        return false;
    }
    if flag_hud {
        return true;
    }
    if let Some(explicit) = parse_env_bool(env_hud) {
        return explicit;
    }
    !is_ci
}

pub(crate) fn hud_enabled_for_runtime(flag_hud: bool, flag_no_hud: bool) -> bool {
    let env_hud = std::env::var("WINPERCEPT_HUD").ok();
    let is_ci = env_flag_true("CI") || env_flag_true("GITHUB_ACTIONS");
    resolve_hud_enabled(flag_hud, flag_no_hud, env_hud.as_deref(), is_ci)
}

pub(crate) fn resolve_exclude_capture(env_val: Option<&str>) -> bool {
    parse_env_bool(env_val).unwrap_or(true)
}

fn hud_exclude_capture_enabled() -> bool {
    resolve_exclude_capture(
        std::env::var("WINPERCEPT_HUD_EXCLUDE_CAPTURE")
            .ok()
            .as_deref(),
    )
}

#[derive(Debug, Default)]
pub struct HudActivity {
    in_flight: usize,
    active_op: Option<&'static str>,
    last_op: Option<&'static str>,
    last_op_at: Option<Instant>,
}

impl HudActivity {
    fn begin(&mut self, op: &'static str) {
        self.in_flight = self.in_flight.saturating_add(1);
        self.active_op = Some(op);
        self.last_op = Some(op);
        self.last_op_at = Some(Instant::now());
    }

    fn end(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
        if self.in_flight == 0 {
            self.active_op = None;
            self.last_op_at = Some(Instant::now());
        }
    }

    fn snapshot(&self) -> (Option<&'static str>, bool) {
        if self.in_flight > 0 {
            return (self.active_op.or(self.last_op), true);
        }
        if let Some(ts) = self.last_op_at {
            if ts.elapsed() < HUD_PULSE_DURATION {
                return (self.last_op, true);
            }
        }
        (None, false)
    }
}

#[derive(Clone)]
pub struct HudStateSource {
    pub takeover: Arc<TakeoverController>,
    pub manual_paused: Arc<AtomicBool>,
    pub status_cache: Arc<Mutex<StatusSnapshot>>,
    pub activity: Arc<Mutex<HudActivity>>,
}

#[derive(Clone)]
pub struct HudNotifier {
    hwnd_raw: Arc<AtomicIsize>,
    activity: Arc<Mutex<HudActivity>>,
}

pub struct HudOpGuard {
    notifier: HudNotifier,
}

impl Drop for HudOpGuard {
    fn drop(&mut self) {
        if let Ok(mut act) = self.notifier.activity.lock() {
            act.end();
        }
        self.notifier.notify();
    }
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

    pub fn begin_op(&self, op: &'static str) -> HudOpGuard {
        if let Ok(mut act) = self.activity.lock() {
            act.begin(op);
        }
        self.notify();
        HudOpGuard {
            notifier: self.clone(),
        }
    }
}

pub struct HudHandle {
    hwnd_raw: Arc<AtomicIsize>,
    activity: Arc<Mutex<HudActivity>>,
    join: Option<JoinHandle<()>>,
}

impl HudHandle {
    pub fn notifier(&self) -> HudNotifier {
        HudNotifier {
            hwnd_raw: Arc::clone(&self.hwnd_raw),
            activity: Arc::clone(&self.activity),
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

type HudSyncKey = (bool, bool, Option<String>, u64, Option<&'static str>, bool);

struct BorderWindowState {
    accent_rgb: u32,
}

enum HudWinState {
    Pill(PillWindowState),
    Border(BorderWindowState),
}

struct PillWindowState {
    source: HudStateSource,
    title_font: HFONT,
    detail_font: HFONT,
    borders: Vec<HWND>,
    borders_visible: bool,
    last_key: Option<HudSyncKey>,
    last_alpha: u8,
    last_border_rgb: u32,
}

impl PillWindowState {
    fn current_key(&self) -> HudSyncKey {
        let (takeover_active, reason, _, _) = self.source.takeover.snapshot_status();
        let paused = self.source.manual_paused.load(Ordering::Acquire) || takeover_active;
        let epoch = self
            .source
            .status_cache
            .lock()
            .map(|g| g.active_epoch)
            .unwrap_or(0);
        let (active_op, recent_op) = self
            .source
            .activity
            .lock()
            .map(|g| g.snapshot())
            .unwrap_or((None, false));
        (paused, takeover_active, reason, epoch, active_op, recent_op)
    }

    unsafe fn sync_borders_and_alpha(&mut self, hwnd: HWND, state: &HudRenderState) {
        if self.last_alpha != state.pill_alpha {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), state.pill_alpha, LWA_ALPHA);
            self.last_alpha = state.pill_alpha;
        }
        let color_changed = self.last_border_rgb != state.accent_rgb;
        self.last_border_rgb = state.accent_rgb;
        for &bhwnd in &self.borders {
            let bptr = GetWindowLongPtrW(bhwnd, GWLP_USERDATA) as *mut HudWinState;
            if let Some(HudWinState::Border(bs)) = bptr.as_mut() {
                bs.accent_rgb = state.accent_rgb;
            }
            if state.show_border {
                if !self.borders_visible {
                    let _ = ShowWindow(bhwnd, SW_SHOWNOACTIVATE);
                }
                if color_changed || !self.borders_visible {
                    let _ = InvalidateRect(bhwnd, None, false);
                    let _ = UpdateWindow(bhwnd);
                }
            } else if self.borders_visible {
                let _ = ShowWindow(bhwnd, SW_HIDE);
            }
        }
        self.borders_visible = state.show_border;
    }
}

unsafe fn create_border_strip(
    hinstance: windows::Win32::Foundation::HINSTANCE,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    exclude_capture: bool,
) -> Option<HWND> {
    let bstate = Box::into_raw(Box::new(HudWinState::Border(BorderWindowState {
        accent_rgb: rgb(14, 165, 233),
    })));
    match CreateWindowExW(
        WINDOW_EX_STYLE(hud_ex_style_flags()),
        w!("WinPerceptHudOverlay"),
        w!("WinPercept HUD Border"),
        WS_POPUP,
        x,
        y,
        w.max(1),
        h.max(1),
        None,
        None,
        hinstance,
        Some(bstate as *const c_void),
    ) {
        Ok(hwnd) => {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), HUD_ALPHA_BORDER, LWA_ALPHA);
            if exclude_capture {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            Some(hwnd)
        }
        Err(_) => {
            drop(Box::from_raw(bstate));
            None
        }
    }
}

pub fn spawn_hud_thread(source: HudStateSource) -> Result<HudHandle, String> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);
    let hwnd_raw = Arc::new(AtomicIsize::new(0));
    let hwnd_store = Arc::clone(&hwnd_raw);
    let activity = Arc::clone(&source.activity);
    let exclude_capture = hud_exclude_capture_enabled();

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
            let wa_w = (wa.right - wa.left).max(1);
            let wa_h = (wa.bottom - wa.top).max(1);
            let t = HUD_BORDER_THICKNESS;
            let mut borders = Vec::with_capacity(4);
            for (bx, by, bw, bh) in [
                (wa.left, wa.top, wa_w, t),
                (wa.left, wa.bottom - t, wa_w, t),
                (wa.left, wa.top + t, t, (wa_h - 2 * t).max(1)),
                (wa.right - t, wa.top + t, t, (wa_h - 2 * t).max(1)),
            ] {
                if let Some(b) = create_border_strip(hinstance, bx, by, bw, bh, exclude_capture) {
                    borders.push(b);
                }
            }

            let x = (wa.right - HUD_WIDTH - HUD_MARGIN).max(wa.left);
            let y = wa.top + HUD_MARGIN;

            let title_font = CreateFontW(
                -15,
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
            let detail_font = CreateFontW(
                -12,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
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

            let state = Box::new(HudWinState::Pill(PillWindowState {
                source,
                title_font,
                detail_font,
                borders,
                borders_visible: false,
                last_key: None,
                last_alpha: 0,
                last_border_rgb: 0,
            }));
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
                    let boxed = Box::from_raw(state_ptr);
                    if let HudWinState::Pill(p) = *boxed {
                        for bhwnd in p.borders {
                            let _ = DestroyWindow(bhwnd);
                        }
                        if !p.title_font.is_invalid() {
                            let _ = DeleteObject(p.title_font);
                        }
                        if !p.detail_font.is_invalid() {
                            let _ = DeleteObject(p.detail_font);
                        }
                    }
                    let _ = ready_tx.send(Err(format!("CreateWindowExW(HUD) failed: {e:?}")));
                    return;
                }
            };

            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), HUD_ALPHA_IDLE, LWA_ALPHA);
            if exclude_capture {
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
            activity,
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
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HudWinState;
            if let Some(HudWinState::Pill(p)) = ptr.as_mut() {
                let key = p.current_key();
                if msg == WM_HUD_SYNC || p.last_key.as_ref() != Some(&key) {
                    let render =
                        hud_render_state(key.0, key.1, key.2.as_deref(), key.3, key.4, key.5);
                    p.sync_borders_and_alpha(hwnd, &render);
                    p.last_key = Some(key);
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
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HudWinState;
            match ptr.as_mut() {
                Some(HudWinState::Border(bs)) => {
                    let brush: HBRUSH = CreateSolidBrush(COLORREF(bs.accent_rgb));
                    FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(brush);
                }
                Some(HudWinState::Pill(p)) => {
                    let key = p.current_key();
                    let render =
                        hud_render_state(key.0, key.1, key.2.as_deref(), key.3, key.4, key.5);
                    p.last_key = Some(key);

                    let bg_brush = CreateSolidBrush(COLORREF(rgb(17, 24, 39)));
                    let frame_pen = CreatePen(PS_SOLID, 2, COLORREF(render.accent_rgb));
                    let old_brush = SelectObject(hdc, bg_brush);
                    let old_pen = SelectObject(hdc, frame_pen);
                    let _ = Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);
                    SelectObject(hdc, old_brush);
                    SelectObject(hdc, old_pen);
                    let _ = DeleteObject(bg_brush);
                    let _ = DeleteObject(frame_pen);

                    let strip_rc = RECT {
                        left: rc.left,
                        top: rc.top,
                        right: rc.left + HUD_ACCENT_WIDTH,
                        bottom: rc.bottom,
                    };
                    let accent_brush = CreateSolidBrush(COLORREF(render.accent_rgb));
                    FillRect(hdc, &strip_rc, accent_brush);
                    let _ = DeleteObject(accent_brush);

                    SetBkMode(hdc, TRANSPARENT);
                    let text_left = rc.left + HUD_ACCENT_WIDTH + 12;
                    let text_right = rc.right - 10;

                    SetTextColor(hdc, COLORREF(rgb(248, 250, 252)));
                    let old_font = if !p.title_font.is_invalid() {
                        Some(SelectObject(hdc, p.title_font))
                    } else {
                        None
                    };
                    let mut title_rc = RECT {
                        left: text_left,
                        top: rc.top + 6,
                        right: text_right,
                        bottom: rc.top + 29,
                    };
                    let mut title_wide: Vec<u16> = render.title_line.encode_utf16().collect();
                    let _ = DrawTextW(
                        hdc,
                        &mut title_wide,
                        &mut title_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );

                    SetTextColor(hdc, COLORREF(rgb(203, 213, 225)));
                    if !p.detail_font.is_invalid() {
                        SelectObject(hdc, p.detail_font);
                    }
                    let mut detail_rc = RECT {
                        left: text_left,
                        top: rc.top + 27,
                        right: text_right,
                        bottom: rc.bottom - 5,
                    };
                    let mut detail_wide: Vec<u16> = render.detail_line.encode_utf16().collect();
                    let _ = DrawTextW(
                        hdc,
                        &mut detail_wide,
                        &mut detail_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );

                    if let Some(old) = old_font {
                        SelectObject(hdc, old);
                    }
                }
                None => {}
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HudWinState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let state = Box::from_raw(ptr);
                if let HudWinState::Pill(p) = *state {
                    let _ = KillTimer(hwnd, HUD_TIMER_ID);
                    for bhwnd in p.borders {
                        let _ = DestroyWindow(bhwnd);
                    }
                    if !p.title_font.is_invalid() {
                        let _ = DeleteObject(p.title_font);
                    }
                    if !p.detail_font.is_invalid() {
                        let _ = DeleteObject(p.detail_font);
                    }
                    PostQuitMessage(0);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wp_core::protocol::ActRequest;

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

    #[test]
    fn hud_enable_resolution_and_capture_exclusion() {
        // Default on for normal desktop sessions, off on CI unless explicitly opted in.
        assert!(resolve_hud_enabled(false, false, None, false));
        assert!(!resolve_hud_enabled(false, false, None, true));
        assert!(resolve_hud_enabled(true, false, None, true));
        assert!(!resolve_hud_enabled(false, true, Some("1"), false));
        assert!(!resolve_hud_enabled(true, true, Some("1"), false));
        assert!(!resolve_hud_enabled(false, false, Some("0"), false));
        assert!(!resolve_hud_enabled(false, false, Some("false"), false));
        assert!(resolve_hud_enabled(false, false, Some("1"), true));
        assert!(resolve_hud_enabled(false, false, Some("yes"), true));

        // Capture exclusion defaults to true for clean OCR/visual capture, opt-out via env.
        assert!(resolve_exclude_capture(None));
        assert!(resolve_exclude_capture(Some("1")));
        assert!(!resolve_exclude_capture(Some("0")));
        assert!(!resolve_exclude_capture(Some("false")));
    }

    #[test]
    fn hud_render_state_and_pii_safe_op_tag() {
        let idle = hud_render_state(false, false, None, 2, None, false);
        assert_eq!(idle.label, "ACTIVE");
        assert!(!idle.show_border);
        assert_eq!(idle.pill_alpha, HUD_ALPHA_IDLE);

        let running = hud_render_state(false, false, None, 2, Some("act:type_text"), true);
        assert_eq!(running.label, "RUNNING");
        assert!(running.show_border);
        assert!(running.detail_line.contains("act:type_text"));
        assert_eq!(running.pill_alpha, HUD_ALPHA_ACTIVE);

        let pulsed = hud_render_state(false, false, None, 2, None, true);
        assert!(pulsed.show_border);

        let req = DaemonRequest::Act(ActRequest {
            ref_id: "e1".into(),
            action: ActionKind::TypeText {
                text: "super-secret-password".into(),
                clear_first: true,
            },
            idempotency_key: None,
            allow_pointer_fallback: false,
            expect: None,
            settle_ms: None,
            consent_token: None,
            force_pointer: false,
        });
        let tag = hud_op_tag(&req).unwrap();
        assert_eq!(tag, "act:type_text");
        assert!(!tag.contains("secret"));
        assert_eq!(
            hud_op_tag(&DaemonRequest::SessionControl {
                action: SessionAction::Status,
            }),
            None
        );
    }
}
