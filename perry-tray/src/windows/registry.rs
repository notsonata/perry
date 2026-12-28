//! Reading what Windows keeps for the whole computer. Needs no special rights.

use std::ptr;

use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumValueW,
    RegGetValueW, RegOpenKeyExW,
};

use crate::platform::wide;

/// longer than any text that is looked for
const LONGEST: usize = 4096;

/// `None` if it is not there, or is no text
pub fn text(key: &str, name: &str) -> Option<String> {
    let (key, name) = (wide(key), wide(name));
    let mut text = vec![0_u16; LONGEST];
    let mut size = size_of_val(text.as_slice()) as u32;
    // SAFETY: the names end with a zero, and there is room for `size` bytes
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (status == 0).then(|| until_zero(&text))
}

/// all texts of a key; those that are too long are left out
pub fn texts(key: &str) -> Vec<String> {
    let key = wide(key);
    let mut open: HKEY = ptr::null_mut();
    // SAFETY: the name ends with a zero, and there is room for the key
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut open,
        )
    };
    if status != 0 {
        return Vec::new();
    }
    let mut texts = Vec::new();
    // no name is longer
    let (mut name, mut text) = (vec![0_u16; 16_384], vec![0_u16; LONGEST]);
    for index in 0.. {
        let mut name_length = name.len() as u32;
        let mut size = size_of_val(text.as_slice()) as u32;
        let mut kind = 0;
        // SAFETY: the key is open, and there is room for as much as is said
        let status = unsafe {
            RegEnumValueW(
                open,
                index,
                name.as_mut_ptr(),
                &mut name_length,
                ptr::null(),
                &mut kind,
                text.as_mut_ptr().cast(),
                &mut size,
            )
        };
        const ERROR_MORE_DATA: u32 = 234;
        match status {
            0 if kind == REG_SZ => {
                let length = (size as usize / 2).min(text.len());
                texts.push(until_zero(&text[..length]));
            }
            0 | ERROR_MORE_DATA => (),
            _ => break,
        }
    }
    // SAFETY: it was opened above, and is closed once
    unsafe { RegCloseKey(open) };
    texts
}

fn until_zero(text: &[u16]) -> String {
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_every_windows_has_is_found() {
        let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let build = text(key, "CurrentBuild").unwrap();
        assert!(build.parse::<u32>().is_ok(), "{build}");
        assert!(texts(key).contains(&build));
        assert_eq!(text(key, "Nothing"), None);
        assert_eq!(texts(r"SOFTWARE\Nothing\At\All"), Vec::<String>::new());
    }
}
