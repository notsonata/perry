use std::sync::OnceLock;

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LWA_ALPHA,
                LoadCursorW, MA_NOACTIVATE, RegisterClassW, SW_HIDE, SWP_NOACTIVATE,
                SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WM_CLOSE,
                WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use super::Place;
use crate::drag::input;

const CLASS: PCWSTR = w!("perry-cover");
/// in pixels; the pointer does not move while it is away
const SIZE: i32 = 100;
/// With 0, the pointer would go through it.
const ALPHA: u8 = 1;

/// how far the pointer is moved, well within the window
const NUDGE: i32 = 3;

/// Made when it is first needed. Belongs to the thread that made it.
#[derive(Default)]
pub struct Window {
    window: Option<HWND>,
    /// where the pointer was before it was moved
    from: Option<POINT>,
}

fn instance() -> Result<HINSTANCE> {
    // SAFETY: this program itself
    unsafe { GetModuleHandleW(None) }.map(Into::into)
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // it stays until we destroy it
        WM_CLOSE => LRESULT(0),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // SAFETY: what Windows gave us, unchanged
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn register_class() -> Result<()> {
    static REGISTERED: OnceLock<Result<()>> = OnceLock::new();
    let register = || {
        // SAFETY: the procedure has the right signature, and the class stays registered
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance()?,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: CLASS,
                ..Default::default()
            };
            match RegisterClassW(&class) {
                0 => Err(Error::from_thread()),
                _ => Ok(()),
            }
        }
    };
    REGISTERED.get_or_init(register).clone()
}

/// hidden, without a frame, above the taskbar
fn create() -> Result<HWND> {
    register_class()?;
    // SAFETY: the class is registered, and the calling thread runs its messages
    unsafe {
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            CLASS,
            w!("Perry"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance()?),
            None,
        )?;
        SetLayeredWindowAttributes(window, COLORREF(0), ALPHA, LWA_ALPHA)?;
        Ok(window)
    }
}

impl Window {
    fn show_below_pointer(&mut self) -> Result<()> {
        let window = match self.window {
            Some(window) => window,
            None => *self.window.insert(create()?),
        };
        self.from = None;
        let at = input::pointer().ok_or_else(Error::from_thread)?;
        // SAFETY: our own window
        unsafe {
            SetWindowPos(
                window,
                Some(HWND_TOPMOST),
                at.x - SIZE / 2,
                at.y - SIZE / 2,
                SIZE,
                SIZE,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        }
    }
}

/// Windows rounds the place of an injected movement, by up to a pixel.
fn is_near(a: POINT, b: POINT, distance: i32) -> bool {
    (a.x - b.x).abs() <= distance && (a.y - b.y).abs() <= distance
}

impl Place for Window {
    fn is_held(&self) -> bool {
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
            .iter()
            // SAFETY: only reads the state
            .any(|button| unsafe { GetAsyncKeyState(i32::from(button.0)) } < 0)
    }

    fn show(&mut self) -> std::result::Result<(), String> {
        self.show_below_pointer().map_err(|e| e.to_string())
    }

    /// There and back. The hook of the service lets it pass, and does not send it to the peer.
    fn nudge(&mut self) -> bool {
        let Some(at) = input::pointer() else {
            return false;
        };
        // another program put it elsewhere, or something is above the window
        if self.window != Some(input::window_at(at)) || self.is_held() {
            return false;
        }
        if let Some(from) = self.from.take() {
            // unless the user has it again already
            if is_near(at, from, NUDGE + 1) {
                input::move_to(from);
            }
            return false;
        }
        self.from = Some(at);
        let above = POINT {
            y: at.y - NUDGE,
            ..at
        };
        // SAFETY: a plain query
        let is_off = unsafe { MonitorFromPoint(above, MONITOR_DEFAULTTONULL) }.is_invalid();
        let below = POINT {
            y: at.y + NUDGE,
            ..at
        };
        input::move_to(if is_off { below } else { above })
    }

    fn hide(&mut self) {
        if let Some(window) = self.window {
            // SAFETY: our own window
            let _ = unsafe { ShowWindow(window, SW_HIDE) };
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(window) = self.window.take() {
            // SAFETY: our own window; `HWND` keeps it on its thread
            let _ = unsafe { DestroyWindow(window) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        mem::size_of,
        time::{Duration, Instant},
    };

    use windows::Win32::UI::{
        Controls::WM_MOUSELEAVE,
        Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
        WindowsAndMessaging::{
            DispatchMessageW, GetCursorPos, GetForegroundWindow, MSG, PM_REMOVE, PeekMessageW,
            WM_MOUSEMOVE, WindowFromPoint,
        },
    };

    use super::*;
    use crate::cover::{AGAIN, Cover};

    thread_local! {
        static MOVED: Cell<bool> = const { Cell::new(false) };
        static LEFT: Cell<bool> = const { Cell::new(false) };
    }

    /// hand out messages until this is so, or for a second
    fn wait_for(done: impl Fn() -> bool) -> bool {
        wait_until(Instant::now() + Duration::from_secs(1), done)
    }

    fn wait_until(end: Instant, done: impl Fn() -> bool) -> bool {
        while !done() && Instant::now() < end {
            let mut message = MSG::default();
            // SAFETY: a place for the answer, and what came from there
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    match message.message {
                        WM_MOUSEMOVE => MOVED.set(true),
                        WM_MOUSELEAVE => LEFT.set(true),
                        _ => {}
                    }
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    /// Nothing is injected: the windows come and go below the pointer, wherever it is.
    #[test]
    #[ignore = "puts windows that cannot be seen below the pointer for a moment"]
    fn a_program_is_told_that_the_pointer_left() {
        let (mut program, mut cover) = (Window::default(), Window::default());
        // SAFETY: only reads the state
        let active = unsafe { GetForegroundWindow() };
        program.show().unwrap();
        assert!(wait_for(|| MOVED.get()), "the program sees the pointer");
        let mut track = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: program.window.unwrap(),
            dwHoverTime: 0,
        };
        // SAFETY: a window of ours
        unsafe { TrackMouseEvent(&mut track) }.unwrap();
        assert!(!wait_for(|| LEFT.get()), "it stays there by itself");

        let start = Instant::now();
        cover.show().unwrap();
        assert!(wait_for(|| LEFT.get()), "the program is told");
        println!("told after {:?}", start.elapsed());
        let mut at = POINT::default();
        // SAFETY: a place for the answer
        unsafe {
            GetCursorPos(&mut at).unwrap();
            assert_eq!(Some(WindowFromPoint(at)), cover.window);
            cover.hide();
            assert_eq!(Some(WindowFromPoint(at)), program.window);
            assert_eq!(GetForegroundWindow(), active, "nothing else became active");
        }
    }

    /// What the app does during a visit, wherever the pointer is. For comparing pictures of
    /// what is below, such as a button of the taskbar.
    #[test]
    #[ignore = "covers the pointer for three seconds, and moves it a little and back"]
    fn a_visit_to_look_at() {
        let before = input::pointer().unwrap();
        let mut cover = Cover::default();
        println!("shown");
        let mut more = cover.update(true);
        while more {
            wait_until(Instant::now() + AGAIN, || false);
            more = cover.again(true);
        }
        let after = input::pointer().unwrap();
        assert!(is_near(after, before, 1), "{before:?}, then {after:?}");
        println!("settled");
        wait_until(Instant::now() + Duration::from_secs(3), || false);
        cover.update(false);
    }
}
