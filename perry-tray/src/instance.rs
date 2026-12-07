//! One tray per user: two starting at once could each spawn a daemon, and one
//! of them would be left behind.

use std::io;

/// Claim to be the only instance. `Ok(None)` means another one holds the claim.
#[cfg(target_os = "macos")]
pub fn acquire() -> io::Result<Option<Guard>> {
    let path = perry_tray::paths::lock_file(|key| std::env::var(key).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    lock(&path)
}

/// holds the lock until dropped
#[cfg(target_os = "macos")]
pub struct Guard {
    file: std::fs::File,
}

#[cfg(target_os = "macos")]
impl Drop for Guard {
    fn drop(&mut self) {
        // closing alone is not enough while a fork that has not reached `exec`
        // yet still shares the file
        if let Err(e) = self.file.unlock() {
            log::warn!("cannot release the instance lock: {e}");
        }
    }
}

#[cfg(target_os = "macos")]
fn lock(path: &std::path::Path) -> io::Result<Option<Guard>> {
    use std::fs::{self, OpenOptions, TryLockError};

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // std opens with `O_CLOEXEC`, so the spawned daemon does not inherit the lock
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // `flock(LOCK_EX | LOCK_NB)`
    match file.try_lock() {
        Ok(()) => Ok(Some(Guard { file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// holds the mutex until dropped
#[cfg(windows)]
pub struct Guard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: the handle is open and owned by this guard
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Claim to be the only instance. `Ok(None)` means another one holds the claim.
#[cfg(windows)]
pub fn acquire() -> io::Result<Option<Guard>> {
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };

    // `Global\`, not `Local\`: the daemon's IPC endpoint (127.0.0.1:5252) is
    // machine-wide, so with Fast User Switching a tray in another logon
    // session would otherwise adopt and drive the same daemon.
    let name = crate::platform::wide("Global\\io.github.notsonata.perry");
    // SAFETY: the name is NUL terminated; no security attributes
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    // SAFETY: reads the calling thread's error code, right after the call
    let error = unsafe { GetLastError() };
    if handle.is_null() {
        // the mutex of an elevated instance cannot be opened
        return match error {
            ERROR_ACCESS_DENIED => Ok(None),
            _ => Err(io::Error::from_raw_os_error(error as i32)),
        };
    }
    let guard = Guard(handle);
    Ok((error != ERROR_ALREADY_EXISTS).then_some(guard))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn the_second_lock_on_a_path_fails() {
        let dir = std::env::temp_dir().join(format!("perry-lock-{}", std::process::id()));
        let path = dir.join("sub").join("perry.lock");

        let first = lock(&path).unwrap();
        assert!(first.is_some(), "creates the directory and locks");
        assert!(lock(&path).unwrap().is_none());

        drop(first);
        assert!(lock(&path).unwrap().is_some(), "released with the guard");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
