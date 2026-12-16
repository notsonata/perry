//! Nothing may stay behind: no held button, no window, no file, however the program ends.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{events, report::lock};

/// Everything ends after this time, the countdown included.
pub const LIMIT: Duration = Duration::from_secs(30);
/// time for an orderly end (with results) before the watchdog ends the process
const GRACE: Duration = Duration::from_secs(3);

static STOP: AtomicBool = AtomicBool::new(false);
static BEGIN: OnceLock<Instant> = OnceLock::new();
static TEMP: OnceLock<PathBuf> = OnceLock::new();
/// files and folders that this process created outside its temporary folder
static CREATED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Windows need no care: they are gone with the process.
pub fn install() {
    BEGIN.get_or_init(Instant::now);
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
            libc::signal(signal, handler);
        }
        // a suspended process would keep the button held and an event tap waiting
        libc::signal(libc::SIGTSTP, libc::SIG_IGN);
    }
    std::panic::set_hook(Box::new(|info| {
        events::release_if_held();
        eprintln!("the probe failed: {info}");
        finish(1);
    }));
    thread::spawn(|| {
        while !stopped() {
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(GRACE);
        events::release_if_held();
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
        thread::sleep(Duration::from_millis(2));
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

/// Create a file that does not exist yet and remember to remove it.
pub fn create_file(path: &Path) -> io::Result<fs::File> {
    refuse_when_stopped()?;
    let file = fs::File::create_new(path)?;
    lock(&CREATED).push(path.to_owned());
    Ok(file)
}

pub fn create_folder(path: &Path) -> io::Result<()> {
    refuse_when_stopped()?;
    fs::create_dir(path)?;
    lock(&CREATED).push(path.to_owned());
    Ok(())
}

fn refuse_when_stopped() -> io::Result<()> {
    match stopped() {
        true => Err(io::Error::other("the probe is ending")),
        false => Ok(()),
    }
}

/// Release the button, remove what this process created, and end it.
pub fn finish(code: i32) -> ! {
    STOP.store(true, Ordering::SeqCst);
    events::release_if_held();
    // writers look at `stopped` at least this often
    thread::sleep(Duration::from_millis(300));
    for path in lock(&CREATED).drain(..).rev() {
        // SAFETY of the user's files: only paths that did not exist before we created them,
        // and a folder only if nothing but Finder's own file is in it.
        let removed = if path.is_dir() {
            let _ = fs::remove_file(path.join(".DS_Store"));
            fs::remove_dir(&path)
        } else {
            fs::remove_file(&path)
        };
        if let Err(e) = removed {
            if e.kind() != io::ErrorKind::NotFound {
                eprintln!("please remove {} yourself: {e}", path.display());
            }
        }
    }
    if let Some(temp) = TEMP.get() {
        if let Err(e) = fs::remove_dir_all(temp) {
            eprintln!("please remove {} yourself: {e}", temp.display());
        }
    }
    use io::Write;
    let _ = io::stdout().flush();
    // SAFETY: ends the process; nothing after this needs to run.
    unsafe { libc::_exit(code) }
}
