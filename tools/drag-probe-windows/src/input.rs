//! Injected input, the hook that watches the real mouse, and hints that a drag is going on.

use std::{
    collections::BTreeMap,
    mem::size_of,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
            KEYBDINPUT, KEYEVENTF_KEYUP, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
            MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
            MOUSEINPUT, SendInput, VK_ESCAPE, VK_LBUTTON,
        },
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, EVENT_OBJECT_DRAGSTART, FindWindowW, GUITHREADINFO,
            GetClassNameW, GetCursorPos, GetGUIThreadInfo, GetMessageW, GetSystemMetrics, MSG,
            MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetWindowsHookExW, WH_MOUSE_LL,
            WINEVENT_OUTOFCONTEXT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        },
    },
};
use windows_core::w;

use crate::{
    report::{lock, mark_quietly},
    safety,
};

/// in the extra information of every event of ours, "PERR" in ASCII
const OURS: usize = 0x5045_5252;

/// whether this process holds the left button
static HELD: AtomicBool = AtomicBool::new(false);

type Outcome = Result<(), String>;

fn send(input: INPUT) -> Outcome {
    // SAFETY: one complete INPUT of the stated size.
    match unsafe { SendInput(&[input], size_of::<INPUT>() as i32) } {
        0 => Err(
            "Windows refused the injected input: is a program in front running as \
                  administrator, or the screen locked?"
                .into(),
        ),
        _ => Ok(()),
    }
}

fn mouse(at: POINT, flags: MOUSE_EVENT_FLAGS) -> Outcome {
    // SAFETY: plain queries.
    let metric = |index| unsafe { GetSystemMetrics(index) };
    // the middle of the pixel in 65536ths of all displays together
    let scale = |at: i32, start, size: i32| {
        ((i64::from(at - start) * 65536 + 32768) / i64::from(size.max(1))) as i32
    };
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: scale(at.x, metric(SM_XVIRTUALSCREEN), metric(SM_CXVIRTUALSCREEN)),
                dy: scale(at.y, metric(SM_YVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN)),
                mouseData: 0,
                dwFlags: flags | MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: OURS,
            },
        },
    })
}

pub fn move_to(at: POINT) -> Outcome {
    mouse(at, MOUSE_EVENT_FLAGS(0))
}

pub fn press(at: POINT) -> Outcome {
    HELD.store(true, Ordering::SeqCst);
    mouse(at, MOUSEEVENTF_LEFTDOWN)
}

pub fn release(at: POINT) -> Outcome {
    mouse(at, MOUSEEVENTF_LEFTUP)?;
    HELD.store(false, Ordering::SeqCst);
    Ok(())
}

/// Tries for a second, as a program of the administrator in front makes Windows refuse it.
pub fn release_if_held() {
    if !HELD.swap(false, Ordering::SeqCst) {
        return;
    }
    for _ in 0..20 {
        if mouse(pointer(), MOUSEEVENTF_LEFTUP).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    eprintln!("THE LEFT BUTTON MAY STILL BE DOWN: click once");
}

pub fn escape() -> Outcome {
    let key = |flags| {
        send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_ESCAPE,
                    wScan: 1,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: OURS,
                },
            },
        })
    };
    key(KEYBD_EVENT_FLAGS(0))?;
    key(KEYEVENTF_KEYUP)
}

/// Move the pointer evenly, about 120 events per second.
pub fn glide(to: POINT, time: Duration) -> Outcome {
    let from = pointer();
    let begin = Instant::now();
    loop {
        if safety::stopped() {
            return Err("stopped while moving the pointer".into());
        }
        let part = (begin.elapsed().as_secs_f64() / time.as_secs_f64()).min(1.);
        let between = |from: i32, to: i32| from + (f64::from(to - from) * part).round() as i32;
        move_to(POINT {
            x: between(from.x, to.x),
            y: between(from.y, to.y),
        })?;
        if part >= 1. {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(8));
    }
}

pub fn pointer() -> POINT {
    let mut at = POINT::default();
    // SAFETY: writes to a valid POINT.
    let _ = unsafe { GetCursorPos(&mut at) };
    at
}

pub fn left_button() -> bool {
    // SAFETY: reads the state of a key, no pointers.
    unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0 }
}

pub fn left_button_text() -> &'static str {
    match left_button() {
        true => "DOWN",
        false => "up",
    }
}

pub fn buttons_swapped() -> bool {
    // SAFETY: a plain query.
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}

/// The outer left or right edge the pointer is at.
pub fn at_edge(at: POINT) -> Option<&'static str> {
    if is_outside(at.x - 2, at.y) {
        Some("left")
    } else if is_outside(at.x + 2, at.y) {
        Some("right")
    } else {
        None
    }
}

pub fn is_outside(x: i32, y: i32) -> bool {
    // SAFETY: a plain query.
    unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.is_invalid()
}

// --- hints from outside that something is being dragged ---

pub fn class_name(window: HWND) -> String {
    let mut name = [0; 128];
    // SAFETY: the buffer is valid, a window that is gone gives 0.
    let length = unsafe { GetClassNameW(window, &mut name) };
    String::from_utf16_lossy(&name[..length as usize])
}

/// The class of the window that has the mouse in the program in front. Not documented, but OLE
/// takes the mouse with its clipboard window (CLIPBRDWNDCLASS) while `DoDragDrop` runs.
pub fn capture_class() -> Option<String> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure has its size set; 0 means the thread in front.
    unsafe { GetGUIThreadInfo(0, &mut info) }.ok()?;
    (!info.hwndCapture.is_invalid()).then(|| class_name(info.hwndCapture))
}

/// The window in which the shell draws the image of a drag.
pub fn shell_image_exists() -> bool {
    // SAFETY: constant strings.
    unsafe { FindWindowW(w!("SysDragImage"), None) }.is_ok()
}

unsafe extern "system" fn on_win_event(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    mark_quietly("EVENT_OBJECT_DRAGSTART");
}

// --- the hook ---

/// What the hook does with real events: nothing yet, watch what the user does after the drag
/// was ended, or watch what comes after the real release.
const BEFORE: u8 = 0;
const ENDED: u8 = 1;
const RELEASED: u8 = 2;
static PHASE: AtomicU8 = AtomicU8::new(BEFORE);
static SWALLOW: AtomicBool = AtomicBool::new(false);
static SEEN: Mutex<BTreeMap<(u8, &'static str), u32>> = Mutex::new(BTreeMap::new());

/// Call right before the local drag is ended.
pub fn drag_ends_now() {
    PHASE.store(ENDED, Ordering::SeqCst);
}

/// The real events between the injected end and the real release, or after that.
pub fn seen(after_release: bool) -> String {
    let phase = if after_release { RELEASED } else { ENDED };
    let seen: Vec<_> = lock(&SEEN)
        .iter()
        .filter(|((p, _), _)| *p == phase)
        .map(|((_, name), count)| format!("{name} x{count}"))
        .collect();
    match seen.is_empty() {
        true => "none".into(),
        false => seen.join(", "),
    }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: what Windows gave us, unchanged.
    let pass = || unsafe { CallNextHookEx(None, code, wparam, lparam) };
    let phase = PHASE.load(Ordering::SeqCst);
    if code < 0 || phase == BEFORE {
        return pass();
    }
    // SAFETY: for this hook and code >= 0 it points to this structure.
    let event = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    let kind = wparam.0 as u32;
    let name = match kind {
        WM_MOUSEMOVE => "WM_MOUSEMOVE",
        WM_LBUTTONDOWN => "WM_LBUTTONDOWN",
        WM_LBUTTONUP => "WM_LBUTTONUP",
        _ => return pass(),
    };
    if event.dwExtraInfo == OURS {
        return pass();
    }
    *lock(&SEEN).entry((phase, name)).or_default() += 1;
    if phase == RELEASED || kind == WM_LBUTTONDOWN {
        return pass();
    }
    if kind == WM_LBUTTONUP {
        mark_quietly("real release");
        PHASE.store(RELEASED, Ordering::SeqCst);
    }
    match SWALLOW.load(Ordering::SeqCst) {
        true => LRESULT(1),
        false => pass(),
    }
}

/// Watch the real mouse on a thread of its own, with the kind of hook Perry's capture uses. With
/// `swallow`, movement and the release are dropped from the end of the drag to that release.
pub fn start_hook(swallow: bool) -> Outcome {
    SWALLOW.store(swallow, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        // SAFETY: both callbacks have the right signature, and this thread runs a message loop.
        unsafe {
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0);
            SetWinEventHook(
                EVENT_OBJECT_DRAGSTART,
                EVENT_OBJECT_DRAGSTART,
                None,
                Some(on_win_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            let failed = hook.is_err();
            let _ = tx.send(hook.map(|_| ()).map_err(|e| format!("no mouse hook: {e}")));
            let mut message = MSG::default();
            while !failed && GetMessageW(&mut message, None, 0, 0).0 > 0 {
                DispatchMessageW(&message);
            }
        }
    });
    rx.recv().map_err(|e| e.to_string())?
}
