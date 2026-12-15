//! Start the app bundle anew once this process has exited, ported from
//! `lan-mouse-gtk/src/macos_privacy.rs`.

use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Command, Stdio},
    sync::{Mutex, PoisonError},
};

use perry_tray::paths;

/// Waits for end of file on stdin, then opens the bundle. `-n` because Launch
/// Services can briefly keep the old registration after the process exits.
const SCRIPT: &str = "while IFS= read -r _; do :; done; exec \"$1\" -n \"$2\"";

/// kept open until the process exits, which releases the helper
static EXIT_SIGNAL: Mutex<Option<UnixStream>> = Mutex::new(None);

/// Schedule a new instance. The caller should quit if this succeeds: the
/// helper waits for that, so the new instance cannot race the old one for the
/// single-instance lock or the daemon socket.
pub fn schedule() -> io::Result<()> {
    let bundle = paths::app_bundle(&std::env::current_exe()?)
        .ok_or_else(|| io::Error::other("not running from an app bundle"))?;
    let mut signal = EXIT_SIGNAL.lock().unwrap_or_else(PoisonError::into_inner);
    if signal.is_none() {
        // both ends are close-on-exec, so no other child keeps this one open
        let (read_end, write_end) = UnixStream::pair()?;
        command(Path::new("/usr/bin/open"), &bundle, read_end).spawn()?;
        *signal = Some(write_end);
    }
    Ok(())
}

fn command(opener: &Path, bundle: &Path, read_end: UnixStream) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", SCRIPT, "perry-relaunch"])
        .arg(opener)
        .arg(bundle)
        .stdin(Stdio::from(OwnedFd::from(read_end)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(test)]
mod tests {
    use std::{
        io::Read,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    fn the_helper_opens_only_after_the_signal_closes() {
        // `echo` stands in for `open` and shows the arguments it would get
        let bundle = Path::new("/Applications/Per $ry `x`.app");
        let (read_end, write_end) = UnixStream::pair().unwrap();
        let mut helper = command(Path::new("/bin/echo"), bundle, read_end)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();

        thread::sleep(Duration::from_millis(300));
        assert!(helper.try_wait().unwrap().is_none(), "opened too early");

        drop(write_end);
        let deadline = Instant::now() + Duration::from_secs(10);
        while helper.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = helper.kill();
                panic!("the helper did not exit");
            }
            thread::sleep(Duration::from_millis(20));
        }
        let mut output = String::new();
        helper
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        // `echo` takes the `-n` as "no newline", which shows that it was passed
        assert_eq!(output, "/Applications/Per $ry `x`.app");
    }
}
