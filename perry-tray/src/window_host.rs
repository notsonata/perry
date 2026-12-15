//! Runs the settings window (`perry --window`), a process of its own, and talks to it as
//! described in [`perry_tray::control`]. One window at most.
//!
//! The window is never waited for on the calling thread: one thread reads what it says and
//! another writes to it, and of what it did not read yet only the latest is kept.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use perry_tray::control::{Page, Status, ToApp, ToWindow};

use crate::logging;

/// how long a window gets to end by itself
const GRACE: Duration = Duration::from_secs(1);
/// longer than any message
const LINE_LIMIT: u64 = 64 * 1024;

/// the argument that makes `perry` the window
const WINDOW_ARG: &str = "--window";

pub enum Event {
    Message(ToApp),
    /// the window was closed, or crashed
    Closed,
}

/// is given the number of the window and what happened; called from other threads
type Report = Arc<dyn Fn(u64, Event) + Send + Sync>;

pub struct WindowHost {
    report: Report,
    window: Option<Window>,
    /// counts the windows, so that nothing from an earlier one is taken for this one's
    last_id: u64,
    /// the ends of earlier windows
    ending: Vec<JoinHandle<()>>,
}

struct Window {
    id: u64,
    child: Child,
    outbox: Arc<Outbox>,
    /// what it was told last
    status: Status,
}

impl WindowHost {
    pub fn new(report: impl Fn(u64, Event) + Send + Sync + 'static) -> Self {
        Self {
            report: Arc::new(report),
            window: None,
            last_id: 0,
            ending: Vec::new(),
        }
    }

    /// Bring the window to the front with this page, starting it if there is none.
    pub fn show(
        &mut self,
        page: Page,
        status: Status,
        command: impl FnOnce() -> io::Result<Command>,
    ) -> io::Result<()> {
        // it may have ended without us having heard of it yet
        if self
            .window
            .as_mut()
            .is_some_and(|w| !matches!(w.child.try_wait(), Ok(None)))
        {
            self.begin_close();
        }
        if self.window.is_none() {
            self.window = Some(self.start(status.clone(), command()?)?);
        }
        self.set_status(status);
        if let Some(window) = &self.window {
            // Windows only lets the program the user just clicked hand on the foreground
            #[cfg(windows)]
            // SAFETY: plain values; at worst the window only flashes in the taskbar
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                    window.child.id(),
                );
            }
            window.outbox.put(|pending| pending.show = Some(page));
        }
        Ok(())
    }

    /// tell the window, if there is one and it does not know yet
    pub fn set_status(&mut self, status: Status) {
        if let Some(window) = self.window.as_mut().filter(|w| w.status != status) {
            window.status = status.clone();
            window
                .outbox
                .put(|pending| pending.status = Some(Box::new(status)));
        }
    }

    pub fn is_open(&self) -> bool {
        self.window.is_some()
    }

    /// Whether an event is from the window that is open now. Call [`Self::closed`] for
    /// its [`Event::Closed`].
    pub fn is_current(&self, id: u64) -> bool {
        self.window.as_ref().is_some_and(|w| w.id == id)
    }

    pub fn closed(&mut self) {
        self.begin_close();
        self.ending.retain(|ending| !ending.is_finished());
    }

    /// Ask the window to end, by closing its input, and see to it that it does.
    /// Does not wait.
    pub fn begin_close(&mut self) {
        if let Some(Window { child, outbox, .. }) = self.window.take() {
            outbox.put(|pending| pending.closed = true);
            let shared = Arc::new(Mutex::new(Some(child)));
            let child = shared.clone();
            let spawned = thread::Builder::new()
                .name("window-end".into())
                .spawn(move || lock(&child).take().map_or((), |child| end(child, GRACE)));
            match spawned {
                Ok(ending) => self.ending.push(ending),
                Err(e) => {
                    log::error!("cannot wait for the window: {e}");
                    if let Some(child) = lock(&shared).take() {
                        end(child, Duration::ZERO);
                    }
                }
            }
        }
    }

    /// wait until no window is left, which takes [`GRACE`] at most
    pub fn finish(&mut self) {
        self.begin_close();
        for ending in self.ending.drain(..) {
            let _ = ending.join();
        }
    }

    fn start(&mut self, status: Status, mut command: Command) -> io::Result<Window> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn()?;
        self.last_id += 1;
        let id = self.last_id;
        log::info!("started the window (pid {})", child.id());
        let outbox = Arc::new(Outbox::default());
        outbox.put(|pending| pending.status = Some(Box::new(status.clone())));

        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            unreachable!("both are piped");
        };
        let writing = outbox.clone();
        let writer = move || write(stdin, &writing);
        let report = self.report.clone();
        let reader = move || {
            read(BufReader::new(stdout), |message| {
                report(id, Event::Message(message))
            });
            report(id, Event::Closed);
        };
        let threads = thread::Builder::new()
            .name("window-writer".into())
            .spawn(writer)
            .and_then(|_| {
                thread::Builder::new()
                    .name("window-reader".into())
                    .spawn(reader)
            });
        if let Err(e) = threads {
            outbox.put(|pending| pending.closed = true);
            end(child, Duration::ZERO);
            return Err(e);
        }
        Ok(Window {
            id,
            child,
            outbox,
            status,
        })
    }
}

impl Drop for WindowHost {
    fn drop(&mut self) {
        self.finish();
    }
}

/// this program as the window; what it prints as errors goes to `app_log`
pub fn command(app_log: &Path) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg(WINDOW_ARG);
    match logging::open(app_log) {
        Ok(log) => command.stderr(log),
        Err(e) => {
            log::error!("cannot open {}: {e}", app_log.display());
            command.stderr(Stdio::null())
        }
    };
    // own process group: Ctrl+C in a terminal reaches only the app, which ends the window
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    Ok(command)
}

/// what the window has yet to be told
#[derive(Default)]
struct Pending {
    status: Option<Box<Status>>,
    show: Option<Page>,
    closed: bool,
}

#[derive(Default)]
struct Outbox {
    pending: Mutex<Pending>,
    changed: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Outbox {
    fn put(&self, change: impl FnOnce(&mut Pending)) {
        change(&mut lock(&self.pending));
        self.changed.notify_one();
    }

    /// the next message, a status before anything else; `None` once closed
    fn next(&self) -> Option<ToWindow> {
        let mut pending = lock(&self.pending);
        loop {
            if pending.closed {
                return None;
            }
            if let Some(status) = pending.status.take() {
                return Some(ToWindow::Status(status));
            }
            if let Some(page) = pending.show.take() {
                return Some(ToWindow::Show(Some(page)));
            }
            pending = self
                .changed
                .wait(pending)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Returning closes the window's input, which ends it.
fn write(mut stdin: impl Write, outbox: &Outbox) {
    while let Some(message) = outbox.next() {
        let mut line = match serde_json::to_vec(&message) {
            Ok(line) => line,
            Err(e) => {
                log::error!("cannot tell the window: {e}");
                continue;
            }
        };
        line.push(b'\n');
        // an error means that it has ended, which the reader reports
        if stdin.write_all(&line).and_then(|()| stdin.flush()).is_err() {
            return;
        }
    }
}

/// Hand on every message until the window ends. What cannot be read is skipped, and not
/// quoted in the log, as it may contain anything.
fn read(mut stdout: impl BufRead, mut report: impl FnMut(ToApp)) {
    let mut line = Vec::new();
    // in the rest of a line that is too long
    let mut skipping = false;
    loop {
        line.clear();
        match (&mut stdout).take(LINE_LIMIT).read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) => return log::warn!("cannot read from the window: {e}"),
        }
        let complete = line.ends_with(b"\n");
        let skip = std::mem::replace(&mut skipping, !complete);
        if skip {
            continue;
        }
        match serde_json::from_slice(&line) {
            Ok(message) => report(message),
            Err(_) => log::warn!("skipping an unreadable line of the window"),
        }
    }
}

/// wait for the end of the window, and kill it after `grace`
fn end(mut child: Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return log::info!("the window has ended: {status}"),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                log::error!("cannot wait for the window: {e}");
                break;
            }
        }
    }
    log::warn!("the window does not end, killing it");
    if let Err(e) = child.kill().and_then(|()| child.wait()) {
        log::error!("cannot kill the window: {e}");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{fs, path::PathBuf, sync::mpsc};

    use perry_tray::control::Service;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn status(service: Service) -> Status {
        Status {
            service,
            trouble: None,
            detailed_logs: false,
            launch_at_login: None,
            uac_helper: None,
            permissions: None,
            pending: vec![],
            error: None,
            service_log: "service".into(),
            app_log: "app".into(),
        }
    }

    type Events = mpsc::Receiver<(u64, Event)>;

    fn host() -> (WindowHost, Events) {
        let (tx, rx) = mpsc::channel();
        let host = WindowHost::new(move |id, event| {
            let _ = tx.send((id, event));
        });
        (host, rx)
    }

    fn shell(script: String) -> impl FnOnce() -> io::Result<Command> {
        move || {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", &script]);
            Ok(command)
        }
    }

    fn not_again() -> io::Result<Command> {
        panic!("a second window")
    }

    fn message(events: &Events) -> (u64, ToApp) {
        match events.recv_timeout(TIMEOUT).unwrap() {
            (id, Event::Message(message)) => (id, message),
            (_, Event::Closed) => panic!("closed"),
        }
    }

    fn temp_file(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("perry-{name}-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        path
    }

    fn wait_for_lines(path: &Path, count: usize) -> Vec<ToWindow> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let text = fs::read_to_string(path).unwrap_or_default();
            if text.ends_with('\n') && text.lines().count() >= count {
                return text
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
            }
            assert!(Instant::now() < deadline, "{text}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_status_comes_first_and_only_changes_are_sent() {
        let received = temp_file("window-status");
        let (mut host, events) = host();
        // nobody to tell
        host.set_status(status(Service::Starting));
        let script = format!("exec cat > '{}'", received.display());
        host.show(Page::Logs, status(Service::Starting), shell(script))
            .unwrap();
        wait_for_lines(&received, 2);
        host.set_status(status(Service::Starting));
        host.set_status(status(Service::Running));
        wait_for_lines(&received, 3);
        host.set_status(status(Service::Running));
        // the same window is shown again
        host.show(Page::General, status(Service::Running), not_again)
            .unwrap();
        let lines = wait_for_lines(&received, 4);
        let to_window = |service| ToWindow::Status(Box::new(status(service)));
        assert_eq!(
            lines,
            [
                to_window(Service::Starting),
                ToWindow::Show(Some(Page::Logs)),
                to_window(Service::Running),
                ToWindow::Show(Some(Page::General)),
            ]
        );

        // `cat` ends with its input, so it is not killed
        let started = Instant::now();
        host.finish();
        assert!(started.elapsed() < GRACE);
        assert!(matches!(
            events.recv_timeout(TIMEOUT),
            Ok((1, Event::Closed))
        ));
        assert!(!host.is_open());
        fs::remove_file(&received).unwrap();
    }

    #[test]
    fn broken_lines_are_skipped() {
        let long = "x".repeat(3 * LINE_LIMIT as usize);
        let input = format!(
            "\"StopService\"\nnot json\n\"NoSuchMessage\"\n\n{long}\n{{\"SetDetailedLogs\":true}}\n\"StartSer"
        );
        let mut messages = vec![];
        let mut input = input.into_bytes();
        input.splice(0..0, *b"\xff\xfe\n");
        read(input.as_slice(), |message| messages.push(message));
        assert_eq!(messages, [ToApp::StopService, ToApp::SetDetailedLogs(true)]);
    }

    #[test]
    fn messages_arrive_until_the_window_is_closed_and_a_new_one_can_follow() {
        let (mut host, events) = host();
        let script = "echo '\"OpenConfig\"'";
        for id in 1..=2 {
            host.show(
                Page::Devices,
                status(Service::Running),
                shell(script.to_owned()),
            )
            .unwrap();
            assert_eq!(message(&events), (id, ToApp::OpenConfig));
            let Ok((closed, Event::Closed)) = events.recv_timeout(TIMEOUT) else {
                panic!("not closed");
            };
            assert!(host.is_current(closed));
            assert!(!host.is_current(closed - 1));
            host.closed();
            assert!(!host.is_open());
        }
    }

    #[test]
    fn a_window_that_neither_reads_nor_ends_blocks_nothing() {
        let (mut host, events) = host();
        let script = "echo '\"OpenConfig\"'; exec sleep 30".to_owned();
        host.show(Page::Devices, status(Service::Running), shell(script))
            .unwrap();
        message(&events);
        // far more than fits into the pipe
        let started = Instant::now();
        for i in 0..200 {
            let mut status = status(Service::Running);
            status.error = Some(format!("{i}{}", "x".repeat(10_000)));
            host.set_status(status);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(started.elapsed() < Duration::from_secs(5));

        let started = Instant::now();
        host.finish();
        let elapsed = started.elapsed();
        assert!(elapsed >= GRACE, "killed only after the grace period");
        assert!(elapsed < GRACE + Duration::from_secs(3), "{elapsed:?}");
        assert!(matches!(
            events.recv_timeout(TIMEOUT),
            Ok((1, Event::Closed))
        ));
    }

    #[test]
    fn a_window_that_cannot_be_started_is_an_error() {
        let (mut host, _events) = host();
        let missing = || Ok(Command::new("/nonexistent/perry"));
        let shown = host.show(Page::Devices, status(Service::Running), missing);
        assert!(shown.is_err());
        assert!(!host.is_open());
    }
}
