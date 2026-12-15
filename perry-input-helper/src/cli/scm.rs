//! Access to the service control manager for `install`, `uninstall` and `status`.

use std::path::Path;
use std::time::{Duration, Instant};

use perry_input_helper::win::{Context, Result, is_code, wide};
use windows::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_NOT_ACTIVE,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE,
    SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
    SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_RUNNING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS, StartServiceW,
};
use windows::core::{Owned, PCWSTR, PWSTR, w};

use super::{SERVICE_NAME, failure};

const DISPLAY_NAME: PCWSTR = w!("Perry input helper");
const DESCRIPTION: &str = "Passes mouse and keyboard input from a paired computer to UAC prompts \
                           and administrator windows.";
const RESTART_DELAY_MS: u32 = 5000;
const DAY_SECS: u32 = 24 * 60 * 60;
const STATE_TIMEOUT: Duration = Duration::from_secs(20);
const STATE_POLL: Duration = Duration::from_millis(200);

pub struct Manager(Owned<SC_HANDLE>);

pub struct Service(Owned<SC_HANDLE>);

impl Manager {
    pub fn open(access: u32) -> Result<Self> {
        // SAFETY: null names select the local machine; the new handle is owned by us.
        unsafe {
            OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access)
                .api("OpenSCManagerW")
                .map(|h| Self(Owned::new(h)))
        }
    }

    /// `None` if the service is not installed.
    pub fn service(&self, access: u32) -> Result<Option<Service>> {
        // SAFETY: the name is a static string; the new handle is owned by us.
        match unsafe { OpenServiceW(*self.0, SERVICE_NAME, access) } {
            // SAFETY: as above.
            Ok(handle) => Ok(Some(Service(unsafe { Owned::new(handle) }))),
            Err(e) if is_code(&e, ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
            Err(e) => Err(e).api("OpenServiceW"),
        }
    }

    pub fn create(&self, exe: &Path) -> Result<Service> {
        let command = service_command(exe);
        // SAFETY: the strings are NUL-terminated and outlive the call; the new handle is
        // owned by us. No account name means LocalSystem.
        unsafe {
            CreateServiceW(
                *self.0,
                SERVICE_NAME,
                DISPLAY_NAME,
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(command.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
            .api("CreateServiceW")
            .map(|h| Service(Owned::new(h)))
        }
    }
}

/// Quoted, so that the space in "Program Files" cannot make Windows run something else.
fn service_command(exe: &Path) -> Vec<u16> {
    wide(format!("\"{}\" service", exe.display()))
}

impl Service {
    /// Bring an existing service to the configuration of a new one.
    pub fn reconfigure(&self, exe: &Path) -> Result<()> {
        let command = service_command(exe);
        // SAFETY: the strings are NUL-terminated and outlive the call; null leaves a setting
        // unchanged.
        unsafe {
            ChangeServiceConfigW(
                *self.0,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(command.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                w!("LocalSystem"),
                w!(""),
                DISPLAY_NAME,
            )
        }
        .api("ChangeServiceConfigW")
    }

    /// Description, and restart after a crash.
    pub fn set_details(&self) -> Result<()> {
        let mut text = wide(DESCRIPTION);
        let description = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(text.as_mut_ptr()),
        };
        let mut action = SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: RESTART_DELAY_MS,
        };
        let on_failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: DAY_SECS,
            cActions: 1,
            lpsaActions: &mut action,
            ..Default::default()
        };
        // SAFETY: each call gets the structure its level asks for; they and what they point
        // to outlive the calls.
        unsafe {
            ChangeServiceConfig2W(
                *self.0,
                SERVICE_CONFIG_DESCRIPTION,
                Some((&raw const description).cast()),
            )
            .api("ChangeServiceConfig2W(description)")?;
            ChangeServiceConfig2W(
                *self.0,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                Some((&raw const on_failure).cast()),
            )
            .api("ChangeServiceConfig2W(failure actions)")
        }
    }

    pub fn state(&self) -> Result<SERVICE_STATUS_CURRENT_STATE> {
        Ok(self.status()?.dwCurrentState)
    }

    fn status(&self) -> Result<SERVICE_STATUS> {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: `status` is a valid out pointer.
        unsafe { QueryServiceStatus(*self.0, &mut status) }.api("QueryServiceStatus")?;
        Ok(status)
    }

    pub fn start_and_wait(&self) -> Result<()> {
        // SAFETY: no arguments are passed.
        match unsafe { StartServiceW(*self.0, None) } {
            Err(e) if !is_code(&e, ERROR_SERVICE_ALREADY_RUNNING) => {
                return Err(e).api("StartServiceW");
            }
            _ => {}
        }
        let deadline = Instant::now() + STATE_TIMEOUT;
        loop {
            let status = self.status()?;
            match status.dwCurrentState {
                SERVICE_RUNNING => return Ok(()),
                SERVICE_STOPPED => {
                    return failure(format!(
                        "the service stopped right after starting (exit code {})",
                        status.dwWin32ExitCode
                    ));
                }
                _ if Instant::now() >= deadline => {
                    return failure("the service did not start in time");
                }
                _ => std::thread::sleep(STATE_POLL),
            }
        }
    }

    /// Also fine if it is stopped already. The service stops its agent before it reports that
    /// it has stopped.
    pub fn stop_and_wait(&self) -> Result<()> {
        let deadline = Instant::now() + STATE_TIMEOUT;
        while self.state()? != SERVICE_STOPPED {
            let mut status = SERVICE_STATUS::default();
            // SAFETY: `status` is a valid out pointer.
            match unsafe { ControlService(*self.0, SERVICE_CONTROL_STOP, &mut status) } {
                // starting or stopping: ask again, or it is about to be done
                Err(e)
                    if !is_code(&e, ERROR_SERVICE_CANNOT_ACCEPT_CTRL)
                        && !is_code(&e, ERROR_SERVICE_NOT_ACTIVE) =>
                {
                    return Err(e).api("ControlService(stop)");
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return failure("the service did not stop in time");
            }
            std::thread::sleep(STATE_POLL);
        }
        Ok(())
    }

    pub fn delete(&self) -> Result<()> {
        // SAFETY: the handle is valid.
        unsafe { DeleteService(*self.0) }.api("DeleteService")
    }
}
