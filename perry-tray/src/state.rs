//! What the tray knows about the daemon, built from IPC events and the daemon
//! supervisor.

use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use lan_mouse_ipc::{
    ClientConfig, ClientHandle, ClientState, ClipboardStatus, FrontendEvent, Status,
};

use crate::permissions::Permissions;

/// "Launch at login", where the platform offers it
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoginItem {
    /// Perry will be started at the next login
    pub enabled: bool,
    /// registered, but the user has to allow it in System Settings
    pub needs_approval: bool,
}

/// "Allow input on UAC prompts" (Windows): the helper service of ADR 0002
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UacHelper {
    /// the service is registered
    pub installed: bool,
    pub running: bool,
}

/// The daemon process, as seen by the supervisor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Process {
    /// the supervisor has not reported yet
    #[default]
    Pending,
    /// a child spawned by the tray is running
    Spawned,
    /// a daemon somebody else started is in use; the tray never stops it
    Adopted,
    /// the child spawned by the tray exited
    Exited {
        /// `None` if the child was terminated by a signal
        code: Option<i32>,
        retry_in: Duration,
    },
    /// the daemon binary could not be started
    SpawnFailed { error: String, retry_in: Duration },
    /// the tray stopped its daemon and starts none until Accessibility is
    /// granted again
    Suspended,
}

impl Process {
    /// whether the daemon is the tray's own responsibility
    pub fn owned(&self) -> bool {
        matches!(
            self,
            Process::Spawned
                | Process::Exited { .. }
                | Process::SpawnFailed { .. }
                | Process::Suspended
        )
    }
}

/// The IPC connection to the daemon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    #[default]
    Connecting,
    Connected,
    Lost,
}

/// The daemon state shown in the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonStatus {
    Starting,
    Running,
    Adopted,
    Unreachable,
    Exited {
        code: Option<i32>,
        retry_in: Duration,
    },
    SpawnFailed {
        retry_in: Duration,
    },
    Suspended,
}

impl fmt::Display for DaemonStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DaemonStatus::Starting => f.write_str("starting"),
            DaemonStatus::Running => f.write_str("running"),
            DaemonStatus::Adopted => f.write_str("running (adopted)"),
            DaemonStatus::Unreachable => f.write_str("unreachable"),
            DaemonStatus::Exited { code, retry_in } => {
                match code {
                    Some(code) => write!(f, "exited with code {code}")?,
                    None => f.write_str("terminated by a signal")?,
                }
                write!(f, ", restarting in {} s", retry_in.as_secs())
            }
            DaemonStatus::SpawnFailed { retry_in } => {
                write!(f, "failed to start, retrying in {} s", retry_in.as_secs())
            }
            DaemonStatus::Suspended => f.write_str("stopped until Accessibility is granted"),
        }
    }
}

/// What [`State::attention`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    None,
    /// would need attention if it lasted: see [`crate::icon::Settle`]
    Settling,
    Now,
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub config: ClientConfig,
    pub state: ClientState,
}

impl Peer {
    /// hostname, else the first IP address
    pub fn name(&self) -> String {
        self.config
            .hostname
            .clone()
            .filter(|h| !h.is_empty())
            .or_else(|| self.config.fix_ips.first().map(ToString::to_string))
            .or_else(|| self.state.ips.iter().min().map(ToString::to_string))
            .unwrap_or_else(|| "Unnamed peer".to_owned())
    }
}

#[derive(Debug, Default)]
pub struct State {
    process: Process,
    link: Link,
    /// id of the current or last IPC connection
    session: u64,
    capture: Option<Status>,
    emulation: Option<Status>,
    /// this computer's keyboard and mouse control another computer
    controlling: bool,
    /// `None` until the daemon has reported it
    clipboard: Option<ClipboardStatus>,
    peers: BTreeMap<ClientHandle, Peer>,
    fingerprint: Option<String>,
    /// fingerprints waiting for approval, oldest first
    pending: Vec<String>,
    /// fingerprints the user chose to ignore for the lifetime of the tray
    ignored: HashSet<String>,
    error: Option<String>,
    /// `None` where the system has no such permissions (Windows)
    permissions: Option<Permissions>,
    /// `None` hides "Launch at login"
    login_item: Option<LoginItem>,
    /// `None` hides "Allow input on UAC prompts"
    uac_helper: Option<UacHelper>,
    /// installing or removing the helper is asked about or under way
    uac_helper_busy: bool,
    /// whether Perry runs from an app bundle it can reopen
    relaunchable: bool,
}

impl State {
    pub fn apply(&mut self, event: FrontendEvent) {
        match event {
            FrontendEvent::Created(handle, config, state)
            | FrontendEvent::State(handle, config, state) => {
                self.peers.insert(handle, Peer { config, state });
            }
            FrontendEvent::Deleted(handle) | FrontendEvent::NoSuchClient(handle) => {
                self.peers.remove(&handle);
            }
            // the complete list: anything not in it is gone
            FrontendEvent::Enumerate(clients) => {
                self.peers = clients
                    .into_iter()
                    .map(|(handle, config, state)| (handle, Peer { config, state }))
                    .collect();
            }
            FrontendEvent::CaptureStatus(status) => self.capture = Some(status),
            FrontendEvent::EmulationStatus(status) => self.emulation = Some(status),
            FrontendEvent::Controlling(controlling) => self.controlling = controlling,
            FrontendEvent::ClipboardStatus(status) => self.clipboard = Some(status),
            // for the settings window
            FrontendEvent::Incoming(_) => {}
            FrontendEvent::PublicKeyFingerprint(fp) => self.fingerprint = Some(fp),
            // the peer keeps retrying, so the same fingerprint arrives repeatedly
            FrontendEvent::ConnectionAttempt { fingerprint } => {
                if !self.ignored.contains(&fingerprint) && !self.pending.contains(&fingerprint) {
                    self.pending.push(fingerprint);
                }
            }
            FrontendEvent::AuthorizedUpdated(keys) => {
                self.pending.retain(|fp| !keys.contains_key(fp));
            }
            FrontendEvent::PortChanged(_, Some(error)) => {
                self.error = Some(format!("could not change port: {error}"));
            }
            FrontendEvent::Error(error) => self.error = Some(error),
            FrontendEvent::PortChanged(_, None)
            | FrontendEvent::DeviceConnected { .. }
            | FrontendEvent::DeviceEntered { .. }
            | FrontendEvent::IncomingDisconnected(_) => {}
        }
    }

    pub fn set_process(&mut self, process: Process) {
        // a fresh child is "starting", not "unreachable"; an existing
        // connection is left alone because the reader may have been faster
        if process == Process::Spawned && self.link == Link::Lost {
            self.link = Link::Connecting;
        }
        self.process = process;
    }

    /// a new IPC connection; `session` is different for each one
    pub fn connected(&mut self, session: u64) {
        self.session = session;
        self.link = Link::Connected;
        self.error = None;
    }

    /// Forget everything the daemon told us: handles are meaningless across
    /// connections and the daemon sends the full state again on connect.
    pub fn disconnected(&mut self) {
        self.link = Link::Lost;
        self.capture = None;
        self.emulation = None;
        self.controlling = false;
        self.clipboard = None;
        self.peers.clear();
        self.fingerprint = None;
        self.pending.clear();
    }

    pub fn session(&self) -> u64 {
        self.session
    }

    /// whether `session` is the live connection
    pub fn is_current(&self, session: u64) -> bool {
        self.link == Link::Connected && self.session == session
    }

    /// Whether an approval asked for during `session` may still be sent: the
    /// daemon behind it must be the same one and still be waiting.
    pub fn can_approve(&self, session: u64, fingerprint: &str) -> bool {
        self.is_current(session) && self.pending.iter().any(|fp| fp == fingerprint)
    }

    /// the user allowed this fingerprint
    pub fn approve(&mut self, fingerprint: &str) {
        self.pending.retain(|fp| fp != fingerprint);
    }

    /// the user ignored this fingerprint
    pub fn ignore(&mut self, fingerprint: &str) {
        self.approve(fingerprint);
        self.ignored.insert(fingerprint.to_owned());
    }

    pub fn set_error(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
    }

    pub fn clear_error(&mut self) {
        self.error = None;
    }

    /// returns what was known before
    pub fn set_permissions(&mut self, permissions: Permissions) -> Option<Permissions> {
        self.permissions.replace(permissions)
    }

    pub fn permissions(&self) -> Option<Permissions> {
        self.permissions
    }

    pub fn set_login_item(&mut self, login_item: Option<LoginItem>) {
        self.login_item = login_item;
    }

    pub fn login_item(&self) -> Option<LoginItem> {
        self.login_item
    }

    pub fn set_uac_helper(&mut self, uac_helper: Option<UacHelper>) {
        self.uac_helper = uac_helper;
    }

    pub fn uac_helper(&self) -> Option<UacHelper> {
        self.uac_helper
    }

    pub fn set_uac_helper_busy(&mut self, busy: bool) {
        self.uac_helper_busy = busy;
    }

    pub fn uac_helper_busy(&self) -> bool {
        self.uac_helper_busy
    }

    pub fn set_relaunchable(&mut self, relaunchable: bool) {
        self.relaunchable = relaunchable;
    }

    pub fn relaunchable(&self) -> bool {
        self.relaunchable
    }

    pub fn daemon_status(&self) -> DaemonStatus {
        match (&self.process, self.link) {
            (Process::Suspended, _) => DaemonStatus::Suspended,
            (&Process::Exited { code, retry_in }, _) => DaemonStatus::Exited { code, retry_in },
            (&Process::SpawnFailed { retry_in, .. }, _) => DaemonStatus::SpawnFailed { retry_in },
            (Process::Adopted, Link::Connected) => DaemonStatus::Adopted,
            (_, Link::Connected) => DaemonStatus::Running,
            (_, Link::Connecting) => DaemonStatus::Starting,
            (_, Link::Lost) => DaemonStatus::Unreachable,
        }
    }

    /// the most relevant error message, if any
    pub fn error(&self) -> Option<&str> {
        match &self.process {
            Process::SpawnFailed { error, .. } => Some(error),
            _ => self.error.as_deref(),
        }
    }

    pub fn process(&self) -> &Process {
        &self.process
    }

    pub fn capture(&self) -> Option<Status> {
        self.capture
    }

    pub fn emulation(&self) -> Option<Status> {
        self.emulation
    }

    /// whether this computer's keyboard and mouse currently control another one
    pub fn controlling(&self) -> bool {
        self.controlling
    }

    /// whether clipboard text is shared with the peers
    pub fn clipboard(&self) -> Option<ClipboardStatus> {
        self.clipboard
    }

    /// Whether something needs the user's attention, and whether it may just be
    /// the daemon starting or restarting.
    pub fn attention(&self) -> Attention {
        let missing = self
            .permissions
            .is_some_and(|p| !(p.accessibility && p.input_monitoring && p.post_event));
        let failed = matches!(
            self.process,
            Process::Exited { .. } | Process::SpawnFailed { .. } | Process::Suspended
        );
        if missing || failed {
            return Attention::Now;
        }
        // A new daemon is not reachable yet, and reports "disabled" until its
        // backends are up. That is normal for a moment, not a failure.
        let settling = match self.link {
            Link::Connecting => false,
            Link::Lost => true,
            Link::Connected => {
                self.capture == Some(Status::Disabled) || self.emulation == Some(Status::Disabled)
            }
        };
        if settling {
            Attention::Settling
        } else {
            Attention::None
        }
    }

    pub fn peers(&self) -> impl Iterator<Item = (ClientHandle, &Peer)> {
        self.peers.iter().map(|(h, p)| (*h, p))
    }

    pub fn peer(&self, handle: ClientHandle) -> Option<&Peer> {
        self.peers.get(&handle)
    }

    pub fn fingerprint(&self) -> Option<&str> {
        self.fingerprint.as_deref()
    }

    pub fn pending(&self) -> &[String] {
        &self.pending
    }
}

/// first four bytes of a `aa:bb:..` fingerprint
pub fn short_fingerprint(fingerprint: &str) -> String {
    fingerprint.split(':').take(4).collect::<Vec<_>>().join(":")
}

/// description stored next to an approved fingerprint in `config.toml`
pub fn approval_description(now: SystemTime) -> String {
    let days = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0);
    let (year, month, day) = civil_from_days(days as i64);
    format!("approved via Perry {year:04}-{month:02}-{day:02}")
}

/// (year, month, day) in UTC from days since 1970-01-01
/// (Howard Hinnant's `civil_from_days`)
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use lan_mouse_ipc::Position;

    use super::*;

    fn config(host: &str, pos: Position) -> ClientConfig {
        ClientConfig {
            hostname: Some(host.to_owned()),
            pos,
            ..Default::default()
        }
    }

    fn active(active: bool) -> ClientState {
        ClientState {
            active,
            ..Default::default()
        }
    }

    fn names(state: &State) -> Vec<(ClientHandle, String)> {
        state.peers().map(|(h, p)| (h, p.name())).collect()
    }

    fn attempt(fp: &str) -> FrontendEvent {
        FrontendEvent::ConnectionAttempt {
            fingerprint: fp.to_owned(),
        }
    }

    #[test]
    fn created_state_deleted() {
        let mut state = State::default();
        state.apply(FrontendEvent::Created(
            0,
            config("pc", Position::Left),
            active(false),
        ));
        assert_eq!(names(&state), [(0, "pc".to_owned())]);
        assert!(!state.peer(0).unwrap().state.active);

        state.apply(FrontendEvent::State(
            0,
            config("pc", Position::Right),
            active(true),
        ));
        let peer = state.peer(0).unwrap();
        assert!(peer.state.active);
        assert_eq!(peer.config.pos, Position::Right);

        state.apply(FrontendEvent::Deleted(0));
        assert!(names(&state).is_empty());
    }

    #[test]
    fn config_reload_recreates_handles() {
        let mut state = State::default();
        let left = config("a", Position::Left);
        let right = config("b", Position::Right);
        state.apply(FrontendEvent::Enumerate(vec![
            (0, left.clone(), active(true)),
            (1, right.clone(), active(false)),
        ]));

        // what `Service::handle_config_change` emits, with reused handles
        state.apply(FrontendEvent::Deleted(0));
        state.apply(FrontendEvent::Deleted(1));
        state.apply(FrontendEvent::Created(1, left.clone(), active(true)));
        state.apply(FrontendEvent::Created(2, right.clone(), active(false)));
        state.apply(FrontendEvent::Enumerate(vec![
            (1, left, active(true)),
            (2, right, active(false)),
        ]));
        assert_eq!(names(&state), [(1, "a".to_owned()), (2, "b".to_owned())]);

        // an enumeration alone also drops stale handles
        state.apply(FrontendEvent::Enumerate(vec![]));
        assert!(names(&state).is_empty());
    }

    #[test]
    fn connection_attempts_are_deduplicated() {
        let mut state = State::default();
        state.apply(attempt("aa"));
        state.apply(attempt("aa"));
        state.apply(attempt("bb"));
        assert_eq!(state.pending(), ["aa", "bb"]);
    }

    #[test]
    fn approval_removes_pending() {
        let mut state = State::default();
        state.apply(attempt("aa"));
        state.apply(attempt("bb"));

        state.approve("aa");
        assert_eq!(state.pending(), ["bb"]);

        // authorized elsewhere (CLI, config file)
        let keys = HashMap::from([("bb".to_owned(), "pc".to_owned())]);
        state.apply(FrontendEvent::AuthorizedUpdated(keys));
        assert!(state.pending().is_empty());
    }

    #[test]
    fn ignored_fingerprint_stays_hidden() {
        let mut state = State::default();
        state.apply(attempt("aa"));
        state.ignore("aa");
        assert!(state.pending().is_empty());

        state.apply(attempt("aa"));
        state.disconnected();
        state.connected(1);
        state.apply(attempt("aa"));
        assert!(state.pending().is_empty());
    }

    #[test]
    fn status_transitions_of_a_spawned_daemon() {
        let mut state = State::default();
        assert_eq!(state.daemon_status(), DaemonStatus::Starting);
        state.set_process(Process::Spawned);
        assert_eq!(state.daemon_status(), DaemonStatus::Starting);
        state.connected(1);
        assert_eq!(state.daemon_status(), DaemonStatus::Running);

        state.apply(FrontendEvent::CaptureStatus(Status::Enabled));
        state.apply(FrontendEvent::EmulationStatus(Status::Disabled));
        assert_eq!(state.capture(), Some(Status::Enabled));
        assert_eq!(state.emulation(), Some(Status::Disabled));

        state.disconnected();
        assert_eq!(state.daemon_status(), DaemonStatus::Unreachable);
        assert_eq!(state.capture(), None);
        assert_eq!(state.emulation(), None);

        state.set_process(Process::Exited {
            code: Some(1),
            retry_in: Duration::from_secs(2),
        });
        assert_eq!(
            state.daemon_status().to_string(),
            "exited with code 1, restarting in 2 s"
        );

        state.set_process(Process::Spawned);
        assert_eq!(state.daemon_status(), DaemonStatus::Starting);
        state.connected(1);
        assert_eq!(state.daemon_status(), DaemonStatus::Running);
    }

    #[test]
    fn adopted_status_in_either_order() {
        let mut state = State::default();
        state.connected(1);
        state.set_process(Process::Adopted);
        assert_eq!(state.daemon_status(), DaemonStatus::Adopted);
        assert!(!state.process().owned());
    }

    #[test]
    fn spawn_failure_surfaces_the_error() {
        let mut state = State::default();
        state.set_process(Process::SpawnFailed {
            error: "no such file".to_owned(),
            retry_in: Duration::from_secs(4),
        });
        assert_eq!(state.error(), Some("no such file"));
        assert_eq!(
            state.daemon_status().to_string(),
            "failed to start, retrying in 4 s"
        );
    }

    #[test]
    fn a_suspended_daemon_says_why() {
        let mut state = State::default();
        state.connected(1);
        // even while the connection to the killed daemon is not yet gone
        state.set_process(Process::Suspended);
        assert_eq!(state.daemon_status(), DaemonStatus::Suspended);
        state.disconnected();
        assert_eq!(
            state.daemon_status().to_string(),
            "stopped until Accessibility is granted"
        );
        state.set_process(Process::Spawned);
        assert_eq!(state.daemon_status(), DaemonStatus::Starting);
    }

    #[test]
    fn reconnecting_clears_old_errors() {
        let mut state = State::default();
        state.apply(FrontendEvent::PortChanged(4242, Some("in use".to_owned())));
        assert_eq!(state.error(), Some("could not change port: in use"));
        state.connected(1);
        assert_eq!(state.error(), None);
    }

    #[test]
    fn peer_name_falls_back_to_ip() {
        let mut peer = Peer {
            config: ClientConfig::default(),
            state: ClientState::default(),
        };
        assert_eq!(peer.name(), "Unnamed peer");
        peer.state.ips.insert("10.0.0.2".parse().unwrap());
        assert_eq!(peer.name(), "10.0.0.2");
        peer.config.fix_ips = vec!["192.168.1.20".parse().unwrap()];
        assert_eq!(peer.name(), "192.168.1.20");
        peer.config.hostname = Some("pc".to_owned());
        assert_eq!(peer.name(), "pc");
    }

    #[test]
    fn fingerprint_helpers() {
        assert_eq!(short_fingerprint("aa:bb:cc:dd:ee:ff"), "aa:bb:cc:dd");
        let at = |secs| approval_description(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(at(0), "approved via Perry 1970-01-01");
        assert_eq!(at(951_782_400), "approved via Perry 2000-02-29");
        assert_eq!(at(1_796_601_600), "approved via Perry 2026-12-07");
    }

    #[test]
    fn approval_is_bound_to_its_session() {
        let mut state = State::default();
        state.connected(1);
        state.apply(attempt("aa"));
        assert!(state.can_approve(1, "aa"));
        assert!(!state.can_approve(1, "bb"), "never asked");

        // the daemon is replaced while the dialog is open
        state.disconnected();
        assert!(!state.can_approve(1, "aa"));
        state.connected(2);
        assert!(!state.can_approve(1, "aa"));
        // the peer retries against the new daemon: the old answer stays void
        state.apply(attempt("aa"));
        assert!(!state.can_approve(1, "aa"));
        assert!(state.can_approve(2, "aa"));
    }

    #[test]
    fn approval_needs_a_pending_request() {
        let mut state = State::default();
        state.connected(1);
        state.apply(attempt("aa"));
        // authorized elsewhere while the dialog is open
        let keys = HashMap::from([("aa".to_owned(), "pc".to_owned())]);
        state.apply(FrontendEvent::AuthorizedUpdated(keys));
        assert!(!state.can_approve(1, "aa"));
    }

    #[test]
    fn only_the_live_connection_is_current() {
        let mut state = State::default();
        assert!(!state.is_current(0));
        state.connected(1);
        assert!(state.is_current(1));
        state.disconnected();
        assert!(!state.is_current(1));
        state.connected(2);
        assert!(!state.is_current(1));
        assert_eq!(state.session(), 2);
    }
}
