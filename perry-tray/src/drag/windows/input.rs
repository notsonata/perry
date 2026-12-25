//! Injected events, and the state of the mouse. All places are real pixels.

use std::mem::size_of;

use input_event::FILE_HELPER_MARK;
use windows::Win32::{
    Foundation::{CloseHandle, HWND, POINT},
    System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
            MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
            MOUSEINPUT, SendInput, VK_LBUTTON, VK_RBUTTON,
        },
        WindowsAndMessaging::{
            GetCursorPos, GetSystemMetrics, GetWindowThreadProcessId, SM_CXVIRTUALSCREEN,
            SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
            SYSTEM_METRICS_INDEX, WindowFromPoint,
        },
    },
};

use windows_core::PWSTR;

fn metric(index: SYSTEM_METRICS_INDEX) -> i32 {
    // SAFETY: a plain query
    unsafe { GetSystemMetrics(index) }
}

/// Injected events and the state of the keys are about the buttons as they are built, while
/// programs see them swapped if the user has set that.
fn is_swapped() -> bool {
    metric(SM_SWAPBUTTON) != 0
}

/// whether the button that programs see as the left one is down
pub fn is_held() -> bool {
    let button = if is_swapped() { VK_RBUTTON } else { VK_LBUTTON };
    // SAFETY: a plain query
    unsafe { GetAsyncKeyState(i32::from(button.0)) < 0 }
}

/// `None` while the screen is locked, for example
pub fn pointer() -> Option<POINT> {
    let mut at = POINT::default();
    // SAFETY: writes to a valid POINT
    unsafe { GetCursorPos(&mut at) }.ok().map(|()| at)
}

/// what a press at this place would reach
pub fn window_at(at: POINT) -> HWND {
    // SAFETY: a plain query
    unsafe { WindowFromPoint(at) }
}

/// whether it belongs to Explorer: a folder, the desktop or the taskbar
pub fn is_explorer(window: HWND) -> bool {
    let (mut process, mut path) = (0, [0; 1024]);
    let mut length = path.len() as u32;
    // SAFETY: plain queries with valid places for the results; the handle is ours
    let found = unsafe {
        GetWindowThreadProcessId(window, Some(&mut process));
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process) else {
            return false;
        };
        let to = PWSTR(path.as_mut_ptr());
        let found = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, to, &mut length);
        let _ = CloseHandle(handle);
        found
    };
    let path = String::from_utf16_lossy(&path[..length as usize]).to_lowercase();
    found.is_ok() && path.ends_with("\\explorer.exe")
}

/// the middle of a pixel, in 65536ths of all displays together
fn scaled(at: i32, start: i32, size: i32) -> i32 {
    let at = i64::from(at) - i64::from(start);
    ((at * 65536 + 32768) / i64::from(size.max(1))) as i32
}

/// The service's capture lets it pass because of the mark, and follows `TakeDrag` only after it
/// has seen the marked release. Returns whether Windows took it. It also says so if a program
/// of the administrator is in front and nothing happens.
fn mouse(at: POINT, flags: MOUSE_EVENT_FLAGS) -> bool {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: scaled(at.x, metric(SM_XVIRTUALSCREEN), metric(SM_CXVIRTUALSCREEN)),
                dy: scaled(at.y, metric(SM_YVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN)),
                mouseData: 0,
                dwFlags: flags | MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: FILE_HELPER_MARK as usize,
            },
        },
    };
    // SAFETY: one complete INPUT of the stated size
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
}

pub fn move_to(at: POINT) -> bool {
    mouse(at, MOUSE_EVENT_FLAGS(0))
}

/// the left button, as programs see it; also moves there, in one step
pub fn release(at: POINT) -> bool {
    match is_swapped() {
        true => mouse(at, MOUSEEVENTF_RIGHTUP),
        false => mouse(at, MOUSEEVENTF_LEFTUP),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows finds the pixel by multiplying with the size again.
    #[test]
    fn every_pixel_is_hit() {
        for (start, size) in [(0, 1920), (-2560, 6400), (-1, 3), (0, 15360)] {
            for at in start..start + size {
                let scaled = i64::from(scaled(at, start, size));
                assert!((0..65536).contains(&scaled));
                assert_eq!(
                    scaled * i64::from(size) / 65536 + i64::from(start),
                    i64::from(at)
                );
            }
        }
        // no display at all
        scaled(5, 0, 0);
    }
}
