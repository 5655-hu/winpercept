//! Window-scoped `SetWinEventHook` + UIA3 event cache (max 3 HWNDs LRU) with
//! 25ms burst coalescing, `EVENT_OBJECT_DESTROY` cleanup, `3000ms` silent-redraw
//! dirty safeguard, and `Condvar` wakeup for `WaitForEvents` and `EffectWitness`.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, VARIANT};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationPropertyChangedEventHandler,
    IUIAutomationPropertyChangedEventHandler_Vtbl, IUIAutomationStructureChangedEventHandler,
    IUIAutomationStructureChangedEventHandler_Vtbl, SetWinEventHook, StructureChangeType,
    TreeScope_Subtree, UIA_BoundingRectanglePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_IsEnabledPropertyId, UIA_NamePropertyId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_ToggleToggleStatePropertyId,
    UIA_ValueValuePropertyId, UnhookWinEvent, HWINEVENTHOOK, UIA_PROPERTY_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetAncestor, GetMessageW, PeekMessageW, PostThreadMessageW, TranslateMessage,
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_DIALOGSTART,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MENUPOPUPSTART, GA_ROOT, MSG, PM_NOREMOVE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::UiEventRecord;

/// Maximum number of simultaneously watched HWNDs (LRU-evicted).
pub const MAX_WATCHED_HWNDS: usize = 3;
/// Burst coalescing window in milliseconds.
pub const COALESCE_WINDOW_MS: u64 = 25;
/// Silent-redraw safeguard ceiling in milliseconds.
pub const SILENT_REDRAW_STALE_MS: u64 = 3000;
/// Maximum retained event records in ring buffer.
const MAX_EVENT_HISTORY: usize = 256;

const OBJID_WINDOW: i32 = 0;
const CHILDID_SELF: i32 = 0;

struct WinEventSink {
    shared: Weak<WatchShared>,
    wake: Arc<(Mutex<u64>, Condvar)>,
}

static GLOBAL_WINEVENT_SINK: OnceLock<Mutex<Option<WinEventSink>>> = OnceLock::new();

fn global_sink() -> &'static Mutex<Option<WinEventSink>> {
    GLOBAL_WINEVENT_SINK.get_or_init(|| Mutex::new(None))
}

struct WatchInner {
    watched_hwnds: Vec<u64>,
    dead_hwnds: Vec<u64>,
    events: VecDeque<UiEventRecord>,
    next_seq: u64,
    dirty_all: bool,
    dirty_hwnds: HashMap<u64, bool>,
    win_epoch: u64,
    last_event_ms: Option<u64>,
    last_event_ms_by_hwnd: HashMap<u64, u64>,
    last_non_location_event_ms_by_hwnd: HashMap<u64, u64>,
    last_global_transition_ms: Option<u64>,
    last_coalesce_ms: HashMap<(u64, &'static str, String), u64>,
    last_location_change_by_hwnd: HashMap<u64, u64>,
    last_location_change_global: Option<u64>,
    last_refresh_ms: HashMap<u64, u64>,
}

impl WatchInner {
    fn new() -> Self {
        Self {
            watched_hwnds: Vec::new(),
            dead_hwnds: Vec::new(),
            events: VecDeque::with_capacity(MAX_EVENT_HISTORY),
            next_seq: 0,
            dirty_all: false,
            dirty_hwnds: HashMap::new(),
            win_epoch: 0,
            last_event_ms: None,
            last_event_ms_by_hwnd: HashMap::new(),
            last_non_location_event_ms_by_hwnd: HashMap::new(),
            last_global_transition_ms: None,
            last_coalesce_ms: HashMap::new(),
            last_location_change_by_hwnd: HashMap::new(),
            last_location_change_global: None,
            last_refresh_ms: HashMap::new(),
        }
    }
}

pub struct WatchShared {
    start: Instant,
    inner: Mutex<WatchInner>,
}

impl WatchShared {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            inner: Mutex::new(WatchInner::new()),
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn record_event(
        &self,
        wake: &Arc<(Mutex<u64>, Condvar)>,
        hwnd: u64,
        kind: &'static str,
        detail: String,
        is_location_change: bool,
        bump_epoch: bool,
        is_destroy: bool,
    ) {
        let now = self.now_ms();
        let mut should_notify = false;

        if let Ok(mut guard) = self.inner.lock() {
            guard.last_event_ms = Some(now);
            guard.dirty_all = true;
            if hwnd != 0 {
                guard.dirty_hwnds.insert(hwnd, true);
                guard.last_event_ms_by_hwnd.insert(hwnd, now);
                if !is_location_change {
                    guard.last_non_location_event_ms_by_hwnd.insert(hwnd, now);
                }
            }

            if is_location_change {
                if hwnd != 0 {
                    guard.last_location_change_by_hwnd.insert(hwnd, now);
                }
                guard.last_location_change_global = Some(now);
            }

            if bump_epoch || kind == "foreground" {
                guard.last_global_transition_ms = Some(now);
            }

            if bump_epoch {
                guard.win_epoch = guard.win_epoch.saturating_add(1);
            }

            if is_destroy && hwnd != 0 {
                guard.watched_hwnds.retain(|&h| h != hwnd);
                if !guard.dead_hwnds.contains(&hwnd) {
                    guard.dead_hwnds.push(hwnd);
                }
                guard.last_location_change_by_hwnd.remove(&hwnd);
                guard.last_event_ms_by_hwnd.remove(&hwnd);
                guard.last_non_location_event_ms_by_hwnd.remove(&hwnd);
                guard.last_refresh_ms.remove(&hwnd);
                guard.dirty_hwnds.remove(&hwnd);
                guard.last_coalesce_ms.retain(|k, _| k.0 != hwnd);
            }

            if guard.last_coalesce_ms.len() > 256 {
                guard
                    .last_coalesce_ms
                    .retain(|_, ts| now.saturating_sub(*ts) < 5000);
            }

            let coalesce_key = (hwnd, kind, detail.clone());
            let in_coalesce_window = guard
                .last_coalesce_ms
                .get(&coalesce_key)
                .map(|&prev| now.saturating_sub(prev) < COALESCE_WINDOW_MS)
                .unwrap_or(false);

            if !in_coalesce_window || bump_epoch {
                guard.last_coalesce_ms.insert(coalesce_key, now);
                guard.next_seq = guard.next_seq.saturating_add(1);
                let seq = guard.next_seq;
                if guard.events.len() >= MAX_EVENT_HISTORY {
                    guard.events.pop_front();
                }
                guard.events.push_back(UiEventRecord {
                    seq,
                    hwnd,
                    kind: kind.to_string(),
                    detail,
                    timestamp_ms: now,
                });
                should_notify = true;
            }
        }

        if should_notify {
            if let Ok(mut w) = wake.0.lock() {
                *w = w.wrapping_add(1);
            }
            wake.1.notify_all();
        }
    }

    fn is_watched(&self, hwnd: u64) -> bool {
        self.inner
            .lock()
            .map(|g| g.watched_hwnds.contains(&hwnd))
            .unwrap_or(false)
    }

    fn needs_stability_check(&self, hwnd: u64) -> bool {
        let now = self.now_ms();
        let Ok(g) = self.inner.lock() else {
            return true;
        };
        if !g.watched_hwnds.contains(&hwnd) {
            return true;
        }
        match g.last_location_change_by_hwnd.get(&hwnd) {
            Some(&ts) => now.saturating_sub(ts) <= 200,
            None => false,
        }
    }

    fn is_clean_within(&self, hwnd: u64, max_age_ms: u64) -> bool {
        let now = self.now_ms();
        let Ok(g) = self.inner.lock() else {
            return false;
        };
        if !g.watched_hwnds.contains(&hwnd) {
            return false;
        }
        if g.dirty_hwnds.get(&hwnd) != Some(&false) {
            return false;
        }
        match g.last_refresh_ms.get(&hwnd) {
            Some(&ts) => now.saturating_sub(ts) <= max_age_ms,
            None => false,
        }
    }

    fn last_relevant_event_ms(&self, hwnd: u64) -> Option<u64> {
        let g = self.inner.lock().ok()?;
        let per_hwnd = g.last_non_location_event_ms_by_hwnd.get(&hwnd).copied();
        let global_tr = g.last_global_transition_ms;
        match (per_hwnd, global_tr) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn relevant_event_stamp(&self, hwnd: u64) -> (Option<u64>, Option<u64>) {
        let Ok(g) = self.inner.lock() else {
            return (None, None);
        };
        (
            g.last_event_ms_by_hwnd.get(&hwnd).copied(),
            g.last_global_transition_ms,
        )
    }
}

fn wake_notify(wake: &Arc<(Mutex<u64>, Condvar)>) {
    if let Ok(mut w) = wake.0.lock() {
        *w = w.wrapping_add(1);
    }
    wake.1.notify_all();
}

const AGILE_OBJECT_IID: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
const S_OK_HR: HRESULT = HRESULT(0);
const E_POINTER_HR: HRESULT = HRESULT(0x8000_4003_u32 as i32);
const E_NOINTERFACE_HR: HRESULT = HRESULT(0x8000_4002_u32 as i32);

#[repr(C)]
struct ComStructureHandler {
    vtable: &'static IUIAutomationStructureChangedEventHandler_Vtbl,
    ref_count: AtomicU32,
    hwnd: u64,
    shared: Arc<WatchShared>,
    wake: Arc<(Mutex<u64>, Condvar)>,
}

impl ComStructureHandler {
    const VTABLE: IUIAutomationStructureChangedEventHandler_Vtbl =
        IUIAutomationStructureChangedEventHandler_Vtbl {
            base__: IUnknown_Vtbl {
                QueryInterface: Self::query_interface,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            HandleStructureChangedEvent: Self::handle_structure_changed_event,
        };

    fn into_interface(
        hwnd: u64,
        shared: Arc<WatchShared>,
        wake: Arc<(Mutex<u64>, Condvar)>,
    ) -> IUIAutomationStructureChangedEventHandler {
        let ptr = Box::into_raw(Box::new(Self {
            vtable: &Self::VTABLE,
            ref_count: AtomicU32::new(1),
            hwnd,
            shared,
            wake,
        }));
        unsafe { IUIAutomationStructureChangedEventHandler::from_raw(ptr as *mut c_void) }
    }

    unsafe extern "system" fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        interface: *mut *mut c_void,
    ) -> HRESULT {
        if iid.is_null() || interface.is_null() {
            return E_POINTER_HR;
        }
        let iid = &*iid;
        if *iid == IUnknown::IID
            || *iid == IUIAutomationStructureChangedEventHandler::IID
            || *iid == AGILE_OBJECT_IID
        {
            *interface = this;
            Self::add_ref(this);
            S_OK_HR
        } else {
            *interface = std::ptr::null_mut();
            E_NOINTERFACE_HR
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        let me = &*(this as *const Self);
        me.ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let me = &*(this as *const Self);
        let prev = me.ref_count.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            drop(Box::from_raw(this as *mut Self));
        }
        prev - 1
    }

    unsafe extern "system" fn handle_structure_changed_event(
        this: *mut c_void,
        _sender: *mut c_void,
        changetype: StructureChangeType,
        _runtimeid: *const SAFEARRAY,
    ) -> HRESULT {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let me = &*(this as *const Self);
            let detail = format!("structure_{}", changetype.0);
            me.shared.record_event(
                &me.wake,
                me.hwnd,
                "structure_changed",
                detail,
                false,
                false,
                false,
            );
        }));
        S_OK_HR
    }
}

#[repr(C)]
struct ComPropertyHandler {
    vtable: &'static IUIAutomationPropertyChangedEventHandler_Vtbl,
    ref_count: AtomicU32,
    hwnd: u64,
    shared: Arc<WatchShared>,
    wake: Arc<(Mutex<u64>, Condvar)>,
}

impl ComPropertyHandler {
    const VTABLE: IUIAutomationPropertyChangedEventHandler_Vtbl =
        IUIAutomationPropertyChangedEventHandler_Vtbl {
            base__: IUnknown_Vtbl {
                QueryInterface: Self::query_interface,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            HandlePropertyChangedEvent: Self::handle_property_changed_event,
        };

    fn into_interface(
        hwnd: u64,
        shared: Arc<WatchShared>,
        wake: Arc<(Mutex<u64>, Condvar)>,
    ) -> IUIAutomationPropertyChangedEventHandler {
        let ptr = Box::into_raw(Box::new(Self {
            vtable: &Self::VTABLE,
            ref_count: AtomicU32::new(1),
            hwnd,
            shared,
            wake,
        }));
        unsafe { IUIAutomationPropertyChangedEventHandler::from_raw(ptr as *mut c_void) }
    }

    unsafe extern "system" fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        interface: *mut *mut c_void,
    ) -> HRESULT {
        if iid.is_null() || interface.is_null() {
            return E_POINTER_HR;
        }
        let iid = &*iid;
        if *iid == IUnknown::IID
            || *iid == IUIAutomationPropertyChangedEventHandler::IID
            || *iid == AGILE_OBJECT_IID
        {
            *interface = this;
            Self::add_ref(this);
            S_OK_HR
        } else {
            *interface = std::ptr::null_mut();
            E_NOINTERFACE_HR
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        let me = &*(this as *const Self);
        me.ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let me = &*(this as *const Self);
        let prev = me.ref_count.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            drop(Box::from_raw(this as *mut Self));
        }
        prev - 1
    }

    unsafe extern "system" fn handle_property_changed_event(
        this: *mut c_void,
        _sender: *mut c_void,
        propertyid: UIA_PROPERTY_ID,
        _newvalue: MaybeUninit<VARIANT>,
    ) -> HRESULT {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let me = &*(this as *const Self);
            let prop_label = match propertyid {
                p if p == UIA_NamePropertyId => "Name",
                p if p == UIA_ValueValuePropertyId => "Value",
                p if p == UIA_IsEnabledPropertyId => "IsEnabled",
                p if p == UIA_ToggleToggleStatePropertyId => "ToggleState",
                p if p == UIA_ExpandCollapseExpandCollapseStatePropertyId => "ExpandCollapseState",
                p if p == UIA_SelectionItemIsSelectedPropertyId => "IsSelected",
                p if p == UIA_BoundingRectanglePropertyId => "BoundingRectangle",
                _ => "Property",
            };
            let is_location_change = propertyid.0 == UIA_BoundingRectanglePropertyId.0;
            me.shared.record_event(
                &me.wake,
                me.hwnd,
                "property_changed",
                prop_label.to_string(),
                is_location_change,
                false,
                false,
            );
        }));
        S_OK_HR
    }
}

unsafe extern "system" fn winevent_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    idobject: i32,
    idchild: i32,
    _ideventthread: u32,
    _dwmseventtime: u32,
) {
    let hwnd_u64 = hwnd.0 as usize as u64;
    let Ok(guard) = global_sink().try_lock() else {
        return;
    };
    let Some(ref sink) = *guard else {
        return;
    };
    let Some(shared) = sink.shared.upgrade() else {
        return;
    };
    let wake = Arc::clone(&sink.wake);
    drop(guard);

    match event {
        EVENT_SYSTEM_FOREGROUND => {
            shared.record_event(
                &wake,
                hwnd_u64,
                "foreground",
                "foreground".into(),
                false,
                false,
                false,
            );
        }
        EVENT_SYSTEM_DIALOGSTART => {
            shared.record_event(
                &wake,
                hwnd_u64,
                "dialog_start",
                "dialog_start".into(),
                false,
                true,
                false,
            );
        }
        EVENT_SYSTEM_MENUPOPUPSTART => {
            shared.record_event(
                &wake,
                hwnd_u64,
                "menu_popup_start",
                "menu_popup_start".into(),
                false,
                true,
                false,
            );
        }
        EVENT_OBJECT_DESTROY => {
            if idobject == OBJID_WINDOW && idchild == CHILDID_SELF && shared.is_watched(hwnd_u64) {
                shared.record_event(
                    &wake,
                    hwnd_u64,
                    "object_destroy",
                    "window_destroyed".into(),
                    false,
                    true,
                    true,
                );
            }
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            if !hwnd.0.is_null() {
                let target = if shared.is_watched(hwnd_u64) {
                    Some(hwnd_u64)
                } else {
                    let root_hwnd = unsafe { GetAncestor(hwnd, GA_ROOT) };
                    let root_u64 = root_hwnd.0 as usize as u64;
                    if root_u64 != 0 && shared.is_watched(root_u64) {
                        Some(root_u64)
                    } else {
                        None
                    }
                };
                if let Some(target_hwnd) = target {
                    let detail = if target_hwnd == hwnd_u64
                        && idobject == OBJID_WINDOW
                        && idchild == CHILDID_SELF
                    {
                        "window_moved"
                    } else {
                        "child_moved"
                    };
                    shared.record_event(
                        &wake,
                        target_hwnd,
                        "location_change",
                        detail.into(),
                        true,
                        false,
                        false,
                    );
                }
            }
        }
        _ => {}
    }
}

struct WinEventThreadHandle {
    thread_id: u32,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl WinEventThreadHandle {
    fn spawn() -> Option<Self> {
        let (tx, rx) = mpsc::channel::<u32>();
        let join_handle = std::thread::Builder::new()
            .name("wp-winevent-hook".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_NOREMOVE);
                let tid = GetCurrentThreadId();
                let _ = tx.send(tid);

                let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
                let hooks = [
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(winevent_proc),
                        0,
                        0,
                        flags,
                    ),
                    SetWinEventHook(
                        EVENT_SYSTEM_MENUPOPUPSTART,
                        EVENT_SYSTEM_MENUPOPUPSTART,
                        None,
                        Some(winevent_proc),
                        0,
                        0,
                        flags,
                    ),
                    SetWinEventHook(
                        EVENT_SYSTEM_DIALOGSTART,
                        EVENT_SYSTEM_DIALOGSTART,
                        None,
                        Some(winevent_proc),
                        0,
                        0,
                        flags,
                    ),
                    SetWinEventHook(
                        EVENT_OBJECT_DESTROY,
                        EVENT_OBJECT_DESTROY,
                        None,
                        Some(winevent_proc),
                        0,
                        0,
                        flags,
                    ),
                    SetWinEventHook(
                        EVENT_OBJECT_LOCATIONCHANGE,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        None,
                        Some(winevent_proc),
                        0,
                        0,
                        flags,
                    ),
                ];

                while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                for h in hooks {
                    if !h.0.is_null() {
                        let _ = UnhookWinEvent(h);
                    }
                }
            })
            .ok()?;

        let thread_id = rx.recv_timeout(Duration::from_secs(2)).ok()?;
        Some(Self {
            thread_id,
            join_handle: Some(join_handle),
        })
    }
}

impl Drop for WinEventThreadHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

struct WatchedComEntry {
    hwnd: u64,
    element: IUIAutomationElement,
    struct_handler: IUIAutomationStructureChangedEventHandler,
    prop_handler: IUIAutomationPropertyChangedEventHandler,
}

/// Outcome returned by `WatchCache::wait_for_events`.
pub struct WaitEventsOutcome {
    pub events: Vec<UiEventRecord>,
    pub latest_seq: u64,
    pub dirty: bool,
    pub last_location_change_ms: Option<u64>,
    pub aborted_by_takeover: bool,
}

/// Outcome returned by `WatchCache::wait_for_settle`.
pub struct SettleOutcome {
    pub events: Vec<UiEventRecord>,
    pub aborted_by_takeover: bool,
    pub settle_elapsed_ms: u64,
}

/// Window-scoped UIA3 + `SetWinEventHook` event cache owned by the MTA worker thread.
pub struct WatchCache {
    shared: Arc<WatchShared>,
    wake: Arc<(Mutex<u64>, Condvar)>,
    automation: Option<IUIAutomation>,
    com_entries: Vec<WatchedComEntry>,
    _hook_thread: Option<WinEventThreadHandle>,
}

impl WatchCache {
    pub fn new(wake: Arc<(Mutex<u64>, Condvar)>) -> Self {
        let shared = Arc::new(WatchShared::new());
        if let Ok(mut slot) = global_sink().lock() {
            *slot = Some(WinEventSink {
                shared: Arc::downgrade(&shared),
                wake: Arc::clone(&wake),
            });
        }
        let hook_thread = WinEventThreadHandle::spawn();
        let automation = crate::win::create_automation().ok();
        Self {
            shared,
            wake,
            automation,
            com_entries: Vec::new(),
            _hook_thread: hook_thread,
        }
    }

    fn detach_com_entry(&self, entry: WatchedComEntry) {
        if let Some(ref auto) = self.automation {
            unsafe {
                let _ =
                    auto.RemoveStructureChangedEventHandler(&entry.element, &entry.struct_handler);
                let _ = auto.RemovePropertyChangedEventHandler(&entry.element, &entry.prop_handler);
            }
        }
    }

    fn sweep_dead_hwnds(&mut self) {
        let dead: Vec<u64> = self
            .shared
            .inner
            .lock()
            .map(|mut g| std::mem::take(&mut g.dead_hwnds))
            .unwrap_or_default();
        if dead.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.com_entries.len() {
            if dead.contains(&self.com_entries[i].hwnd) {
                let entry = self.com_entries.remove(i);
                self.detach_com_entry(entry);
            } else {
                i += 1;
            }
        }
    }

    /// Watch `hwnd` (LRU-bounded to `MAX_WATCHED_HWNDS = 3`, window-scoped only).
    /// NEVER registers UIA events on Desktop root (`TreeScope_Descendants`).
    pub fn watch_window(&mut self, hwnd: u64) -> Result<Vec<u64>, WpError> {
        if hwnd == 0 {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "cannot watch null HWND (desktop root event registration is forbidden)",
            ));
        }

        self.sweep_dead_hwnds();

        // Already watched -> promote to MRU.
        if let Some(pos) = self.com_entries.iter().position(|e| e.hwnd == hwnd) {
            let entry = self.com_entries.remove(pos);
            self.com_entries.push(entry);
            let watched = if let Ok(mut g) = self.shared.inner.lock() {
                g.watched_hwnds.retain(|&h| h != hwnd);
                g.watched_hwnds.push(hwnd);
                g.watched_hwnds.clone()
            } else {
                Vec::new()
            };
            return Ok(watched);
        }

        // Evict oldest watched HWND if at capacity (max 3).
        while self.com_entries.len() >= MAX_WATCHED_HWNDS {
            let oldest = self.com_entries.remove(0);
            let evicted_hwnd = oldest.hwnd;
            self.detach_com_entry(oldest);
            if let Ok(mut g) = self.shared.inner.lock() {
                g.watched_hwnds.retain(|&h| h != evicted_hwnd);
                g.dirty_hwnds.remove(&evicted_hwnd);
            }
        }

        if self.automation.is_none() {
            self.automation = crate::win::create_automation().ok();
        }
        let auto = self.automation.as_ref().ok_or_else(|| {
            WpError::new(
                ErrorCode::InternalError,
                "IUIAutomation unavailable for WatchWindow",
            )
        })?;

        let win_hwnd = HWND(hwnd as usize as *mut _);
        let elem = unsafe {
            auto.ElementFromHandle(win_hwnd).map_err(|e| {
                WpError::new(
                    ErrorCode::WindowNotFound,
                    format!("ElementFromHandle failed for watch hwnd 0x{hwnd:X}: {e:?}"),
                )
            })?
        };

        let struct_handler = ComStructureHandler::into_interface(
            hwnd,
            Arc::clone(&self.shared),
            Arc::clone(&self.wake),
        );

        let prop_handler = ComPropertyHandler::into_interface(
            hwnd,
            Arc::clone(&self.shared),
            Arc::clone(&self.wake),
        );

        let props = [
            UIA_NamePropertyId,
            UIA_ValueValuePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_BoundingRectanglePropertyId,
        ];

        // Window-scoped ONLY (`elem` is the window element, never Desktop root).
        unsafe {
            auto.AddStructureChangedEventHandler(&elem, TreeScope_Subtree, None, &struct_handler)
                .map_err(|e| {
                    WpError::new(
                        ErrorCode::InternalError,
                        format!("AddStructureChangedEventHandler failed: {e:?}"),
                    )
                })?;

            if let Err(e) = auto.AddPropertyChangedEventHandlerNativeArray(
                &elem,
                TreeScope_Subtree,
                None,
                &prop_handler,
                &props,
            ) {
                let _ = auto.RemoveStructureChangedEventHandler(&elem, &struct_handler);
                return Err(WpError::new(
                    ErrorCode::InternalError,
                    format!("AddPropertyChangedEventHandlerNativeArray failed: {e:?}"),
                ));
            }
        }

        self.com_entries.push(WatchedComEntry {
            hwnd,
            element: elem,
            struct_handler,
            prop_handler,
        });

        let now = self.shared.now_ms();
        let watched = if let Ok(mut g) = self.shared.inner.lock() {
            g.watched_hwnds.retain(|&h| h != hwnd);
            g.watched_hwnds.push(hwnd);
            g.last_refresh_ms.entry(hwnd).or_insert(now);
            g.watched_hwnds.clone()
        } else {
            Vec::new()
        };

        Ok(watched)
    }

    pub fn unwatch_window(&mut self, hwnd: u64) -> Vec<u64> {
        self.sweep_dead_hwnds();
        if let Some(pos) = self.com_entries.iter().position(|e| e.hwnd == hwnd) {
            let entry = self.com_entries.remove(pos);
            self.detach_com_entry(entry);
        }
        if let Ok(mut g) = self.shared.inner.lock() {
            g.watched_hwnds.retain(|&h| h != hwnd);
            g.dirty_hwnds.remove(&hwnd);
            g.watched_hwnds.clone()
        } else {
            Vec::new()
        }
    }

    pub fn latest_seq(&self) -> u64 {
        self.shared.inner.lock().map(|g| g.next_seq).unwrap_or(0)
    }

    pub fn mark_refreshed(&self, hwnd: u64) {
        let now = self.shared.now_ms();
        if let Ok(mut g) = self.shared.inner.lock() {
            g.dirty_hwnds.insert(hwnd, false);
            g.dirty_all = false;
            g.last_refresh_ms.insert(hwnd, now);
        }
    }

    /// Capture the pre-walk event stamp for `hwnd` so `mark_refreshed_if_clean` only clears
    /// dirty state when zero events hit `hwnd` (or global transitions) during the walk.
    pub fn event_stamp(&self, hwnd: u64) -> (Option<u64>, Option<u64>) {
        self.shared.relevant_event_stamp(hwnd)
    }

    /// Mark `hwnd` clean only if no event hit `hwnd` (or global transitions) since `stamp`.
    pub fn mark_refreshed_if_clean(&self, hwnd: u64, stamp: (Option<u64>, Option<u64>)) {
        let now = self.shared.now_ms();
        if let Ok(mut g) = self.shared.inner.lock() {
            let cur_hwnd = g.last_event_ms_by_hwnd.get(&hwnd).copied();
            let cur_global = g.last_global_transition_ms;
            if cur_hwnd == stamp.0 && cur_global == stamp.1 {
                g.dirty_hwnds.insert(hwnd, false);
                g.dirty_all = false;
                g.last_refresh_ms.insert(hwnd, now);
            }
        }
    }

    /// Returns `true` iff `hwnd` is actively watched, has zero dirty events since last refresh,
    /// and its last refresh age is `<= max_age_ms`.
    pub fn is_clean_within(&self, hwnd: u64, max_age_ms: u64) -> bool {
        self.shared.is_clean_within(hwnd, max_age_ms)
    }

    /// Collect events since `since_seq` with zero sleep (used when direct readback already
    /// verified the action outcome).
    pub fn snapshot_since(
        &mut self,
        hwnd: u64,
        since_seq: u64,
        takeover_flag: &AtomicBool,
    ) -> SettleOutcome {
        self.sweep_dead_hwnds();
        let aborted = takeover_flag.load(Ordering::SeqCst);
        let snap = self.snapshot_events(hwnd, since_seq, aborted);
        SettleOutcome {
            events: snap.events,
            aborted_by_takeover: aborted,
            settle_elapsed_ms: 0,
        }
    }

    /// Returns `true` if G6 2-sample geometry stability check is required:
    /// either `hwnd` is unwatched OR it saw `EVENT_OBJECT_LOCATIONCHANGE` / `BoundingRectangle` within the last `200ms`.
    pub fn needs_stability_check(&self, hwnd: u64) -> bool {
        self.shared.needs_stability_check(hwnd)
    }

    /// Sleep on `Condvar` until matching UI events arrive (`seq > since_seq`),
    /// `takeover_flag` fires, or `timeout_ms` expires.
    pub fn wait_for_events(
        &mut self,
        hwnd: u64,
        since_seq: u64,
        timeout_ms: u64,
        takeover_flag: &AtomicBool,
    ) -> WaitEventsOutcome {
        self.sweep_dead_hwnds();
        let clamped_ms = timeout_ms.min(30_000);
        let deadline = Instant::now() + Duration::from_millis(clamped_ms);

        loop {
            let gen_before = self.wake.0.lock().map(|g| *g).unwrap_or(0);

            if takeover_flag.load(Ordering::SeqCst) {
                return self.snapshot_events(hwnd, since_seq, true);
            }

            {
                let out = self.snapshot_events(hwnd, since_seq, false);
                if !out.events.is_empty() {
                    return out;
                }
            }

            let now = Instant::now();
            if now >= deadline {
                return self.snapshot_events(hwnd, since_seq, takeover_flag.load(Ordering::SeqCst));
            }
            let remaining = deadline.saturating_duration_since(now);

            if let Ok(wg) = self.wake.0.lock() {
                if *wg == gen_before && !takeover_flag.load(Ordering::SeqCst) {
                    let _ = self.wake.1.wait_timeout(wg, remaining);
                }
            }
        }
    }

    fn snapshot_events(
        &self,
        hwnd: u64,
        since_seq: u64,
        aborted_by_takeover: bool,
    ) -> WaitEventsOutcome {
        let now = self.shared.now_ms();
        let Ok(g) = self.shared.inner.lock() else {
            return WaitEventsOutcome {
                events: Vec::new(),
                latest_seq: since_seq,
                dirty: true,
                last_location_change_ms: None,
                aborted_by_takeover,
            };
        };

        let events: Vec<UiEventRecord> = g
            .events
            .iter()
            .filter(|e| {
                e.seq > since_seq
                    && (hwnd == 0
                        || e.hwnd == hwnd
                        || matches!(
                            e.kind.as_str(),
                            "foreground" | "dialog_start" | "menu_popup_start"
                        ))
            })
            .cloned()
            .collect();

        let dirty = if hwnd == 0 {
            g.dirty_all
        } else {
            *g.dirty_hwnds.get(&hwnd).unwrap_or(&false)
                || g.last_refresh_ms
                    .get(&hwnd)
                    .map(|&ts| now.saturating_sub(ts) > SILENT_REDRAW_STALE_MS)
                    .unwrap_or(true)
        };

        let last_location_change_ms = if hwnd == 0 {
            g.last_location_change_global
        } else {
            g.last_location_change_by_hwnd
                .get(&hwnd)
                .copied()
                .or(g.last_location_change_global)
        };

        WaitEventsOutcome {
            events,
            latest_seq: g.next_seq,
            dirty,
            last_location_change_ms,
            aborted_by_takeover,
        }
    }

    /// Post-action `EffectWitness` settle wait on `Condvar`:
    /// waits at least `min_ms` (`40ms`), then until `quiet_debounce_ms` (`40ms`) passes
    /// with no new UI events or `max_ms` (`settle_ms`) elapses, aborting immediately on `takeover_flag`.
    pub fn wait_for_settle(
        &mut self,
        hwnd: u64,
        since_seq: u64,
        min_ms: u64,
        max_ms: u64,
        quiet_debounce_ms: u64,
        takeover_flag: &AtomicBool,
    ) -> SettleOutcome {
        self.sweep_dead_hwnds();
        let start = Instant::now();
        let min_deadline = start + Duration::from_millis(min_ms);
        let max_deadline = start + Duration::from_millis(max_ms.max(min_ms));

        loop {
            let gen_before = self.wake.0.lock().map(|g| *g).unwrap_or(0);

            if takeover_flag.load(Ordering::SeqCst) {
                let snap = self.snapshot_events(hwnd, since_seq, true);
                return SettleOutcome {
                    events: snap.events,
                    aborted_by_takeover: true,
                    settle_elapsed_ms: start.elapsed().as_millis() as u64,
                };
            }

            let now = Instant::now();
            if now >= max_deadline {
                let snap = self.snapshot_events(hwnd, since_seq, false);
                return SettleOutcome {
                    events: snap.events,
                    aborted_by_takeover: false,
                    settle_elapsed_ms: start.elapsed().as_millis() as u64,
                };
            }

            let quiet_remaining = if now >= min_deadline {
                let now_shared = self.shared.now_ms();
                // Ignore continuous location_change noise on sibling animated widgets;
                // debounce only on target non-location UI events and global modal/focus transitions.
                let last_ev = self.shared.last_relevant_event_ms(hwnd);
                match last_ev {
                    Some(ts) => {
                        let since_last = now_shared.saturating_sub(ts);
                        if since_last >= quiet_debounce_ms {
                            let snap = self.snapshot_events(hwnd, since_seq, false);
                            return SettleOutcome {
                                events: snap.events,
                                aborted_by_takeover: false,
                                settle_elapsed_ms: start.elapsed().as_millis() as u64,
                            };
                        }
                        Duration::from_millis(quiet_debounce_ms - since_last)
                    }
                    None => {
                        let snap = self.snapshot_events(hwnd, since_seq, false);
                        return SettleOutcome {
                            events: snap.events,
                            aborted_by_takeover: false,
                            settle_elapsed_ms: start.elapsed().as_millis() as u64,
                        };
                    }
                }
            } else {
                min_deadline.saturating_duration_since(now)
            };

            let wait_dur = quiet_remaining.min(max_deadline.saturating_duration_since(now));
            if let Ok(wg) = self.wake.0.lock() {
                if *wg == gen_before && !takeover_flag.load(Ordering::SeqCst) {
                    let _ = self.wake.1.wait_timeout(wg, wait_dur);
                }
            }
        }
    }
}

impl Drop for WatchCache {
    fn drop(&mut self) {
        let entries = std::mem::take(&mut self.com_entries);
        for entry in entries {
            self.detach_com_entry(entry);
        }
        if let Ok(mut slot) = global_sink().lock() {
            if let Some(ref sink) = *slot {
                if Weak::ptr_eq(&sink.shared, &Arc::downgrade(&self.shared)) {
                    *slot = None;
                }
            }
        }
        wake_notify(&self.wake);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_shared_needs_stability_check_tracks_recent_location_change() {
        let shared = WatchShared::new();
        let wake = Arc::new((Mutex::new(0u64), Condvar::new()));
        let watched_hwnd = 0x1234_u64;
        let unwatched_hwnd = 0x5678_u64;

        // Unwatched HWND always requires stability check.
        assert!(shared.needs_stability_check(unwatched_hwnd));

        // Watched HWND with no recent location change skips the 40ms sleep.
        {
            let mut g = shared.inner.lock().unwrap();
            g.watched_hwnds.push(watched_hwnd);
        }
        assert!(!shared.needs_stability_check(watched_hwnd));

        // Recording a location_change event (e.g. from child control under watched root)
        // triggers needs_stability_check == true within 200ms.
        shared.record_event(
            &wake,
            watched_hwnd,
            "location_change",
            "child_moved".into(),
            true,
            false,
            false,
        );
        assert!(shared.needs_stability_check(watched_hwnd));
    }

    #[test]
    fn watch_shared_clean_within_and_non_location_settle_debounce() {
        let shared = WatchShared::new();
        let wake = Arc::new((Mutex::new(0u64), Condvar::new()));
        let hwnd = 0x2222_u64;
        assert!(!shared.is_clean_within(hwnd, 1500));

        {
            let mut g = shared.inner.lock().unwrap();
            g.watched_hwnds.push(hwnd);
            g.dirty_hwnds.insert(hwnd, false);
            g.last_refresh_ms.insert(hwnd, shared.now_ms());
        }
        assert!(shared.is_clean_within(hwnd, 1500));

        // location_change marks dirty (so clean-diff falls back to walk) but must NOT
        // advance last_relevant_event_ms (so settle debounce is not starved by animation).
        shared.record_event(
            &wake,
            hwnd,
            "location_change",
            "child_moved".into(),
            true,
            false,
            false,
        );
        assert!(!shared.is_clean_within(hwnd, 1500));
        assert_eq!(shared.last_relevant_event_ms(hwnd), None);

        // Non-location property_changed event advances last_relevant_event_ms.
        shared.record_event(
            &wake,
            hwnd,
            "property_changed",
            "Value".into(),
            false,
            false,
            false,
        );
        assert!(shared.last_relevant_event_ms(hwnd).is_some());

        // Destroy clears per-HWND tracking maps.
        shared.record_event(
            &wake,
            hwnd,
            "object_destroy",
            "window_destroyed".into(),
            false,
            true,
            true,
        );
        assert!(!shared.is_clean_within(hwnd, 1500));
    }
}
