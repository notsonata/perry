//! Runs a helper, which is this program with another argument (ADR 0007), while it is needed: one
//! at most, started again after growing pauses if it ends by itself.

use std::{
    io,
    process::Command,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use perry_tray::backoff::Backoff;
use serde::de::DeserializeOwned;

use crate::child::{Pending, Process};

/// the pauses before it is started again
const PAUSE: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));
/// how soon to look again whether the one before has ended
const ENDING: Duration = Duration::from_millis(50);
/// after this long it was no failed start
const STABLE: Duration = Duration::from_secs(60);

pub enum Event<M> {
    Message(M),
    Ended,
    /// the pause after its end is over
    Restart,
}

/// what an [`Event`] means for the one who runs the helper
pub enum Happened<M> {
    Nothing,
    Said(M),
    /// It ended by itself, and is started again.
    Stopped,
}

/// is given the number of the helper and what happened; called from other threads
type Report<M> = Arc<dyn Fn(u64, Event<M>) + Send + Sync>;

/// `P`: what it is told, `M`: what it says
pub struct HelperHost<P: Pending, M> {
    /// for the log
    name: &'static str,
    report: Report<M>,
    command: Box<dyn Fn() -> io::Result<Command>>,
    enabled: bool,
    helper: Option<Helper<P>>,
    /// counts the helpers, so that nothing from an earlier one is taken for this one's
    last_id: u64,
    backoff: Backoff,
    /// why it does not run although it should
    problem: Option<String>,
    /// the ends of earlier helpers
    ending: Vec<JoinHandle<()>>,
}

struct Helper<P> {
    process: Process<P>,
    since: Instant,
}

impl<P: Pending, M: DeserializeOwned + Send + 'static> HelperHost<P, M> {
    pub fn new(
        name: &'static str,
        command: impl Fn() -> io::Result<Command> + 'static,
        report: impl Fn(u64, Event<M>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            report: Arc::new(report),
            command: Box::new(command),
            enabled: false,
            helper: None,
            last_id: 0,
            backoff: Backoff::new(PAUSE.0, PAUSE.1),
            problem: None,
            ending: Vec::new(),
        }
    }

    #[cfg(all(test, unix))]
    pub fn set_pauses(&mut self, first: Duration, longest: Duration) {
        self.backoff = Backoff::new(first, longest);
    }

    #[cfg(all(test, unix))]
    pub fn is_running(&self) -> bool {
        self.helper.is_some()
    }

    #[cfg(all(test, unix))]
    pub fn last_id(&self) -> u64 {
        self.last_id
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// `first` is what it has to be told when it is started. Returns whether that changes
    /// anything.
    pub fn set_enabled(&mut self, enabled: bool, first: impl FnOnce() -> P) -> bool {
        if std::mem::replace(&mut self.enabled, enabled) == enabled {
            return false;
        }
        self.problem = None;
        self.backoff.reset();
        match enabled {
            true => self.start(first),
            false => self.begin_close(),
        }
        true
    }

    /// Start it anew, if it runs. Returns whether it did.
    pub fn restart(&mut self, first: impl FnOnce() -> P) -> bool {
        let runs = self.helper.is_some();
        if runs {
            self.begin_close();
            self.start(first);
        }
        runs
    }

    /// if it runs; otherwise it is told what it has to know when it is started
    pub fn tell(&self, change: impl FnOnce(&mut P)) {
        if let Some(helper) = &self.helper {
            helper.process.tell(change);
        }
    }

    pub fn event(&mut self, id: u64, event: Event<M>, first: impl FnOnce() -> P) -> Happened<M> {
        if id != self.last_id {
            return Happened::Nothing;
        }
        match event {
            Event::Message(message) if self.helper.is_some() => {
                self.problem = None;
                return Happened::Said(message);
            }
            Event::Ended => {
                let Some(helper) = self.helper.take() else {
                    return Happened::Nothing;
                };
                self.ending.extend(helper.process.close());
                self.problem = Some("It stopped unexpectedly.".to_owned());
                let pause = self.backoff.delay_after_run(helper.since.elapsed(), STABLE);
                log::warn!(
                    "{} ended by itself, starting it again in {pause:?}",
                    self.name
                );
                self.restart_after(pause);
                return Happened::Stopped;
            }
            Event::Restart if self.enabled && self.helper.is_none() => self.start(first),
            Event::Message(_) | Event::Restart => {}
        }
        Happened::Nothing
    }

    fn start(&mut self, first: impl FnOnce() -> P) {
        // The service must hear that the old one is gone before the new one is ready.
        self.ending.retain(|ending| !ending.is_finished());
        if !self.ending.is_empty() {
            return self.restart_after(ENDING);
        }
        self.last_id += 1;
        let id = self.last_id;
        let report = self.report.clone();
        let started = (self.command)().and_then(|command| {
            Process::start(self.name, command, first(), move |message: Option<M>| {
                report(id, message.map_or(Event::Ended, Event::Message));
            })
        });
        match started {
            Ok(process) => {
                let since = Instant::now();
                self.helper = Some(Helper { process, since });
            }
            Err(e) => {
                log::error!("cannot start {}: {e}", self.name);
                self.problem = Some(format!("It cannot be started: {e}."));
                let pause = self.backoff.next_delay();
                self.restart_after(pause);
            }
        }
    }

    fn restart_after(&self, pause: Duration) {
        let (id, report) = (self.last_id, self.report.clone());
        let waiting = thread::Builder::new()
            .name("helper-restart".into())
            .spawn(move || {
                thread::sleep(pause);
                report(id, Event::Restart);
            });
        if let Err(e) = waiting {
            log::error!("cannot start {} again: {e}", self.name);
        }
    }
}

impl<P: Pending, M> HelperHost<P, M> {
    /// Ask it to end, by closing its input, and see to it that it does. Does not wait.
    pub fn begin_close(&mut self) {
        if let Some(helper) = self.helper.take() {
            self.ending.extend(helper.process.close());
        }
    }

    /// wait until no helper is left, which takes [`crate::child::GRACE`] at most
    pub fn finish(&mut self) {
        // none is started any more
        self.enabled = false;
        self.begin_close();
        for ending in self.ending.drain(..) {
            let _ = ending.join();
        }
    }
}

impl<P: Pending, M> Drop for HelperHost<P, M> {
    fn drop(&mut self) {
        self.finish();
    }
}
