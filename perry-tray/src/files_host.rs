//! Runs the helper for files (`perry --files`, ADR 0008) while files may be dragged or the
//! clipboard is shared (ADR 0012), and keeps what it said last, for the window.

use std::{
    collections::VecDeque,
    io,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use perry_tray::control::{Files, FromFiles, ToFiles, Transfer, TransferState};

use crate::{
    child,
    helper_host::{self, Happened, HelperHost},
};

/// the argument that makes `perry` the helper
pub const FILES_ARG: &str = "--files";

pub type Event = helper_host::Event<FromFiles>;

pub struct FilesHost {
    host: HelperHost<Pending, FromFiles>,
    drag: bool,
    clipboard: bool,
    problem: Option<String>,
    transfers: Vec<Transfer>,
}

impl FilesHost {
    pub fn new(
        command: impl Fn() -> io::Result<Command> + 'static,
        report: impl Fn(u64, Event) + Send + Sync + 'static,
    ) -> Self {
        Self {
            host: HelperHost::new("the helper for files", command, report),
            drag: false,
            clipboard: false,
            problem: None,
            transfers: Vec::new(),
        }
    }

    pub fn status(&self) -> Files {
        let problem = self.host.problem().or(self.problem.as_deref());
        Files {
            enabled: self.drag,
            problem: problem.map(str::to_owned),
            transfers: self.transfers.clone(),
        }
    }

    pub fn set_drag(&mut self, drag: bool) {
        self.set(drag, self.clipboard);
    }

    /// whether the service shares the clipboard; the helper hears that from it as well
    pub fn set_clipboard(&mut self, clipboard: bool) {
        self.set(self.drag, clipboard);
    }

    fn set(&mut self, drag: bool, clipboard: bool) {
        let has_changed = std::mem::replace(&mut self.drag, drag) != drag;
        self.clipboard = clipboard;
        if self
            .host
            .set_enabled(drag || clipboard, || Pending::first(drag))
        {
            self.problem = None;
            self.end_transfers(|at| TransferState::Cancelled { at });
        } else if has_changed {
            self.tell(ToFiles::Drag(drag));
        }
    }

    /// whether anything is shared
    pub fn is_needed(&self) -> bool {
        self.drag || self.clipboard
    }

    /// what it looked up when it was started has changed
    pub fn restart(&mut self) {
        let drag = self.drag;
        if self.host.restart(|| Pending::first(drag)) {
            self.end_transfers(|at| TransferState::Cancelled { at });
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
        self.host
            .tell(|Pending(messages)| messages.push_back(message));
    }

    pub fn event(&mut self, id: u64, event: Event) {
        let drag = self.drag;
        match self.host.event(id, event, || Pending::first(drag)) {
            Happened::Nothing => {}
            Happened::Said(FromFiles::Transfers(transfers)) => self.transfers = transfers,
            Happened::Said(FromFiles::Problem(problem)) => self.problem = problem,
            Happened::Stopped => self.end_transfers(|at| TransferState::Failed {
                at,
                reason: "Perry’s helper for files stopped".to_owned(),
            }),
        }
    }

    /// what was running when the helper ended
    fn end_transfers(&mut self, state: impl Fn(u64) -> TransferState) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        let running = self.transfers.iter_mut();
        for transfer in running.filter(|transfer| transfer.is_running()) {
            transfer.state = state(now);
        }
    }

    /// Ask it to end, by closing its input, and see to it that it does. Does not wait.
    pub fn begin_close(&mut self) {
        self.host.begin_close();
    }

    /// wait until no helper is left, which takes [`child::GRACE`] at most
    pub fn finish(&mut self) {
        self.host.finish();
    }
}

/// what the helper has yet to be told
#[derive(Default)]
struct Pending(VecDeque<ToFiles>);

impl Pending {
    fn first(drag: bool) -> Self {
        Self(VecDeque::from([ToFiles::Drag(drag), ToFiles::Connect]))
    }
}

impl child::Pending for Pending {
    type Message = ToFiles;

    fn next(&mut self) -> Option<ToFiles> {
        self.0.pop_front()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        process::Command,
        sync::mpsc,
        time::{Duration, Instant},
    };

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
        let mut host = FilesHost::new(command, report);
        host.host.set_pauses(pauses.0, pauses.1);
        (host, rx)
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
        host.set_drag(true);
        host.set_drag(true);
        next(&mut host, &events);
        assert!(host.status().transfers[0].is_running());
        host.cancel(7);

        let started = Instant::now();
        host.set_drag(false);
        let state = host.status().transfers[0].state.clone();
        assert!(matches!(state, TransferState::Cancelled { .. }));
        assert_eq!(next(&mut host, &events), (1, true));
        host.finish();
        assert!(started.elapsed() < GRACE, "not killed");
        assert!(events.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(host.status().problem, None);
    }

    #[test]
    fn it_runs_for_either_switch() {
        // says what it was told, as the reason of a problem
        let script = r#"while read -r line; do
            line=$(echo "$line" | tr -d '"')
            echo "{\"Problem\":\"$line\"}"
        done"#;
        let (mut host, events) = host(script.to_owned());
        let told = |host: &mut FilesHost| {
            next(host, &events);
            host.problem.clone().unwrap()
        };
        host.set_clipboard(true);
        assert!(!host.status().enabled, "only what is said about dragging");
        assert_eq!(told(&mut host), "{Drag:false}");
        assert_eq!(told(&mut host), "Connect");
        host.set_drag(true);
        assert!(host.status().enabled);
        assert_eq!(told(&mut host), "{Drag:true}");
        host.set_clipboard(false);
        host.set_drag(true);
        host.set_clipboard(true);
        host.set_drag(false);
        assert_eq!(told(&mut host), "{Drag:false}", "nothing else was told");
        assert!(host.host.is_running());
        host.set_clipboard(false);
        assert_eq!(next(&mut host, &events), (1, true));
        host.finish();
    }

    #[test]
    fn it_is_replaced_when_it_has_to_look_again() {
        let (mut host, events) = host(format!("read first; echo '{}'; cat >&2", copying()));
        host.restart();
        assert!(!host.host.is_running(), "it is not needed");
        host.set_drag(true);
        next(&mut host, &events);
        host.restart();
        let state = host.status().transfers[0].state.clone();
        assert!(matches!(state, TransferState::Cancelled { .. }));
        // the first one has to end before
        while !host.status().transfers.iter().any(Transfer::is_running) {
            next(&mut host, &events);
        }
        assert_eq!(host.host.last_id(), 2);
        assert_eq!(host.status().problem, None);
    }

    #[test]
    fn it_is_started_again_if_it_crashes() {
        let (mut host, events) = host(format!("echo '{}'; exit 3", copying()));
        host.set_drag(true);
        for id in 1..=3 {
            // the pause, which may be longer than needed
            while host.host.last_id() < id {
                next(&mut host, &events);
            }
            assert_eq!(next(&mut host, &events), (id, false));
            assert_eq!(next(&mut host, &events), (id, true));
            let state = host.status().transfers[0].state.clone();
            assert!(matches!(state, TransferState::Failed { .. }), "{state:?}");
            assert!(host.status().problem.is_some());
        }
        host.set_drag(false);
        // whatever is still on its way starts nothing
        while let Ok((id, event)) = events.recv_timeout(Duration::from_millis(300)) {
            host.event(id, event);
        }
        assert!(!host.host.is_running());
    }

    #[test]
    fn one_that_does_not_end_is_killed() {
        let (mut host, events) = host(format!("echo '{}'; exec sleep 30", copying()));
        host.set_drag(true);
        next(&mut host, &events);
        let started = Instant::now();
        host.finish();
        let elapsed = started.elapsed();
        assert!(elapsed >= GRACE, "{elapsed:?}");
        assert!(elapsed < GRACE + Duration::from_secs(3), "{elapsed:?}");
    }
}
