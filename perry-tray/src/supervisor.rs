//! Runs `lan-mouse daemon` as a child of the tray, or adopts a running one.

use std::{
    fs::OpenOptions,
    io,
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use perry_tray::{backoff::Backoff, state::Process};

/// how often the child and pending deadlines are checked
const TICK: Duration = Duration::from_millis(200);
/// a child that ran this long restarts with the initial delay again
const STABLE_UPTIME: Duration = Duration::from_secs(60);
/// grace period between losing an adopted daemon and probing for it
const ADOPTED_RECHECK: Duration = Duration::from_secs(1);
/// how long a child gets to exit after SIGINT before it is killed
#[cfg(unix)]
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Options {
    pub binary: PathBuf,
    /// stdout and stderr of the child are appended here
    pub log_file: Option<PathBuf>,
    /// normally [`lan_mouse_ipc::is_service_running`]
    pub is_running: fn() -> bool,
}

enum Request {
    Restart,
    ConnectionLost,
    Stop,
}

/// Set once a stop was requested. The worker holds the lock while it spawns, so
/// no child can appear after [`Supervisor::stop`] has set it.
type Stopping = Arc<Mutex<bool>>;

fn lock(stopping: &Stopping) -> MutexGuard<'_, bool> {
    stopping.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Supervisor {
    requests: mpsc::Sender<Request>,
    stopping: Stopping,
    thread: Option<thread::JoinHandle<()>>,
}

impl Supervisor {
    pub fn start(options: Options, report: impl Fn(Process) + Send + 'static) -> io::Result<Self> {
        let (requests, rx) = mpsc::channel();
        let stopping = Stopping::default();
        let worker_stopping = stopping.clone();
        let thread = thread::Builder::new()
            .name("supervisor".into())
            .spawn(move || Worker::new(options, report, worker_stopping).run(rx))?;
        Ok(Self {
            requests,
            stopping,
            thread: Some(thread),
        })
    }

    /// restart the child; no effect on an adopted daemon
    pub fn restart(&self) {
        let _ = self.requests.send(Request::Restart);
    }

    /// the IPC connection dropped, which is the only sign that an adopted
    /// daemon went away
    pub fn connection_lost(&self) {
        let _ = self.requests.send(Request::ConnectionLost);
    }

    /// Stop the child, if the tray spawned one, and wait until it is gone.
    /// Safe to call more than once.
    pub fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // cancels any relaunch, including one the worker is about to do
            // before it gets to the message
            *lock(&self.stopping) = true;
            let _ = self.requests.send(Request::Stop);
            if thread.join().is_err() {
                log::error!("the supervisor thread panicked");
            }
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Daemon {
    Running {
        child: Child,
        since: Instant,
    },
    Adopted {
        recheck_at: Option<Instant>,
    },
    Waiting {
        until: Instant,
    },
    /// a launch was cancelled by a stop request
    Stopped,
}

struct Worker<F> {
    options: Options,
    report: F,
    backoff: Backoff,
    stopping: Stopping,
}

impl<F: Fn(Process)> Worker<F> {
    fn new(options: Options, report: F, stopping: Stopping) -> Self {
        Self {
            options,
            report,
            stopping,
            backoff: Backoff::new(Duration::from_secs(1), Duration::from_secs(30)),
        }
    }

    fn run(mut self, requests: mpsc::Receiver<Request>) {
        let mut daemon = self.launch();
        loop {
            match requests.recv_timeout(TICK) {
                Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Request::Restart) => {
                    if !matches!(daemon, Daemon::Adopted { .. }) {
                        log::info!("restarting the daemon");
                        if let Daemon::Running { child, .. } = daemon {
                            stop_child(child);
                        }
                        self.backoff.reset();
                        daemon = self.launch();
                    }
                }
                Ok(Request::ConnectionLost) => {
                    if let Daemon::Adopted { recheck_at } = &mut daemon {
                        *recheck_at = Some(Instant::now() + ADOPTED_RECHECK);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            daemon = self.check(daemon);
        }
        if let Daemon::Running { child, .. } = daemon {
            stop_child(child);
        }
    }

    fn check(&mut self, daemon: Daemon) -> Daemon {
        let now = Instant::now();
        match daemon {
            Daemon::Running { mut child, since } => match child.try_wait() {
                Ok(None) => Daemon::Running { child, since },
                Ok(Some(status)) => {
                    let retry_in = self.backoff.delay_after_run(since.elapsed(), STABLE_UPTIME);
                    log::warn!("daemon exited ({status}), restarting in {retry_in:?}");
                    (self.report)(Process::Exited {
                        code: status.code(),
                        retry_in,
                    });
                    Daemon::Waiting {
                        until: now + retry_in,
                    }
                }
                Err(e) => {
                    log::error!("could not check on the daemon: {e}");
                    Daemon::Running { child, since }
                }
            },
            Daemon::Waiting { until } if now >= until => self.launch(),
            Daemon::Adopted {
                recheck_at: Some(at),
            } if now >= at => {
                if (self.options.is_running)() {
                    Daemon::Adopted { recheck_at: None }
                } else {
                    log::warn!("the adopted daemon is gone, starting our own");
                    self.launch()
                }
            }
            other => other,
        }
    }

    /// adopt a running daemon, else spawn one unless stopping
    fn launch(&mut self) -> Daemon {
        if (self.options.is_running)() {
            log::info!("a daemon is already running, adopting it");
            (self.report)(Process::Adopted);
            return Daemon::Adopted { recheck_at: None };
        }
        let spawned = {
            let stopping = lock(&self.stopping);
            if *stopping {
                return Daemon::Stopped;
            }
            self.spawn()
        };
        match spawned {
            Ok(child) => {
                log::info!(
                    "spawned {} daemon (pid {})",
                    self.options.binary.display(),
                    child.id()
                );
                (self.report)(Process::Spawned);
                Daemon::Running {
                    child,
                    since: Instant::now(),
                }
            }
            Err(e) => {
                let error = format!("cannot run {}: {e}", self.options.binary.display());
                let retry_in = self.backoff.next_delay();
                log::error!("{error}, retrying in {retry_in:?}");
                (self.report)(Process::SpawnFailed { error, retry_in });
                Daemon::Waiting {
                    until: Instant::now() + retry_in,
                }
            }
        }
    }

    fn spawn(&self) -> io::Result<Child> {
        let mut command = Command::new(&self.options.binary);
        command.arg("daemon").stdin(Stdio::null());

        let log_file = self.options.log_file.as_ref().and_then(|path| {
            let open = || {
                let out = OpenOptions::new().create(true).append(true).open(path)?;
                let err = out.try_clone()?;
                io::Result::Ok((out, err))
            };
            open()
                .map_err(|e| log::error!("cannot open {}: {e}", path.display()))
                .ok()
        });
        match log_file {
            Some((out, err)) => command.stdout(out).stderr(err),
            None => command.stdout(Stdio::null()).stderr(Stdio::null()),
        };

        // own process group: Ctrl+C in a terminal reaches only the tray, which
        // then stops the daemon itself instead of seeing it "crash"
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        }

        // TODO(A3): put the Windows child into a kill-on-close Job Object here.
        command.spawn()
    }
}

/// SIGINT first so the daemon can release keys and clean up, then SIGKILL.
/// Windows has no equivalent for a windowless child, so it is killed.
fn stop_child(mut child: Child) -> Option<ExitStatus> {
    let pid = child.id();
    #[cfg(unix)]
    {
        // SAFETY: plain syscall; the pid is ours until the child is reaped
        let sent = unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) } == 0;
        let deadline = Instant::now() + STOP_TIMEOUT;
        while sent && Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => {
                    log::info!("daemon (pid {pid}) stopped: {status}");
                    return Some(status);
                }
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    log::error!("could not wait for the daemon: {e}");
                    break;
                }
            }
        }
        log::warn!("daemon (pid {pid}) did not stop in time, killing it");
    }
    match child.kill().and_then(|()| child.wait()) {
        Ok(status) => {
            log::info!("daemon (pid {pid}) killed: {status}");
            Some(status)
        }
        Err(e) => {
            log::error!("could not kill the daemon (pid {pid}): {e}");
            None
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        os::unix::process::ExitStatusExt,
    };

    use super::*;

    fn start(binary: &str, is_running: fn() -> bool) -> (Supervisor, mpsc::Receiver<Process>) {
        let (tx, rx) = mpsc::channel();
        let options = Options {
            binary: PathBuf::from(binary),
            log_file: None,
            is_running,
        };
        let supervisor = Supervisor::start(options, move |p| {
            let _ = tx.send(p);
        })
        .unwrap();
        (supervisor, rx)
    }

    fn next(rx: &mpsc::Receiver<Process>) -> Process {
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    #[test]
    fn restarts_an_exiting_child_with_backoff() {
        // `false daemon` exits with code 1 right away
        let (mut supervisor, rx) = start("/usr/bin/false", || false);
        for seconds in [1, 2] {
            assert_eq!(next(&rx), Process::Spawned);
            assert_eq!(
                next(&rx),
                Process::Exited {
                    code: Some(1),
                    retry_in: Duration::from_secs(seconds)
                }
            );
        }
        supervisor.stop();
        supervisor.stop();
    }

    #[test]
    fn stop_during_the_restart_backoff_spawns_nothing() {
        let (mut supervisor, rx) = start("/usr/bin/false", || false);
        assert_eq!(next(&rx), Process::Spawned);
        assert!(matches!(next(&rx), Process::Exited { .. }));
        supervisor.stop();
        assert!(rx.try_recv().is_err(), "no relaunch after stop");
    }

    #[test]
    fn expired_backoff_does_not_spawn_once_stopping() {
        // the stop request is set but its message not yet received
        let options = Options {
            binary: PathBuf::from("/usr/bin/false"),
            log_file: None,
            is_running: || false,
        };
        let report = |p| panic!("unexpected report: {p:?}");
        let mut worker = Worker::new(options, report, Arc::new(Mutex::new(true)));
        let daemon = worker.check(Daemon::Waiting {
            until: Instant::now(),
        });
        assert!(matches!(daemon, Daemon::Stopped));
    }

    #[test]
    fn stop_while_restart_waits_for_the_old_child_spawns_nothing() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = std::env::temp_dir().join(format!("perry-restart-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("daemon.sh");
        let starts = dir.join("starts");
        let _ = fs::remove_file(&starts);
        // ignores SIGINT, so stopping it takes the whole `STOP_TIMEOUT`
        let body = format!(
            "#!/bin/sh\ntrap '' INT\necho started >> '{}'\nexec sleep 30\n",
            starts.display()
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let (mut supervisor, rx) = start(script.to_str().unwrap(), || false);
        assert_eq!(next(&rx), Process::Spawned);
        let deadline = Instant::now() + Duration::from_secs(10);
        while fs::read_to_string(&starts).unwrap_or_default().is_empty() {
            assert!(Instant::now() < deadline, "the fake daemon did not start");
            thread::sleep(Duration::from_millis(20));
        }

        supervisor.restart();
        thread::sleep(Duration::from_millis(500));
        supervisor.stop();

        assert!(rx.try_recv().is_err(), "no new child after stop");
        assert_eq!(fs::read_to_string(&starts).unwrap(), "started\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reports_a_missing_binary() {
        let (_supervisor, rx) = start("/nonexistent/lan-mouse", || false);
        let Process::SpawnFailed { error, retry_in } = next(&rx) else {
            panic!("expected a spawn failure");
        };
        assert!(error.contains("/nonexistent/lan-mouse"), "{error}");
        assert_eq!(retry_in, Duration::from_secs(1));
    }

    #[test]
    fn adopts_a_running_daemon() {
        let (mut supervisor, rx) = start("/nonexistent/lan-mouse", || true);
        assert_eq!(next(&rx), Process::Adopted);
        supervisor.restart();
        supervisor.connection_lost();
        supervisor.stop();
        assert!(rx.try_recv().is_err(), "an adopted daemon is left alone");
    }

    /// a shell that has set up its signal disposition and then sleeps
    fn sleeper(setup: &str) -> Child {
        let mut child = Command::new("/bin/sh")
            .args(["-c", &format!("{setup}; echo ready; exec sleep 30")])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        child
    }

    #[test]
    fn stops_a_child_with_sigint() {
        let child = sleeper("true");
        let started = Instant::now();
        let status = stop_child(child).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGINT));
        assert!(started.elapsed() < STOP_TIMEOUT);
    }

    #[test]
    fn kills_a_child_that_ignores_sigint() {
        let child = sleeper("trap '' INT");
        let started = Instant::now();
        let status = stop_child(child).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(started.elapsed() >= STOP_TIMEOUT);
    }
}
