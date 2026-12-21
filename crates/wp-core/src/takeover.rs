//! Pure-Rust human takeover state machine, sliding-window mouse displacement detector,
//! `Ctrl+Alt+Pause` (`VK_PAUSE` / `VK_CANCEL`) chord detector, and cross-module `ModifierTracker`.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};

/// Virtual-key constants (Win32-compatible, zero Win32 dependency).
pub const VK_CANCEL: u16 = 0x03;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_PAUSE: u16 = 0x13;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_RSHIFT: u16 = 0xA1;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_RCONTROL: u16 = 0xA3;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_RMENU: u16 = 0xA5;

/// Bitmask constants for `ModifierTracker`.
pub const MOD_LCTRL: u32 = 1 << 0;
pub const MOD_RCTRL: u32 = 1 << 1;
pub const MOD_LALT: u32 = 1 << 2;
pub const MOD_RALT: u32 = 1 << 3;
pub const MOD_LSHIFT: u32 = 1 << 4;
pub const MOD_RSHIFT: u32 = 1 << 5;
pub const MOD_LWIN: u32 = 1 << 6;
pub const MOD_RWIN: u32 = 1 << 7;
pub const MOD_CTRL_ANY: u32 = MOD_LCTRL | MOD_RCTRL;
pub const MOD_ALT_ANY: u32 = MOD_LALT | MOD_RALT;
pub const MOD_SHIFT_ANY: u32 = MOD_LSHIFT | MOD_RSHIFT;

/// Reason the agent was frozen for human takeover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverReason {
    PhysicalMouse,
    PhysicalKeyboard,
    KillSwitch,
    ManualPause,
}

impl TakeoverReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PhysicalMouse => "physical_mouse",
            Self::PhysicalKeyboard => "physical_keyboard",
            Self::KillSwitch => "kill_switch",
            Self::ManualPause => "manual_pause",
        }
    }
}

/// Maximum raw physical mouse samples retained per takeover episode.
pub const MAX_TAKEOVER_MOUSE_SAMPLES: usize = 64;

/// One bounded, privacy-safe raw physical mouse displacement sample (`WM_INPUT`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverMouseSample {
    pub t_ms: u64,
    pub device_id: u64,
    pub is_absolute: bool,
    pub x: i32,
    pub y: i32,
    pub manhattan: i64,
    pub window_sum: i64,
    pub triggered: bool,
}

/// Bounded raw mouse displacement summary & ring buffer to distinguish real movement
/// from optical jitter, high-polling sensor noise, or absolute-coordinate mapping.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverMouseTelemetry {
    pub window_ms: u64,
    pub threshold_units: i64,
    pub total_samples: u64,
    pub total_manhattan: i64,
    pub max_step_manhattan: i64,
    pub abs_samples: u64,
    pub rel_samples: u64,
    pub sign_flips_x: u64,
    pub sign_flips_y: u64,
    pub distinct_devices: u32,
    pub net_dx: i64,
    pub net_dy: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_trigger_sample: Option<TakeoverMouseSample>,
    #[serde(default)]
    pub recent_samples: VecDeque<TakeoverMouseSample>,
    #[serde(skip)]
    last_sign_x: i8,
    #[serde(skip)]
    last_sign_y: i8,
    #[serde(skip)]
    seen_devices: Vec<u64>,
}

impl TakeoverMouseTelemetry {
    pub fn new(window_ms: u64, threshold_units: i64) -> Self {
        Self {
            window_ms: window_ms.max(1),
            threshold_units: threshold_units.max(1),
            ..Default::default()
        }
    }

    pub fn reset(&mut self) {
        let window_ms = self.window_ms;
        let threshold_units = self.threshold_units;
        *self = Self::new(window_ms, threshold_units);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        t_ms: u64,
        device_id: u64,
        is_absolute: bool,
        raw_x: i32,
        raw_y: i32,
        eff_dx: i64,
        eff_dy: i64,
        manhattan: i64,
        window_sum: i64,
        triggered: bool,
        is_first_trigger: bool,
    ) {
        self.total_samples = self.total_samples.saturating_add(1);
        self.total_manhattan = self.total_manhattan.saturating_add(manhattan);
        if manhattan > self.max_step_manhattan {
            self.max_step_manhattan = manhattan;
        }
        if is_absolute {
            self.abs_samples = self.abs_samples.saturating_add(1);
        } else {
            self.rel_samples = self.rel_samples.saturating_add(1);
        }
        self.net_dx = self.net_dx.saturating_add(eff_dx);
        self.net_dy = self.net_dy.saturating_add(eff_dy);

        if eff_dx != 0 {
            let s: i8 = if eff_dx > 0 { 1 } else { -1 };
            if self.last_sign_x != 0 && self.last_sign_x != s {
                self.sign_flips_x = self.sign_flips_x.saturating_add(1);
            }
            self.last_sign_x = s;
        }
        if eff_dy != 0 {
            let s: i8 = if eff_dy > 0 { 1 } else { -1 };
            if self.last_sign_y != 0 && self.last_sign_y != s {
                self.sign_flips_y = self.sign_flips_y.saturating_add(1);
            }
            self.last_sign_y = s;
        }

        if device_id != 0 && !self.seen_devices.contains(&device_id) && self.seen_devices.len() < 16
        {
            self.seen_devices.push(device_id);
            self.distinct_devices = self.seen_devices.len() as u32;
        }

        let sample = TakeoverMouseSample {
            t_ms,
            device_id,
            is_absolute,
            x: raw_x,
            y: raw_y,
            manhattan,
            window_sum,
            triggered,
        };
        if is_first_trigger && self.first_trigger_sample.is_none() {
            self.first_trigger_sample = Some(sample.clone());
        }
        if self.recent_samples.len() >= MAX_TAKEOVER_MOUSE_SAMPLES {
            self.recent_samples.pop_front();
        }
        self.recent_samples.push_back(sample);
    }
}

/// Sliding-window Manhattan displacement detector that ignores touchpad micro-drift
/// while triggering promptly when cumulative physical motion exceeds `threshold_units`.
#[derive(Debug, Clone)]
pub struct SlidingMouseWindow {
    window_ms: u64,
    threshold_units: i64,
    samples: VecDeque<(u64, i64)>,
    running_sum: i64,
    last_abs: Option<(i32, i32)>,
}

impl SlidingMouseWindow {
    pub fn new(window_ms: u64, threshold_units: i64) -> Self {
        Self {
            window_ms: window_ms.max(1),
            threshold_units: threshold_units.max(1),
            samples: VecDeque::new(),
            running_sum: 0,
            last_abs: None,
        }
    }

    pub fn window_ms(&self) -> u64 {
        self.window_ms
    }

    pub fn threshold_units(&self) -> i64 {
        self.threshold_units
    }

    pub fn running_sum(&self) -> i64 {
        self.running_sum
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.running_sum = 0;
        self.last_abs = None;
    }

    fn prune_before(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(self.window_ms);
        while let Some(&(ts, dist)) = self.samples.front() {
            if ts < cutoff {
                self.samples.pop_front();
                self.running_sum = self.running_sum.saturating_sub(dist);
            } else {
                break;
            }
        }
    }

    /// Record a direct Manhattan distance unit at `now_ms`. Returns `true` if threshold exceeded.
    pub fn record_delta(&mut self, now_ms: u64, manhattan_dist: i64) -> bool {
        self.prune_before(now_ms);
        let d = manhattan_dist.max(0);
        if d > 0 {
            self.samples.push_back((now_ms, d));
            self.running_sum += d;
        }
        self.running_sum > self.threshold_units
    }

    /// Record a relative `MOUSE_MOVE_RELATIVE` motion `(dx, dy)`. Returns `true` if threshold exceeded.
    pub fn record_relative(&mut self, now_ms: u64, dx: i32, dy: i32) -> bool {
        self.record_relative_detailed(now_ms, dx, dy).0
    }

    /// Record a relative motion and return `(exceeded, eff_dx, eff_dy, manhattan, window_sum)`.
    pub fn record_relative_detailed(
        &mut self,
        now_ms: u64,
        dx: i32,
        dy: i32,
    ) -> (bool, i64, i64, i64, i64) {
        let eff_dx = dx as i64;
        let eff_dy = dy as i64;
        let dist = eff_dx.abs().saturating_add(eff_dy.abs());
        let exceeded = self.record_delta(now_ms, dist);
        (exceeded, eff_dx, eff_dy, dist, self.running_sum)
    }

    /// Record a `MOUSE_MOVE_ABSOLUTE` sample `(abs_x, abs_y)`, computing delta from previous sample.
    pub fn record_absolute(&mut self, now_ms: u64, abs_x: i32, abs_y: i32) -> bool {
        self.record_absolute_detailed(now_ms, abs_x, abs_y).0
    }

    /// Record an absolute sample and return `(exceeded, eff_dx, eff_dy, manhattan, window_sum)`.
    pub fn record_absolute_detailed(
        &mut self,
        now_ms: u64,
        abs_x: i32,
        abs_y: i32,
    ) -> (bool, i64, i64, i64, i64) {
        self.prune_before(now_ms);
        let Some((lx, ly)) = self.last_abs else {
            self.last_abs = Some((abs_x, abs_y));
            let exceeded = self.running_sum > self.threshold_units;
            return (exceeded, 0, 0, 0, self.running_sum);
        };
        self.last_abs = Some((abs_x, abs_y));
        let eff_dx = abs_x as i64 - lx as i64;
        let eff_dy = abs_y as i64 - ly as i64;
        let dist = eff_dx.abs().saturating_add(eff_dy.abs());
        let exceeded = self.record_delta(now_ms, dist);
        (exceeded, eff_dx, eff_dy, dist, self.running_sum)
    }
}

/// Pure-Rust takeover state core shared across `wp-core` tests and `wp-cli` daemon.
#[derive(Debug, Clone)]
pub struct TakeoverCore {
    pub frozen: bool,
    pub reason: Option<TakeoverReason>,
    pub events_count: u64,
    pub episode_count: u64,
    pub events_in_episode: u64,
    pub last_freeze_latency_ms: Option<f64>,
    pub mouse_window: SlidingMouseWindow,
    pub mouse_telemetry: TakeoverMouseTelemetry,
    pub ctrl_down: bool,
    pub alt_down: bool,
}

impl TakeoverCore {
    pub fn new(window_ms: u64, threshold_units: i64) -> Self {
        Self {
            frozen: false,
            reason: None,
            events_count: 0,
            episode_count: 0,
            events_in_episode: 0,
            last_freeze_latency_ms: None,
            mouse_window: SlidingMouseWindow::new(window_ms, threshold_units),
            mouse_telemetry: TakeoverMouseTelemetry::new(window_ms, threshold_units),
            ctrl_down: false,
            alt_down: false,
        }
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    pub fn trigger(&mut self, reason: TakeoverReason) -> bool {
        let was_frozen = self.frozen;
        self.frozen = true;
        if reason == TakeoverReason::KillSwitch || self.reason.is_none() {
            self.reason = Some(reason);
        }
        self.events_count += 1;
        if !was_frozen {
            self.episode_count += 1;
        }
        self.events_in_episode += 1;
        !was_frozen
    }

    pub fn record_freeze_latency(&mut self, latency_ms: f64) {
        self.last_freeze_latency_ms = Some(latency_ms);
    }

    pub fn resume(&mut self) {
        self.frozen = false;
        self.reason = None;
        self.events_in_episode = 0;
        self.ctrl_down = false;
        self.alt_down = false;
        self.mouse_window.reset();
        self.mouse_telemetry.reset();
    }

    /// Handle a raw mouse event. Injected events (`is_physical == false`) are always ignored.
    pub fn on_raw_mouse(
        &mut self,
        is_physical: bool,
        is_absolute: bool,
        x: i32,
        y: i32,
        now_ms: u64,
    ) -> Option<TakeoverReason> {
        self.on_raw_mouse_with_device(is_physical, is_absolute, x, y, now_ms, 0)
    }

    /// Handle a raw mouse event tagged with its opaque Win32 `hDevice` handle (`0` if omitted).
    pub fn on_raw_mouse_with_device(
        &mut self,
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
        let was_frozen = self.frozen;
        let (exceeded, eff_dx, eff_dy, manhattan, window_sum) = if is_absolute {
            self.mouse_window.record_absolute_detailed(now_ms, x, y)
        } else {
            self.mouse_window.record_relative_detailed(now_ms, x, y)
        };
        let is_first_trigger = exceeded && !was_frozen;
        self.mouse_telemetry.record(
            now_ms,
            device_id,
            is_absolute,
            x,
            y,
            eff_dx,
            eff_dy,
            manhattan,
            window_sum,
            exceeded,
            is_first_trigger,
        );
        if exceeded {
            self.trigger(TakeoverReason::PhysicalMouse);
            Some(TakeoverReason::PhysicalMouse)
        } else {
            None
        }
    }

    /// Handle a raw keyboard event (`vkey`, `is_key_up`).
    ///
    /// - Injected events (`is_physical == false`) are ignored.
    /// - Tracks `Ctrl` and `Alt` modifier chord state.
    /// - Matches `Ctrl+Alt+Pause` on BOTH `VK_PAUSE` (`0x13`) and `VK_CANCEL` (`0x03`).
    /// - Any physical key-down freezes immediately.
    pub fn on_raw_key(
        &mut self,
        is_physical: bool,
        vkey: u16,
        is_key_up: bool,
    ) -> Option<TakeoverReason> {
        if !is_physical {
            return None;
        }

        match vkey {
            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => {
                self.ctrl_down = !is_key_up;
            }
            VK_MENU | VK_LMENU | VK_RMENU => {
                self.alt_down = !is_key_up;
            }
            _ => {}
        }

        if is_key_up {
            return None;
        }

        // Windows translates Ctrl+Pause to VK_CANCEL (0x03); Ctrl+Alt+Pause can emit either VK_PAUSE or VK_CANCEL.
        let is_kill_chord = (vkey == VK_PAUSE && self.ctrl_down && self.alt_down)
            || (vkey == VK_CANCEL && (self.ctrl_down && self.alt_down || self.alt_down));

        if is_kill_chord {
            self.trigger(TakeoverReason::KillSwitch);
            Some(TakeoverReason::KillSwitch)
        } else {
            self.trigger(TakeoverReason::PhysicalKeyboard);
            Some(TakeoverReason::PhysicalKeyboard)
        }
    }
}

/// Lock-free atomic bitmask tracking synthetic modifier keys held by `SendInput`.
#[derive(Debug, Default)]
pub struct ModifierTracker {
    held_mask: AtomicU32,
}

impl ModifierTracker {
    pub const fn new() -> Self {
        Self {
            held_mask: AtomicU32::new(0),
        }
    }

    pub fn mark_down(&self, bits: u32) {
        self.held_mask.fetch_or(bits, Ordering::SeqCst);
    }

    pub fn mark_up(&self, bits: u32) {
        self.held_mask.fetch_and(!bits, Ordering::SeqCst);
    }

    pub fn held_mask(&self) -> u32 {
        self.held_mask.load(Ordering::SeqCst)
    }

    pub fn take_all(&self) -> u32 {
        self.held_mask.swap(0, Ordering::SeqCst)
    }

    /// Acquire an RAII guard that marks `bits` held and clears them on `Drop`.
    pub fn scoped<'a>(&'a self, bits: u32) -> ScopedModifier<'a> {
        self.mark_down(bits);
        ScopedModifier {
            tracker: self,
            bits,
            armed: true,
            on_release: None,
        }
    }

    /// Acquire an RAII guard that marks `bits` held and invokes `release(bits)` on `Drop`
    /// unless explicitly disarmed after manual release.
    pub fn scoped_with_release<'a, F>(&'a self, bits: u32, release: F) -> ScopedModifier<'a>
    where
        F: FnOnce(u32) + 'a,
    {
        self.mark_down(bits);
        ScopedModifier {
            tracker: self,
            bits,
            armed: true,
            on_release: Some(Box::new(release)),
        }
    }
}

/// RAII modifier guard ensuring `ModifierTracker` (and optional Win32 `KEYUP` callback)
/// is always cleaned up on scope exit or panic unwind.
pub struct ScopedModifier<'a> {
    tracker: &'a ModifierTracker,
    bits: u32,
    armed: bool,
    on_release: Option<Box<dyn FnOnce(u32) + 'a>>,
}

impl<'a> ScopedModifier<'a> {
    /// Clear tracking bits and skip the `on_release` callback on drop (after manual release).
    pub fn disarm(mut self) {
        self.armed = false;
        self.tracker.mark_up(self.bits);
        self.on_release = None;
    }
}

impl<'a> Drop for ScopedModifier<'a> {
    fn drop(&mut self) {
        self.tracker.mark_up(self.bits);
        if self.armed {
            if let Some(cb) = self.on_release.take() {
                cb(self.bits);
            }
        }
    }
}
