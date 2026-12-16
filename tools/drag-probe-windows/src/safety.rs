//! Nothing may stay behind: no held button, no window, no file, however the program ends.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::{
        Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
        Threading::{GetCurrentProcess, TerminateProcess},
    },
    UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
};
use windows_core::BOOL;

use crate::{input, report::lock};

/// Everything ends after this time, the countdown included.
pub const LIMIT: Duration = Duration::from_secs(30);
/// time for an orderly end (with results) before the watchdog ends the process
const GRACE: Duration = Duration::from_secs(3);

static STOP: AtomicBool = AtomicBool::new(false);
static BEGIN: OnceLock<Instant> = OnceLock::new();
static TEMP: OnceLock<PathBuf> = OnceLock::new();
/// what Explorer creates for us outside the temporary folder; none of it existed before
static CREATED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// the Explorer window that was opened for the temporary folder
static EXPLORER: AtomicIsize = AtomicIsize::new(0);

/// Runs on a thread of its own.
unsafe extern "system" fn on_console(event: u32) -> BOOL {
    STOP.store(true, Ordering::SeqCst);
    input::release_if_held();
    if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
        // The console is closed or the user logs off: Windows ends the process when this
        // returns, so leave the time to clean up.
        thread::sleep(Duration::from_millis(4500));
    }
    true.into()
}

/// Windows need no care: they are gone with the process.
pub fn install() {
    BEGIN.get_or_init(Instant::now);
    // SAFETY: the handler has the right signature and lives as long as the process.
    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(on_console), true) } {
        eprintln!("Ctrl+C is not handled: {e}");
    }
    std::panic::set_hook(Box::new(|info| {
        input::release_if_held();
        eprintln!("the probe failed: {info}");
        finish(1);
    }));
    thread::spawn(|| {
        while !stopped() {
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(GRACE);
        input::release_if_held();
        eprintln!("the watchdog ends the probe");
        finish(1);
    });
}

pub fn elapsed() -> Duration {
    BEGIN.get().map_or(Duration::ZERO, Instant::elapsed)
}

pub fn stopped() -> bool {
    STOP.load(Ordering::SeqCst) || elapsed() >= LIMIT
}

/// Wait until `done`, at most `seconds`. An error means: Ctrl+C or the time limit.
pub fn wait(seconds: f64, mut done: impl FnMut() -> bool) -> Result<bool, String> {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        if done() {
            return Ok(true);
        }
        if stopped() {
            return Err("stopped by Ctrl+C or the 30 s limit".into());
        }
        if Instant::now() >= end {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(1));
    }
}

pub fn pause(seconds: f64) -> Result<(), String> {
    wait(seconds, || false).map(|_| ())
}

/// The temporary folder of this run.
pub fn temp_folder() -> io::Result<&'static Path> {
    if TEMP.get().is_none() {
        let path = std::env::temp_dir().join(format!("perry-drag-probe-{}", std::process::id()));
        fs::create_dir(&path)?;
        let _ = TEMP.set(path);
    }
    Ok(TEMP.get().expect("just set"))
}

/// Remember to remove what Explorer is going to create here. Refuses if any of it exists.
pub fn will_create(folder: &Path, names: &[String]) -> Result<(), String> {
    let paths: Vec<_> = names.iter().map(|name| folder.join(name)).collect();
    if let Some(path) = paths.iter().find(|path| path.exists()) {
        return Err(format!("{} exists already", path.display()));
    }
    // a folder comes before what is in it
    lock(&CREATED).extend(paths);
    Ok(())
}

pub fn close_at_the_end(explorer: HWND) {
    EXPLORER.store(explorer.0 as isize, Ordering::SeqCst);
}

/// Release the button, remove what came from this process, and end it.
pub fn finish(code: u32) -> ! {
    STOP.store(true, Ordering::SeqCst);
    input::release_if_held();
    let explorer = EXPLORER.swap(0, Ordering::SeqCst);
    if explorer != 0 {
        // SAFETY: a message to a window that may be gone already.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(explorer as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
    thread::sleep(Duration::from_millis(300));
    for path in lock(&CREATED).drain(..).rev() {
        remove(&path, || match path.is_dir() {
            // only if nothing else is in it
            true => fs::remove_dir(&path),
            false => fs::remove_file(&path),
        });
    }
    if let Some(temp) = TEMP.get() {
        remove(temp, || fs::remove_dir_all(temp));
    }
    use io::Write;
    let _ = io::stdout().flush();
    // SAFETY: ends this process; unlike `exit` it does not wait for a thread in COM.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), code);
    }
    std::process::abort()
}

/// Explorer may still hold it for a moment.
fn remove(path: &Path, attempt: impl Fn() -> io::Result<()>) {
    let mut result = Ok(());
    for _ in 0..10 {
        result = attempt();
        match &result {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                thread::sleep(Duration::from_millis(100));
            }
            _ => return,
        }
    }
    if let Err(e) = result {
        eprintln!("please remove {} yourself: {e}", path.display());
    }
}
