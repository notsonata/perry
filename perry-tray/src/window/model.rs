//! What the window knows and what follows from it, without drawing anything.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use device_names::Names;
use lan_mouse_ipc::{
    ClientConfig, ClientHandle, ClientState, ClipboardStatus, FrontendEvent, FrontendRequest,
    IncomingSettings, LastSync, Position, SyncResult, SyncTarget,
};
use perry_tray::{
    control::{Page, Service, Status, ToApp, ToWindow, Trouble},
    state::approval_description,
};

use super::{address::Address, settings::InputSettings};

/// decides the wording and which settings there are
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Mac,
    Windows,
}

impl Os {
    pub const THIS: Self = if cfg!(windows) {
        Self::Windows
    } else {
        Self::Mac
    };
}

/// what the window wants to have done
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    App(ToApp),
    Service(FrontendRequest),
    Copy(String),
    /// wait (not for long) until what was sent to the service is written
    Flush,
}

/// what the service said since it was connected
#[derive(Debug, Default)]
pub struct Remote {
    /// `None` until it has sent the list
    pub devices: Option<BTreeMap<ClientHandle, Device>>,
    pub names: Names,
    /// the service has told the names, so it is of a version that can change them
    pub can_rename: bool,
    /// the service has told which devices are allowed
    knows_allowed: bool,
    pub clipboard: Option<ClipboardStatus>,
    pub input: InputSettings,
    /// what became of each [`Model::sync`], `None` until the service has said it
    syncs: BTreeMap<(u64, ClientHandle), Option<SyncResult>>,
    /// the last sync since the service started, whoever asked for it
    pub last_sync: Option<LastSync>,
}

impl Remote {
    pub fn name(&self, device: &Device) -> String {
        let fingerprint = device.state.fingerprint.as_deref();
        fingerprint.map_or_else(|| device.address().name(), |fp| self.names.of(fp))
    }

    /// (name, fingerprint), in the order shown
    pub fn allowed(&self) -> Option<BTreeSet<(String, String)>> {
        let fingerprints = self.names.typed.keys();
        let allowed = fingerprints.map(|fp| (self.names.of(fp), fp.clone()));
        self.knows_allowed.then(|| allowed.collect())
    }
}

#[derive(Clone, Debug)]
pub struct Device {
    pub config: ClientConfig,
    pub state: ClientState,
}

/// host name, addresses and side; not what the service finds out, such as who is active
pub type Identity = (Address, Position);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Off,
    LookingUp,
    AddressNotFound,
    NotConnected,
    Connecting,
    Connected,
}

impl Device {
    pub fn address(&self) -> Address {
        let mut ips = self.config.fix_ips.clone();
        // the service keeps them in no particular order
        ips.sort();
        Address {
            hostname: self.config.hostname.clone().filter(|h| !h.is_empty()),
            ips,
        }
    }

    /// What makes it this device and not another one that got the same handle.
    pub fn identity(&self) -> Identity {
        (self.address(), self.config.pos)
    }

    pub fn connection(&self) -> Connection {
        let state = &self.state;
        match state.active_addr {
            _ if !state.active => Connection::Off,
            Some(_) if state.alive => Connection::Connected,
            Some(_) => Connection::Connecting,
            None if !state.ips.is_empty() => Connection::NotConnected,
            None if state.resolving => Connection::LookingUp,
            None => Connection::AddressNotFound,
        }
    }
}

/// Whether the pages that need the service can be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Ready,
    /// on its way
    Wait(&'static str),
    Stopped,
    NeedsPermission,
    Failed,
}

/// The one thing that is wrong, the most important first.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub text: String,
    pub fix: Fix,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    App(&'static str, ToApp),
    ShowLogs,
    /// nothing to do about it
    Dismiss,
}

#[derive(Debug)]
pub struct Model {
    pub os: Os,
    pub page: Page,
    pub status: Option<Status>,
    /// `None` while there is no connection
    remote: Option<Remote>,
    /// asked the service for a new device, which is to be set up like this
    adding: Option<(Address, Position)>,
    /// fingerprints that were answered, until the app has taken them off its list
    answered: HashSet<String>,
    /// a problem only the window knows about
    notice: Option<String>,
}

impl Model {
    pub fn new(os: Os) -> Self {
        Self {
            os,
            page: Page::default(),
            status: None,
            remote: None,
            adding: None,
            answered: HashSet::new(),
            notice: None,
        }
    }

    /// Returns whether the window has to come to the front.
    pub fn app(&mut self, message: ToWindow) -> bool {
        match message {
            ToWindow::Status(status) => {
                self.answered.retain(|fp| status.pending.contains(fp));
                self.status = Some(*status);
                false
            }
            ToWindow::Show(page) => {
                self.page = page.unwrap_or(self.page);
                true
            }
        }
    }

    pub fn connected(&mut self) {
        self.disconnected();
        self.remote = Some(Remote::default());
    }

    /// Handles mean nothing on the next connection, so nothing is kept.
    pub fn disconnected(&mut self) {
        self.remote = None;
        self.answered.clear();
        if self.adding.take().is_some() {
            self.notice = Some("Perry was stopped before the device was added.".to_owned());
        }
    }

    pub fn is_connected(&self) -> bool {
        self.remote.is_some()
    }

    pub fn event(&mut self, event: FrontendEvent, now: Instant, out: &mut Vec<Effect>) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        match event {
            FrontendEvent::Enumerate(clients) => {
                let device = |(handle, config, state)| (handle, Device { config, state });
                remote.devices = Some(clients.into_iter().map(device).collect());
            }
            FrontendEvent::Created(handle, config, state) => {
                let new = config == ClientConfig::default() && !state.active;
                let device = Device { config, state };
                remote
                    .devices
                    .get_or_insert_default()
                    .insert(handle, device);
                // others may add devices as well, but not empty ones at the same time
                if let Some((address, position)) = self.adding.take_if(|_| new) {
                    out.extend(address_requests(handle, &Address::default(), &address));
                    out.push(Effect::Service(FrontendRequest::UpdatePosition(
                        handle, position,
                    )));
                    out.push(Effect::Service(FrontendRequest::Activate(handle, true)));
                }
            }
            FrontendEvent::State(handle, config, state) => {
                let device = Device { config, state };
                remote
                    .devices
                    .get_or_insert_default()
                    .insert(handle, device);
            }
            FrontendEvent::Deleted(handle) | FrontendEvent::NoSuchClient(handle) => {
                remote.devices.get_or_insert_default().remove(&handle);
            }
            FrontendEvent::AuthorizedUpdated(keys) => {
                remote.names.typed = keys;
                remote.knows_allowed = true;
            }
            FrontendEvent::PublicKeyFingerprint(fp) => remote.names.own_fingerprint = Some(fp),
            FrontendEvent::DeviceNames {
                own,
                computer,
                given,
            } => {
                remote.names.own = own;
                remote.names.computer = computer;
                remote.names.given = given;
                remote.can_rename = true;
            }
            FrontendEvent::ClipboardStatus(status) => remote.clipboard = Some(status),
            FrontendEvent::Incoming(settings) => remote.input.received(settings, now),
            FrontendEvent::IncomingSynced { id, client, result } => {
                // others may sync as well
                if let Some(waiting) = remote.syncs.get_mut(&(id, client)) {
                    *waiting = Some(result);
                }
            }
            FrontendEvent::LastSync(sync) => remote.last_sync = Some(sync),
            FrontendEvent::Error(error) => {
                remote.input.refused();
                self.notice = Some(error);
            }
            // the app's business; it puts new devices on its list of pending ones
            FrontendEvent::PortChanged(..)
            | FrontendEvent::CaptureStatus(_)
            | FrontendEvent::EmulationStatus(_)
            | FrontendEvent::Controlling(_)
            | FrontendEvent::DeviceConnected { .. }
            | FrontendEvent::DeviceEntered { .. }
            | FrontendEvent::IncomingDisconnected(_)
            | FrontendEvent::ConnectionAttempt { .. }
            // for the helpers
            | FrontendEvent::FilesPeers(_)
            | FrontendEvent::MediaPeers(_)
            | FrontendEvent::DragAtEdge { .. }
            | FrontendEvent::DragArrived { .. }
            | FrontendEvent::DragCancelled { .. } => {}
        }
    }

    /// Send edited input settings if it is time to. Returns how long it is until then.
    pub fn send_settings(&mut self, now: Instant, out: &mut Vec<Effect>) -> Option<Duration> {
        let input = &mut self.remote.as_mut()?.input;
        if let Some(settings) = input.take_due(now) {
            out.push(Effect::Service(FrontendRequest::SetIncoming(settings)));
        }
        input.due().map(|due| due - now)
    }

    /// Before the app ends or restarts the service, it gets what was edited a moment ago, and
    /// the message is held back until that is written.
    pub fn in_order(&mut self, now: Instant, effects: Vec<Effect>) -> Vec<Effect> {
        let ends = |e: &Effect| matches!(e, Effect::App(m) if m.ends_service());
        let Some(first) = effects.iter().position(ends) else {
            return effects;
        };
        let mut ordered = effects;
        let mut before = Vec::new();
        self.closing(now, &mut before);
        before.push(Effect::Flush);
        ordered.splice(first..first, before);
        ordered
    }

    /// what was edited and not sent yet, which must not get lost when the window closes
    pub fn closing(&mut self, now: Instant, out: &mut Vec<Effect>) {
        let remote = self.remote.as_mut();
        if let Some(settings) = remote.and_then(|r| r.input.take_unsent(now)) {
            out.push(Effect::Service(FrontendRequest::SetIncoming(settings)));
        }
    }

    /// Have these devices use the input settings shown, also what was edited a moment ago.
    /// Returns the number to ask [`Self::take_synced`] with, or `None` if there is nothing
    /// to send yet.
    pub fn sync(
        &mut self,
        targets: Vec<SyncTarget>,
        now: Instant,
        out: &mut Vec<Effect>,
    ) -> Option<u64> {
        let settings = self.remote.as_ref()?.input.get()?.clone();
        // different from those of other frontends
        let id = SystemTime::now().duration_since(UNIX_EPOCH);
        let id = id.map_or(0, |d| d.as_nanos() as u64);
        self.closing(now, out);
        if let Some(remote) = &mut self.remote {
            let waiting = targets.iter().map(|t| ((id, t.client), None));
            remote.syncs.extend(waiting);
        }
        let request = FrontendRequest::SyncIncoming {
            id,
            settings,
            targets,
        };
        out.push(Effect::Service(request));
        Some(id)
    }

    /// `None` if the connection it was asked over is gone, and so will be the answer;
    /// `Some(None)` while it is not answered. The result is only given once.
    pub fn take_synced(&mut self, id: u64, client: ClientHandle) -> Option<Option<SyncResult>> {
        let syncs = &mut self.remote.as_mut()?.syncs;
        let result = syncs.get(&(id, client)).copied()?;
        if result.is_some() {
            syncs.remove(&(id, client));
        }
        Some(result)
    }

    /// The answer to this one is no longer awaited, and will be dropped if it comes.
    pub fn forget_sync(&mut self, id: u64, client: ClientHandle) {
        if let Some(remote) = &mut self.remote {
            remote.syncs.remove(&(id, client));
        }
    }

    /// Nobody asks for what became of a sync any more, and what comes is not wanted.
    pub fn forget_syncs(&mut self) {
        if let Some(remote) = &mut self.remote {
            remote.syncs.clear();
        }
    }

    pub fn service(&self) -> Option<&Service> {
        self.status.as_ref().map(|s| &s.service)
    }

    /// what is wrong with a service that does answer
    pub fn trouble(&self) -> Option<&Trouble> {
        let status = self.status.as_ref()?;
        let answers = matches!(status.service, Service::Running | Service::Foreign);
        status.trouble.as_ref().filter(|_| answers)
    }

    /// whether it is worth connecting to it
    pub fn service_may_run(&self) -> bool {
        // it may also run while a permission is missing
        let service = self.service();
        matches!(
            service,
            Some(Service::Running | Service::Foreign | Service::NeedsPermission)
        )
    }

    pub fn availability(&self) -> Availability {
        let answered = self.remote.as_ref().is_some_and(|r| r.devices.is_some());
        match self.service() {
            None => Availability::Wait("Loading…"),
            Some(_) if answered && self.service_may_run() => Availability::Ready,
            Some(Service::Running | Service::Foreign) => Availability::Wait("Connecting…"),
            Some(Service::Starting) => Availability::Wait("Perry is starting…"),
            Some(Service::Stopped) => Availability::Stopped,
            Some(Service::NeedsPermission) => Availability::NeedsPermission,
            Some(Service::Failed(_)) => Availability::Failed,
        }
    }

    /// the service's data, if it is running and can be changed
    pub fn ready(&self) -> Option<&Remote> {
        let ready = self.availability() == Availability::Ready;
        self.remote.as_ref().filter(|_| ready)
    }

    pub fn edit_input(&mut self, settings: IncomingSettings, now: Instant) {
        if let Some(remote) = &mut self.remote {
            remote.input.edit(settings, now);
        }
    }

    /// devices waiting for approval that were not answered yet
    pub fn pending(&self) -> Vec<String> {
        let pending = self.status.iter().flat_map(|s| &s.pending);
        let open = pending.filter(|fp| !self.answered.contains(*fp));
        open.cloned().collect()
    }

    pub fn name(&self, device: &Device) -> String {
        let remote = self.remote.as_ref();
        remote.map_or_else(|| device.address().name(), |r| r.name(device))
    }

    /// Call this computer so on all devices.
    pub fn rename(&self, name: &str, out: &mut Vec<Effect>) {
        let computer = self.remote.as_ref().and_then(|r| r.names.own_computer());
        let name = (computer.as_deref() != Some(name)).then(|| name.to_owned());
        out.push(Effect::Service(FrontendRequest::SetName(name)));
    }

    pub fn allow(&mut self, fingerprint: &str, out: &mut Vec<Effect>) {
        // it has a name already
        let name = approval_description(SystemTime::now());
        self.answered.insert(fingerprint.to_owned());
        let request = FrontendRequest::AuthorizeKey(name, fingerprint.to_owned());
        out.push(Effect::Service(request));
    }

    pub fn ignore(&mut self, fingerprint: &str, out: &mut Vec<Effect>) {
        self.answered.insert(fingerprint.to_owned());
        out.push(Effect::App(ToApp::IgnoreDevice(fingerprint.to_owned())));
    }

    /// The service first creates an empty device, see [`FrontendEvent::Created`] above.
    pub fn add_device(&mut self, address: Address, position: Position, out: &mut Vec<Effect>) {
        self.adding = Some((address, position));
        out.push(Effect::Service(FrontendRequest::Create));
    }

    pub fn change_address(&self, handle: ClientHandle, new: &Address, out: &mut Vec<Effect>) {
        let devices = self.ready().and_then(|r| r.devices.as_ref());
        if let Some(device) = devices.and_then(|d| d.get(&handle)) {
            out.extend(address_requests(handle, &device.address(), new));
        }
    }

    /// the device that is on at this side; the service turns it off for another one
    fn device_at(&self, position: Position) -> Option<ClientHandle> {
        let devices = self.ready()?.devices.as_ref()?;
        let mut at = devices
            .iter()
            .filter(|(_, d)| d.state.active && d.config.pos == position);
        at.next().map(|(handle, _)| *handle)
    }

    pub fn is_free(&self, position: Position) -> bool {
        self.device_at(position).is_none()
    }

    /// Use this device, at this side. The one that is there takes its place, if it had one.
    pub fn place(&self, handle: ClientHandle, position: Position, out: &mut Vec<Effect>) {
        let devices = self.ready().and_then(|r| r.devices.as_ref());
        let Some(device) = devices.and_then(|d| d.get(&handle)) else {
            return;
        };
        let (active, from) = (device.state.active, device.config.pos);
        let other = self.device_at(position).filter(|other| *other != handle);
        let mut send = |request| out.push(Effect::Service(request));
        if from != position {
            send(FrontendRequest::UpdatePosition(handle, position));
        }
        if !active {
            send(FrontendRequest::Activate(handle, true));
        } else if let Some(other) = other {
            // the service has turned it off
            send(FrontendRequest::UpdatePosition(other, from));
            send(FrontendRequest::Activate(other, true));
        }
    }

    /// Use this device or not. It comes back where it was, or where nothing is.
    pub fn switch(&self, handle: ClientHandle, on: bool, out: &mut Vec<Effect>) {
        let devices = self.ready().and_then(|r| r.devices.as_ref());
        let was = devices.and_then(|d| d.get(&handle)).map(|d| d.config.pos);
        let order = [
            Position::Right,
            Position::Left,
            Position::Top,
            Position::Bottom,
        ];
        let mut free = was.into_iter().chain(order).filter(|p| self.is_free(*p));
        match free.next().or(was) {
            Some(position) if on => self.place(handle, position, out),
            _ => out.push(Effect::Service(FrontendRequest::Activate(handle, on))),
        }
    }

    pub fn problem(&self) -> Option<Problem> {
        let problem = |text: &str, fix| {
            let text = text.to_owned();
            Some(Problem { text, fix })
        };
        if let Some(status) = &self.status {
            if let Some(permissions) = status.permissions {
                // sending input is granted along with Accessibility
                if !permissions.accessibility || !permissions.post_event {
                    let text = "Perry needs the Accessibility permission to share the mouse and \
                                keyboard.";
                    return problem(text, Fix::App("Grant…", ToApp::GrantAccessibility));
                }
                if !permissions.input_monitoring {
                    let text = "Perry needs the Input Monitoring permission to read this Mac’s \
                                keyboard and mouse.";
                    return problem(text, Fix::App("Grant…", ToApp::GrantInputMonitoring));
                }
            }
            if let Service::Failed(error) = &status.service {
                let text = format!("Perry isn’t working: {error}. Restarting it may help.");
                return problem(&text, Fix::ShowLogs);
            }
            if let Some(error) = &status.error {
                return problem(error, Fix::ShowLogs);
            }
        }
        let notice = self.notice.as_deref()?;
        problem(notice, Fix::Dismiss)
    }

    pub fn dismiss(&mut self) {
        self.notice = None;
    }
}

/// Only what is different: each request is written to the config file.
fn address_requests(handle: ClientHandle, old: &Address, new: &Address) -> Vec<Effect> {
    let mut out = Vec::new();
    if new.hostname != old.hostname {
        let request = FrontendRequest::UpdateHostname(handle, new.hostname.clone());
        out.push(Effect::Service(request));
    }
    if new.ips != old.ips {
        let request = FrontendRequest::UpdateFixIps(handle, new.ips.clone());
        out.push(Effect::Service(request));
    }
    out
}
