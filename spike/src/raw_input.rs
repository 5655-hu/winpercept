//! `Raw Input` (`WM_INPUT` + `RIDEV_INPUTSINK`) probe verifying physical hardware
//! (`RAWINPUTHEADER.hDevice != 0`) vs injected `SendInput` (`hDevice == 0`) separation
//! and live `SlidingMouseWindow` takeover triggering.

use crate::pack::SlidingMouseWindow;
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, KillTimer, PeekMessageW,
    RegisterClassExW, SetTimer, TranslateMessage, HWND_MESSAGE, MSG, PM_REMOVE, WM_INPUT,
    WM_TIMER, WNDCLASSEXW,
};

#[derive(Default)]
struct ProbeStats {
    physical_mouse: usize,
    injected_mouse: usize,
    physical_key: usize,
    injected_key: usize,
    takeover_triggered_at_ms: Option<u64>,
    max_window_sum: i64,
}

struct ProbeState {
    started_at: Instant,
    mouse_window: SlidingMouseWindow,
    stats: ProbeStats,
}

thread_local! {
    static STATE: RefCell<Option<ProbeState>> = const { RefCell::new(None) };
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_INPUT {
        handle_wm_input(lparam);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn handle_wm_input(lparam: LPARAM) {
    let hraw = HRAWINPUT(lparam.0 as *mut _);
    let mut size = 0u32;
    let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    if GetRawInputData(hraw, RID_INPUT, None, &mut size, header_size) != 0 || size == 0 {
        return;
    }

    let mut buf = vec![0u8; size as usize];
    let read = GetRawInputData(
        hraw,
        RID_INPUT,
        Some(buf.as_mut_ptr() as *mut _),
        &mut size,
        header_size,
    );
    if read == u32::MAX || (read as usize) < std::mem::size_of::<RAWINPUTHEADER>() {
        return;
    }

    let raw = &*(buf.as_ptr() as *const RAWINPUT);
    let is_physical = (raw.header.hDevice.0 as isize) != 0;

    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return;
        };
        let now_ms = state.started_at.elapsed().as_millis() as u64;

        if raw.header.dwType == RIM_TYPEMOUSE.0 {
            let m = raw.data.mouse;
            if is_physical {
                state.stats.physical_mouse += 1;
                let (triggered, sum) = state.mouse_window.push(now_ms, m.lLastX, m.lLastY);
                state.stats.max_window_sum = state.stats.max_window_sum.max(sum);
                if triggered && state.stats.takeover_triggered_at_ms.is_none() {
                    state.stats.takeover_triggered_at_ms = Some(now_ms);
                    println!(
                        "  [TAKEOVER] physical mouse threshold exceeded at {}ms (window_sum={} units)",
                        now_ms, sum
                    );
                }
            } else {
                state.stats.injected_mouse += 1;
                println!(
                    "  [INJECTED_MOUSE] t={}ms dx={} dy={} hDevice=0 (ignored by takeover)",
                    now_ms, m.lLastX, m.lLastY
                );
            }
        } else if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
            let k = raw.data.keyboard;
            if is_physical {
                state.stats.physical_key += 1;
                println!(
                    "  [PHYSICAL_KEY] t={}ms vkey=0x{:02X} flags=0x{:X} hDevice={:?}",
                    now_ms, k.VKey, k.Flags, raw.header.hDevice.0
                );
            } else {
                state.stats.injected_key += 1;
                println!(
                    "  [INJECTED_KEY] t={}ms vkey=0x{:02X} hDevice=0",
                    now_ms, k.VKey
                );
            }
        }
    });
}

fn inject_synthetic_micro_move() {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 1,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn run_raw_input_probe(seconds: u64, inject_self_test: bool) -> Result<(), String> {
    unsafe {
        let hinstance = GetModuleHandleW(None)
            .map_err(|e| format!("GetModuleHandleW failed: {e:?}"))?;
        let class_name = w!("WinPerceptPhase0RawInputProbe");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            w!("WinPercept RawInput Probe"),
            Default::default(),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("CreateWindowExW(HWND_MESSAGE) failed: {e:?}"))?;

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
        RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            .map_err(|e| format!("RegisterRawInputDevices failed: {e:?}"))?;

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(ProbeState {
                started_at: Instant::now(),
                mouse_window: SlidingMouseWindow::new(250, 40),
                stats: ProbeStats::default(),
            });
        });

        println!(
            "Raw Input probe active for {}s (move mouse / press keys to test hDevice != 0; inject={})...",
            seconds, inject_self_test
        );

        let _timer = SetTimer(hwnd, 1, 50, None);
        let started_at = Instant::now();
        let deadline = started_at + Duration::from_secs(seconds.max(1));
        let mut injected_once = false;

        let mut msg = MSG::default();
        while Instant::now() < deadline {
            if inject_self_test && !injected_once && started_at.elapsed() >= Duration::from_millis(300) {
                inject_synthetic_micro_move();
                injected_once = true;
            }
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message != WM_TIMER {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let _ = KillTimer(hwnd, 1);
        let _ = DestroyWindow(hwnd);

        STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().take() {
                let s = state.stats;
                println!("--- Raw Input Summary ---");
                println!(
                    "physical_mouse={} | injected_mouse={} | physical_key={} | injected_key={}",
                    s.physical_mouse, s.injected_mouse, s.physical_key, s.injected_key
                );
                println!(
                    "max_sliding_window_sum={} | takeover_triggered_at_ms={:?}",
                    s.max_window_sum, s.takeover_triggered_at_ms
                );
            }
        });
    }
    Ok(())
}
