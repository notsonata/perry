//! Runs `lan-mouse daemon` as a child of the tray, or adopts a running one.

use std::{
    fs, io,
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use perry_tray::{
    backoff::Backoff,
    orphan::{self, Identity, Verdict},
    permissions::{Permissions, Reaction, reactions},
    settings::{Settings, service_log_level},
    state::Process,
};

use crate::{files, logging};

#[cfg(target_os = "macos")]
use crate::macos::process;
#[cfg(windows)]
use crate::windows::process;

/// how often the child and pending deadlines are checked
const TICK: Duration = Duration::from_millis(200);
/// a child that ran this long restarts with the initial delay again
const STABLE_UPTIME: Duration = Duration::from_secs(60);
/// grace period between losing an adopted daemon and probing for it
const ADOPTED_RECHECK: Duration = Duration::from_secs(1);
/// how long a daemon gets to exit after SIGINT before it is killed
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// read by the daemon
const LOG_LEVEL_ENV: &str = "LAN_MOUSE_LOG_LEVEL";

pub struct Options {
    pub binary: PathBuf,
    /// stdout and stderr of the child are appended here
    pub log_file: Option<PathBuf>,
    /// Where the child is recorded while it runs, so that a later tray knows it
    /// as its own. Without it, no running daemon is ever reclaimed.
    pub record: Option<PathBuf>,
    /// whether the user had stopped the daemon, and how much it logs
    pub settings: Settings,
    /// normally [`lan_mouse_ipc::is_service_running`]
    pub is_running: fn() -> bool,
    /// the process serving the IPC endpoint; normally [`process::server_pid`]
    pub server_pid: fn() -> Option<u32>,
}

enum Request {
    Restart,
    Hold,
    /// by the user: [`Handle::start`] and [`Handle::stop`]
    Start,
    Stop,
    /// restart a running child, so that it gets the new log level
    NewLogLevel,
    Connected,
    ConnectionLost,
    Quit,
}

/// Whether children may be spawned. The worker holds the lock while it spawns,
/// so no child can appear after the caller has closed the gate.
///
/// The three reasons are independent: a child runs only if there is none. So a
/// permission that is granted does not start what the user stopped, and the user
/// cannot start what is held for a missing permission.
#[derive(Default)]
struct Gate {
    /// [`Supervisor::stop`] was called
    quitting: bool,
    /// [`Handle::hold`] was called, and no [`Handle::reload`] since
    held: bool,
    /// [`Handle::stop`] was called, and neither [`Handle::start`] nor
    /// [`Handle::restart`] since
    stopped: bool,
    /// for the next child
    detailed_logs: bool,
}

type SharedGate = Arc<Mutex<Gate>>;

fn lock(gate: &SharedGate) -> MutexGuard<'_, Gate> {
    gate.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What other threads may ask of the supervisor. It reaches the worker thread
/// directly, without the event loop.
#[derive(Clone)]
pub struct Handle {
    requests: mpsc::Sender<Request>,
    gate: SharedGate,
}

impl Handle {
    fn send(&self, request: Request) {
        let _ = self.requests.send(request);
    }

    /// Restart the child, also if the user had stopped it. No effect on an adopted
    /// daemon, and none is started during a hold.
    pub fn restart(&self) {
        lock(&self.gate).stopped = false;
        self.send(Request::Restart);
    }

    /// Start a child if there is none. Like [`Handle::restart`], but a running one is
    /// left alone.
    pub fn start(&self) {
        lock(&self.gate).stopped = false;
        self.send(Request::Start);
    }

    /// Stop the child and spawn none until [`Handle::start`]. An adopted daemon is
    /// left alone, but is not replaced if it goes away.
    pub fn stop(&self) {
        lock(&self.gate).stopped = true;
        self.send(Request::Stop);
    }

    /// also restarts a running child if that changes how much it logs
    pub fn set_detailed_logs(&self, detailed: bool) {
        let before = std::mem::replace(&mut lock(&self.gate).detailed_logs, detailed);
        if log_level(before) != log_level(detailed) {
            self.send(Request::NewLogLevel);
        }
    }

    /// Kill the child at once and spawn none until [`Handle::reload`]. An
    /// adopted daemon is left alone, but is not replaced if it goes away.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn hold(&self) {
        lock(&self.gate).held = true;
        self.send(Request::Hold);
    }

    /// Lift a hold and (re)start the child, unless the user stopped it. No effect on
    /// an adopted daemon.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn reload(&self) {
        lock(&self.gate).held = false;
        self.send(Request::Restart);
    }

    /// Something serves the IPC endpoint. While we run no child, that is a daemon
    /// somebody else started.
    pub fn connected(&self) {
        self.send(Request::Connected);
    }

    /// the IPC connection dropped, which is the only sign that an adopted
    /// daemon went away
    pub fn connection_lost(&self) {
        self.send(Request::ConnectionLost);
    }
}

/// `None`: whatever the environment says
fn log_level(detailed: bool) -> Option<&'static str> {
    service_log_level(detailed, std::env::var_os(LOG_LEVEL_ENV).is_some())
}

/// What the thread watching the grants does with a change: hold or reload the
/// daemon right there, then `notify` the event loop, which may be busy. Both
/// happen on that one thread, so they apply in the order the changes were seen.
/// Returns what `notify` does.
#[cfg_attr(windows, allow(dead_code))]
pub fn on_permission_change(
    supervisor: Option<&Handle>,
    before: Permissions,
    after: Permissions,
    notify: impl FnOnce(Permissions) -> bool,
) -> bool {
    if let Some(supervisor) = supervisor {
        // whether the daemon is adopted only matters to the event loop
        for reaction in reactions(before, after, false) {
            match reaction {
                Reaction::Hold => supervisor.hold(),
                Reaction::Reload => supervisor.reload(),
                Reaction::Reenable => {}
            }
            // logged afterwards: a hold must not wait for the log file
            log::info!("permissions: {reaction:?}");
        }
    }
    notify(after)
}

/// Without the thread watching the grants a revoke would go unnoticed, and a
/// live event tap can wedge all input then. So if it could not be started, the
/// spawned daemon is stopped, and the error to show is returned.
#[cfg_attr(windows, allow(dead_code))]
pub fn require_watcher(supervisor: Option<&Handle>, started: io::Result<()>) -> Result<(), String> {
    started.map_err(|e| {
        if let Some(supervisor) = supervisor {
            supervisor.hold();
        }
        format!("stopped, as permissions cannot be watched (relaunch Perry): {e}")
    })
}

pub struct Supervisor {
    handle: Handle,
    thread: Option<thread::JoinHandle<()>>,
}

impl Supervisor {
    pub fn start(options: Options, report: impl Fn(Process) + Send + 'static) -> io::Result<Self> {
        let (requests, rx) = mpsc::channel();
        let gate = Arc::new(Mutex::new(Gate {
            stopped: options.settings.stopped,
            detailed_logs: options.settings.detailed_logs,
            ..Default::default()
        }));
        let worker_gate = gate.clone();
        let thread = thread::Builder::new()
            .name("supervisor".into())
            .spawn(move || Worker::new(options, report, worker_gate).run(rx))?;
        Ok(Self {
            handle: Handle { requests, gate },
            thread: Some(thread),
        })
    }

    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    /// Stop the child, if the tray spawned one, and wait until it is gone.
    /// Safe to call more than once.
    pub fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // cancels any relaunch, including one the worker is about to do
            // before it gets to the message
            lock(&self.handle.gate).quitting = true;
            self.handle.send(Request::Quit);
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
    /// no child until the hold is lifted
    Held,
    /// no child until the user wants one
    Stopped,
    /// a launch was cancelled because the tray quits
    Quitting,
}

struct Worker<F> {
    options: Options,
    report: F,
    backoff: Backoff,
    gate: SharedGate,
    /// ends the children with the tray, even if that crashes
    #[cfg(windows)]
    job: Option<crate::windows::job::Job>,
}

impl<F: Fn(Process)> Worker<F> {
    fn new(options: Options, report: F, gate: SharedGate) -> Self {
        Self {
            options,
            report,
            gate,
            #[cfg(windows)]
            job: crate::windows::job::Job::new()
                .map_err(|e| log::error!("cannot create a job for the daemon: {e}"))
                .ok(),
            backoff: Backoff::new(Duration::from_secs(1), Duration::from_secs(30)),
        }
    }

    fn run(mut self, requests: mpsc::Receiver<Request>) {
        let mut daemon = self.launch();
        loop {
            match requests.recv_timeout(TICK) {
                Ok(Request::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Request::Restart) => {
                    if !matches!(daemon, Daemon::Adopted { .. }) {
                        log::info!("restarting the daemon");
                        if let Daemon::Running { child, .. } = daemon {
                            self.stop_owned(child, || lock(&self.gate).held);
                        }
                        self.backoff.reset();
                        daemon = self.launch();
                    }
                }
                Ok(Request::Start) => {
                    if !matches!(daemon, Daemon::Adopted { .. } | Daemon::Running { .. }) {
                        self.backoff.reset();
                        daemon = self.launch();
                    }
                }
                Ok(Request::Stop) => {
                    daemon = match daemon {
                        Daemon::Running { child, .. } => {
                            log::info!("stopping the daemon for the user");
                            self.stop_owned(child, || lock(&self.gate).held);
                            self.stopped()
                        }
                        Daemon::Waiting { .. } | Daemon::Held => self.stopped(),
                        other => other,
                    };
                }
                Ok(Request::NewLogLevel) => {
                    if let Daemon::Running { child, .. } = daemon {
                        log::info!("restarting the daemon with another log level");
                        self.stop_owned(child, || lock(&self.gate).held);
                        daemon = self.launch();
                    }
                }
                Ok(Request::Connected) => {
                    // unless that was our child just before it ended
                    let idle = matches!(daemon, Daemon::Stopped | Daemon::Held);
                    if idle && (self.options.is_running)() {
                        daemon = self.launch();
                    }
                }
                Ok(Request::Hold) => {
                    daemon = match daemon {
                        Daemon::Running { child, .. } => {
                            self.stop_owned(child, || true);
                            self.suspended()
                        }
                        Daemon::Waiting { .. } => self.suspended(),
                        other => other,
                    };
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
            // a revoke during Quit must not wait out the grace period either
            self.stop_owned(child, || lock(&self.gate).held);
        }
    }

    /// stop the child and, once it is gone, forget it
    fn stop_owned(&self, child: Child, urgent: impl Fn() -> bool) {
        if stop_child(child, urgent).is_some() {
            self.forget();
        }
    }

    /// Note which process we just launched. Failing only means that a later
    /// tray adopts it instead of reclaiming it.
    fn remember(&self, pid: u32) {
        let Some(path) = &self.options.record else {
            return;
        };
        // A hold is already on its way to this child: kill it first. A record
        // left over from before cannot match it.
        if lock(&self.gate).held {
            return;
        }
        // an earlier record must not outlive a failure to write this one
        self.forget();
        // The binary as configured, which is what it is compared with later.
        let identity = process::identity(pid).and_then(|identity| {
            let executable = self.options.binary.canonicalize().ok()?;
            Some(Identity {
                executable,
                ..identity
            })
        });
        let Some(record) = identity.as_ref().and_then(Identity::encode) else {
            log::warn!("cannot identify the daemon (pid {pid}), not recording it");
            return;
        };
        if let Err(e) = files::write(path, &record) {
            log::warn!("cannot write {}: {e}", path.display());
        }
    }

    fn forget(&self) {
        let Some(path) = &self.options.record else {
            return;
        };
        match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                log::warn!("cannot remove {}: {e}", path.display());
            }
            _ => {}
        }
    }

    fn recorded(&self) -> Option<Identity> {
        let path = self.options.record.as_ref()?;
        let record = files::read(path)
            .map_err(|e| {
                if e.kind() != io::ErrorKind::NotFound {
                    log::warn!("cannot read {}: {e}", path.display());
                }
            })
            .ok()?;
        Identity::decode(&record)
    }

    fn suspended(&self) -> Daemon {
        (self.report)(Process::Suspended);
        Daemon::Held
    }

    fn stopped(&self) -> Daemon {
        (self.report)(Process::Stopped);
        Daemon::Stopped
    }

    fn check(&mut self, daemon: Daemon) -> Daemon {
        let now = Instant::now();
        match daemon {
            Daemon::Running { mut child, since } => match child.try_wait() {
                Ok(None) => Daemon::Running { child, since },
                Ok(Some(status)) => {
                    self.forget();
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
            // whatever answers now is looked at anew
            Daemon::Adopted {
                recheck_at: Some(at),
            } if now >= at => self.launch(),
            other => other,
        }
    }

    /// Stop the running daemon if it is our own orphan. Returns whether it is
    /// gone; any other daemon is not touched.
    fn reclaim(&self) -> bool {
        let Some(pid) = (self.options.server_pid)() else {
            return false;
        };
        let server = process::identity(pid);
        let ours = self.options.binary.canonicalize().ok();
        let verdict = orphan::classify(server.as_ref(), self.recorded().as_ref(), ours.as_deref());
        let (Verdict::Reclaim, Some(server)) = (verdict, &server) else {
            log::info!("the running daemon (pid {pid}) was not launched by us: {server:?}");
            return false;
        };
        log::warn!("reclaiming our orphaned daemon (pid {pid})");
        // no grace period if a hold comes in meanwhile
        let gone = process::stop(server, STOP_TIMEOUT, || lock(&self.gate).held);
        if gone {
            self.forget();
            log::info!("orphaned daemon (pid {pid}) stopped");
        } else {
            log::error!("could not stop the orphaned daemon (pid {pid})");
        }
        gone
    }

    /// Replace our own orphan or adopt another running daemon, else spawn one
    /// unless quitting, stopped by the user or held.
    fn launch(&mut self) -> Daemon {
        if (self.options.is_running)() && !self.reclaim() {
            log::info!("a daemon is already running, adopting it");
            (self.report)(Process::Adopted);
            return Daemon::Adopted { recheck_at: None };
        }
        // Missing Accessibility does not stop the spawn: the daemon's active
        // event tap cannot be created without it, so such a daemon cannot wedge
        // input. A hold is for a revoke during the run, when a tap may be live.
        let spawned = {
            let gate = lock(&self.gate);
            if gate.quitting {
                return Daemon::Quitting;
            }
            if gate.stopped {
                drop(gate);
                return self.stopped();
            }
            if gate.held {
                drop(gate);
                return self.suspended();
            }
            self.spawn(log_level(gate.detailed_logs))
        };
        match spawned {
            Ok(child) => {
                self.remember(child.id());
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

    /// The log files are handed to the child itself rather than copied from a pipe by the
    /// tray. Its output then neither depends on the tray nor waits for it: a tray that
    /// hangs would leave a pipe full and block the daemon in the middle of handling input,
    /// and one that crashed would leave it closed, so every write fails, also those of the
    /// programs the daemon starts. [`crate::logging`] keeps the files small from outside.
    fn spawn(&self, log_level: Option<&str>) -> io::Result<Child> {
        let mut command = Command::new(&self.options.binary);
        command.arg("daemon").stdin(Stdio::null());
        if let Some(level) = log_level {
            command.env(LOG_LEVEL_ENV, level);
        }

        let log_file = self.options.log_file.as_ref().and_then(|path| {
            let open = || {
                let out = logging::open(path)?;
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

        let child = command.spawn()?;
        #[cfg(windows)]
        if let Some(Err(e)) = self.job.as_ref().map(|job| job.add(&child)) {
            log::error!("the daemon would outlive a crash of Perry: {e}");
        }
        Ok(child)
    }
}

/// SIGINT first so the daemon can release keys and clean up, then SIGKILL, at
/// the latest after [`STOP_TIMEOUT`] or as soon as `urgent` says so. If it is
/// urgent from the start, no SIGINT is sent: there would be no time to act on it.
/// Windows has no equivalent for a windowless child, so it is killed.
fn stop_child(
    mut child: Child,
    #[cfg_attr(windows, allow(unused_variables))] urgent: impl Fn() -> bool,
) -> Option<ExitStatus> {
    let pid = child.id();
    #[cfg(unix)]
    {
        // SAFETY: plain syscall; the pid is ours until the child is reaped
        let sent = !urgent() && unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) } == 0;
        let deadline = Instant::now() + STOP_TIMEOUT;
        while sent && !urgent() && Instant::now() < deadline {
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
    }
    // killed before anything is logged: an urgent stop must not wait for that
    let killed = child.kill();
    #[cfg(unix)]
    log::warn!("killing the daemon (pid {pid})");
    match killed.and_then(|()| child.wait()) {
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
        sync::atomic::{AtomicU32, Ordering},
    };

    use std::path::Path;

    use super::*;

    fn start(binary: &str, is_running: fn() -> bool) -> (Supervisor, mpsc::Receiver<Process>) {
        start_with(binary, is_running, Settings::default())
    }

    fn start_with(
        binary: &str,
        is_running: fn() -> bool,
        settings: Settings,
    ) -> (Supervisor, mpsc::Receiver<Process>) {
        let (tx, rx) = mpsc::channel();
        let options = Options {
            binary: PathBuf::from(binary),
            log_file: None,
            settings,
            record: None,
            is_running,
            server_pid: || None,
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
            settings: Settings::default(),
            record: None,
            is_running: || false,
            server_pid: || None,
        };
        let report = |p| panic!("unexpected report: {p:?}");
        let gate = Gate {
            quitting: true,
            ..Default::default()
        };
        let mut worker = Worker::new(options, report, Arc::new(Mutex::new(gate)));
        let daemon = worker.check(Daemon::Waiting {
            until: Instant::now(),
        });
        assert!(matches!(daemon, Daemon::Quitting));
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

        supervisor.handle().restart();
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
        supervisor.handle().restart();
        supervisor.handle().connection_lost();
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
        let status = stop_child(child, || false).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGINT));
        assert!(started.elapsed() < STOP_TIMEOUT);
    }

    #[test]
    fn kills_a_child_that_ignores_sigint() {
        let child = sleeper("trap '' INT");
        let started = Instant::now();
        let status = stop_child(child, || false).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(started.elapsed() >= STOP_TIMEOUT);
    }

    #[test]
    fn an_urgent_stop_does_not_wait() {
        let child = sleeper("trap '' INT");
        let started = Instant::now();
        let status = stop_child(child, || true).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(started.elapsed() < STOP_TIMEOUT);
    }

    #[test]
    fn hold_kills_the_child_until_reload() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = std::env::temp_dir().join(format!("perry-hold-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("daemon.sh");
        fs::write(&script, "#!/bin/sh\ntrap '' INT\nexec sleep 30\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let (mut supervisor, rx) = start(script.to_str().unwrap(), || false);
        assert_eq!(next(&rx), Process::Spawned);

        let started = Instant::now();
        supervisor.handle().hold();
        assert_eq!(next(&rx), Process::Suspended);
        assert!(started.elapsed() < STOP_TIMEOUT, "killed, not asked");
        // a restart from the menu does not override the hold
        supervisor.handle().restart();
        assert_eq!(next(&rx), Process::Suspended);
        assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err());

        supervisor.handle().reload();
        assert_eq!(next(&rx), Process::Spawned);
        supervisor.handle().hold();
        assert_eq!(next(&rx), Process::Suspended);
        supervisor.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hold_during_the_restart_backoff_cancels_the_relaunch() {
        let (mut supervisor, rx) = start("/usr/bin/false", || false);
        assert_eq!(next(&rx), Process::Spawned);
        assert!(matches!(next(&rx), Process::Exited { .. }));
        supervisor.handle().hold();
        assert_eq!(next(&rx), Process::Suspended);
        assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err());
        supervisor.stop();
    }

    #[test]
    fn hold_leaves_an_adopted_daemon_alone() {
        let (mut supervisor, rx) = start("/nonexistent/lan-mouse", || true);
        assert_eq!(next(&rx), Process::Adopted);
        supervisor.handle().hold();
        supervisor.handle().reload();
        supervisor.stop();
        assert!(rx.try_recv().is_err());
    }

    const fn permissions(granted: bool) -> Permissions {
        Permissions {
            accessibility: granted,
            input_monitoring: granted,
            post_event: granted,
        }
    }

    #[test]
    fn a_revoke_stops_the_child_without_the_event_loop() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = std::env::temp_dir().join(format!("perry-revoke-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("daemon.sh");
        let pid_file = dir.join("pid");
        let _ = fs::remove_file(&pid_file);
        let body = format!(
            "#!/bin/sh\ntrap '' INT\necho $$ > '{}'\nexec sleep 30\n",
            pid_file.display()
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let (mut supervisor, rx) = start(script.to_str().unwrap(), || false);
        assert_eq!(next(&rx), Process::Spawned);
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid: u32 = loop {
            let written = fs::read_to_string(&pid_file).unwrap_or_default();
            if let Ok(pid) = written.trim().parse() {
                break pid;
            }
            assert!(Instant::now() < deadline, "the fake daemon did not start");
            thread::sleep(Duration::from_millis(20));
        };

        // the watcher thread's view; `notify` stands for a busy event loop
        let handle = supervisor.handle().clone();
        let started = Instant::now();
        let delivered = on_permission_change(
            Some(&handle),
            permissions(true),
            permissions(false),
            |now| {
                assert_eq!(now, permissions(false));
                assert_eq!(next(&rx), Process::Suspended);
                assert!(process::exited(pid), "stopped before the loop was told");
                true
            },
        );
        assert!(delivered);
        assert!(started.elapsed() < STOP_TIMEOUT, "killed, not asked");
        // held until the grant is back
        handle.restart();
        assert_eq!(next(&rx), Process::Suspended);
        assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err());

        on_permission_change(Some(&handle), permissions(false), permissions(true), |_| {
            true
        });
        assert_eq!(next(&rx), Process::Spawned);
        supervisor.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    /// a process nobody here supervises, like a daemon left by an earlier tray
    fn orphan(ignore_sigint: bool) -> Child {
        let mut command = Command::new("/bin/sleep");
        command.arg("30");
        if ignore_sigint {
            // SAFETY: `signal` is async-signal-safe
            unsafe {
                std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                    libc::signal(libc::SIGINT, libc::SIG_IGN);
                    Ok(())
                })
            };
        }
        command.spawn().unwrap()
    }

    /// a fresh directory for one test
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("perry-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// a launch record for the process `pid`, as an earlier tray left it
    fn recorded(name: &str, pid: u32) -> PathBuf {
        let path = temp_dir(name).join("daemon.record");
        let identity = process::identity(pid).unwrap();
        files::write(&path, &identity.encode().unwrap()).unwrap();
        path
    }

    /// Options for which the process in `$pid` serves the IPC endpoint
    macro_rules! served_by {
        ($pid:ident, $binary:expr, $record:expr) => {
            Options {
                binary: PathBuf::from($binary),
                log_file: None,
                settings: Settings::default(),
                record: Some($record),
                is_running: || !process::exited($pid.load(Ordering::SeqCst)),
                server_pid: || Some($pid.load(Ordering::SeqCst)),
            }
        };
    }

    #[test]
    fn replaces_its_own_orphan_with_a_child() {
        static PID: AtomicU32 = AtomicU32::new(0);
        let mut orphan = orphan(false);
        PID.store(orphan.id(), Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        let record = recorded("reclaim", orphan.id());
        // the same binary as the orphan; `sleep daemon` fails right away
        let options = served_by!(PID, "/bin/sleep", record.clone());
        let mut supervisor = Supervisor::start(options, move |p| {
            let _ = tx.send(p);
        })
        .unwrap();
        assert_eq!(next(&rx), Process::Spawned);
        let status = orphan.try_wait().unwrap().expect("the orphan is gone");
        assert_eq!(status.signal(), Some(libc::SIGINT));
        supervisor.stop();
        fs::remove_dir_all(record.parent().unwrap()).unwrap();
    }

    /// `launch` must adopt `other` and leave it running, also when held
    fn assert_left_alone(options: Options, mut other: Child) {
        let (tx, rx) = mpsc::channel();
        let mut supervisor = Supervisor::start(options, move |p| {
            let _ = tx.send(p);
        })
        .unwrap();
        assert_eq!(next(&rx), Process::Adopted);
        supervisor.handle().hold();
        supervisor.stop();
        assert!(other.try_wait().unwrap().is_none(), "left running");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn adopts_our_binary_if_we_did_not_launch_it() {
        // as started by hand: the right binary, but no record
        static PID: AtomicU32 = AtomicU32::new(0);
        let other = orphan(false);
        PID.store(other.id(), Ordering::SeqCst);
        let record = temp_dir("by-hand").join("daemon.record");
        assert_left_alone(served_by!(PID, "/bin/sleep", record.clone()), other);
        fs::remove_dir_all(record.parent().unwrap()).unwrap();
    }

    #[test]
    fn adopts_a_process_that_reuses_the_recorded_pid() {
        static PID: AtomicU32 = AtomicU32::new(0);
        let other = orphan(false);
        PID.store(other.id(), Ordering::SeqCst);
        let record = recorded("reused", other.id());
        let mut earlier = process::identity(other.id()).unwrap();
        earlier.started.0 -= 60;
        files::write(&record, &earlier.encode().unwrap()).unwrap();
        assert_left_alone(served_by!(PID, "/bin/sleep", record.clone()), other);
        fs::remove_dir_all(record.parent().unwrap()).unwrap();
    }

    #[test]
    fn adopts_another_binary_without_signalling_it() {
        static PID: AtomicU32 = AtomicU32::new(0);
        let other = orphan(false);
        PID.store(other.id(), Ordering::SeqCst);
        let record = recorded("other-binary", other.id());
        assert_left_alone(served_by!(PID, "/usr/bin/false", record.clone()), other);
        fs::remove_dir_all(record.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_held_supervisor_kills_its_orphan_at_once_and_spawns_nothing() {
        static PID: AtomicU32 = AtomicU32::new(0);
        let mut orphan = orphan(true);
        PID.store(orphan.id(), Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        let report = move |p| {
            let _ = tx.send(p);
        };
        let gate = Gate {
            held: true,
            ..Default::default()
        };
        let record = recorded("held-orphan", orphan.id());
        let options = served_by!(PID, "/bin/sleep", record.clone());
        let mut worker = Worker::new(options, report, Arc::new(Mutex::new(gate)));
        let started = Instant::now();
        assert!(matches!(worker.launch(), Daemon::Held));
        assert!(started.elapsed() < STOP_TIMEOUT);
        assert_eq!(next(&rx), Process::Suspended);
        let status = orphan.try_wait().unwrap().expect("the orphan is gone");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(!record.exists(), "forgotten");
        fs::remove_dir_all(record.parent().unwrap()).unwrap();
    }

    fn script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let script = dir.join("daemon.sh");
        fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    /// supervise `binary`, recording launches in `record`
    fn recording(binary: PathBuf, record: &Path) -> (Supervisor, mpsc::Receiver<Process>) {
        let (tx, rx) = mpsc::channel();
        let options = Options {
            binary,
            log_file: None,
            settings: Settings::default(),
            record: Some(record.to_owned()),
            is_running: || false,
            server_pid: || None,
        };
        let supervisor = Supervisor::start(options, move |p| {
            let _ = tx.send(p);
        })
        .unwrap();
        (supervisor, rx)
    }

    #[test]
    fn a_running_child_is_recorded_until_it_is_stopped() {
        let dir = temp_dir("record");
        let record = dir.join("state").join("daemon.record");
        let binary = script(&dir, "exec sleep 30");
        let (mut supervisor, rx) = recording(binary.clone(), &record);
        assert_eq!(next(&rx), Process::Spawned);
        let written = Identity::decode(&fs::read_to_string(&record).unwrap()).unwrap();
        assert_eq!(written.executable, binary.canonicalize().unwrap());
        let actual = process::identity(written.pid).unwrap();
        assert_eq!(written.started, actual.started);

        supervisor.handle().hold();
        assert_eq!(next(&rx), Process::Suspended);
        assert!(!record.exists(), "forgotten once stopped");
        supervisor.handle().reload();
        assert_eq!(next(&rx), Process::Spawned);
        assert!(record.exists());
        supervisor.stop();
        assert!(!record.exists(), "forgotten on quit");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_child_that_exits_is_forgotten() {
        let dir = temp_dir("exit-record");
        let record = dir.join("daemon.record");
        // long enough to be identified and recorded
        let binary = script(&dir, "sleep 1\nexit 3");
        let (mut supervisor, rx) = recording(binary, &record);
        assert_eq!(next(&rx), Process::Spawned);
        assert!(record.exists());
        assert!(matches!(next(&rx), Process::Exited { code: Some(3), .. }));
        assert!(!record.exists());
        supervisor.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_revoke_during_quit_cuts_the_grace_period_short() {
        let dir = temp_dir("quit-revoke");
        let ready = dir.join("ready");
        let body = format!("trap '' INT\necho > '{}'\nexec sleep 30", ready.display());
        let (mut supervisor, rx) = start(script(&dir, &body).to_str().unwrap(), || false);
        assert_eq!(next(&rx), Process::Spawned);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "the fake daemon did not start");
            thread::sleep(Duration::from_millis(20));
        }

        // the watcher thread, while Quit waits for the daemon
        let handle = supervisor.handle().clone();
        let watcher = thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            handle.hold();
        });
        let started = Instant::now();
        supervisor.stop();
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(500),
            "was waiting: {elapsed:?}"
        );
        assert!(elapsed < STOP_TIMEOUT, "killed on the hold: {elapsed:?}");
        watcher.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_watcher_that_cannot_start_holds_the_daemon() {
        let dir = temp_dir("no-watcher");
        let binary = script(&dir, "exec sleep 30");
        let (mut supervisor, rx) = start(binary.to_str().unwrap(), || false);
        assert_eq!(next(&rx), Process::Spawned);
        assert_eq!(require_watcher(Some(supervisor.handle()), Ok(())), Ok(()));
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());

        let failed = Err(io::Error::other("no threads left"));
        let error = require_watcher(Some(supervisor.handle()), failed).unwrap_err();
        assert!(error.contains("no threads left"), "{error}");
        assert_eq!(next(&rx), Process::Suspended);
        supervisor.handle().restart();
        assert_eq!(next(&rx), Process::Suspended);
        supervisor.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    fn stopped() -> Settings {
        Settings {
            stopped: true,
            ..Default::default()
        }
    }

    fn assert_quiet(rx: &mpsc::Receiver<Process>) {
        let report = rx.recv_timeout(Duration::from_millis(700));
        assert!(report.is_err(), "{report:?}");
    }

    #[test]
    fn the_user_stops_and_starts_the_child() {
        let dir = temp_dir("user-stop");
        let record = dir.join("daemon.record");
        let binary = script(&dir, "exec sleep 30");
        let (mut supervisor, rx) = recording(binary, &record);
        assert_eq!(next(&rx), Process::Spawned);
        let pid = Identity::decode(&fs::read_to_string(&record).unwrap())
            .unwrap()
            .pid;
        // already running
        supervisor.handle().start();
        assert_quiet(&rx);

        supervisor.handle().stop();
        assert_eq!(next(&rx), Process::Stopped);
        assert!(process::exited(pid));
        assert!(!record.exists());
        supervisor.handle().stop();
        supervisor.handle().connection_lost();
        supervisor.handle().connected();
        assert_quiet(&rx);

        supervisor.handle().start();
        assert_eq!(next(&rx), Process::Spawned);
        supervisor.handle().stop();
        assert_eq!(next(&rx), Process::Stopped);
        supervisor.handle().restart();
        assert_eq!(next(&rx), Process::Spawned);
        supervisor.stop();
        assert!(!record.exists(), "no child is left");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_stop_is_remembered_from_the_last_run() {
        let (mut supervisor, rx) = start_with("/bin/sleep", || false, stopped());
        assert_eq!(next(&rx), Process::Stopped);
        assert_quiet(&rx);
        supervisor.handle().start();
        assert_eq!(next(&rx), Process::Spawned);
        supervisor.stop();
    }

    #[test]
    fn a_stop_during_the_restart_backoff_cancels_the_relaunch() {
        let (mut supervisor, rx) = start("/usr/bin/false", || false);
        assert_eq!(next(&rx), Process::Spawned);
        assert!(matches!(next(&rx), Process::Exited { .. }));
        supervisor.handle().stop();
        assert_eq!(next(&rx), Process::Stopped);
        assert!(rx.recv_timeout(Duration::from_millis(1500)).is_err());
        supervisor.stop();
    }

    #[test]
    fn permissions_do_not_start_what_the_user_stopped() {
        let dir = temp_dir("stop-hold");
        let binary = script(&dir, "exec sleep 30");
        let (mut supervisor, rx) = start(binary.to_str().unwrap(), || false);
        let handle = supervisor.handle().clone();
        assert_eq!(next(&rx), Process::Spawned);
        handle.stop();
        assert_eq!(next(&rx), Process::Stopped);

        // revoked: stays the user's stop; granted: still stopped
        handle.hold();
        assert_quiet(&rx);
        handle.reload();
        assert_eq!(next(&rx), Process::Stopped);
        assert_quiet(&rx);

        // starting does not get around a missing permission
        handle.hold();
        handle.start();
        assert_eq!(next(&rx), Process::Suspended);
        assert_quiet(&rx);
        // now it is only the permission
        handle.reload();
        assert_eq!(next(&rx), Process::Spawned);

        // the other way round: held first, then stopped by the user
        handle.hold();
        assert_eq!(next(&rx), Process::Suspended);
        handle.stop();
        assert_eq!(next(&rx), Process::Stopped);
        handle.reload();
        assert_eq!(next(&rx), Process::Stopped);
        handle.start();
        assert_eq!(next(&rx), Process::Spawned);
        supervisor.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quitting_stops_a_child_that_was_started_again() {
        let dir = temp_dir("stop-quit");
        let pid_file = dir.join("pid");
        let body = format!("echo $$ > '{}'\nexec sleep 30", pid_file.display());
        let binary = script(&dir, &body);
        let (mut supervisor, rx) = start_with(binary.to_str().unwrap(), || false, stopped());
        assert_eq!(next(&rx), Process::Stopped);
        supervisor.handle().start();
        assert_eq!(next(&rx), Process::Spawned);
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid: u32 = loop {
            let written = fs::read_to_string(&pid_file).unwrap_or_default();
            if let Ok(pid) = written.trim().parse() {
                break pid;
            }
            assert!(Instant::now() < deadline, "the fake daemon did not start");
            thread::sleep(Duration::from_millis(20));
        };
        supervisor.stop();
        assert!(process::exited(pid));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_foreign_daemon_is_used_while_stopped_and_not_replaced_afterwards() {
        use std::sync::atomic::AtomicBool;

        static FOREIGN: AtomicBool = AtomicBool::new(false);
        let is_running = || FOREIGN.load(Ordering::SeqCst);
        let (mut supervisor, rx) = start_with("/bin/sleep", is_running, stopped());
        assert_eq!(next(&rx), Process::Stopped);
        FOREIGN.store(true, Ordering::SeqCst);
        supervisor.handle().connected();
        assert_eq!(next(&rx), Process::Adopted);
        supervisor.handle().stop();
        supervisor.handle().restart();
        supervisor.handle().stop();
        assert_quiet(&rx);
        FOREIGN.store(false, Ordering::SeqCst);
        supervisor.handle().connection_lost();
        assert_eq!(next(&rx), Process::Stopped);
        supervisor.stop();
    }

    #[test]
    fn detailed_logs_restart_the_child_with_another_level() {
        if std::env::var_os(LOG_LEVEL_ENV).is_some() {
            return; // which takes precedence
        }
        let dir = temp_dir("log-level");
        let binary = script(&dir, "echo \"level=$LAN_MOUSE_LOG_LEVEL\"\nexec sleep 30");
        let log_file = dir.join("service.log");
        let (tx, rx) = mpsc::channel();
        let options = Options {
            binary,
            log_file: Some(log_file.clone()),
            settings: Settings::default(),
            record: None,
            is_running: || false,
            server_pid: || None,
        };
        let mut supervisor = Supervisor::start(options, move |p| {
            let _ = tx.send(p);
        })
        .unwrap();
        let logged = |lines: usize| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let log = fs::read_to_string(&log_file).unwrap_or_default();
                if log.lines().count() == lines {
                    return log.lines().last().unwrap().to_owned();
                }
                assert!(Instant::now() < deadline, "{log}");
                thread::sleep(Duration::from_millis(20));
            }
        };
        assert_eq!(next(&rx), Process::Spawned);
        assert_eq!(logged(1), "level=");
        supervisor.handle().set_detailed_logs(false);
        assert_quiet(&rx);
        supervisor.handle().set_detailed_logs(true);
        assert_eq!(next(&rx), Process::Spawned);
        let detailed = format!("level={}", perry_tray::settings::DETAILED_LOG_LEVEL);
        assert_eq!(logged(2), detailed);

        // a stopped one is not started for it
        supervisor.handle().stop();
        assert_eq!(next(&rx), Process::Stopped);
        supervisor.handle().set_detailed_logs(false);
        assert_quiet(&rx);
        supervisor.stop();
        fs::remove_dir_all(&dir).unwrap();
    }
}
