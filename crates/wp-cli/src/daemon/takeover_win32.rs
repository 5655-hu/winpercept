//! Win32 Raw Input (`WM_INPUT`) takeover monitor, `Ctrl+Alt+Pause` (`VK_PAUSE` / `VK_CANCEL`)
//! kill-switch, `TakeoverController`, and RAII `ModifierGuard` for `SendInput` cleanup.

use crate::worker::WorkerWakeHandle;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows::core::w;
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL,
    VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_PAUSE,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW, TranslateMessage,
    CREATESTRUCTW, GWLP_USERDATA, HWND_MESSAGE, MSG, RI_KEY_BREAK, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_DESTROY, WM_HOTKEY, WM_INPUT, WM_NCCREATE, WNDCLASSEXW,
};
use wp_core::takeover::{
    ModifierTracker, TakeoverCore, TakeoverMouseTelemetry, TakeoverReason, MOD_LALT, MOD_LCTRL,
    MOD_LSHIFT, MOD_LWIN, MOD_RALT, MOD_RCTRL, MOD_RSHIFT, MOD_RWIN,
};

const KILL_SWITCH_ID: i32 = 1;

static PANIC_HOOK_ONCE: Once = Once::new();
static WINDOW_CLASS_ONCE: Once = Once::new();

#[derive(Debug)]
struct TakeoverInner {
    core: TakeoverCore,
    trigger_instant: Option<Instant>,
}

fn epoch_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Thread-safe takeover coordinator bridging the Win32 Raw Input thread,
/// `SessionControl` fast-path, `WorkerWakeHandle`, and `ModifierGuard`.
pub struct TakeoverController {
    frozen: Arc<AtomicBool>,
    consent_dialog_active: AtomicBool,
    last_physical_input_epoch_ms: AtomicU64,
    inner: Mutex<TakeoverInner>,
    modifier_tracker: Arc<ModifierTracker>,
    worker_wake: WorkerWakeHandle,
}

impl TakeoverController {
    pub fn new(
        window_ms: u64,
        threshold_units: i64,
        frozen: Arc<AtomicBool>,
        modifier_tracker: Arc<ModifierTracker>,
        worker_wake: WorkerWakeHandle,
    ) -> Self {
        Self {
            frozen,
            consent_dialog_active: AtomicBool::new(false),
            last_physical_input_epoch_ms: AtomicU64::new(0),
            inner: Mutex::new(TakeoverInner {
                core: TakeoverCore::new(window_ms, threshold_units),
                trigger_instant: None,
            }),
            modifier_tracker,
            worker_wake,
        }
    }

    pub fn set_consent_dialog_active(&self, active: bool) {
        self.consent_dialog_active.store(active, Ordering::Release);
    }

    pub fn had_recent_physical_input(&self, window_ms: u64) -> bool {
        let last = self.last_physical_input_epoch_ms.load(Ordering::Acquire);
        last > 0 && epoch_ms_now().saturating_sub(last) <= window_ms
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub fn frozen_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.frozen)
    }

    pub fn modifier_tracker(&self) -> Arc<ModifierTracker> {
        Arc::clone(&self.modifier_tracker)
    }

    pub fn wake_worker(&self) {
        self.worker_wake.notify_all();
    }

    pub fn trigger_manual_pause(&self) {
        self.apply_trigger(TakeoverReason::ManualPause);
    }

    pub fn trigger_kill_switch(&self) {
        self.apply_trigger(TakeoverReason::KillSwitch);
    }

    fn apply_trigger(&self, reason: TakeoverReason) {
        let now = Instant::now();
        let should_release = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let was_frozen = guard.core.is_frozen();
            guard.core.trigger(reason);
            if !was_frozen {
                guard.trigger_instant = Some(now);
                guard
                    .core
                    .record_freeze_latency(now.elapsed().as_secs_f64() * 1000.0);
            }
            !was_frozen || reason == TakeoverReason::KillSwitch
        };

        self.frozen.store(true, Ordering::Release);
        self.worker_wake.notify_all();
        if should_release {
            ModifierGuard::release_all(&self.modifier_tracker);
        }
    }

    #[cfg(test)]
    pub fn handle_raw_mouse(
        &self,
        is_physical: bool,
        is_absolute: bool,
        x: i32,
        y: i32,
        now_ms: u64,
    ) -> Option<TakeoverReason> {
        self.handle_raw_mouse_with_device(is_physical, is_absolute, x, y, now_ms, 0)
    }

    pub fn handle_raw_mouse_with_device(
        &self,
        is_physical: bool,
        is_absolute: bool,
        x: i32,
        y: i32,
        now_ms: u64,
        device_id: u64,
    ) -> Option<TakeoverReason> {
        if !is_physical {
            return None;
        }
        self.last_physical_input_epoch_ms
            .store(epoch_ms_now(), Ordering::Release);
        if self.consent_dialog_active.load(Ordering::Acquire) {
            return None;
        }
        let now = Instant::now();
        let (triggered, was_frozen) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let was_frozen = guard.core.is_frozen();
            let res =
                guard
                    .core
                    .on_raw_mouse_with_device(true, is_absolute, x, y, now_ms, device_id);
            if res.is_some() && !was_frozen {
                guard.trigger_instant = Some(now);
                guard
                    .core
                    .record_freeze_latency(now.elapsed().as_secs_f64() * 1000.0);
            }
            (res, was_frozen)
        };

        if triggered.is_some() {
            self.frozen.store(true, Ordering::Release);
            self.worker_wake.notify_all();
            if !was_frozen {
                ModifierGuard::release_all(&self.modifier_tracker);
            }
        }
        triggered
    }

    pub fn handle_raw_key(
        &self,
        is_physical: bool,
        vkey: u16,
        is_key_up: bool,
    ) -> Option<TakeoverReason> {
        if !is_physical {
            return None;
        }
        self.last_physical_input_epoch_ms
            .store(epoch_ms_now(), Ordering::Release);
        // Kill-switch always works even while the consent dialog is open.
        let is_kill = vkey == VK_PAUSE.0 || vkey == 0x03;
        if self.consent_dialog_active.load(Ordering::Acquire) && !is_kill {
            return None;
        }
        let now = Instant::now();
        let (triggered, was_frozen) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let was_frozen = guard.core.is_frozen();
            let res = guard.core.on_raw_key(true, vkey, is_key_up);
            if res.is_some() && !was_frozen {
                guard.trigger_instant = Some(now);
                guard
                    .core
                    .record_freeze_latency(now.elapsed().as_secs_f64() * 1000.0);
            }
            (res, was_frozen)
        };

        if let Some(reason) = triggered {
            self.frozen.store(true, Ordering::Release);
            self.worker_wake.notify_all();
            if !was_frozen || reason == TakeoverReason::KillSwitch {
                ModifierGuard::release_all(&self.modifier_tracker);
            }
        }
        triggered
    }

    /// Finalize freeze latency when an active `batch`/`wait_for`/`act` aborts mid-flight.
    ///
    /// Pre-flight checks on an already-frozen session must call `last_freeze_latency_ms()`
    /// instead so idle time since takeover never overwrites the recorded freeze latency.
    pub fn measure_freeze_latency(&self) -> Option<f64> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(inst) = guard.trigger_instant.take() {
            let ms = inst.elapsed().as_secs_f64() * 1000.0;
            guard.core.record_freeze_latency(ms);
            Some(ms)
        } else {
            guard.core.last_freeze_latency_ms
        }
    }

    /// Read the most recently recorded freeze latency without mutating `trigger_instant`.
    pub fn last_freeze_latency_ms(&self) -> Option<f64> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.core.last_freeze_latency_ms
    }

    /// Clear takeover freeze, reset sliding mouse window, and restore normal execution.
    pub fn resume(&self) {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.core.resume();
            guard.trigger_instant = None;
        }
        self.frozen.store(false, Ordering::Release);
        self.worker_wake.notify_all();
    }

    /// Snapshot current takeover state for `SessionStatus`.
    pub fn snapshot_status(&self) -> (bool, Option<String>, u64, Option<f64>) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let active = self.frozen.load(Ordering::Acquire) || guard.core.is_frozen();
        (
            active,
            guard.core.reason.map(|r| r.as_str().to_string()),
            guard.core.events_count,
            guard.core.last_freeze_latency_ms,
        )
    }

    /// Return `(episode_count, events_in_current_or_last_episode)` for `SessionStatus` (`WP-031`).
    pub fn episode_counts(&self) -> (u64, u64) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (guard.core.episode_count, guard.core.events_in_episode)
    }

    /// Snapshot bounded raw mouse displacement telemetry for diagnosing jitter vs. human input.
    pub fn mouse_telemetry(&self) -> TakeoverMouseTelemetry {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.core.mouse_telemetry.clone()
    }
}

/// RAII + static modifier cleanup releasing all held or stuck modifier keys via `SendInput`.
pub struct ModifierGuard {
    tracker: Arc<ModifierTracker>,
}

impl ModifierGuard {
    pub fn new(tracker: Arc<ModifierTracker>) -> Self {
        Self { tracker }
    }

    /// Install a process-wide panic hook (once) so panics always release held synthetic modifiers.
    pub fn install_panic_hook(tracker: Arc<ModifierTracker>) {
        PANIC_HOOK_ONCE.call_once(move || {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                Self::release_all(&tracker);
                prev(info);
            }));
        });
    }

    /// Drain `ModifierTracker` and inspect `GetAsyncKeyState`, emitting `KEYEVENTF_KEYUP`
    /// (with `KEYEVENTF_EXTENDEDKEY` for `VK_RCONTROL`, `VK_RMENU`, `VK_LWIN`, `VK_RWIN`).
    pub fn release_all(tracker: &ModifierTracker) {
        let tracked = tracker.take_all();
        let mut inputs: Vec<INPUT> = Vec::with_capacity(11);

        let specific: &[(u32, VIRTUAL_KEY, bool)] = &[
            (MOD_RCTRL, VK_RCONTROL, true),
            (MOD_RALT, VK_RMENU, true),
            (MOD_LWIN, VK_LWIN, true),
            (MOD_RWIN, VK_RWIN, true),
            (MOD_LCTRL, VK_LCONTROL, false),
            (MOD_LALT, VK_LMENU, false),
            (MOD_LSHIFT, VK_LSHIFT, false),
            (MOD_RSHIFT, VK_RSHIFT, false),
        ];

        for &(bit, vk, extended) in specific {
            let is_tracked = (tracked & bit) != 0;
            let is_down = unsafe { GetAsyncKeyState(vk.0 as i32) } < 0;
            if is_tracked || is_down {
                inputs.push(make_keyup_input(vk, extended));
            }
        }

        // Also clear generic virtual keys if OS still reports them pressed.
        for vk in [VK_CONTROL, VK_MENU, VK_SHIFT] {
            if unsafe { GetAsyncKeyState(vk.0 as i32) } < 0 {
                inputs.push(make_keyup_input(vk, false));
            }
        }

        if !inputs.is_empty() {
            unsafe {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }
}

impl Drop for ModifierGuard {
    fn drop(&mut self) {
        Self::release_all(&self.tracker);
    }
}

fn make_keyup_input(vk: VIRTUAL_KEY, extended: bool) -> INPUT {
    let flags: KEYBD_EVENT_FLAGS = if extended {
        KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP
    } else {
        KEYEVENTF_KEYUP
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

struct RawInputWindowState {
    controller: Arc<TakeoverController>,
    start: Instant,
}

/// Handle owning the background Win32 `wp-raw-input` message-only window thread.
pub struct RawInputThreadHandle {
    hwnd_raw: Arc<AtomicIsize>,
    join: Option<JoinHandle<()>>,
}

impl RawInputThreadHandle {
    pub fn shutdown(&mut self) {
        let raw = self.hwnd_raw.swap(0, Ordering::AcqRel);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for RawInputThreadHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Spawn the dedicated Win32 `HWND_MESSAGE` + `RAWINPUTDEVICE` + `RegisterHotKey` thread.
pub fn spawn_raw_input_thread(
    controller: Arc<TakeoverController>,
) -> Result<RawInputThreadHandle, String> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);
    let hwnd_raw = Arc::new(AtomicIsize::new(0));
    let hwnd_store = Arc::clone(&hwnd_raw);

    let join = std::thread::Builder::new()
        .name("wp-raw-input".into())
        .spawn(move || unsafe {
            let hinstance = match GetModuleHandleW(None) {
                Ok(h) => h.into(),
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("GetModuleHandleW failed: {e:?}")));
                    return;
                }
            };

            let class_name = w!("WinPerceptRawInputMsgWindow");
            let mut reg_err: Option<String> = None;
            WINDOW_CLASS_ONCE.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(raw_input_wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                if RegisterClassExW(&wc) == 0 {
                    let err = GetLastError();
                    if err != ERROR_CLASS_ALREADY_EXISTS {
                        reg_err = Some(format!("RegisterClassExW failed: {err:?}"));
                    }
                }
            });
            if let Some(err) = reg_err {
                let _ = ready_tx.send(Err(err));
                return;
            }

            let state = Box::new(RawInputWindowState {
                controller,
                start: Instant::now(),
            });
            let state_ptr = Box::into_raw(state);

            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("WinPerceptRawInput"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                hinstance,
                Some(state_ptr as *const c_void),
            ) {
                Ok(h) => h,
                Err(e) => {
                    drop(Box::from_raw(state_ptr));
                    let _ =
                        ready_tx.send(Err(format!("CreateWindowExW(HWND_MESSAGE) failed: {e:?}")));
                    return;
                }
            };

            let devices = [
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x02, // Mouse
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                },
                RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x06, // Keyboard
                    dwFlags: RIDEV_INPUTSINK,
                    hwndTarget: hwnd,
                },
            ];
            if let Err(e) =
                RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                let _ = ready_tx.send(Err(format!("RegisterRawInputDevices failed: {e:?}")));
                return;
            }

            // Best-effort global kill-switch hotkey (Ctrl+Alt+Pause); Raw Input still catches VK_PAUSE/VK_CANCEL if busy.
            let _ = RegisterHotKey(
                hwnd,
                KILL_SWITCH_ID,
                MOD_CONTROL | MOD_ALT,
                VK_PAUSE.0 as u32,
            );

            hwnd_store.store(hwnd.0 as isize, Ordering::Release);
            let _ = ready_tx.send(Ok(hwnd.0 as isize));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            hwnd_store.store(0, Ordering::Release);
        })
        .map_err(|e| format!("failed to spawn wp-raw-input thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok(_)) => Ok(RawInputThreadHandle {
            hwnd_raw,
            join: Some(join),
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            let _ = join.join();
            Err("wp-raw-input thread exited before initialization".into())
        }
    }
}

unsafe extern "system" fn raw_input_wnd_proc(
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
        WM_INPUT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RawInputWindowState;
            if !ptr.is_null() {
                handle_wm_input(&*ptr, lparam);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_HOTKEY => {
            if wparam.0 == KILL_SWITCH_ID as usize {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RawInputWindowState;
                if !ptr.is_null() {
                    (*ptr).controller.trigger_kill_switch();
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = UnregisterHotKey(hwnd, KILL_SWITCH_ID);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RawInputWindowState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn handle_wm_input(state: &RawInputWindowState, lparam: LPARAM) {
    let hraw = HRAWINPUT(lparam.0 as *mut c_void);
    let hdr_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    if GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_size) != 0 || size == 0 {
        return;
    }

    let mut stack_buf = [0u64; 32];
    let mut heap_buf: Vec<u64> = Vec::new();
    let buf_ptr: *mut u8 = if (size as usize) <= std::mem::size_of_val(&stack_buf) {
        stack_buf.as_mut_ptr() as *mut u8
    } else {
        heap_buf.resize((size as usize + 7) / 8, 0);
        heap_buf.as_mut_ptr() as *mut u8
    };

    let copied = GetRawInputData(
        hraw,
        RID_INPUT,
        Some(buf_ptr as *mut c_void),
        &mut size,
        hdr_size,
    );
    if copied == u32::MAX || copied < hdr_size {
        return;
    }

    let raw = &*(buf_ptr as *const RAWINPUT);
    // Ignore synthetic SendInput (hDevice == 0).
    let is_physical = (raw.header.hDevice.0 as isize) != 0;
    if !is_physical {
        return;
    }

    if raw.header.dwType == RIM_TYPEMOUSE.0 {
        let mouse = raw.data.mouse;
        // MOUSE_MOVE_ABSOLUTE == 0x01; MOUSE_MOVE_RELATIVE == 0x00.
        let is_absolute = (mouse.usFlags.0 & 1) != 0;
        let dx = mouse.lLastX;
        let dy = mouse.lLastY;
        if dx != 0 || dy != 0 {
            let now_ms = state.start.elapsed().as_millis() as u64;
            let device_id = raw.header.hDevice.0 as usize as u64;
            state.controller.handle_raw_mouse_with_device(
                true,
                is_absolute,
                dx,
                dy,
                now_ms,
                device_id,
            );
        }
    } else if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        let kb = raw.data.keyboard;
        let vkey = kb.VKey;
        if vkey == 0 || vkey == 0xFF {
            return;
        }
        let is_key_up = (kb.Flags as u32 & RI_KEY_BREAK) != 0;
        state.controller.handle_raw_key(true, vkey, is_key_up);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::InProcessMtaWorker;
    use wp_core::takeover::{VK_CANCEL, VK_MENU};

    #[test]
    fn takeover_controller_ignores_synthetic_and_freezes_on_physical() {
        let frozen = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ModifierTracker::new());
        let (_worker, wake) =
            InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
        let ctrl = TakeoverController::new(250, 40, frozen, tracker, wake);

        assert!(ctrl.handle_raw_mouse(false, false, 500, 500, 10).is_none());
        assert!(ctrl.handle_raw_key(false, 0x41, false).is_none());
        assert!(!ctrl.is_frozen());

        // Below threshold -> not frozen
        assert!(ctrl.handle_raw_mouse(true, false, 10, 10, 20).is_none());
        assert!(!ctrl.is_frozen());

        // Exceed threshold -> frozen immediately
        assert_eq!(
            ctrl.handle_raw_mouse(true, false, 20, 15, 30),
            Some(TakeoverReason::PhysicalMouse)
        );
        assert!(ctrl.is_frozen());
        let lat = ctrl.measure_freeze_latency();
        assert!(lat.is_some());

        ctrl.resume();
        assert!(!ctrl.is_frozen());

        // Ctrl+Alt+Pause via VK_CANCEL triggers KillSwitch
        ctrl.handle_raw_key(true, VK_MENU, false);
        assert_eq!(
            ctrl.handle_raw_key(true, VK_CANCEL, false),
            Some(TakeoverReason::KillSwitch)
        );
        assert!(ctrl.is_frozen());
    }

    #[test]
    fn last_freeze_latency_ms_ignores_idle_time_before_preflight() {
        let frozen = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ModifierTracker::new());
        let (_worker, wake) =
            InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
        let ctrl = TakeoverController::new(250, 40, frozen, tracker, wake);

        assert_eq!(
            ctrl.handle_raw_key(true, 0x41, false),
            Some(TakeoverReason::PhysicalKeyboard)
        );
        let initial = ctrl.last_freeze_latency_ms().unwrap();
        assert!(
            initial < 20.0,
            "expected sub-20ms initial freeze latency, got {initial}"
        );
        std::thread::sleep(std::time::Duration::from_millis(35));
        let after_idle = ctrl.last_freeze_latency_ms().unwrap();
        assert!(
            (after_idle - initial).abs() < f64::EPSILON,
            "non-mutating read must not drift: {initial} vs {after_idle}"
        );
    }

    #[test]
    fn mouse_telemetry_captures_jitter_signature_trigger_and_caps_buffer() {
        let frozen = Arc::new(AtomicBool::new(false));
        let tracker = Arc::new(ModifierTracker::new());
        let (_worker, wake) =
            InProcessMtaWorker::spawn_with_control(Arc::clone(&frozen), Arc::clone(&tracker));
        let ctrl = TakeoverController::new(250, 40, frozen, tracker, wake);

        // Simulate rapid optical jitter (+2/-2 oscillating across 80 samples from device 0x1234).
        for i in 0..80u64 {
            let dx = if i % 2 == 0 { 2 } else { -2 };
            let _ = ctrl.handle_raw_mouse_with_device(true, false, dx, 0, i * 2, 0x1234);
        }
        let tel = ctrl.mouse_telemetry();
        assert_eq!(tel.total_samples, 80);
        assert_eq!(tel.rel_samples, 80);
        assert_eq!(tel.abs_samples, 0);
        assert_eq!(tel.max_step_manhattan, 2);
        assert_eq!(tel.net_dx, 0);
        assert_eq!(tel.net_dy, 0);
        assert_eq!(tel.distinct_devices, 1);
        assert_eq!(tel.sign_flips_x, 79);
        assert_eq!(
            tel.recent_samples.len(),
            wp_core::takeover::MAX_TAKEOVER_MOUSE_SAMPLES
        );
        let trig = tel.first_trigger_sample.expect("jitter crossed 40 units");
        assert!(trig.triggered);
        assert_eq!(trig.device_id, 0x1234);
        assert_eq!(trig.t_ms, 40); // sample #20 brings cumulative window sum to 42 (>40)

        // Resume clears per-episode telemetry while keeping window/threshold config.
        ctrl.resume();
        let after_resume = ctrl.mouse_telemetry();
        assert_eq!(after_resume.total_samples, 0);
        assert_eq!(after_resume.window_ms, 250);
        assert_eq!(after_resume.threshold_units, 40);
        assert!(after_resume.first_trigger_sample.is_none());
        assert!(after_resume.recent_samples.is_empty());

        // Absolute samples track abs_samples and compute delta from previous coordinate.
        let _ = ctrl.handle_raw_mouse_with_device(true, true, 1000, 1000, 500, 0x5678);
        let _ = ctrl.handle_raw_mouse_with_device(true, true, 1050, 1020, 510, 0x5678);
        let abs_tel = ctrl.mouse_telemetry();
        assert_eq!(abs_tel.abs_samples, 2);
        assert_eq!(abs_tel.total_manhattan, 70);
        assert_eq!(abs_tel.max_step_manhattan, 70);
        assert_eq!(abs_tel.distinct_devices, 1);
        assert_eq!(abs_tel.recent_samples[0].manhattan, 0);
        assert_eq!(abs_tel.recent_samples[1].manhattan, 70);
    }
}
