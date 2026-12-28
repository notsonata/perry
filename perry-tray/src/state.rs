//! What the tray knows about the daemon, built from IPC events and the daemon
//! supervisor.

use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, SocketAddr},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use device_names::Names;
use lan_mouse_ipc::{
    ClientConfig, ClientHandle, ClientState, ClipboardStatus, FrontendEvent, Status,
};

use crate::{control, permissions::Permissions, settings::Settings};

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
    /// the user stopped the daemon, and only the user starts it again
    Stopped,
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
                | Process::Stopped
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

/// How Perry is doing, for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    Running,
    Starting,
    /// by the user
    Stopped,
    /// the missing macOS permission
    Needs(&'static str),
    /// why
    Failing(&'static str),
}

/// What is known about connections to other devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    /// this computer's keyboard and mouse control the named device, or one of several
    Controlling(Option<String>),
    Connected(Vec<String>),
    Nobody,
}

/// a connection that another device made to this one
#[derive(Debug)]
struct Incoming {
    fingerprint: String,
    /// The service only reports the end of a connection that was used to control this
    /// computer, so any other may be long gone.
    entered: bool,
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
    /// hostname, else the first IP address: for a device nobody has connected to yet
    fn address(&self) -> String {
        self.config
            .hostname
            .clone()
            .filter(|h| !h.is_empty())
            .or_else(|| self.config.fix_ips.first().map(ToString::to_string))
            .or_else(|| self.state.ips.iter().min().map(ToString::to_string))
            .unwrap_or_else(|| "Unnamed device".to_owned())
    }

    fn has_ip(&self, ip: IpAddr) -> bool {
        let (config, state) = (&self.config, &self.state);
        let mut ips = config
            .fix_ips
            .iter()
            .chain(&state.dns_ips)
            .chain(&state.ips);
        ips.any(|other| other.to_canonical() == ip)
    }
}

/// what the helpers do, for the window
#[derive(Default)]
pub struct Shared {
    pub firewall: Option<control::Firewall>,
    pub files: Option<control::Files>,
    pub sound: Option<control::Sound>,
    pub camera: Option<control::Camera>,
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
    incoming: BTreeMap<SocketAddr, Incoming>,
    /// Whether `incoming` is complete: the service does not repeat connections that
    /// were made before the tray connected to it.
    incoming_complete: bool,
    /// a child was spawned since the last IPC connection
    fresh: bool,
    names: Names,
    /// fingerprints waiting for approval, oldest first
    pending: Vec<String>,
    /// fingerprints the user chose to ignore for the lifetime of the tray
    ignored: HashSet<String>,
    error: Option<String>,
    sound: control::Sound,
    camera: control::Camera,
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
            FrontendEvent::Incoming(_)
            | FrontendEvent::IncomingSynced { .. }
            | FrontendEvent::LastSync(_)
            // for the helpers
            | FrontendEvent::FilesPeers(_)
            | FrontendEvent::MediaPeers(_)
            | FrontendEvent::DragAtEdge { .. }
            | FrontendEvent::DragArrived { .. }
            | FrontendEvent::DragCancelled { .. } => {}
            FrontendEvent::PublicKeyFingerprint(fp) => self.names.own_fingerprint = Some(fp),
            FrontendEvent::DeviceNames {
                own,
                computer,
                given,
            } => {
                self.names.own = own;
                self.names.computer = computer;
                self.names.given = given;
            }
            // the peer keeps retrying, so the same fingerprint arrives repeatedly
            FrontendEvent::ConnectionAttempt { fingerprint } => {
                if !self.ignored.contains(&fingerprint) && !self.pending.contains(&fingerprint) {
                    self.pending.push(fingerprint);
                }
            }
            FrontendEvent::AuthorizedUpdated(keys) => {
                self.pending.retain(|fp| !keys.contains_key(fp));
                self.names.typed = keys;
            }
            FrontendEvent::PortChanged(_, Some(error)) => {
                self.error = Some(format!("could not change port: {error}"));
            }
            FrontendEvent::Error(error) => self.error = Some(error),
            FrontendEvent::PortChanged(_, None) => {}
            FrontendEvent::DeviceConnected { addr, fingerprint } => {
                // a device that connects anew has given up its unused connection
                self.incoming
                    .retain(|_, i| i.entered || i.fingerprint != fingerprint);
                let incoming = Incoming {
                    fingerprint,
                    entered: false,
                };
                self.incoming.insert(addr, incoming);
            }
            FrontendEvent::DeviceEntered {
                addr, fingerprint, ..
            } => {
                let incoming = Incoming {
                    fingerprint,
                    entered: true,
                };
                self.incoming.insert(addr, incoming);
            }
            FrontendEvent::IncomingDisconnected(addr) => {
                self.incoming.remove(&addr);
            }
        }
    }

    pub fn set_process(&mut self, process: Process) {
        // a fresh child is "starting", not "unreachable"; an existing
        // connection is left alone because the reader may have been faster
        if process == Process::Spawned && self.link == Link::Lost {
            self.link = Link::Connecting;
        }
        if process == Process::Spawned {
            self.fresh = true;
            self.incoming_complete |= self.link == Link::Connected;
        }
        self.process = process;
    }

    /// a new IPC connection; `session` is different for each one
    pub fn connected(&mut self, session: u64) {
        self.session = session;
        self.link = Link::Connected;
        self.incoming_complete = std::mem::take(&mut self.fresh);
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
        self.incoming.clear();
        self.incoming_complete = false;
        self.names = Names::default();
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

    /// `settled`: see [`crate::icon::Settle`]. Until then, what may just be the service
    /// starting is taken for that.
    pub fn health(&self, settled: bool) -> Health {
        const ENDED: &str = "it ended unexpectedly";
        const UNSTARTABLE: &str = "its service cannot be started";
        let missing = self.permissions.and_then(|p| p.missing());
        match (&self.process, missing) {
            (Process::Stopped, _) => return Health::Stopped,
            (_, Some(permission)) => return Health::Needs(permission),
            (Process::Suspended, _) => return Health::Failing("stopped for safety"),
            (Process::Exited { .. }, _) => return Health::Failing(ENDED),
            (Process::SpawnFailed { .. }, _) => return Health::Failing(UNSTARTABLE),
            _ => {}
        }
        let disabled = Some(Status::Disabled);
        let problem = match self.link {
            Link::Connecting => return Health::Starting,
            Link::Lost => "its service does not answer",
            Link::Connected => match (self.capture, self.emulation) {
                (None, _) | (_, None) => return Health::Starting,
                (capture, emulation) if capture == disabled && emulation == disabled => {
                    "it cannot use the mouse and keyboard"
                }
                (capture, _) if capture == disabled => "it cannot read the mouse and keyboard",
                (_, emulation) if emulation == disabled => "other devices cannot control this one",
                _ => return Health::Running,
            },
        };
        if settled {
            Health::Failing(problem)
        } else {
            Health::Starting
        }
    }

    /// the service as the settings window sees it
    pub fn service(&self, settled: bool) -> control::Service {
        use control::Service;

        match (&self.process, self.health(settled)) {
            (Process::Adopted, _) => Service::Foreign,
            (Process::Suspended, _) | (_, Health::Needs(_)) => Service::NeedsPermission,
            (_, Health::Stopped) => Service::Stopped,
            // the window hears from the service itself whether it can do its work
            (Process::Spawned | Process::Pending, _) if self.link == Link::Connected => {
                Service::Running
            }
            (_, Health::Running) => Service::Running,
            (_, Health::Starting) => Service::Starting,
            (_, Health::Failing(reason)) => Service::Failed(reason.to_owned()),
        }
    }

    fn trouble(&self, settled: bool) -> Option<control::Trouble> {
        use control::{Service, Trouble};

        let answers = matches!(self.service(settled), Service::Running | Service::Foreign);
        match self.health(settled) {
            Health::Starting if answers => Some(Trouble::Starting),
            Health::Failing(reason) if answers => Some(Trouble::Failing(reason.to_owned())),
            _ => None,
        }
    }

    /// everything the settings window has to be told
    pub fn window_status(
        &self,
        settled: bool,
        settings: &Settings,
        shared: Shared,
        service_log: &Path,
        app_log: &Path,
    ) -> control::Status {
        control::Status {
            service: self.service(settled),
            trouble: self.trouble(settled),
            detailed_logs: settings.detailed_logs,
            launch_at_login: self.login_item.map(|item| control::LaunchAtLogin {
                enabled: item.enabled,
                needs_approval: item.needs_approval,
            }),
            uac_helper: self.uac_helper.map(|helper| control::UacHelper {
                installed: helper.installed,
                running: helper.running,
                busy: self.uac_helper_busy,
            }),
            firewall: shared.firewall,
            permissions: self.permissions,
            pending: self.pending.clone(),
            error: self.error().map(str::to_owned),
            files: shared.files,
            sound: shared.sound,
            camera: shared.camera,
            service_log: service_log.to_owned(),
            app_log: app_log.to_owned(),
        }
    }

    pub fn set_sound(&mut self, sound: control::Sound) {
        self.sound = sound;
    }

    pub fn sound(&self) -> &control::Sound {
        &self.sound
    }

    pub fn set_camera(&mut self, camera: control::Camera) {
        self.camera = camera;
    }

    pub fn camera(&self) -> &control::Camera {
        &self.camera
    }

    /// `None` if it cannot be told
    pub fn connection(&self) -> Option<Connection> {
        if self.link != Link::Connected || self.process == Process::Stopped {
            return None;
        }
        if self.controlling {
            // the service does not say which one
            let mut active = self.peers.values().filter(|p| p.state.active);
            let name = match (active.next(), active.next()) {
                (Some(peer), None) => Some(self.peer_name(peer)),
                _ => None,
            };
            return Some(Connection::Controlling(name));
        }
        let mut names: Vec<String> = Vec::new();
        let outgoing = self
            .peers
            .values()
            .filter(|p| p.state.active_addr.is_some());
        let incoming = self.incoming.iter().filter(|(_, i)| i.entered);
        for name in outgoing
            .map(|p| self.peer_name(p))
            .chain(incoming.map(|(addr, i)| self.incoming_name(addr, i)))
        {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if !names.is_empty() {
            Some(Connection::Connected(names))
        } else if self.incoming_complete && self.incoming.is_empty() {
            Some(Connection::Nobody)
        } else {
            None
        }
    }

    fn incoming_name(&self, addr: &SocketAddr, incoming: &Incoming) -> String {
        let ip = addr.ip().to_canonical();
        let mut peers = self.peers.values();
        // not yet known to be that device, but surely the same one
        if let Some(peer) = peers.find(|p| p.state.fingerprint.is_none() && p.has_ip(ip)) {
            return peer.address();
        }
        self.name_of(&incoming.fingerprint)
    }

    /// what the device with this fingerprint is called
    pub fn name_of(&self, fingerprint: &str) -> String {
        self.names.of(fingerprint)
    }

    pub fn peer_name(&self, peer: &Peer) -> String {
        let fingerprint = peer.state.fingerprint.as_deref();
        fingerprint.map_or_else(|| peer.address(), |fp| self.name_of(fp))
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
        if self.process == Process::Stopped {
            return Attention::None;
        }
        let missing = self.permissions.is_some_and(|p| p.missing().is_some());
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

    /// whether the service has told about itself, which it does after the list of peers
    pub fn synced(&self) -> bool {
        self.link == Link::Connected && self.capture.is_some() && self.emulation.is_some()
    }

    pub fn peer(&self, handle: ClientHandle) -> Option<&Peer> {
        self.peers.get(&handle)
    }

    pub fn pending(&self) -> &[String] {
        &self.pending
    }
}

/// A fingerprint in two lines, which are easier to compare than one. The user knows it as the
/// security code.
pub fn two_lines(fingerprint: &str) -> String {
    let parts: Vec<_> = fingerprint.split(':').collect();
    let (a, b) = parts.split_at(parts.len().div_ceil(2));
    [a.join(":"), b.join(":")].join("\n").trim_end().to_owned()
}

/// description stored next to an approved fingerprint in `config.toml`
pub fn approval_description(now: SystemTime) -> String {
    let days = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0);
    let (year, month, day) = civil_from_days(days as i64);
    device_names::approval_description(&format!("{year:04}-{month:02}-{day:02}"))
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
    use crate::control::Service;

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
        state
            .peers()
            .map(|(h, p)| (h, state.peer_name(p)))
            .collect()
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

    /// what the service reports about itself on connect
    fn report(state: &mut State, capture: Status, emulation: Status) {
        state.apply(FrontendEvent::CaptureStatus(capture));
        state.apply(FrontendEvent::EmulationStatus(emulation));
    }

    #[test]
    fn health_of_a_spawned_daemon() {
        let mut state = State::default();
        assert_eq!(state.health(true), Health::Starting);
        state.set_process(Process::Spawned);
        assert_eq!(state.health(true), Health::Starting);
        state.connected(1);
        assert_eq!(state.health(true), Health::Starting, "nothing reported");
        assert_eq!(state.service(true), Service::Running);

        // until the backends are up
        report(&mut state, Status::Disabled, Status::Disabled);
        assert_eq!(state.health(false), Health::Starting);
        assert!(matches!(state.health(true), Health::Failing(_)));
        report(&mut state, Status::Enabled, Status::Enabled);
        assert_eq!(state.health(false), Health::Running);

        state.disconnected();
        assert_eq!(state.health(false), Health::Starting);
        assert_eq!(state.service(false), Service::Starting);
        assert!(matches!(state.health(true), Health::Failing(_)));
        assert!(matches!(state.service(true), Service::Failed(_)));
        assert_eq!(state.capture(), None);
        assert_eq!(state.emulation(), None);

        state.set_process(Process::Exited {
            code: Some(1),
            retry_in: Duration::from_secs(2),
        });
        assert!(matches!(state.health(false), Health::Failing(_)));
        assert!(matches!(state.service(false), Service::Failed(_)));
        state.set_process(Process::Spawned);
        assert_eq!(state.health(true), Health::Starting);
    }

    #[test]
    fn an_adopted_daemon_is_foreign_in_either_order() {
        let mut state = State::default();
        state.connected(1);
        state.set_process(Process::Adopted);
        assert_eq!(state.service(false), Service::Foreign);
        assert!(!state.process().owned());
        state.disconnected();
        assert_eq!(state.service(false), Service::Foreign);
    }

    #[test]
    fn spawn_failure_surfaces_the_error() {
        let mut state = State::default();
        state.set_process(Process::SpawnFailed {
            error: "no such file".to_owned(),
            retry_in: Duration::from_secs(4),
        });
        assert_eq!(state.error(), Some("no such file"));
        assert!(matches!(state.health(false), Health::Failing(_)));
    }

    const NOTHING_GRANTED: Permissions = Permissions {
        accessibility: false,
        input_monitoring: false,
        post_event: false,
    };

    #[test]
    fn a_suspended_daemon_says_why() {
        let mut state = State::default();
        state.connected(1);
        // even while the connection to the killed daemon is not yet gone
        state.set_permissions(NOTHING_GRANTED);
        state.set_process(Process::Suspended);
        assert_eq!(state.health(false), Health::Needs("Accessibility"));
        assert_eq!(state.service(false), Service::NeedsPermission);
    }

    #[test]
    fn stopped_wins_over_everything_else() {
        let mut state = State::default();
        state.connected(1);
        state.set_permissions(NOTHING_GRANTED);
        state.set_process(Process::Stopped);
        for _ in 0..2 {
            assert_eq!(state.health(true), Health::Stopped);
            assert_eq!(state.service(true), Service::Stopped);
            assert_eq!(state.connection(), None);
            state.disconnected();
        }
    }

    fn named_peer(state: &mut State, handle: ClientHandle, host: &str, connected: bool) {
        let client = ClientState {
            active: true,
            active_addr: connected.then(|| "10.0.0.2:4242".parse().unwrap()),
            ips: HashSet::from(["10.0.0.2".parse().unwrap()]),
            ..Default::default()
        };
        state.apply(FrontendEvent::State(
            handle,
            config(host, Position::Left),
            client,
        ));
    }

    fn spawned() -> State {
        let mut state = State::default();
        state.set_process(Process::Spawned);
        state.connected(1);
        state
    }

    fn connected_to(names: &[&str]) -> Option<Connection> {
        let names = names.iter().map(|n| (*n).to_owned()).collect();
        Some(Connection::Connected(names))
    }

    #[test]
    fn outgoing_connections_and_control() {
        let mut state = spawned();
        assert_eq!(state.connection(), Some(Connection::Nobody));
        named_peer(&mut state, 1, "pc", false);
        assert_eq!(state.connection(), Some(Connection::Nobody));
        named_peer(&mut state, 1, "pc", true);
        assert_eq!(state.connection(), connected_to(&["pc"]));

        state.apply(FrontendEvent::Controlling(true));
        let pc = Connection::Controlling(Some("pc".to_owned()));
        assert_eq!(state.connection(), Some(pc));
        // which of the two is not known
        named_peer(&mut state, 2, "laptop", false);
        assert_eq!(state.connection(), Some(Connection::Controlling(None)));

        state.disconnected();
        assert_eq!(state.connection(), None);
    }

    fn incoming(entered: bool, addr: &str, fingerprint: &str) -> FrontendEvent {
        let addr = addr.parse().unwrap();
        let fingerprint = fingerprint.to_owned();
        if entered {
            FrontendEvent::DeviceEntered {
                fingerprint,
                addr,
                pos: Position::Left,
            }
        } else {
            FrontendEvent::DeviceConnected { addr, fingerprint }
        }
    }

    #[test]
    fn incoming_connections_are_only_claimed_while_they_are_certain() {
        let mut state = spawned();
        state.apply(incoming(false, "10.0.0.2:50000", "aa"));
        assert_eq!(state.connection(), None, "its end would not be reported");
        state.apply(incoming(true, "10.0.0.2:50000", "aa"));
        let unnamed = device_names::unnamed("aa");
        assert_eq!(state.connection(), connected_to(&[&unnamed]));
        let mut keys = HashMap::from([("aa".to_owned(), "desk".to_owned())]);
        state.apply(FrontendEvent::AuthorizedUpdated(keys.clone()));
        assert_eq!(state.connection(), connected_to(&["desk"]));
        keys.insert("aa".to_owned(), approval_description(UNIX_EPOCH));
        state.apply(FrontendEvent::AuthorizedUpdated(keys));
        assert_eq!(state.connection(), connected_to(&[&unnamed]));
        // recognized by its address, and only named once
        named_peer(&mut state, 1, "pc", true);
        assert_eq!(state.connection(), connected_to(&["pc"]));
        // also when it is known to be this device
        let mut peer = state.peer(1).unwrap().clone();
        peer.state.fingerprint = Some("aa".to_owned());
        state.apply(FrontendEvent::State(1, peer.config, peer.state));
        assert_eq!(state.connection(), connected_to(&[&unnamed]));
        state.apply(FrontendEvent::DeviceNames {
            own: None,
            computer: None,
            given: HashMap::from([("aa".to_owned(), "Studio".to_owned())]),
        });
        assert_eq!(state.connection(), connected_to(&["Studio"]));

        named_peer(&mut state, 1, "pc", false);
        let gone = "10.0.0.2:50000".parse().unwrap();
        state.apply(FrontendEvent::IncomingDisconnected(gone));
        assert_eq!(state.connection(), Some(Connection::Nobody));

        // a reconnect replaces the connection that was never used
        state.apply(incoming(false, "10.0.0.2:50001", "aa"));
        state.apply(incoming(false, "10.0.0.2:50002", "aa"));
        state.apply(incoming(true, "10.0.0.2:50002", "aa"));
        let gone = "10.0.0.2:50002".parse().unwrap();
        state.apply(FrontendEvent::IncomingDisconnected(gone));
        assert_eq!(state.connection(), Some(Connection::Nobody));
    }

    #[test]
    fn earlier_connections_of_a_running_service_are_unknown() {
        let mut state = State::default();
        state.set_process(Process::Adopted);
        state.connected(1);
        assert_eq!(state.connection(), None);

        // our own one, but connected to again
        let mut state = spawned();
        state.disconnected();
        state.connected(2);
        assert_eq!(state.connection(), None);
        // a new one starts from nothing, whichever is seen first
        state.disconnected();
        state.connected(3);
        state.set_process(Process::Spawned);
        assert_eq!(state.connection(), Some(Connection::Nobody));
    }

    #[test]
    fn the_window_is_told_what_only_the_app_knows() {
        let mut state = spawned();
        report(&mut state, Status::Enabled, Status::Enabled);
        state.apply(attempt("aa"));
        state.set_uac_helper(Some(UacHelper {
            installed: true,
            running: false,
        }));
        state.set_uac_helper_busy(true);
        state.set_error("boom");
        let settings = Settings {
            detailed_logs: true,
            ..Default::default()
        };
        let status = state.window_status(
            false,
            &settings,
            Shared::default(),
            Path::new("s"),
            Path::new("a"),
        );
        let expected = control::Status {
            service: Service::Running,
            trouble: None,
            detailed_logs: true,
            launch_at_login: None,
            uac_helper: Some(control::UacHelper {
                installed: true,
                running: false,
                busy: true,
            }),
            firewall: None,
            permissions: None,
            pending: vec!["aa".to_owned()],
            error: Some("boom".to_owned()),
            files: None,
            sound: None,
            camera: None,
            service_log: "s".into(),
            app_log: "a".into(),
        };
        assert_eq!(status, expected);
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
    fn a_device_nobody_has_connected_to_is_called_by_its_address() {
        let mut peer = Peer {
            config: ClientConfig::default(),
            state: ClientState::default(),
        };
        assert_eq!(peer.address(), "Unnamed device");
        peer.state.ips.insert("10.0.0.2".parse().unwrap());
        assert_eq!(peer.address(), "10.0.0.2");
        peer.config.fix_ips = vec!["192.168.1.20".parse().unwrap()];
        assert_eq!(peer.address(), "192.168.1.20");
        peer.config.hostname = Some("pc".to_owned());
        assert_eq!(peer.address(), "pc");
    }

    #[test]
    fn codes_in_two_lines() {
        assert_eq!(two_lines("aa:bb:cc:dd"), "aa:bb\ncc:dd");
        assert_eq!(two_lines("aa:bb:cc"), "aa:bb\ncc");
        assert_eq!(two_lines("aa"), "aa");
    }

    #[test]
    fn approvals_have_a_date() {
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
