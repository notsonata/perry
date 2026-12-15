//! "Launch at login": a value of the current user's `Run` registry key.

use std::{io, ptr};

use perry_tray::run_value;
use windows_sys::Win32::{
    Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE, WIN32_ERROR,
    },
    System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    },
};

use crate::platform::wide;

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "Perry";

fn current_exe() -> io::Result<String> {
    let exe = std::env::current_exe()?.into_os_string();
    exe.into_string()
        .map_err(|_| io::Error::other("the path of perry.exe is not valid Unicode"))
}

fn check(error: WIN32_ERROR) -> io::Result<()> {
    match error {
        ERROR_SUCCESS => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

/// whether Windows starts this very program at login
pub fn is_set() -> io::Result<bool> {
    let exe = current_exe()?;
    let (key, name) = (wide(KEY), wide(NAME));
    // longer than any path Windows starts from there
    let mut value = vec![0u16; 4096];
    let mut size = (value.len() * size_of::<u16>()) as u32;
    // SAFETY: both strings are NUL terminated, and `value` has room for `size` bytes
    let error = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match error {
        // the latter two: not a value of ours
        ERROR_FILE_NOT_FOUND | ERROR_UNSUPPORTED_TYPE | ERROR_MORE_DATA => Ok(false),
        error => {
            check(error)?;
            let value = value.split(|c| *c == 0).next().unwrap_or_default();
            Ok(run_value::starts(&String::from_utf16_lossy(value), &exe))
        }
    }
}

pub fn set() -> io::Result<()> {
    let value = wide(&run_value::command(&current_exe()?));
    let (key, name) = (wide(KEY), wide(NAME));
    // SAFETY: all strings are NUL terminated; the size in bytes includes that of the value
    check(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            size_of_val(value.as_slice()) as u32,
        )
    })
}

pub fn remove() -> io::Result<()> {
    let (key, name) = (wide(KEY), wide(NAME));
    // SAFETY: both strings are NUL terminated
    let error = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
    match error {
        ERROR_FILE_NOT_FOUND => Ok(()),
        error => check(error),
    }
}
