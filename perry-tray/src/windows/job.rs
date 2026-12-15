//! A Job Object that ends the daemon together with Perry, however Perry ends.

use std::{io, mem, os::windows::io::AsRawHandle, process::Child, ptr};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    },
};

/// Windows kills what is in the job when its last handle is closed. This is the only one:
/// it is not inherited, and Windows closes it if Perry crashes.
pub struct Job(HANDLE);

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed once
        unsafe { CloseHandle(self.0) };
    }
}

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: no security attributes (so not inheritable) and no name
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(job);
        // SAFETY: plain data, for which all zeroes is valid
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
        // what the daemon's hooks start is the user's and not ended with it
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        // SAFETY: the job is open, and `limits` is what this class expects, with its size
        let set = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                mem::size_of_val(&limits) as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    pub fn add(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are open, the child's as long as `child` is
        if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn closing_the_job_ends_the_child() {
        let job = Job::new().unwrap();
        // waits for its input, which stays open
        let mut child = Command::new("cmd.exe")
            .args(["/c", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        job.add(&child).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        let stdin = child.stdin.take();
        drop(job);
        child.wait().unwrap();
        drop(stdin);
    }
}
