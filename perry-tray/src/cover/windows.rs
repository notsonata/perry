use std::sync::OnceLock;

use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HWND_TOPMOST,
                IDC_ARROW, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, RegisterClassW, SW_HIDE,
                SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos,
                ShowWindow, WM_CLOSE, WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{Error, PCWSTR, Result, w},
};

use super::Place;

const CLASS: PCWSTR = w!("perry-cover");
/// in pixels; the pointer does not move while it is away
const SIZE: i32 = 100;
/// With 0, the pointer would go through it.
const ALPHA: u8 = 1;

/// Made when it is first needed. Belongs to the thread that made it.
#[derive(Default)]
pub struct Window(Option<HWND>);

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
        let window = match self.0 {
            Some(window) => window,
            None => *self.0.insert(create()?),
        };
        let mut at = POINT::default();
        // SAFETY: our own window, and a place for the answer
        unsafe {
            GetCursorPos(&mut at)?;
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

    fn hide(&mut self) {
        if let Some(window) = self.0 {
            // SAFETY: our own window
            let _ = unsafe { ShowWindow(window, SW_HIDE) };
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(window) = self.0.take() {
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
            DispatchMessageW, GetForegroundWindow, MSG, PM_REMOVE, PeekMessageW, WM_MOUSEMOVE,
            WindowFromPoint,
        },
    };

    use super::*;

    thread_local! {
        static MOVED: Cell<bool> = const { Cell::new(false) };
        static LEFT: Cell<bool> = const { Cell::new(false) };
    }

    /// hand out messages until this is so, or for a second
    fn wait_for(done: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while !done() && start.elapsed() < Duration::from_secs(1) {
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
            hwndTrack: program.0.unwrap(),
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
            assert_eq!(Some(WindowFromPoint(at)), cover.0);
            cover.hide();
            assert_eq!(Some(WindowFromPoint(at)), program.0);
            assert_eq!(GetForegroundWindow(), active, "nothing else became active");
        }
    }
}
