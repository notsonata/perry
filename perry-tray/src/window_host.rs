//! Runs the settings window (`perry --window`), a process of its own, and talks to it as
//! described in [`perry_tray::control`]. One window at most. Of what it did not read yet only
//! the latest is kept.

use std::{io, process::Command, sync::Arc, thread::JoinHandle};

use perry_tray::control::{Page, Status, ToApp, ToWindow};

use crate::child::{self, Process};

/// the argument that makes `perry` the window
pub const WINDOW_ARG: &str = "--window";

const NAME: &str = "the window";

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
    process: Process<Pending>,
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
        if self.window.as_mut().is_some_and(|w| w.process.has_ended()) {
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
                    window.process.id(),
                );
            }
            window.process.tell(|pending| pending.show = Some(page));
        }
        Ok(())
    }

    /// tell the window, if there is one and it does not know yet
    pub fn set_status(&mut self, status: Status) {
        if let Some(window) = self.window.as_mut().filter(|w| w.status != status) {
            window.status = status.clone();
            window
                .process
                .tell(|pending| pending.status = Some(Box::new(status)));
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
        if let Some(window) = self.window.take() {
            self.ending.extend(window.process.close());
        }
    }

    /// wait until no window is left, which takes [`child::GRACE`] at most
    pub fn finish(&mut self) {
        self.begin_close();
        for ending in self.ending.drain(..) {
            let _ = ending.join();
        }
    }

    fn start(&mut self, status: Status, command: Command) -> io::Result<Window> {
        self.last_id += 1;
        let id = self.last_id;
        let first = Pending {
            status: Some(Box::new(status.clone())),
            show: None,
        };
        let report = self.report.clone();
        let process = Process::start(NAME, command, first, move |message| {
            report(id, message.map_or(Event::Closed, Event::Message));
        })?;
        Ok(Window {
            id,
            process,
            status,
        })
    }
}

impl Drop for WindowHost {
    fn drop(&mut self) {
        self.finish();
    }
}

/// what the window has yet to be told; only the latest is kept
#[derive(Default)]
struct Pending {
    status: Option<Box<Status>>,
    show: Option<Page>,
}

impl child::Pending for Pending {
    type Message = ToWindow;

    /// a status before anything else
    fn next(&mut self) -> Option<ToWindow> {
        let status = self.status.take().map(ToWindow::Status);
        status.or_else(|| self.show.take().map(|page| ToWindow::Show(Some(page))))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use perry_tray::control::Service;

    use super::*;
    use crate::child::{GRACE, LINE_LIMIT, read};

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn status(service: Service) -> Status {
        Status {
            service,
            trouble: None,
            detailed_logs: false,
            launch_at_login: None,
            uac_helper: None,
            firewall: None,
            permissions: None,
            pending: vec![],
            error: None,
            files: None,
            sound: None,
            camera: None,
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
        let mut messages: Vec<ToApp> = vec![];
        let mut input = input.into_bytes();
        input.splice(0..0, *b"\xff\xfe\n");
        read(NAME, input.as_slice(), |message| messages.push(message));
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
