use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ptr::addr_of_mut;
use std::time::{Duration, Instant};

use std::default::Default;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use windows::Win32::Foundation::{FALSE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
    EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT, RIDEV_INPUTSINK, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::core::{PCWSTR, w};

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    EDD_GET_DEVICE_INTERFACE_NAME, GetCursorPos, GetMessageTime, GetMessageW, GetPhysicalCursorPos,
    GetSystemMetrics, HOOKPROC, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED,
    MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, RI_MOUSE_BUTTON_4_DOWN,
    RI_MOUSE_BUTTON_4_UP, RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_BUTTON_5_UP, RI_MOUSE_HWHEEL,
    RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP, RI_MOUSE_MIDDLE_BUTTON_DOWN,
    RI_MOUSE_MIDDLE_BUTTON_UP, RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP,
    RI_MOUSE_WHEEL, RegisterClassW, SM_SWAPBUTTON, SetWindowsHookExW, TranslateMessage,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOW_STYLE, WM_DISPLAYCHANGE, WM_INPUT, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_USER, WM_XBUTTONDOWN,
    WM_XBUTTONUP, WNDCLASSW, WNDPROC,
};

use input_event::{
    BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, FILE_HELPER_MARK, KeyboardEvent,
    PointerEvent,
    scancode::{self, Linux},
};

use super::{CaptureEvent, Position, display_util};
use crate::coalesce::Sender;
use crate::hand::{EDGE, Hand};
use crate::keys::Keys;
use crate::{Holder, NO_POSITION};

pub(crate) struct EventThread {
    request_buffer: Arc<Mutex<Vec<ClientUpdate>>>,
    thread: Option<thread::JoinHandle<()>>,
    thread_id: u32,
}

impl EventThread {
    pub(crate) fn new(event_tx: Sender) -> Self {
        let request_buffer = Default::default();
        let (thread, thread_id) = start(event_tx, Arc::clone(&request_buffer));
        Self {
            request_buffer,
            thread: Some(thread),
            thread_id,
        }
    }

    pub(crate) fn release_capture(&self) {
        self.signal(RequestType::Release);
    }

    pub(crate) fn create(&self, pos: Position) {
        self.client_update(ClientUpdate::Create(pos));
    }

    pub(crate) fn destroy(&self, pos: Position) {
        self.client_update(ClientUpdate::Destroy(pos));
    }

    pub(crate) fn cross(&self, pos: Position) {
        self.client_update(ClientUpdate::Cross(pos));
    }

    pub(crate) fn hold(&self, hold: bool) {
        self.client_update(ClientUpdate::Hold(hold));
    }

    fn exit(&self) {
        self.signal(RequestType::Exit);
    }

    fn client_update(&self, request: ClientUpdate) {
        {
            let mut requests = self.request_buffer.lock().unwrap();
            requests.push(request);
        }
        self.signal(RequestType::ClientUpdate);
    }

    fn signal(&self, event_type: RequestType) {
        let id = self.thread_id;
        unsafe { PostThreadMessageW(id, WM_USER, WPARAM(event_type as usize), LPARAM(0)).unwrap() };
    }
}

impl Drop for EventThread {
    fn drop(&mut self) {
        self.exit();
        let _ = self.thread.take().expect("thread").join();
    }
}

enum RequestType {
    ClientUpdate = 0,
    Release = 1,
    Exit = 2,
}

enum ClientUpdate {
    Create(Position),
    Destroy(Position),
    /// capture although the left button is held
    Cross(Position),
    /// whether the pointer has to stay here
    Hold(bool),
}

/// Hand an event to the consumer from inside a hook callback.
///
/// This never blocks and never drops an event (pointer motion is merged, see
/// `crate::coalesce`), so key/button releases and `Begin` always reach the Mac.
fn send_event(pos: Position, event: CaptureEvent) {
    let delivered = EVENT_TX.with_borrow(|tx| match tx.as_ref() {
        Some(tx) => tx.send(pos, event),
        None => false,
    });
    if !delivered {
        log::warn!("capture event dropped: receiver is gone");
    }
}

thread_local! {
    /// all configured clients
    static CLIENTS: RefCell<HashSet<Position>> = RefCell::new(HashSet::new());
    /// currently active client
    static ACTIVE_CLIENT: Cell<Option<Position>> = const { Cell::new(None) };
    /// input event channel
    static EVENT_TX: RefCell<Option<Sender>> = const { RefCell::new(None) };
    /// position of barrier entry
    static ENTRY_POINT: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    /// time of the hook event that entered the barrier
    static ENTRY_TIME: Cell<u32> = const { Cell::new(0) };
    /// previous mouse position
    static PREV_POS: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
    /// what is held, by the user or for a peer
    static HAND: RefCell<Hand> = RefCell::default();
    /// which keys are down, here and there
    static KEYS: RefCell<Keys> = RefCell::default();
    /// the pointer must not cross
    static HOLD: Cell<bool> = const { Cell::new(false) };
    /// displays and generation counter
    static DISPLAYS: RefCell<(Vec<RECT>, i32)> = const { RefCell::new((Vec::new(), 0)) };
    /// hook motion events seen since the last relative raw input motion
    static HOOK_MOVES_WITHOUT_RAW: Cell<u32> = const { Cell::new(0) };
    /// captured hook events of any kind seen since the last raw mouse input
    static HOOK_EVENTS_WITHOUT_RAW: Cell<u32> = const { Cell::new(0) };
    /// time of the last hook event of the mouse
    static HOOK_TIME: Cell<u32> = const { Cell::new(0) };
    /// whether a program injected it
    static HOOK_INJECTED: Cell<bool> = const { Cell::new(false) };
    /// where the real cursor sat at the previous captured event
    static PARKED_AT: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
    /// captured events Windows let through anyway (hook timed out), and their distance
    static LEAKS: Cell<(u64, i64, i64)> = const { Cell::new((0, 0, 0)) };
    static LAST_LEAK_LOG: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Live cursor position in physical pixels, the unit of `MSLLHOOKSTRUCT.pt`.
///
/// `GetCursorPos` is DPI virtualized according to the awareness context of the
/// caller. `lan-mouse.exe` ships without a DPI manifest (the process is DPI
/// unaware), and inside the low-level hook `GetCursorPos` returns logical
/// coordinates on a scaled display (for example pt / 1.25 at 125%), while
/// `MSLLHOOKSTRUCT.pt` is always physical. `GetPhysicalCursorPos` returns
/// physical pixels regardless of the caller's DPI awareness.
fn live_cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    if unsafe { GetPhysicalCursorPos(&mut p) }.is_ok() {
        return (p.x, p.y);
    }
    if unsafe { GetCursorPos(&mut p) }.is_ok() {
        (p.x, p.y)
    } else {
        ENTRY_POINT.get()
    }
}

/// While captured the hook swallows every event, so the real cursor should not
/// move. If it did, Windows passed an event through because the hook missed
/// `LowLevelHooksTimeout`. Deltas are relative to the live cursor, so this no
/// longer skews motion; count it so the logs show how often it happens.
fn note_cursor_leak() {
    let cur = live_cursor_pos();
    let prev = PARKED_AT.replace(Some(cur));
    let Some(prev) = prev else { return };
    if prev == cur {
        return;
    }
    let (n, sx, sy) = LEAKS.get();
    let leaks = (
        n + 1,
        sx + (cur.0 - prev.0) as i64,
        sy + (cur.1 - prev.1) as i64,
    );
    LEAKS.set(leaks);
    let now = Instant::now();
    if LAST_LEAK_LOG
        .get()
        .is_none_or(|t| now.duration_since(t) > Duration::from_secs(5))
    {
        LAST_LEAK_LOG.set(Some(now));
        log::info!(
            "cursor moved while captured: {} leak(s) so far, total ({}, {}) px; hook missed LowLevelHooksTimeout (motion deltas use the live cursor, no drift)",
            leaks.0,
            leaks.1,
            leaks.2
        );
    }
}

/// Captured motion is taken from raw input, which carries the device's own
/// deltas before Windows applies pointer speed and acceleration. The low-level
/// hook still swallows the moves, but only falls back to sending its own
/// (accelerated) deltas after this many moves without any relative raw input,
/// e.g. if registration failed or the device reports absolute positions
/// (tablets, remote desktop). The margin covers hook calls being dispatched
/// ahead of queued WM_INPUT messages.
///
/// Buttons and wheel are taken from raw input as well, so that they stay in
/// order with the motion. Devices reporting absolute positions still deliver
/// them as raw input, so the hook only sends them after this many events
/// without any raw mouse input at all.
///
/// Perry: what programs inject is left to the hook, which knows more about it (see
/// `check_hand`). In raw input it only shows as input without a device.
const RAW_INPUT_GRACE_EVENTS: u32 = 32;

fn get_msg() -> Option<MSG> {
    unsafe {
        let mut msg = std::mem::zeroed();
        let ret = GetMessageW(addr_of_mut!(msg), None, 0, 0);
        match ret.0 {
            0 => None,
            x if x > 0 => Some(msg),
            _ => panic!("error in GetMessageW"),
        }
    }
}

fn start(
    event_tx: Sender,
    request_buffer: Arc<Mutex<Vec<ClientUpdate>>>,
) -> (thread::JoinHandle<()>, u32) {
    /* condition variable to wait for thead id */
    let thread_id = Arc::new((Condvar::new(), Mutex::new(None)));
    let thread_id_ = Arc::clone(&thread_id);

    let msg_thread = thread::spawn(|| start_routine(thread_id_, event_tx, request_buffer));

    /* wait for thread to set its id */
    let (cond, thread_id) = &*thread_id;
    let mut thread_id = thread_id.lock().unwrap();
    while (*thread_id).is_none() {
        thread_id = cond.wait(thread_id).expect("channel closed");
    }
    (msg_thread, thread_id.expect("thread id"))
}

fn start_routine(
    ready: Arc<(Condvar, Mutex<Option<u32>>)>,
    event_tx: Sender,
    request_buffer: Arc<Mutex<Vec<ClientUpdate>>>,
) {
    EVENT_TX.replace(Some(event_tx));

    /* force creation of the message queue before publishing the thread id,
     * otherwise early PostThreadMessageW calls fail with ERROR_INVALID_THREAD_ID */
    unsafe {
        let mut msg = std::mem::zeroed();
        let _ = PeekMessageW(addr_of_mut!(msg), None, WM_USER, WM_USER, PM_NOREMOVE);
    }

    /* communicate thread id */
    {
        let (cnd, mtx) = &*ready;
        let mut ready = mtx.lock().unwrap();
        *ready = Some(unsafe { GetCurrentThreadId() });
        cnd.notify_one();
    }

    let mouse_proc: HOOKPROC = Some(mouse_proc);
    let kybrd_proc: HOOKPROC = Some(kybrd_proc);
    let window_proc: WNDPROC = Some(window_proc);

    /* register hooks */
    unsafe {
        let _ = SetWindowsHookExW(WH_MOUSE_LL, mouse_proc, None, 0).unwrap();
        let _ = SetWindowsHookExW(WH_KEYBOARD_LL, kybrd_proc, None, 0).unwrap();
    }

    let instance = unsafe { GetModuleHandleW(None).unwrap() };
    let instance = instance.into();
    let window_class: WNDCLASSW = WNDCLASSW {
        lpfnWndProc: window_proc,
        hInstance: instance,
        lpszClassName: w!("lan-mouse-message-window-class"),
        ..Default::default()
    };

    static WINDOW_CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
    if WINDOW_CLASS_REGISTERED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        /* register window class if not yet done so */
        unsafe {
            let ret = RegisterClassW(&window_class);
            if ret == 0 {
                panic!("RegisterClassW");
            }
        }
    }

    /* window is used ro receive WM_DISPLAYCHANGE and WM_INPUT messages */
    let window = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("lan-mouse-message-window-class"),
            w!("lan-mouse-msg-window"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
        .expect("CreateWindowExW")
    };

    register_raw_mouse_input(window);

    /* run message loop */
    while let Some(msg) = get_msg() {
        // mouse / keybrd proc do not actually return a message
        if msg.hwnd.0.is_null() {
            /* messages sent via PostThreadMessage */
            match msg.wParam.0 {
                x if x == RequestType::Exit as usize => break,
                x if x == RequestType::Release as usize => {
                    ACTIVE_CLIENT.take();
                    report_hand();
                }
                x if x == RequestType::ClientUpdate as usize => {
                    let requests = {
                        let mut res = vec![];
                        let mut requests = request_buffer.lock().unwrap();
                        for request in requests.drain(..) {
                            res.push(request);
                        }
                        res
                    };

                    for request in requests {
                        update_clients(request)
                    }
                }
                _ => {}
            }
        } else {
            /* other messages for window_procs */
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

fn check_client_activation(wparam: WPARAM, lparam: LPARAM) -> bool {
    if wparam.0 != WM_MOUSEMOVE as usize {
        return ACTIVE_CLIENT.get().is_some();
    }
    let mouse_low_level: MSLLHOOKSTRUCT = unsafe { *(lparam.0 as *const MSLLHOOKSTRUCT) };
    let curr_pos = (mouse_low_level.pt.x, mouse_low_level.pt.y);
    let prev_pos = PREV_POS.get().unwrap_or(curr_pos);
    PREV_POS.replace(Some(curr_pos));

    /* next event is the first actual event */
    let ret = ACTIVE_CLIENT.get().is_some();

    /* client already active, no need to check */
    if ACTIVE_CLIENT.get().is_some() {
        return ret;
    }

    /* check if a client was activated */
    let entered = DISPLAYS.with_borrow_mut(|(displays, generation)| {
        update_display_regions(displays, generation);
        display_util::entered_barrier(prev_pos, curr_pos, displays)
    });

    if HOLD.get() || HAND.with_borrow(|hand| !hand.may_cross()) {
        return ret;
    }
    if HAND.with_borrow(|hand| hand.drags()) && is_button_held() {
        check_push(entered, curr_pos);
        return ret;
    }

    let Some(pos) = entered else {
        return ret;
    };

    /* check if a client is registered for the barrier */
    if !CLIENTS.with_borrow(|clients| clients.contains(&pos)) {
        return ret;
    }

    /* Not in the middle of a drag: its release would go to the client, and whatever is being
     * dragged here would never be let go. The same as on macOS. */
    if is_button_held() {
        return ret;
    }

    /* update active client and entry point */
    ACTIVE_CLIENT.replace(Some(pos));
    let entry_point = DISPLAYS.with_borrow(|(displays, _)| {
        display_util::clamp_to_display_bounds(displays, prev_pos, curr_pos)
    });
    ENTRY_POINT.replace(entry_point);
    ENTRY_TIME.set(mouse_low_level.time);
    PARKED_AT.set(None);

    /* notify main thread */
    log::debug!("ENTERED @ {prev_pos:?} -> {curr_pos:?}");
    let active = ACTIVE_CLIENT.get().expect("active client");
    send_event(active, CaptureEvent::Begin);

    ret
}

/// Report if the user pushes what they drag against an edge with a client.
fn check_push(entered: Option<Position>, pointer: (i32, i32)) {
    let pushed = entered.filter(|pos| CLIENTS.with_borrow(|clients| clients.contains(pos)));
    let is_near = |pos| {
        DISPLAYS.with_borrow(|(displays, _)| display_util::is_near(pointer, displays, pos, EDGE))
    };
    let report = HAND.with_borrow_mut(|hand| hand.moved(pushed, is_near));
    if let Some((pos, event)) = report {
        send_event(pos, event);
    }
}

/// Tell about the user's own left button if that is wanted and there is something new.
fn report_hand() {
    let captured = ACTIVE_CLIENT.get().is_some();
    if let Some(report) = HAND.with_borrow_mut(|hand| hand.report(captured)) {
        send_event(NO_POSITION, report);
    }
}

/// who gets an event of the mouse
enum For {
    /// one of Perry's file helper
    System,
    /// the client if something is captured, otherwise the system
    Either,
    Nobody,
}

/// Keep track of what is held.
fn check_hand(wparam: WPARAM, lparam: LPARAM) -> For {
    let info: MSLLHOOKSTRUCT = unsafe { *(lparam.0 as *const MSLLHOOKSTRUCT) };
    let is_injected = info.flags & LLMHF_INJECTED != 0;
    if is_injected && info.dwExtraInfo == FILE_HELPER_MARK as usize {
        match wparam.0 as u32 {
            WM_LBUTTONUP => HAND.with_borrow_mut(|hand| hand.released_by_helper()),
            WM_MOUSEMOVE => {
                PREV_POS.set(Some((info.pt.x, info.pt.y)));
                // not a leak
                PARKED_AT.set(None);
            }
            _ => {}
        }
        return For::System;
    }
    if matches!(
        wparam.0 as u32,
        WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
    ) {
        return For::Either;
    }
    if let Some(PointerEvent::Button { button, state, .. }) = to_mouse_event(wparam, lparam) {
        // Another program may have injected it as well. Nothing comes of that: the service knows
        // what the peers hold.
        let holder = match is_injected {
            true => Holder::Peer,
            false => Holder::Own,
        };
        let (captured, down) = (ACTIVE_CLIENT.get().is_some(), state != 0);
        let (is_spent, let_go) = HAND.with_borrow_mut(|hand| {
            let is_spent = captured && hand.is_spent(holder, button, down);
            (is_spent, hand.button(holder, button, down))
        });
        // while captured, the release is input like any other
        if let Some(pos) = let_go.filter(|_| !captured) {
            send_event(pos, CaptureEvent::LetGo);
        }
        report_hand();
        if is_spent {
            return For::Nobody;
        }
    }
    For::Either
}

/// whether a mouse button is down for this PC, also one that a peer holds
fn is_button_held() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        // SAFETY: reads the state of a key, no pointers
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
}

unsafe extern "system" fn mouse_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    /* a negative code means the hook must not process the message (see CallNextHookEx docs) */
    if ncode < 0 {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    let info: MSLLHOOKSTRUCT = *(lparam.0 as *const MSLLHOOKSTRUCT);
    let is_injected = info.flags & LLMHF_INJECTED != 0;
    HOOK_TIME.set(info.time);
    HOOK_INJECTED.set(is_injected);

    match check_hand(wparam, lparam) {
        For::System => return CallNextHookEx(None, ncode, wparam, lparam),
        For::Nobody => return LRESULT(1),
        For::Either => {}
    }

    let active = check_client_activation(wparam, lparam);

    /* no client was active */
    if !active {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    /* get active client if any */
    let Some(pos) = ACTIVE_CLIENT.get() else {
        return LRESULT(1);
    };

    note_cursor_leak();

    if !is_injected && comes_from_raw_input(wparam.0 == WM_MOUSEMOVE as usize) {
        return LRESULT(1);
    }

    /* convert to lan-mouse event */
    let Some(pointer_event) = to_mouse_event(wparam, lparam) else {
        return LRESULT(1);
    };

    /* notify mainthread (never blocks, never drops button releases) */
    send_event(pos, CaptureEvent::Input(Event::Pointer(pointer_event)));

    /* don't pass event to applications */
    LRESULT(1)
}

/// Count a captured hook event. Whether it is sent from raw input instead.
fn comes_from_raw_input(is_motion: bool) -> bool {
    let events = HOOK_EVENTS_WITHOUT_RAW.get().saturating_add(1);
    HOOK_EVENTS_WITHOUT_RAW.set(events);
    if !is_motion {
        return events <= RAW_INPUT_GRACE_EVENTS;
    }
    let moves = HOOK_MOVES_WITHOUT_RAW.get().saturating_add(1);
    HOOK_MOVES_WITHOUT_RAW.set(moves);
    if moves == RAW_INPUT_GRACE_EVENTS + 1 {
        log::warn!("no relative raw input motion, sending accelerated cursor motion");
    }
    moves <= RAW_INPUT_GRACE_EVENTS
}

unsafe extern "system" fn kybrd_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    /* a negative code means the hook must not process the message (see CallNextHookEx docs) */
    if ncode < 0 {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    /* a key of Perry's file helper is for the system only */
    let key = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    if key.flags.contains(LLKHF_INJECTED) && key.dwExtraInfo == FILE_HELPER_MARK as usize {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    let vk = key.vkCode;
    let down = [WM_KEYDOWN, WM_SYSKEYDOWN].contains(&(wparam.0 as u32));

    /* get active client if any */
    let Some(client) = ACTIVE_CLIENT.get() else {
        KEYS.with_borrow_mut(|keys| {
            if down {
                keys.pressed_here(vk);
            } else {
                keys.released(vk, None);
            }
        });
        return CallNextHookEx(None, ncode, wparam, lparam);
    };

    /* convert to key event */
    let code = to_key(key);
    let send = |key, state| {
        let event = KeyboardEvent::Key {
            time: 0,
            key,
            state,
        };
        send_event(client, CaptureEvent::Input(Event::Keyboard(event)));
    };

    if down {
        if let Some(code) = code {
            KEYS.with_borrow_mut(|keys| keys.pressed_there(vk, code));
            send(code, 1);
        }
        /* don't pass event to applications */
        return LRESULT(1);
    }

    let release = KEYS.with_borrow_mut(|keys| keys.released(vk, code));
    if release.differs {
        // not which one: it may be part of what the user types
        log::info!("the release of a key did not look like its press");
    }
    for code in release.peer {
        send(code, 0);
    }
    if release.local {
        /* it went down before the pointer crossed: without this it stays down here */
        return CallNextHookEx(None, ncode, wparam, lparam);
    }
    LRESULT(1)
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    uint: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match uint {
        WM_DISPLAYCHANGE => {
            log::debug!("display resolution changed");
            DISPLAY_RESOLUTION_GENERATION.fetch_add(1, Ordering::Release);
        }
        WM_INPUT => {
            handle_raw_input(lparam);
            /* lets the system clean up the raw input data */
            return unsafe { DefWindowProcW(hwnd, uint, wparam, lparam) };
        }
        _ => {}
    }
    LRESULT(1)
}

/// Receive raw mouse input on `window`, also while it is not in the foreground.
fn register_raw_mouse_input(window: HWND) {
    let device = RAWINPUTDEVICE {
        usUsagePage: 0x01, // generic desktop
        usUsage: 0x02,     // mouse
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: window,
    };
    let size = std::mem::size_of::<RAWINPUTDEVICE>() as u32;
    if let Err(e) = unsafe { RegisterRawInputDevices(&[device], size) } {
        log::warn!("failed to register for raw mouse input, sending accelerated motion: {e}");
        send_from_hook();
    }
}

/// There is no use in waiting for raw input.
fn send_from_hook() {
    HOOK_MOVES_WITHOUT_RAW.set(u32::MAX);
    HOOK_EVENTS_WITHOUT_RAW.set(u32::MAX);
}

fn handle_raw_input(lparam: LPARAM) {
    let mut raw = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let ret = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as _),
            RID_INPUT,
            Some(addr_of_mut!(raw).cast()),
            &mut size,
            header_size,
        )
    };
    if ret == u32::MAX {
        log::warn!("GetRawInputData failed");
        return;
    }
    if raw.header.dwType != RIM_TYPEMOUSE.0 {
        return;
    }
    if raw.header.hDevice.is_invalid() {
        /* injected, or from a precision touchpad: both come from the hook */
        if !HOOK_INJECTED.get() {
            send_from_hook();
        }
        return;
    }
    HOOK_EVENTS_WITHOUT_RAW.set(0);

    let mouse = unsafe { raw.data.mouse };
    /* absolute positions are left to the hook */
    let relative = mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0;
    let (dx, dy) = (mouse.lLastX, mouse.lLastY);
    let motion = relative && (dx != 0 || dy != 0);
    if motion {
        HOOK_MOVES_WITHOUT_RAW.set(0);
    }

    let Some(pos) = ACTIVE_CLIENT.get() else {
        return;
    };

    /* input queued before the barrier was crossed already went to local applications */
    let time = unsafe { GetMessageTime() } as u32;
    if (time.wrapping_sub(ENTRY_TIME.get()) as i32) < 0 {
        return;
    }

    if motion {
        send_raw_event(
            pos,
            PointerEvent::Motion {
                time: 0,
                dx: dx as f64,
                dy: dy as f64,
            },
        );
    }

    let buttons = unsafe { mouse.Anonymous.Anonymous };
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    for event in raw_button_events(buttons.usButtonFlags, buttons.usButtonData, swapped) {
        send_raw_event(pos, event);
    }
}

fn send_raw_event(pos: Position, event: PointerEvent) {
    send_event(pos, CaptureEvent::Input(Event::Pointer(event)));
}

/// Translate the button and wheel part of a raw input packet, which may contain
/// several transitions at once. Raw input reports physical buttons, `swapped`
/// applies the user's primary button setting.
fn raw_button_events(flags: u16, data: u16, swapped: bool) -> Vec<PointerEvent> {
    let (left, right) = if swapped {
        (BTN_RIGHT, BTN_LEFT)
    } else {
        (BTN_LEFT, BTN_RIGHT)
    };
    let flags = flags as u32;
    let mut events: Vec<_> = [
        (RI_MOUSE_LEFT_BUTTON_DOWN, left, 1),
        (RI_MOUSE_LEFT_BUTTON_UP, left, 0),
        (RI_MOUSE_RIGHT_BUTTON_DOWN, right, 1),
        (RI_MOUSE_RIGHT_BUTTON_UP, right, 0),
        (RI_MOUSE_MIDDLE_BUTTON_DOWN, BTN_MIDDLE, 1),
        (RI_MOUSE_MIDDLE_BUTTON_UP, BTN_MIDDLE, 0),
        (RI_MOUSE_BUTTON_4_DOWN, BTN_BACK, 1),
        (RI_MOUSE_BUTTON_4_UP, BTN_BACK, 0),
        (RI_MOUSE_BUTTON_5_DOWN, BTN_FORWARD, 1),
        (RI_MOUSE_BUTTON_5_UP, BTN_FORWARD, 0),
    ]
    .into_iter()
    .filter(|(flag, ..)| flags & flag != 0)
    .map(|(_, button, state)| PointerEvent::Button {
        time: 0,
        button,
        state,
    })
    .collect();

    /* the wheel delta is a signed value */
    let delta = data as i16 as i32;
    if flags & RI_MOUSE_WHEEL != 0 {
        events.push(PointerEvent::AxisDiscrete120 {
            axis: 0,
            value: -delta,
        });
    }
    if flags & RI_MOUSE_HWHEEL != 0 {
        events.push(PointerEvent::AxisDiscrete120 {
            axis: 1, // Horizontal
            value: delta,
        });
    }
    events
}

static DISPLAY_RESOLUTION_GENERATION: AtomicI32 = AtomicI32::new(1);

fn update_display_regions(displays: &mut Vec<RECT>, generation: &mut i32) {
    let global_generation = DISPLAY_RESOLUTION_GENERATION.load(Ordering::Acquire);
    if *generation != global_generation {
        enumerate_displays(displays);
        log::debug!("displays: {displays:?}");
        *generation = global_generation;
    }
}

fn enumerate_displays(display_rects: &mut Vec<RECT>) {
    display_rects.clear();
    unsafe {
        let mut devices = vec![];
        for i in 0.. {
            let mut device: DISPLAY_DEVICEW = std::mem::zeroed();
            device.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
            let ret = EnumDisplayDevicesW(None, i, &mut device, EDD_GET_DEVICE_INTERFACE_NAME);
            if ret == FALSE {
                break;
            }
            if device
                .StateFlags
                .contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
            {
                devices.push(device.DeviceName);
            }
        }
        for device in devices {
            let mut dev_mode: DEVMODEW = std::mem::zeroed();
            dev_mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            let ret = EnumDisplaySettingsW(
                PCWSTR::from_raw(&device as *const _),
                ENUM_CURRENT_SETTINGS,
                &mut dev_mode,
            );
            if ret == FALSE {
                log::warn!("no display mode");
            }

            let pos = dev_mode.Anonymous1.Anonymous2.dmPosition;
            let (x, y) = (pos.x, pos.y);
            let (width, height) = (dev_mode.dmPelsWidth, dev_mode.dmPelsHeight);

            display_rects.push(RECT {
                left: x,
                right: x + width as i32,
                top: y,
                bottom: y + height as i32,
            });
        }
    }
}

fn update_clients(request: ClientUpdate) {
    match request {
        ClientUpdate::Create(pos) => {
            CLIENTS.with_borrow_mut(|clients| clients.insert(pos));
        }
        ClientUpdate::Destroy(pos) => {
            if let Some(active_pos) = ACTIVE_CLIENT.get() {
                if pos == active_pos {
                    let _ = ACTIVE_CLIENT.take();
                }
            }
            CLIENTS.with_borrow_mut(|clients| clients.remove(&pos));
            report_hand();
        }
        ClientUpdate::Cross(pos) => {
            let event = match cross(pos) {
                Some(()) => CaptureEvent::Begin,
                None => CaptureEvent::LetGo,
            };
            send_event(pos, event);
        }
        ClientUpdate::Hold(hold) => {
            HOLD.set(hold);
            HAND.with_borrow_mut(|hand| hand.watch(hold));
            report_hand();
        }
    }
}

/// Capture with what the user drags. `None` if that is not possible.
fn cross(pos: Position) -> Option<()> {
    let possible = ACTIVE_CLIENT.get().is_none()
        && !HOLD.get()
        && CLIENTS.with_borrow(|clients| clients.contains(&pos))
        && HAND.with_borrow(|hand| hand.cross())
        && !is_button_held();
    // All movement is measured from where the pointer really is: from now on it stays there.
    let pointer = possible.then(pointer)??;
    ENTRY_POINT.set(pointer);
    // Not the current time: the user may have let go already, and the hook is yet to see it.
    ENTRY_TIME.set(HOOK_TIME.get());
    PARKED_AT.set(None);
    PREV_POS.set(Some(pointer));
    ACTIVE_CLIENT.set(Some(pos));
    Some(())
}

/// where the pointer is, in the same coordinates as in the hook
fn pointer() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    // SAFETY: `point` is valid for the call; the awareness of this thread is restored.
    let read = unsafe {
        let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let read = GetCursorPos(&mut point);
        SetThreadDpiAwarenessContext(before);
        read
    };
    read.ok().map(|()| (point.x, point.y))
}

/// The evdev code of a key, if it has one.
fn to_key(key: &KBDLLHOOKSTRUCT) -> Option<u32> {
    /* many keyboards send these without a scan code */
    if let Some(key) = input_event::media::from_virtual_key(key.vkCode) {
        return Some(key as u32);
    }
    let mut scan_code = key.scanCode;
    log::trace!("scan_code: {scan_code}");
    if key.flags.contains(LLKHF_EXTENDED) {
        scan_code |= 0xE000;
    }
    let Ok(win_scan_code) = scancode::Windows::try_from(scan_code) else {
        log::warn!("skipping a key with an unknown scan code");
        return None;
    };
    log::trace!("windows_scan: {win_scan_code:?}");
    let Ok(linux_scan_code): Result<Linux, ()> = win_scan_code.try_into() else {
        log::warn!("skipping a key that cannot be translated");
        return None;
    };
    log::trace!("windows_scan: {linux_scan_code:?}");
    Some(linux_scan_code as u32)
}

fn to_mouse_event(wparam: WPARAM, lparam: LPARAM) -> Option<PointerEvent> {
    let mouse_low_level: MSLLHOOKSTRUCT = unsafe { *(lparam.0 as *const MSLLHOOKSTRUCT) };
    match wparam {
        WPARAM(p) if p == WM_LBUTTONDOWN as usize => Some(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state: 1,
        }),
        WPARAM(p) if p == WM_MBUTTONDOWN as usize => Some(PointerEvent::Button {
            time: 0,
            button: BTN_MIDDLE,
            state: 1,
        }),
        WPARAM(p) if p == WM_RBUTTONDOWN as usize => Some(PointerEvent::Button {
            time: 0,
            button: BTN_RIGHT,
            state: 1,
        }),
        WPARAM(p) if p == WM_LBUTTONUP as usize => Some(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state: 0,
        }),
        WPARAM(p) if p == WM_MBUTTONUP as usize => Some(PointerEvent::Button {
            time: 0,
            button: BTN_MIDDLE,
            state: 0,
        }),
        WPARAM(p) if p == WM_RBUTTONUP as usize => Some(PointerEvent::Button {
            time: 0,
            button: BTN_RIGHT,
            state: 0,
        }),
        WPARAM(p) if p == WM_MOUSEMOVE as usize => {
            /* pt is the position Windows *would* move the cursor to (pointer
             * speed already applied), so the delta is pt minus where the
             * cursor actually is right now.
             *
             * This used to be pt - ENTRY_POINT, assuming the cursor stays
             * frozen at the entry point. It does not: whenever the hook misses
             * LowLevelHooksTimeout Windows ignores the "swallow" and moves the
             * real cursor. From then on every motion event carried the constant
             * offset (cursor - entry) as a phantom delta, a bias that only went
             * away on the next crossing (new ENTRY_POINT). */
            let (x, y) = (mouse_low_level.pt.x, mouse_low_level.pt.y);
            let (cx, cy) = live_cursor_pos();
            let (dx, dy) = ((x - cx) as f64, (y - cy) as f64);
            Some(PointerEvent::Motion {
                time: mouse_low_level.time,
                dx,
                dy,
            })
        }
        WPARAM(p) if p == WM_MOUSEWHEEL as usize => Some(PointerEvent::AxisDiscrete120 {
            axis: 0,
            value: -(mouse_low_level.mouseData as i32 >> 16),
        }),
        WPARAM(p) if p == WM_XBUTTONDOWN as usize || p == WM_XBUTTONUP as usize => {
            let hb = mouse_low_level.mouseData >> 16;
            let button = match hb {
                1 => BTN_BACK,
                2 => BTN_FORWARD,
                _ => {
                    log::warn!("unknown mouse button");
                    return None;
                }
            };
            Some(PointerEvent::Button {
                time: 0,
                button,
                state: if p == WM_XBUTTONDOWN as usize { 1 } else { 0 },
            })
        }
        WPARAM(p) if p == WM_MOUSEHWHEEL as usize => Some(PointerEvent::AxisDiscrete120 {
            axis: 1, // Horizontal
            value: mouse_low_level.mouseData as i32 >> 16,
        }),
        w => {
            log::warn!("unknown mouse event: {w:?}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(button: u32, state: u32) -> PointerEvent {
        PointerEvent::Button {
            time: 0,
            button,
            state,
        }
    }

    #[test]
    fn media_keys_need_no_scan_code() {
        // "play", as many keyboards send it
        let mut key = KBDLLHOOKSTRUCT {
            vkCode: 0xB3,
            ..Default::default()
        };
        assert_eq!(to_key(&key), Some(Linux::KeyPlayPause as u32));
        // and as others do
        key.scanCode = 0x22;
        key.flags = LLKHF_EXTENDED;
        assert_eq!(to_key(&key), Some(Linux::KeyPlayPause as u32));
    }

    #[test]
    fn raw_buttons() {
        assert_eq!(raw_button_events(0, 0, false), vec![]);
        for (flag, btn, state) in [
            (0x001, BTN_LEFT, 1),
            (0x002, BTN_LEFT, 0),
            (0x004, BTN_RIGHT, 1),
            (0x008, BTN_RIGHT, 0),
            (0x010, BTN_MIDDLE, 1),
            (0x020, BTN_MIDDLE, 0),
            (0x040, BTN_BACK, 1),
            (0x080, BTN_BACK, 0),
            (0x100, BTN_FORWARD, 1),
            (0x200, BTN_FORWARD, 0),
        ] {
            assert_eq!(raw_button_events(flag, 0, false), vec![button(btn, state)]);
        }
    }

    #[test]
    fn raw_buttons_combined_in_one_packet() {
        assert_eq!(
            raw_button_events(0x001 | 0x008, 0, false),
            vec![button(BTN_LEFT, 1), button(BTN_RIGHT, 0)]
        );
    }

    #[test]
    fn raw_buttons_swapped() {
        assert_eq!(
            raw_button_events(0x001, 0, true),
            vec![button(BTN_RIGHT, 1)]
        );
        assert_eq!(raw_button_events(0x008, 0, true), vec![button(BTN_LEFT, 0)]);
        assert_eq!(
            raw_button_events(0x010, 0, true),
            vec![button(BTN_MIDDLE, 1)]
        );
    }

    #[test]
    fn raw_wheel() {
        let down = -120i16 as u16;
        let axis = |axis, value| vec![PointerEvent::AxisDiscrete120 { axis, value }];
        assert_eq!(raw_button_events(0x400, 120, false), axis(0, -120));
        assert_eq!(raw_button_events(0x400, down, false), axis(0, 120));
        assert_eq!(raw_button_events(0x800, 120, false), axis(1, 120));
        assert_eq!(raw_button_events(0x800, down, false), axis(1, -120));
    }
}
