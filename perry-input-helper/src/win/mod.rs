//! Win32 pieces shared by the daemon's side and the helper binary.

pub mod transport;

use std::ffi::OsStr;
use std::fmt;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0, WIN32_ERROR};
use windows::Win32::Security::{
    GetKernelObjectSecurity, GetSecurityDescriptorOwner, IsWellKnownSid,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_MODE, FILE_WRITE_ATTRIBUTES,
    FILE_WRITE_DATA, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{PIPE_READMODE_MESSAGE, SetNamedPipeHandleState};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects};
use windows::core::{BOOL, Owned, PCWSTR};

/// What a client may do with the pipe: read, write, set the read mode, see the owner.
/// `GENERIC_WRITE` would include `FILE_CREATE_PIPE_INSTANCE`, the right to add a server end.
pub const PIPE_CLIENT_ACCESS: u32 =
    FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0 | FILE_WRITE_ATTRIBUTES.0;

/// An error message that names what failed.
#[derive(Debug)]
pub struct Failure(pub String);

pub type Result<T> = std::result::Result<T, Failure>;

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Turns an API error into a [`Failure`] with the API's name.
pub trait Context<T> {
    fn api(self, name: &str) -> Result<T>;
}

impl<T, E: fmt::Display> Context<T> for std::result::Result<T, E> {
    fn api(self, name: &str) -> Result<T> {
        self.map_err(|e| Failure(format!("{name} failed: {e}")))
    }
}

pub fn is_code(error: &windows::core::Error, code: WIN32_ERROR) -> bool {
    error.code() == code.to_hresult()
}

/// `s` as a NUL-terminated UTF-16 string.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

pub fn pipe_name(session: u32) -> String {
    format!(r"\\.\pipe\perry-input-{session}")
}

/// The session this process runs in.
pub fn current_session() -> Result<u32> {
    let mut session = 0;
    // SAFETY: `session` is a valid out pointer.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }
        .api("ProcessIdToSessionId")?;
    Ok(session)
}

/// A manual-reset event without a name, not inheritable.
pub fn create_event() -> windows::core::Result<Owned<HANDLE>> {
    // SAFETY: no pointers are passed, and the new handle is owned by nobody else.
    unsafe { Ok(Owned::new(CreateEventW(None, true, false, PCWSTR::null())?)) }
}

/// Connect to the agent of `session`. Does not wait if the pipe is busy.
pub fn open_pipe(session: u32) -> windows::core::Result<Owned<HANDLE>> {
    let name = wide(pipe_name(session));
    // SAFETY: `name` is NUL-terminated and outlives the call; the new handle is owned by
    // nobody else. Whoever serves the pipe can identify this process but not act as it.
    unsafe {
        let pipe = Owned::new(CreateFileW(
            PCWSTR(name.as_ptr()),
            PIPE_CLIENT_ACCESS,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )?);
        SetNamedPipeHandleState(*pipe, Some(&PIPE_READMODE_MESSAGE), None, None)?;
        Ok(pipe)
    }
}

/// Whether the object belongs to SYSTEM. Normal users cannot create such an object.
pub fn owner_is_system(object: HANDLE) -> Result<bool> {
    // u64 for the alignment; an owner-only descriptor is far smaller
    let mut buffer = [0u64; 64];
    let descriptor = PSECURITY_DESCRIPTOR(buffer.as_mut_ptr().cast());
    let mut needed = 0;
    let mut owner = PSID::default();
    let mut defaulted = BOOL::default();
    // SAFETY: `descriptor` points to `size_of_val(&buffer)` writable bytes; `owner` points
    // into `buffer`, which outlives its use, and is checked before it is read.
    unsafe {
        GetKernelObjectSecurity(
            object,
            OWNER_SECURITY_INFORMATION.0,
            Some(descriptor),
            size_of_val(&buffer) as u32,
            &mut needed,
        )
        .api("GetKernelObjectSecurity")?;
        GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted)
            .api("GetSecurityDescriptorOwner")?;
        Ok(!owner.is_invalid() && IsWellKnownSid(owner, WinLocalSystemSid).as_bool())
    }
}

/// How an overlapped operation ended. In every case it no longer uses its buffers.
pub enum Io {
    /// transferred this many bytes
    Done(u32),
    /// failed at once
    NotStarted(windows::core::Error),
    /// failed later
    Failed(windows::core::Error),
    /// timed out, or an interrupt was signalled; `Some` if it completed all the same
    Interrupted(Option<u32>),
}

/// Run one overlapped operation to its end, or cancel it after `timeout_ms` or as soon as one
/// of `interrupts` is signalled.
///
/// # Safety
/// `start` must start at most one operation, on `file`, with the `OVERLAPPED` it is given, and
/// return its result. The operation's buffers must outlive this call.
pub unsafe fn run_io(
    file: HANDLE,
    event: HANDLE,
    interrupts: &[HANDLE],
    timeout_ms: u32,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> Io {
    let mut overlapped = OVERLAPPED {
        hEvent: event,
        ..Default::default()
    };
    let overlapped = &raw mut overlapped;
    if let Err(e) = start(overlapped) {
        if !is_code(&e, ERROR_IO_PENDING) {
            return Io::NotStarted(e);
        }
    }
    // interrupts first: the lowest signalled index wins, so a busy peer cannot hide them
    let handles: Vec<HANDLE> = interrupts.iter().copied().chain([event]).collect();
    let completed = WAIT_OBJECT_0.0 + interrupts.len() as u32;
    let mut bytes = 0;
    // SAFETY: the caller guarantees that `overlapped` belongs to an operation on `file`. It
    // lives until the operation has finished, because the second branch waits for that.
    unsafe {
        if WaitForMultipleObjects(&handles, false, timeout_ms).0 == completed {
            match GetOverlappedResult(file, overlapped, &mut bytes, false) {
                Ok(()) => Io::Done(bytes),
                Err(e) => Io::Failed(e),
            }
        } else {
            // fails if the operation has just completed, which the next call finds out
            let _ = CancelIoEx(file, Some(overlapped));
            let result = GetOverlappedResult(file, overlapped, &mut bytes, true);
            Io::Interrupted(result.ok().map(|()| bytes))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Storage::FileSystem::FILE_CREATE_PIPE_INSTANCE;

    #[test]
    fn clients_cannot_add_pipe_instances() {
        assert_eq!(PIPE_CLIENT_ACCESS & FILE_CREATE_PIPE_INSTANCE.0, 0);
    }
}
