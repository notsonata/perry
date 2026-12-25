//! Runs the helper for files (`perry --files`, ADR 0008) while files may be dragged: one at
//! most, started again after growing pauses if it ends by itself. It keeps what the helper
//! said last, for the window.

use std::{
    collections::VecDeque,
    io,
    process::Command,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use perry_tray::{
    backoff::Backoff,
    control::{Files, FromFiles, ToFiles, TransferState},
};

use crate::child::{self, Process};

/// the argument that makes `perry` the helper
pub const FILES_ARG: &str = "--files";

const NAME: &str = "the helper for files";

/// the pauses before it is started again
const PAUSE: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));
/// how soon to look again whether the one before has ended
const ENDING: Duration = Duration::from_millis(50);
/// after this long it was no failed start
const STABLE: Duration = Duration::from_secs(60);

pub enum Event {
    Message(FromFiles),
    Ended,
    /// the pause after its end is over
    Restart,
}

/// is given the number of the helper and what happened; called from other threads
type Report = Arc<dyn Fn(u64, Event) + Send + Sync>;

pub struct FilesHost {
    report: Report,
    command: Box<dyn Fn() -> io::Result<Command>>,
    helper: Option<Helper>,
    /// counts the helpers, so that nothing from an earlier one is taken for this one's
    last_id: u64,
    backoff: Backoff,
    status: Files,
    /// the ends of earlier helpers
    ending: Vec<JoinHandle<()>>,
}

struct Helper {
    process: Process<Pending>,
    since: Instant,
}

impl FilesHost {
    pub fn new(
        command: impl Fn() -> io::Result<Command> + 'static,
        report: impl Fn(u64, Event) + Send + Sync + 'static,
    ) -> Self {
        Self::with_pauses(command, report, PAUSE)
    }

    fn with_pauses(
        command: impl Fn() -> io::Result<Command> + 'static,
        report: impl Fn(u64, Event) + Send + Sync + 'static,
        (first, longest): (Duration, Duration),
    ) -> Self {
        Self {
            report: Arc::new(report),
            command: Box::new(command),
            helper: None,
            last_id: 0,
            backoff: Backoff::new(first, longest),
            status: Files::default(),
            ending: Vec::new(),
        }
    }

    pub fn status(&self) -> &Files {
        &self.status
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if std::mem::replace(&mut self.status.enabled, enabled) == enabled {
            return;
        }
        self.status.problem = None;
        self.backoff.reset();
        match enabled {
            true => self.start(),
            false => self.begin_close(),
        }
    }

    /// the service was started
    pub fn connect(&self) {
        self.tell(ToFiles::Connect);
    }

    pub fn cancel(&self, transfer: u64) {
        self.tell(ToFiles::Cancel(transfer));
    }

    fn tell(&self, message: ToFiles) {
        if let Some(helper) = &self.helper {
            helper
                .process
                .tell(|Pending(messages)| messages.push_back(message));
        }
    }

    pub fn event(&mut self, id: u64, event: Event) {
        if id != self.last_id {
            return;
        }
        match event {
            Event::Message(message) if self.helper.is_some() => match message {
                FromFiles::Transfers(transfers) => self.status.transfers = transfers,
                FromFiles::Problem(problem) => self.status.problem = problem,
            },
            Event::Ended => {
                let Some(helper) = self.helper.take() else {
                    return;
                };
                self.ending.extend(helper.process.close());
                self.end_transfers(|at| TransferState::Failed {
                    at,
                    reason: "Perry’s helper for files stopped".to_owned(),
                });
                self.status.problem = Some("It stopped unexpectedly.".to_owned());
                let pause = self.backoff.delay_after_run(helper.since.elapsed(), STABLE);
                log::warn!("{NAME} ended by itself, starting it again in {pause:?}");
                self.restart_after(pause);
            }
            Event::Restart if self.status.enabled && self.helper.is_none() => self.start(),
            Event::Message(_) | Event::Restart => {}
        }
    }

    fn start(&mut self) {
        // The service must hear that the old one is gone before the new one is ready.
        self.ending.retain(|ending| !ending.is_finished());
        if !self.ending.is_empty() {
            return self.restart_after(ENDING);
        }
        self.last_id += 1;
        let id = self.last_id;
        let report = self.report.clone();
        let first = Pending(VecDeque::from([ToFiles::Connect]));
        let started = (self.command)().and_then(|command| {
            Process::start(NAME, command, first, move |message| {
                report(id, message.map_or(Event::Ended, Event::Message));
            })
        });
        match started {
            Ok(process) => {
                let since = Instant::now();
                self.helper = Some(Helper { process, since });
            }
            Err(e) => {
                log::error!("cannot start {NAME}: {e}");
                self.status.problem = Some(format!("It cannot be started: {e}."));
                let pause = self.backoff.next_delay();
                self.restart_after(pause);
            }
        }
    }

    fn restart_after(&self, pause: Duration) {
        let (id, report) = (self.last_id, self.report.clone());
        let waiting = thread::Builder::new()
            .name("files-restart".into())
            .spawn(move || {
                thread::sleep(pause);
                report(id, Event::Restart);
            });
        if let Err(e) = waiting {
            log::error!("cannot start {NAME} again: {e}");
        }
    }

    /// what was running when the helper ended
    fn end_transfers(&mut self, state: impl Fn(u64) -> TransferState) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        let running = self.status.transfers.iter_mut();
        for transfer in running.filter(|transfer| transfer.is_running()) {
            transfer.state = state(now);
        }
    }

    /// Ask it to end, by closing its input, and see to it that it does. Does not wait.
    pub fn begin_close(&mut self) {
        if let Some(helper) = self.helper.take() {
            self.ending.extend(helper.process.close());
            self.end_transfers(|at| TransferState::Cancelled { at });
        }
    }

    /// wait until no helper is left, which takes [`child::GRACE`] at most
    pub fn finish(&mut self) {
        // none is started any more
        self.status.enabled = false;
        self.begin_close();
        for ending in self.ending.drain(..) {
            let _ = ending.join();
        }
    }
}

impl Drop for FilesHost {
    fn drop(&mut self) {
        self.finish();
    }
}

/// what the helper has yet to be told
#[derive(Default)]
struct Pending(VecDeque<ToFiles>);

impl child::Pending for Pending {
    type Message = ToFiles;

    fn next(&mut self) -> Option<ToFiles> {
        self.0.pop_front()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::mpsc;

    use perry_tray::control::Transfer;

    use super::*;
    use crate::child::GRACE;

    const TIMEOUT: Duration = Duration::from_secs(10);

    type Events = mpsc::Receiver<(u64, Event)>;

    fn host(script: String) -> (FilesHost, Events) {
        let (tx, rx) = mpsc::channel();
        let command = move || {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", &script]);
            Ok(command)
        };
        let report = move |id, event| {
            let _ = tx.send((id, event));
        };
        let pauses = (Duration::from_millis(20), Duration::from_millis(50));
        (FilesHost::with_pauses(command, report, pauses), rx)
    }

    /// hands on the next event, and returns the number of the helper and whether it ended
    fn next(host: &mut FilesHost, events: &Events) -> (u64, bool) {
        let (id, event) = events.recv_timeout(TIMEOUT).unwrap();
        let ended = matches!(event, Event::Ended);
        host.event(id, event);
        (id, ended)
    }

    fn copying() -> String {
        let transfer = Transfer {
            id: 7,
            device: "Studio".to_owned(),
            receiving: true,
            files: 1,
            folders: 0,
            state: TransferState::Copying { percent: 10 },
        };
        serde_json::to_string(&FromFiles::Transfers(vec![transfer])).unwrap()
    }

    #[test]
    fn it_runs_while_files_may_be_dragged() {
        // says something, and ends with its input
        let (mut host, events) = host(format!("read first; echo '{}'; cat >&2", copying()));
        host.set_enabled(true);
        host.set_enabled(true);
        next(&mut host, &events);
        assert!(host.status().transfers[0].is_running());
        host.cancel(7);

        let started = Instant::now();
        host.set_enabled(false);
        let state = &host.status().transfers[0].state;
        assert!(matches!(state, TransferState::Cancelled { .. }));
        assert_eq!(next(&mut host, &events), (1, true));
        host.finish();
        assert!(started.elapsed() < GRACE, "not killed");
        assert!(events.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(host.status().problem, None);
    }

    #[test]
    fn it_is_started_again_if_it_crashes() {
        let (mut host, events) = host(format!("echo '{}'; exit 3", copying()));
        host.set_enabled(true);
        for id in 1..=3 {
            // the pause, which may be longer than needed
            while host.last_id < id {
                next(&mut host, &events);
            }
            assert_eq!(next(&mut host, &events), (id, false));
            assert_eq!(next(&mut host, &events), (id, true));
            let state = &host.status().transfers[0].state;
            assert!(matches!(state, TransferState::Failed { .. }), "{state:?}");
            assert!(host.status().problem.is_some());
        }
        host.set_enabled(false);
        // whatever is still on its way starts nothing
        while let Ok((id, event)) = events.recv_timeout(Duration::from_millis(300)) {
            host.event(id, event);
        }
        assert!(host.helper.is_none());
    }

    #[test]
    fn one_that_does_not_end_is_killed() {
        let (mut host, events) = host(format!("echo '{}'; exec sleep 30", copying()));
        host.set_enabled(true);
        next(&mut host, &events);
        let started = Instant::now();
        host.finish();
        let elapsed = started.elapsed();
        assert!(elapsed >= GRACE, "{elapsed:?}");
        assert!(elapsed < GRACE + Duration::from_secs(3), "{elapsed:?}");
    }
}
