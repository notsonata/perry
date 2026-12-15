//! The LocalSystem service: keeps one agent running in the console session.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use perry_input_helper::session::{Backoff, Step, next_step, target_session};
use perry_input_helper::win::{Context, Result, is_code, wide};
use windows::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, HANDLE, NO_ERROR,
    WAIT_FAILED, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary,
    TokenSessionId,
};
use windows::Win32::System::Com::CoCreateGuid;
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN,
    SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateEventW, CreateProcessAsUserW, PROCESS_INFORMATION, STARTUPINFOW,
    SetEvent, TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{Owned, PCWSTR, PWSTR};

use super::{SERVICE_NAME, current_exe, failure, process_token, report};

/// How often the session is checked without an event.
const POLL: Duration = Duration::from_secs(3);
/// How long the agent gets to exit.
const AGENT_EXIT_TIMEOUT_MS: u32 = 2000;
const STOP_WAIT_HINT_MS: u32 = 5000;

/// Shared with the control handler, which runs on another thread.
struct Control {
    /// auto-reset
    wake: Owned<HANDLE>,
    stop: AtomicBool,
}

// SAFETY: event handles may be used from any thread.
unsafe impl Send for Control {}
// SAFETY: as above.
unsafe impl Sync for Control {}

static CONTROL: OnceLock<Control> = OnceLock::new();

/// Hand the main thread to the service control manager until the service has stopped.
pub fn dispatch() -> Result<()> {
    // SAFETY: no pointers are passed, and the new handle is owned by nobody else.
    let wake = unsafe { CreateEventW(None, false, false, PCWSTR::null()).map(|h| Owned::new(h)) }
        .api("CreateEventW")?;
    CONTROL.get_or_init(|| Control {
        wake,
        stop: AtomicBool::new(false),
    });
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(SERVICE_NAME.0.cast_mut()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table ends with an empty entry and outlives the call. The name is only read.
    match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
        Err(e) if is_code(&e, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) => {
            failure("this command is for the Windows service manager; use `install`")
        }
        result => result.api("StartServiceCtrlDispatcherW"),
    }
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    let Some(control) = CONTROL.get() else { return };
    // SAFETY: the name is a static string and the handler has the required signature.
    let handle = unsafe { RegisterServiceCtrlHandlerExW(SERVICE_NAME, Some(on_control), None) };
    let handle = match handle {
        Ok(handle) => handle,
        Err(e) => return report(&format!("RegisterServiceCtrlHandlerExW failed: {e}")),
    };
    set_status(handle, SERVICE_RUNNING);
    supervise(control, || set_status(handle, SERVICE_STOP_PENDING));
    set_status(handle, SERVICE_STOPPED);
}

unsafe extern "system" fn on_control(control: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    let Some(shared) = CONTROL.get() else {
        return ERROR_CALL_NOT_IMPLEMENTED.0;
    };
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            shared.stop.store(true, Ordering::SeqCst)
        }
        SERVICE_CONTROL_SESSIONCHANGE => {}
        SERVICE_CONTROL_INTERROGATE => return NO_ERROR.0,
        _ => return ERROR_CALL_NOT_IMPLEMENTED.0,
    }
    // SAFETY: the event lives as long as the process.
    let _ = unsafe { SetEvent(*shared.wake) };
    NO_ERROR.0
}

fn set_status(handle: SERVICE_STATUS_HANDLE, state: SERVICE_STATUS_CURRENT_STATE) {
    let running = state == SERVICE_RUNNING;
    let stopping = state == SERVICE_STOP_PENDING;
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if running {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
        } else {
            0
        },
        dwWaitHint: if stopping { STOP_WAIT_HINT_MS } else { 0 },
        ..Default::default()
    };
    // SAFETY: `status` is valid for the call; `handle` comes from the registration.
    if let Err(e) = unsafe { SetServiceStatus(handle, &status) } {
        report(&format!("SetServiceStatus failed: {e}"));
    }
}

/// Keep the right agent running until the service is asked to stop.
fn supervise(control: &Control, on_stopping: impl FnOnce()) {
    let mut agent: Option<Agent> = None;
    let mut backoff = Backoff::default();
    while !control.stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        if let Some(ended) = agent.take_if(|a| a.has_exited()) {
            // it has reported the reason itself, unless it crashed or was killed
            backoff.failed(ended.started.elapsed(), now);
        }
        // SAFETY: plain query without arguments.
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        let target = target_session(console, is_signed_in);
        let running = agent.as_ref().map(|a| a.session);
        match next_step(running, target, backoff.remaining(now).is_zero()) {
            Step::Wait => {}
            Step::Stop => {
                if let Some(agent) = agent.take() {
                    agent.stop();
                }
                backoff.reset();
                continue;
            }
            Step::Start(session) => match Agent::start(session) {
                Ok(started) => agent = Some(started),
                Err(e) => {
                    if backoff.failed(Duration::ZERO, now) {
                        report(&format!("starting the agent: {e}"));
                    }
                }
            },
        }
        let mut handles = vec![*control.wake];
        handles.extend(agent.as_ref().map(|a| *a.process));
        let timeout = match backoff.remaining(now) {
            Duration::ZERO => POLL,
            // +1 ms: the timeout is rounded down
            remaining => POLL.min(remaining + Duration::from_millis(1)),
        };
        // SAFETY: the handles are owned by `control` and `agent`.
        let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout.as_millis() as u32) };
        if wait == WAIT_FAILED {
            std::thread::sleep(POLL);
        }
    }
    on_stopping();
    if let Some(agent) = agent {
        agent.stop();
    }
}

fn is_signed_in(session: u32) -> bool {
    let mut token = HANDLE::default();
    // SAFETY: `token` is a valid out pointer and the handle it receives is owned by us.
    unsafe {
        let signed_in = WTSQueryUserToken(session, &mut token).is_ok();
        drop(Owned::new(token));
        signed_in
    }
}

struct Agent {
    process: Owned<HANDLE>,
    stop: Owned<HANDLE>,
    session: u32,
    started: Instant,
}

impl Agent {
    fn has_exited(&self) -> bool {
        // SAFETY: the handle is valid.
        unsafe { WaitForSingleObject(*self.process, 0) == WAIT_OBJECT_0 }
    }

    /// Ask it to end, and end it if it does not.
    fn stop(self) {
        // SAFETY: the handles are valid and owned by `self`.
        unsafe {
            let _ = SetEvent(*self.stop);
            if WaitForSingleObject(*self.process, AGENT_EXIT_TIMEOUT_MS) != WAIT_OBJECT_0 {
                report("the agent did not stop in time and was terminated");
                let _ = TerminateProcess(*self.process, 1);
                WaitForSingleObject(*self.process, AGENT_EXIT_TIMEOUT_MS);
            }
        }
    }

    /// Start this program as an agent in `session`, with the service's own token.
    ///
    /// Windows does not let a process in another session inherit handles, so the agent opens
    /// the stop event by name and this process by its ID. Normal users cannot get in between:
    /// the name is random, and by default SYSTEM's objects are closed to them.
    fn start(session: u32) -> Result<Self> {
        let token = token_for(session)?;
        // SAFETY: the name is NUL-terminated and outlives the call; the new handle is owned by
        // nobody else.
        let (name, stop) = unsafe {
            let id = CoCreateGuid().api("CoCreateGuid")?;
            let name = format!("Global\\perry-input-helper-stop-{id:?}");
            let wide_name = wide(&name);
            let stop = CreateEventW(None, true, false, PCWSTR(wide_name.as_ptr()))
                .api("CreateEventW")
                .map(|h| Owned::new(h))?;
            (name, stop)
        };
        let exe = current_exe()?;
        let application = wide(&exe);
        let mut command_line = wide(format!(
            "\"{}\" agent {name} {}",
            exe.display(),
            std::process::id()
        ));
        let mut desktop = wide("winsta0\\default");
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        // SAFETY: all strings are NUL-terminated, the command line and the desktop are
        // writable, and everything outlives the call. The two returned handles are owned by us.
        unsafe {
            CreateProcessAsUserW(
                Some(*token),
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command_line.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &startup,
                &mut process,
            )
            .api("CreateProcessAsUserW")?;
            drop(Owned::new(process.hThread));
            Ok(Self {
                process: Owned::new(process.hProcess),
                stop,
                session,
                started: Instant::now(),
            })
        }
    }
}

/// A copy of the service's own token, moved to `session`.
fn token_for(session: u32) -> Result<Owned<HANDLE>> {
    let own = process_token(TOKEN_DUPLICATE)?;
    let mut token = HANDLE::default();
    // SAFETY: the out pointer is valid and the handle it receives is owned by us;
    // TokenSessionId takes a u32.
    unsafe {
        DuplicateTokenEx(
            *own,
            TOKEN_QUERY
                | TOKEN_DUPLICATE
                | TOKEN_ASSIGN_PRIMARY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut token,
        )
        .api("DuplicateTokenEx")?;
        let token = Owned::new(token);
        SetTokenInformation(
            *token,
            TokenSessionId,
            (&raw const session).cast(),
            size_of::<u32>() as u32,
        )
        .api("SetTokenInformation(TokenSessionId)")?;
        Ok(token)
    }
}
