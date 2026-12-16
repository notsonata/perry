//! Other programs: which window is where, whose it is, whether it runs as administrator.

use std::{mem::size_of, path::Path};

use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM},
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::{
        Com::CoTaskMemFree,
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    },
    UI::{
        Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW},
        WindowsAndMessaging::{
            EnumWindows, GA_ROOT, GetAncestor, GetForegroundWindow, GetWindowRect, GetWindowTextW,
            GetWindowThreadProcessId, IsWindowVisible, SMTO_BLOCK, SW_SHOWNORMAL,
            SendMessageTimeoutW, WM_NULL, WindowFromPoint,
        },
    },
};
use windows_core::{BOOL, HSTRING, PWSTR, w};

use crate::{input::class_name, report::now};

/// The top-level window a click at this point would reach.
pub fn window_at(at: POINT) -> HWND {
    // SAFETY: plain queries; no window gives a null handle.
    unsafe { GetAncestor(WindowFromPoint(at), GA_ROOT) }
}

pub fn is_desktop(window: HWND) -> bool {
    matches!(class_name(window).as_str(), "Progman" | "WorkerW")
}

pub fn in_front() -> HWND {
    // SAFETY: a plain query.
    unsafe { GetForegroundWindow() }
}

fn process_id(window: HWND) -> u32 {
    let mut id = 0;
    // SAFETY: writes to a valid number.
    unsafe { GetWindowThreadProcessId(window, Some(&mut id)) };
    id
}

pub fn program(window: HWND) -> String {
    if window.is_invalid() {
        return "nothing".into();
    }
    let mut path = [0; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the buffer has the stated length, the handle is closed.
    let found = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id(window)).and_then(
            |process| {
                let result = QueryFullProcessImageNameW(
                    process,
                    PROCESS_NAME_WIN32,
                    PWSTR(path.as_mut_ptr()),
                    &mut length,
                );
                let _ = CloseHandle(process);
                result
            },
        )
    };
    if found.is_err() {
        return format!("? ({})", class_name(window));
    }
    let path = String::from_utf16_lossy(&path[..length as usize]);
    path.rsplit('\\').next().unwrap_or_default().to_string()
}

/// Whether a process runs as administrator; `None` if Windows does not tell.
fn token_elevated(process: HANDLE) -> Option<bool> {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut length = 0;
    // SAFETY: the structure has the stated size, the handle is closed.
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        );
        let _ = CloseHandle(token);
        result.ok()?;
    }
    Some(elevation.TokenIsElevated != 0)
}

pub fn elevated() -> bool {
    // SAFETY: a constant handle that needs no closing.
    token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false)
}

/// A line about the window in front, as Windows refuses our input if that one is elevated.
pub fn front_text() -> String {
    let window = in_front();
    if window.is_invalid() {
        return "nothing".into();
    }
    // SAFETY: the handle is closed.
    let elevated = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id(window))
            .ok()
            .and_then(|process| {
                let result = token_elevated(process);
                let _ = CloseHandle(process);
                result
            })
    };
    let elevated = match elevated {
        Some(false) => "",
        Some(true) => " (RUNS AS ADMINISTRATOR, injected input is refused)",
        None => " (Windows does not tell whether it runs as administrator; probably it does)",
    };
    format!("{}{elevated}", program(window))
}

pub fn bounds(window: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: writes to a valid RECT.
    let _ = unsafe { GetWindowRect(window, &mut rect) };
    rect
}

pub fn open_folder(path: &Path) -> Result<(), String> {
    let path = HSTRING::from(path.as_os_str());
    // SAFETY: valid strings.
    let result = unsafe { ShellExecuteW(None, w!("open"), &path, None, None, SW_SHOWNORMAL) };
    match result.0 as isize {
        code if code > 32 => Ok(()),
        code => Err(format!(
            "Explorer did not open the temporary folder ({code})"
        )),
    }
}

pub fn explorer_windows() -> Vec<HWND> {
    unsafe extern "system" fn each(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: the vector below, only used during `EnumWindows`.
        let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
        // SAFETY: a plain query.
        if unsafe { IsWindowVisible(window) }.as_bool() && class_name(window) == "CabinetWClass" {
            list.push(window);
        }
        true.into()
    }
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: the callback gets the vector it expects.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut list as isize)) };
    list
}

pub fn title(window: HWND) -> String {
    let mut text = [0; 512];
    // SAFETY: a valid buffer.
    let length = unsafe { GetWindowTextW(window, &mut text) };
    String::from_utf16_lossy(&text[..length as usize])
}

/// How long the window takes to answer a message, in ms, at most 2000.
pub fn answer_time(window: HWND) -> f64 {
    let begin = now();
    // SAFETY: a message without content.
    unsafe {
        SendMessageTimeoutW(
            window,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_BLOCK,
            2000,
            None,
        )
    };
    now() - begin
}

pub fn desktop_folder() -> Result<std::path::PathBuf, String> {
    // SAFETY: the string is copied, then freed once.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)
            .map_err(|e| e.to_string())?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(Into::into).map_err(|e| e.to_string())
    }
}
