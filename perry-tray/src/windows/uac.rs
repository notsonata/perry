//! The Windows side of "Allow input on UAC prompts": reading the state of the
//! helper service without elevation, and running the helper elevated.

use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
    sync::Mutex,
    thread,
    time::Duration,
};

use perry_tray::{
    powershell,
    state::UacHelper,
    uac_helper::{self, Command, Ran},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_HANDLE, ERROR_SERVICE_DOES_NOT_EXIST, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    },
    System::{
        Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
            CoUninitialize,
        },
        Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
            SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
        },
        SystemInformation::GetSystemDirectoryW,
        Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
    },
    UI::{
        Shell::{
            FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC,
            SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW,
        },
        WindowsAndMessaging::SW_HIDE,
    },
};

use crate::platform::wide;

/// the name the helper registers its service under
const SERVICE_NAME: &str = "PerryInputHelper";

/// how often the state is read again; it is also changed from outside
const POLL: Duration = Duration::from_secs(10);

/// a service control manager or service handle, closed on drop
struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed once
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// a process handle, closed on drop
struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by `ShellExecuteExW` and is closed once
        unsafe { CloseHandle(self.0) };
    }
}

/// The service as an unelevated user sees it: opened with the least rights
/// (`SC_MANAGER_CONNECT`, `SERVICE_QUERY_STATUS`). A service that does not exist
/// is not an error.
pub fn query() -> io::Result<UacHelper> {
    let name = wide(SERVICE_NAME);
    // SAFETY: null names select the local machine and its active database
    let manager = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return Err(io::Error::last_os_error());
    }
    let manager = Service(manager);
    // SAFETY: the manager handle is open and the name is NUL terminated
    let service = unsafe { OpenServiceW(manager.0, name.as_ptr(), SERVICE_QUERY_STATUS) };
    if service.is_null() {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(code) if code as u32 == ERROR_SERVICE_DOES_NOT_EXIST => Ok(UacHelper::default()),
            _ => Err(error),
        };
    }
    let service = Service(service);
    // SAFETY: plain data, for which all zeroes is valid
    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: the service handle is open and `status` is writable
    if unsafe { QueryServiceStatus(service.0, &mut status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(UacHelper {
        installed: true,
        running: status.dwCurrentState == SERVICE_RUNNING,
    })
}

/// What the menu shows. Reading needs no special rights, so it is not expected to fail.
pub fn read(beside: &Path) -> io::Result<Option<UacHelper>> {
    Ok(uac_helper::visible(query()?, beside.is_file()))
}

/// Read the state and hand it to `report`, unless it cannot be read. One caller at a
/// time, so that an older state is never reported after a newer one. Returns `false`
/// if `report` did.
pub fn publish(beside: &Path, report: impl FnOnce(Option<UacHelper>) -> bool) -> bool {
    static ORDER: Mutex<()> = Mutex::new(());
    let _order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    read(beside).map_or(true, report)
}

/// [`publish`] from a thread of its own until `report` returns `false`.
pub fn watch(
    beside: PathBuf,
    report: impl Fn(Option<UacHelper>) -> bool + Send + 'static,
) -> io::Result<()> {
    thread::Builder::new()
        .name("uac-helper".into())
        .spawn(move || {
            loop {
                thread::sleep(POLL);
                if !publish(&beside, &report) {
                    return;
                }
            }
        })?;
    Ok(())
}

/// `%ProgramFiles%\Perry\perry-input-helper.exe`, asked from Windows: the
/// environment can be changed by the user, and this is started elevated.
pub fn installed_program() -> Option<PathBuf> {
    let mut path: *mut u16 = ptr::null_mut();
    // SAFETY: `FOLDERID_ProgramFiles` outlives the call, a null token means the current
    // user, and `path` is writable
    let result = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_ProgramFiles,
            KF_FLAG_DEFAULT as u32,
            ptr::null_mut(),
            &mut path,
        )
    };
    let folder = (result >= 0 && !path.is_null()).then(|| {
        // SAFETY: on success `path` is a NUL terminated string, valid until freed below
        let len = (0..).take_while(|&i| unsafe { *path.add(i) } != 0).count();
        // SAFETY: the `len` units before the terminator were just read
        OsString::from_wide(unsafe { std::slice::from_raw_parts(path, len) })
    });
    // SAFETY: the string is freed once, whether the call succeeded or not
    unsafe { CoTaskMemFree(path.cast_const().cast()) };
    folder.map(|folder| {
        Path::new(&folder)
            .join("Perry")
            .join(uac_helper::HELPER_EXE)
    })
}

/// `C:\Windows\System32`, asked from Windows for the same reason
pub fn system_folder() -> io::Result<PathBuf> {
    let mut path = [0; 260];
    // SAFETY: there is room for as many
    let length = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) };
    match path.get(..length as usize) {
        Some(folder) if length > 0 => Ok(OsString::from_wide(folder).into()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Run `program command` elevated with a hidden window, and wait for its end.
/// Blocks: call it from a thread of its own.
pub fn run(command: Command, program: &Path) -> Ran {
    run_elevated(program, command.arg())
}

/// Run a script of [`powershell`] elevated.
pub fn run_script(script: &str) -> Ran {
    match system_folder() {
        Ok(folder) => run_elevated(
            &folder.join(r"WindowsPowerShell\v1.0\powershell.exe"),
            &powershell::arguments(script),
        ),
        Err(e) => Ran::WindowsError(e.raw_os_error().unwrap_or(0) as u32),
    }
}

/// like [`run`], with these arguments
pub fn run_elevated(program: &Path, arguments: &str) -> Ran {
    let file: Vec<u16> = program.as_os_str().encode_wide().chain(Some(0)).collect();
    let verb = wide("runas");
    let parameters = wide(arguments);

    // The shell may use COM for the launch. S_FALSE (already initialized) counts as
    // success and has to be balanced as well; a different apartment (negative) does not.
    // SAFETY: a null reserved pointer; balanced by `CoUninitialize` below
    let com = unsafe {
        CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    } >= 0;
    let process = launch(&file, &verb, &parameters);
    // before the wait: a COM apartment must not block without handling messages
    if com {
        // SAFETY: balances the successful `CoInitializeEx` above
        unsafe { CoUninitialize() };
    }
    match process.and_then(|process| wait(&process)) {
        Ok(code) => Ran::Exited(code),
        Err(code) => Ran::WindowsError(code),
    }
}

/// Start the program; the error is a Windows error code.
fn launch(file: &[u16], verb: &[u16], parameters: &[u16]) -> Result<Process, u32> {
    // SAFETY: plain data, for which all zeroes is valid
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    // NOASYNC: this thread ends soon after, which would cut off an asynchronous launch.
    // NO_UI: errors are shown in the menu; the permission prompt appears all the same.
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_HIDE;
    // SAFETY: `info` is initialized and the strings it points to are NUL terminated and
    // outlive the call
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(last_error());
    }
    if info.hProcess.is_null() || info.hProcess == INVALID_HANDLE_VALUE {
        // the launch worked, but without a handle there is nothing to wait for
        return Err(ERROR_INVALID_HANDLE);
    }
    Ok(Process(info.hProcess))
}

/// Wait for the end of the process and return its exit code.
fn wait(process: &Process) -> Result<u32, u32> {
    // SAFETY: the process handle is open and has `SYNCHRONIZE` access
    if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
        return Err(last_error());
    }
    let mut code = 0;
    // SAFETY: the process handle is open and `code` is writable
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return Err(last_error());
    }
    Ok(code)
}

fn last_error() -> u32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
}
