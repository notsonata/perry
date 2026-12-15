//! The SYSTEM process in the user's session: takes frames from the pipe and injects them.

use std::time::Instant;

use perry_input_helper::lock_gate::LockGate;
use perry_input_helper::protocol::{FRAME_LEN, InputEvent, REPLY_REFUSED, REPLY_SENT};
use perry_input_helper::win::{
    Context, Failure, Io, PIPE_CLIENT_ACCESS, Result, create_event, current_session, is_code,
    pipe_name, run_io, wide,
};
use windows::Win32::Foundation::{
    ERROR_NO_DATA, ERROR_PIPE_CONNECTED, GENERIC_ALL, HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientSessionId,
    PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSFreeMemory,
    WTSGetActiveConsoleSessionId, WTSINFOEXW, WTSQuerySessionInformationW, WTSQueryUserToken,
    WTSSessionInfoEx,
};
use windows::Win32::System::StationsAndDesktops::{
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, OpenInputDesktop, SetThreadDesktop,
};
use windows::Win32::System::Threading::{
    INFINITE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, MOUSE_EVENT_FLAGS,
    MOUSEINPUT, SendInput,
};
use windows::core::{Owned, PCWSTR, PWSTR};

use super::{User, debug, failure, process_token};

/// A client that does not take its reply for this long is dropped.
const REPLY_TIMEOUT_MS: u32 = 1000;

/// `stop` is the name of the event that asks the agent to end, `parent` the service's process
/// ID. Runs entirely on the main thread, which never owns a window or a hook, as
/// `SetThreadDesktop` requires.
///
/// It keeps no record of what is held: the daemon does, and sends a refused release again.
pub fn run(stop: &str, parent: &str) -> Result<()> {
    if !User::of(*process_token(TOKEN_QUERY)?)?.is_system() {
        return failure("the agent is started by the service only");
    }
    let stop = wide(stop);
    let parent = parent.parse().api("reading the service's process ID")?;
    // SAFETY: the name is NUL-terminated and outlives the call; the new handles are owned by
    // nobody else.
    // The process first: the event exists only as long as the service does, so if it opens, the
    // process was still the service.
    let (parent, stop) = unsafe {
        (
            OpenProcess(PROCESS_SYNCHRONIZE, false, parent)
                .map(|h| Owned::new(h))
                .api("OpenProcess")?,
            OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(stop.as_ptr()))
                .map(|h| Owned::new(h))
                .api("OpenEventW")?,
        )
    };
    let session = current_session()?;
    let server = Server {
        pipe: create_pipe(session)?,
        event: create_event().api("CreateEventW")?,
        interrupts: [*stop, *parent],
        session,
    };
    let mut injector = Injector::new(session);
    while server.wait_for_client()? {
        server.serve(&mut injector);
        server.disconnect();
    }
    Ok(())
}

struct Server {
    pipe: Owned<HANDLE>,
    event: Owned<HANDLE>,
    interrupts: [HANDLE; 2],
    session: u32,
}

impl Server {
    /// `false` if the agent has to end.
    fn wait_for_client(&self) -> Result<bool> {
        loop {
            // SAFETY: one operation on the pipe, without buffers.
            let io = unsafe {
                run_io(*self.pipe, *self.event, &self.interrupts, INFINITE, |o| {
                    ConnectNamedPipe(*self.pipe, Some(o))
                })
            };
            match io {
                Io::Done(_) => {}
                Io::NotStarted(e) if is_code(&e, ERROR_PIPE_CONNECTED) => {}
                // came and went already
                Io::NotStarted(e) if is_code(&e, ERROR_NO_DATA) => {
                    self.disconnect();
                    continue;
                }
                Io::Interrupted(_) => return Ok(false),
                Io::NotStarted(e) | Io::Failed(e) => return Err(e).api("ConnectNamedPipe"),
            }
            if self.client_session() == Some(self.session) {
                return Ok(true);
            }
            debug("refused a client from another session");
            self.disconnect();
        }
    }

    fn client_session(&self) -> Option<u32> {
        let mut session = 0;
        // SAFETY: `session` is a valid out pointer.
        unsafe { GetNamedPipeClientSessionId(*self.pipe, &mut session) }.ok()?;
        Some(session)
    }

    /// Serve the client until it leaves, breaks the protocol, or the agent has to end (which
    /// the next `wait_for_client` notices again).
    fn serve(&self, injector: &mut Injector) {
        loop {
            // one byte more than a frame, so that a longer message is not mistaken for one
            let mut buffer = [0u8; FRAME_LEN + 1];
            // SAFETY: one operation on the pipe; `buffer` outlives `run_io`.
            let io = unsafe {
                run_io(*self.pipe, *self.event, &self.interrupts, INFINITE, |o| {
                    ReadFile(*self.pipe, Some(&mut buffer), None, Some(o))
                })
            };
            let Io::Done(len) = io else { return };
            let Some(event) = buffer.get(..len as usize).and_then(InputEvent::decode) else {
                debug("dropped a client that sent an invalid frame");
                return;
            };
            let reply = [match injector.inject(&event) {
                true => REPLY_SENT,
                false => REPLY_REFUSED,
            }];
            // SAFETY: one operation on the pipe; `reply` outlives `run_io`.
            let io = unsafe {
                run_io(
                    *self.pipe,
                    *self.event,
                    &self.interrupts,
                    REPLY_TIMEOUT_MS,
                    |o| WriteFile(*self.pipe, Some(&reply), None, Some(o)),
                )
            };
            let Io::Done(_) = io else { return };
        }
    }

    fn disconnect(&self) {
        // SAFETY: the pipe handle is valid and no operation is pending on it.
        let _ = unsafe { DisconnectNamedPipe(*self.pipe) };
    }
}

/// The session's pipe: owned by SYSTEM, usable by SYSTEM and the signed-in user. The label
/// keeps programs below medium integrity from opening it at all, which would occupy the only
/// instance. Fails if anybody else has created a pipe of that name.
fn create_pipe(session: u32) -> Result<Owned<HANDLE>> {
    let sddl = wide(format!(
        "O:SYG:SYD:P(A;;GA;;;SY)(A;;{PIPE_CLIENT_ACCESS:#x};;;{})S:(ML;;NWNRNX;;;ME)",
        session_user_sid(session)?
    ));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `sddl` is NUL-terminated; the descriptor is allocated with LocalAlloc and freed
    // by `_descriptor` after the pipe has been created.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .api("ConvertStringSecurityDescriptorToSecurityDescriptorW")?;
        let _descriptor = Owned::new(HLOCAL(descriptor.0));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let name = wide(pipe_name(session));
        let pipe = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            512,
            512,
            0,
            Some(&attributes),
        );
        if pipe.is_invalid() {
            return Err(windows::core::Error::from_win32()).api("CreateNamedPipeW");
        }
        Ok(Owned::new(pipe))
    }
}

fn session_user_sid(session: u32) -> Result<String> {
    let mut token = HANDLE::default();
    let mut text = PWSTR::null();
    // SAFETY: the out pointers are valid; token and string are owned by us and freed once, the
    // string after it has been copied.
    unsafe {
        WTSQueryUserToken(session, &mut token).api("WTSQueryUserToken")?;
        let token = Owned::new(token);
        let user = User::of(*token)?;
        ConvertSidToStringSidW(user.sid(), &mut text).api("ConvertSidToStringSidW")?;
        let _text = Owned::new(HLOCAL(text.0.cast()));
        text.to_string()
            .map_err(|e| Failure(format!("the user's SID is not valid text: {e}")))
    }
}

struct Injector {
    session: u32,
    gate: LockGate,
    /// the desktop this thread is on, once it has been moved
    desktop: Option<Owned<HDESK>>,
}

impl Injector {
    fn new(session: u32) -> Self {
        Self {
            session,
            gate: LockGate::default(),
            desktop: None,
        }
    }

    /// One attempt to inject `event` on the desktop that currently receives input.
    fn inject(&mut self, event: &InputEvent) -> bool {
        // The service stops the agent when the PC's screen shows another session or this one
        // moves to Remote Desktop, but not at once.
        // SAFETY: plain query without arguments.
        if unsafe { WTSGetActiveConsoleSessionId() } != self.session {
            return false;
        }
        // SAFETY: no pointers are passed, and the new handle is owned by nobody else.
        let desktop = unsafe {
            OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0),
            )
            .map(|d| Owned::new(d))
        };
        let Ok(desktop) = desktop else { return false };
        let session = self.session;
        if !self
            .gate
            .may_inject(event.is_motion(), Instant::now(), || is_locked(session))
        {
            return false;
        }
        // Opened before the lock check on purpose: if the input desktop changes from there on,
        // the thread is on the wrong one and `SendInput` refuses.
        // SAFETY: the handle is valid, and this thread has no windows or hooks.
        if unsafe { SetThreadDesktop(*desktop) }.is_err() {
            return false;
        }
        // closes the previous desktop, which the thread has just left
        self.desktop = Some(desktop);
        // SAFETY: the input is fully initialized and `cbSize` is its size.
        unsafe { SendInput(&[to_input(event)], size_of::<INPUT>() as i32) == 1 }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        // the thread is still on this desktop; the handle goes away with the process
        std::mem::forget(self.desktop.take());
    }
}

/// `None` if the lock state cannot be read or the session is not the one on the screen.
fn is_locked(session: u32) -> Option<bool> {
    let mut buffer = PWSTR::null();
    let mut len = 0;
    // SAFETY: the out pointers are valid. The buffer is read only if it is large enough for a
    // level 1 WTSINFOEXW, and freed once.
    unsafe {
        WTSQuerySessionInformationW(None, session, WTSSessionInfoEx, &mut buffer, &mut len).ok()?;
        let info = (!buffer.is_null() && len as usize >= size_of::<WTSINFOEXW>())
            .then(|| buffer.0.cast::<WTSINFOEXW>().read_unaligned());
        WTSFreeMemory(buffer.0.cast());
        let info = info.filter(|info| info.Level == 1)?.Data.WTSInfoExLevel1;
        if info.SessionState != WTSActive {
            return None;
        }
        match info.SessionFlags as u32 {
            WTS_SESSIONSTATE_LOCK => Some(true),
            WTS_SESSIONSTATE_UNLOCK => Some(false),
            _ => None,
        }
    }
}

fn to_input(event: &InputEvent) -> INPUT {
    match *event {
        InputEvent::Mouse {
            dx,
            dy,
            data,
            flags,
        } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        InputEvent::Key { scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: Default::default(),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    }
}
