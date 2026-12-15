mod agent;
mod install;
mod scm;
mod service;
mod status;

use std::process::ExitCode;

use perry_input_helper::win::{Context, Failure, Result, wide};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{
    GetTokenInformation, IsWellKnownSid, PSID, TOKEN_ACCESS_MASK, TOKEN_ELEVATION, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser, WinLocalSystemSid,
};
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::EventLog::{
    DeregisterEventSource, EVENTLOG_ERROR_TYPE, RegisterEventSourceW, ReportEventW,
};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{Owned, PCWSTR, w};

const SERVICE_NAME: PCWSTR = w!("PerryInputHelper");

const USAGE: &str = "\
usage: perry-input-helper <command>

  install    install or update the service (elevated terminal)
  uninstall  remove the service and its files (elevated terminal)
  status     show whether the helper works in this session";

pub fn run() -> ExitCode {
    // build.rs covers the DLLs this program links to, this covers what they load later
    // SAFETY: no pointers are passed.
    if let Err(e) = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        eprintln!("error: SetDefaultDllDirectories failed: {e}");
        return ExitCode::FAILURE;
    }
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["install"] => install::install(),
        ["uninstall"] => install::uninstall(),
        ["status"] => {
            return match status::print() {
                true => ExitCode::SUCCESS,
                false => ExitCode::FAILURE,
            };
        }
        ["service"] => service::dispatch(),
        ["agent", stop, parent] => agent::run(stop, parent).inspect_err(|e| {
            report(&format!("agent: {e}"));
        }),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// For the service and the agent, which have no console: an entry in the Application event
/// log. Without a registered message file the viewer adds a note, but shows the text.
fn report(message: &str) {
    debug(message);
    let text = wide(message);
    // SAFETY: the strings are NUL-terminated and outlive the calls; the source is closed once.
    unsafe {
        if let Ok(source) = RegisterEventSourceW(PCWSTR::null(), SERVICE_NAME) {
            let strings = [PCWSTR(text.as_ptr())];
            let _ = ReportEventW(
                source,
                EVENTLOG_ERROR_TYPE,
                0,
                1,
                None,
                0,
                Some(&strings),
                None,
            );
            let _ = DeregisterEventSource(source);
        }
    }
}

fn debug(message: &str) {
    let text = wide(format!("perry-input-helper: {message}\n"));
    // SAFETY: `text` is NUL-terminated and outlives the call.
    unsafe { OutputDebugStringW(PCWSTR(text.as_ptr())) };
}

fn process_token(access: TOKEN_ACCESS_MASK) -> Result<Owned<HANDLE>> {
    let mut token = HANDLE::default();
    // SAFETY: `token` is a valid out pointer and the handle it receives is owned by us.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), access, &mut token).api("OpenProcessToken")?;
        Ok(Owned::new(token))
    }
}

fn is_elevated() -> Result<bool> {
    let token = process_token(TOKEN_QUERY)?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0;
    // SAFETY: TokenElevation fills a TOKEN_ELEVATION, whose size is passed.
    unsafe {
        GetTokenInformation(
            *token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    }
    .api("GetTokenInformation(TokenElevation)")?;
    Ok(elevation.TokenIsElevated != 0)
}

/// The user of a token: a `TOKEN_USER` followed by the SID it points to.
struct User(Box<[u64; 32]>);

impl User {
    fn of(token: HANDLE) -> Result<Self> {
        // TOKEN_USER plus the longest SID (68 bytes) fit easily; u64 for the alignment
        let mut buffer = Box::new([0u64; 32]);
        let mut len = 0;
        // SAFETY: the buffer is writable for the size passed and aligned for TOKEN_USER.
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size_of_val(&*buffer) as u32,
                &mut len,
            )
        }
        .api("GetTokenInformation(TokenUser)")?;
        Ok(Self(buffer))
    }

    /// Valid as long as `self`, whose heap buffer does not move.
    fn sid(&self) -> PSID {
        // SAFETY: `of` had the buffer filled with a TOKEN_USER.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn is_system(&self) -> bool {
        // SAFETY: the SID lies in `self`.
        unsafe { IsWellKnownSid(self.sid(), WinLocalSystemSid).as_bool() }
    }
}

fn current_exe() -> Result<std::path::PathBuf> {
    std::env::current_exe().api("finding the path of this program")
}

fn failure<T>(message: impl Into<String>) -> Result<T> {
    Err(Failure(message.into()))
}
