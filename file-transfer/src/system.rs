//! What each system does in its own way.

use std::{fs::File, io, path::Path};

/// bytes that can still be written into a folder
pub fn free_space(folder: &Path) -> io::Result<u64> {
    imp::free_space(folder)
}

/// Marks a file as coming from another computer, so that the system asks before it is
/// opened. File systems that cannot keep such a mark are no error.
pub(crate) fn mark(file: &File) -> io::Result<()> {
    match imp::mark(file) {
        Err(e) if imp::is_unsupported(&e) => {
            log::debug!("the file system does not support marks: {e}");
            Ok(())
        }
        result => result,
    }
}

/// Files and folders with a dot at the beginning are already hidden elsewhere.
pub(crate) fn hide(folder: &Path) {
    #[cfg(windows)]
    if let Err(e) = imp::hide(folder) {
        log::debug!("could not hide a folder: {e}");
    }
    #[cfg(not(windows))]
    let _ = folder;
}

/// Exchanges two files or folders in one step. `Ok(false)`: not possible here.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn exchange(
    (a, a_name): (&cap_std::fs::Dir, &str),
    (b, b_name): (&cap_std::fs::Dir, &str),
) -> io::Result<bool> {
    use rustix::{fs::RenameFlags, io::Errno};
    match rustix::fs::renameat_with(a, a_name, b, b_name, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(true),
        Err(Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn exchange(
    _: (&cap_std::fs::Dir, &str),
    _: (&cap_std::fs::Dir, &str),
) -> io::Result<bool> {
    Ok(false)
}

#[cfg(unix)]
mod imp {
    use super::*;

    pub(super) fn free_space(folder: &Path) -> io::Result<u64> {
        let space = rustix::fs::statvfs(folder)?;
        Ok(space.f_bavail.saturating_mul(space.f_frsize))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn mark(file: &File) -> io::Result<()> {
        use rustix::fs::{XattrFlags, fsetxattr};
        use std::time::SystemTime;

        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let seconds = now.map_or(0, |now| now.as_secs());
        // Flags ("downloaded, not approved yet"), time, program, and the id of an entry in
        // a database of downloads, which is not needed.
        let value = format!("0081;{seconds:08x};Perry;");
        let name = "com.apple.quarantine";
        Ok(fsetxattr(
            file,
            name,
            value.as_bytes(),
            XattrFlags::empty(),
        )?)
    }

    /// There is no such mark that anything would respect.
    #[cfg(not(target_os = "macos"))]
    pub(super) fn mark(_: &File) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn is_unsupported(e: &io::Error) -> bool {
        use rustix::io::Errno;
        // two numbers for the same on macOS
        [Errno::NOTSUP, Errno::OPNOTSUPP]
            .iter()
            .any(|errno| e.raw_os_error() == Some(errno.raw_os_error()))
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::{
        ffi::OsString,
        io::Write,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            io::AsRawHandle,
        },
        path::PathBuf,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED},
        Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, GetDiskFreeSpaceExW, GetFinalPathNameByHandleW,
            SetFileAttributesW,
        },
    };

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    pub(super) fn free_space(folder: &Path) -> io::Result<u64> {
        let path = wide(folder);
        let mut free = 0;
        // SAFETY: the path ends with 0, and the pointers are valid or null as allowed
        let result = unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        match result {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(free),
        }
    }

    pub(super) fn hide(folder: &Path) -> io::Result<()> {
        let path = wide(folder);
        // SAFETY: the path ends with 0
        match unsafe { SetFileAttributesW(path.as_ptr(), FILE_ATTRIBUTE_HIDDEN) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    /// The mark is in a second stream of the file, which can only be opened by its path.
    /// The file was opened without `FILE_SHARE_DELETE`, so as long as it is, neither it nor
    /// a folder above it can be renamed or replaced by a link.
    pub(super) fn mark(file: &File) -> io::Result<()> {
        let mut path = path_of(file)?.into_os_string();
        path.push(":Zone.Identifier");
        File::create(path)?.write_all(b"[ZoneTransfer]\r\nZoneId=3\r\n")
    }

    fn path_of(file: &File) -> io::Result<PathBuf> {
        let mut path = vec![0_u16; 1024];
        loop {
            // SAFETY: the handle is open, and the length is the one of the buffer
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    path.as_mut_ptr(),
                    path.len() as u32,
                    0,
                )
            } as usize;
            match length {
                0 => return Err(io::Error::last_os_error()),
                // without the 0 at the end if it fits, or else the size that is needed
                _ if length < path.len() => {
                    return Ok(OsString::from_wide(&path[..length]).into());
                }
                _ => path.resize(length + 1, 0),
            }
        }
    }

    pub(super) fn is_unsupported(e: &io::Error) -> bool {
        [
            ERROR_INVALID_NAME,
            ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
        ]
        .iter()
        .any(|code| e.raw_os_error() == Some(*code as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_is_known() {
        assert!(free_space(&std::env::temp_dir()).unwrap() > 0);
        assert!(free_space(Path::new("/does/not/exist")).is_err());
    }
}
