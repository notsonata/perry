//! Identifying processes, and stopping a daemon that is not a child of this
//! process.

use std::{
    ffi::OsString,
    io,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStringExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use perry_tray::orphan::Identity;

/// how soon an unheeded SIGINT is sent again
const SIGINT_REPEAT: Duration = Duration::from_millis(500);
/// how long a killed process gets to disappear
const KILL_TIMEOUT: Duration = Duration::from_secs(2);

/// the process serving the daemon's IPC socket
pub fn server_pid() -> Option<u32> {
    server_pid_at(&lan_mouse_ipc::default_socket_path().ok()?)
}

fn server_pid_at(socket: &Path) -> Option<u32> {
    let stream = UnixStream::connect(socket).ok()?;
    let mut pid: libc::pid_t = 0;
    let mut len = size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: the descriptor is open, and `pid` and `len` are writable and match
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    };
    if result != 0 {
        log::warn!(
            "cannot tell who serves the IPC socket: {}",
            io::Error::last_os_error()
        );
        return None;
    }
    u32::try_from(pid).ok().filter(|&pid| pid > 0)
}

fn pid_path(pid: u32) -> io::Result<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable and its size is passed along
    let len = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
        )
    };
    if len <= 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(len as usize);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

/// the canonical path of what a process runs, if that can be told
fn executable(pid: u32) -> Option<PathBuf> {
    pid_path(pid).ok()?.canonicalize().ok()
}

/// when a process started, if that can be told
fn start_time(pid: u32) -> Option<(u64, u64)> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: a plain C struct of integers, for which all zeroes is a value
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable and its size is passed along
    let len =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (len == size).then_some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// which process has this pid right now, if that can be told
pub fn identity(pid: u32) -> Option<Identity> {
    Some(Identity {
        pid,
        started: start_time(pid)?,
        executable: executable(pid)?,
    })
}

/// whether there is no such process anymore; one that is yet to be reaped counts
pub fn exited(pid: u32) -> bool {
    pid_path(pid).is_err_and(|e| e.raw_os_error() == Some(libc::ESRCH))
}

/// SIGINT so it can release keys, then SIGKILL after `grace` or as soon as
/// `urgent` says so. Returns whether the process is gone.
///
/// SIGINT is repeated during `grace`. The daemon listens for it from the first
/// poll of its main loop on, so one that arrives while it is still starting up
/// does not reach that listener; a daemon built before it kept the listener also
/// misses one while busy with a frontend. An urgent stop sends no SIGINT: there
/// would be no time to act on it.
///
/// `process` is what was identified as ours. Pid, start time and executable are
/// all checked again before each signal, as the pid may meanwhile belong to
/// something else.
pub fn stop(process: &Identity, grace: Duration, urgent: impl Fn() -> bool) -> bool {
    let pid = process.pid;
    // 0 and negative pids address process groups
    let Some(target) = libc::pid_t::try_from(pid).ok().filter(|&pid| pid > 1) else {
        return false;
    };
    if pid == std::process::id() {
        return false;
    }
    let signal = |signal| {
        if identity(pid).as_ref() != Some(process) {
            return false;
        }
        // Accepted limitation: macOS has no pidfd, so if the process exits and
        // its pid is reused between the check above and `kill`, the new one is
        // signalled. Pids are handed out sequentially, so that takes a full
        // wraparound within microseconds. The fix is a `Shutdown` request over
        // IPC (a follow-up).
        // SAFETY: plain syscall on a pid just checked to be our daemon
        let sent = unsafe { libc::kill(target, signal) } == 0;
        if !sent {
            log::warn!("cannot signal pid {pid}: {}", io::Error::last_os_error());
        }
        sent
    };
    let gone_within = |timeout, urgent: &dyn Fn() -> bool| {
        let deadline = Instant::now() + timeout;
        while !exited(pid) {
            if urgent() || Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
        true
    };

    let deadline = Instant::now() + grace;
    while !urgent() && signal(libc::SIGINT) {
        let left = deadline.saturating_duration_since(Instant::now());
        if gone_within(left.min(SIGINT_REPEAT), &urgent) {
            return true;
        }
        if urgent() || left <= SIGINT_REPEAT {
            break;
        }
    }
    if signal(libc::SIGKILL) {
        log::warn!("killing pid {pid}");
        return gone_within(KILL_TIMEOUT, &|| false);
    }
    exited(pid)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{BufRead, BufReader},
        os::unix::{net::UnixListener, process::ExitStatusExt},
        process::{Command, Stdio},
    };

    use super::*;

    fn socket(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("perry-{name}-{}.sock", std::process::id()));
        let _ = fs::remove_file(&path);
        path
    }

    #[test]
    fn finds_the_process_serving_a_socket() {
        // another process, as the daemon is
        let path = socket("peer");
        let mut server = Command::new("/usr/bin/nc")
            .arg("-klU")
            .arg(&path)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid = loop {
            if let Some(pid) = server_pid_at(&path) {
                break pid;
            }
            assert!(Instant::now() < deadline, "nc did not start listening");
            thread::sleep(Duration::from_millis(20));
        };
        let found = executable(pid);
        server.kill().unwrap();
        server.wait().unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(pid, server.id());
        assert_eq!(found, Some(PathBuf::from("/usr/bin/nc")));
    }

    #[test]
    fn nobody_serves_a_missing_or_stale_socket() {
        let path = socket("stale");
        assert_eq!(server_pid_at(&path), None);
        drop(UnixListener::bind(&path).unwrap());
        // a test forking in parallel holds a copy of the listener until it execs
        let deadline = Instant::now() + Duration::from_secs(10);
        while server_pid_at(&path).is_some() {
            assert!(Instant::now() < deadline, "a stale socket still answers");
            thread::sleep(Duration::from_millis(20));
        }
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_process_that_is_not_reaped_has_exited() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        assert!(!exited(child.id()));
        child.kill().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !exited(child.id()) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        child.wait().unwrap();
    }

    #[test]
    fn sigint_is_repeated_until_it_is_heard() {
        // misses the first one, as a busy daemon does
        let script = "$| = 1; $SIG{INT} = sub { exit 0 if ++$n == 2 }; \
                      print qq(ready\\n); sleep 30 while 1";
        let mut child = Command::new("/usr/bin/perl")
            .args(["-e", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ours = identity(child.id()).unwrap();
        assert!(stop(&ours, Duration::from_secs(10), || false));
        let status = child.wait().unwrap();
        assert_eq!((status.code(), status.signal()), (Some(0), None));
    }

    #[test]
    fn a_process_that_does_not_match_is_not_signalled() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let actual = identity(child.id()).unwrap();
        let reused = Identity {
            started: (actual.started.0 - 1, actual.started.1),
            ..actual.clone()
        };
        let other_binary = Identity {
            executable: PathBuf::from("/usr/bin/false"),
            ..actual
        };
        for expected in [reused, other_binary] {
            assert!(!stop(&expected, Duration::ZERO, || true));
            assert!(!stop(&expected, Duration::from_secs(1), || false));
        }
        assert!(child.try_wait().unwrap().is_none(), "still running");
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn identifies_a_process_by_start_time_and_path() {
        let mut first = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let identity_of_first = identity(first.id()).unwrap();
        assert_eq!(identity_of_first.executable, PathBuf::from("/bin/sleep"));
        assert!(identity_of_first.started.0 > 0);
        assert_eq!(identity(first.id()), Some(identity_of_first.clone()));

        let mut second = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let started = identity(second.id()).unwrap().started;
        assert!(started > identity_of_first.started);

        for child in [&mut first, &mut second] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert_eq!(identity(first.id()), None);
    }
}
