use crate::{
    capture::{Capture, CaptureType, ICaptureEvent},
    client::ClientManager,
    clipboard::Clipboard,
    config::{Config, ConfigClient, Reload},
    connect::{Connector, LanMouseConnection},
    crypto,
    device_names::link_clients,
    dns::{DnsEvent, DnsResolver},
    emulation::{Emulation, EmulationEvent, FileHelper},
    files::target::CANCEL,
    helpers::Helpers,
    listen::{LanMouseListener, ListenerCreationError},
    redial::Redial,
    settings_sync::{Received, SettingsSync, SyncEvent, is_same_device},
    shared_layout::{self, Arrangement},
};
use ::device_names::{self, Names};
use futures::StreamExt;
use lan_mouse_ipc::{
    AsyncFrontendListener, ClientConfig, ClientHandle, ClientState, FrontendEvent, FrontendRequest,
    HelperPeer, IncomingSettings, IpcError, IpcListenerCreationError, LastSync, Position, Status,
    SyncResult,
    layout::{self, Layout},
};
use local_channel::mpsc::{Receiver, channel};
use log;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{process::Command, signal, sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error(transparent)]
    IpcListen(#[from] IpcListenerCreationError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    ListenError(#[from] ListenerCreationError),
    #[error("failed to load certificate: `{0}`")]
    Certificate(#[from] crypto::Error),
}

pub struct Service {
    /// configuration
    config: Config,
    /// input capture
    capture: Capture,
    /// input emulation
    emulation: Emulation,
    /// dns resolver
    resolver: DnsResolver,
    /// frontend listener
    frontend_listener: AsyncFrontendListener,
    /// authorized public key sha256 fingerprints
    authorized_keys: Arc<RwLock<HashMap<String, String>>>,
    /// (outgoing) client information
    client_manager: ClientManager,
    /// current port
    port: u16,
    /// the public key fingerprint for (D)TLS
    public_key_fingerprint: String,
    /// notify for pending frontend events
    frontend_event_pending: Notify,
    /// frontend events queued for sending
    pending_frontend_events: VecDeque<FrontendEvent>,
    /// status of input capture (enabled / disabled)
    capture_status: Status,
    /// status of input emulation (enabled / disabled)
    emulation_status: Status,
    /// the client this computer's keyboard and mouse currently control
    controlling: Option<ClientHandle>,
    /// keep track of registered connections to avoid duplicate barriers
    incoming_conns: HashSet<SocketAddr>,
    /// map from capture handle to connection info
    incoming_conn_info: HashMap<ClientHandle, Incoming>,
    next_trigger_handle: u64,
    /// fingerprints of peers that outgoing connections refused
    refused_peers: Receiver<String>,
    /// shares clipboard text with the peers
    clipboard: Clipboard,
    /// gives the peers the input settings of this computer, and takes theirs
    settings_sync: SettingsSync,
    sync_events: Receiver<SyncEvent>,
    last_sync: Option<LastSync>,
    /// the last one that was sent, with the number of the request: its devices answer one
    /// by one, and settings may be received in between
    last_sent: Option<(u64, LastSync)>,
    connector: Connector,
    /// when to save what was found out about the devices
    remember_at: Option<Instant>,
    /// what this computer is called in the settings of its system
    computer: Option<String>,
    redial: Redial,
    /// the clients the pointer goes to directly from here, and at which edge
    neighbours: BTreeMap<ClientHandle, Position>,
    /// a device brought dragged files, and the drag goes on here
    dragging: bool,
    capture_window_id: Arc<Mutex<Option<input_capture::WindowIdentifier>>>,
    emulation_window_id: Arc<Mutex<Option<input_emulation::WindowIdentifier>>>,
    /// triggered once the frontend reported its window id (or that it has none);
    /// a token instead of `Notify` so the signal is not lost if it arrives early
    notify_window_id: Option<CancellationToken>,
}

/// Found out about several devices at once, it is saved once. Nothing is lost if it is not
/// saved at all: it would be found out again.
const REMEMBER: Duration = Duration::from_secs(1);
/// how long to wait for a config file that the user is editing
const REMEMBER_AGAIN: Duration = Duration::from_secs(10);

/// what a device is called before it is known which one it is
fn client_address(config: &ClientConfig) -> String {
    let hostname = config.hostname.clone().filter(|h| !h.is_empty());
    let ip = || config.fix_ips.iter().min().map(ToString::to_string);
    hostname
        .or_else(ip)
        .unwrap_or_else(|| "Unnamed device".to_owned())
}

#[derive(Debug)]
struct Incoming {
    fingerprint: String,
    addr: SocketAddr,
    pos: Position,
}

/// how long to wait for the frontend to report its window identifier
/// before starting input capture / emulation without one
const WINDOW_ID_TIMEOUT: Duration = Duration::from_secs(5);

/// `None` if there is no portal backend that could make use of the identifier
fn to_emulation_window_id(
    handle: Option<lan_mouse_ipc::WindowIdentifier>,
) -> Option<input_emulation::WindowIdentifier> {
    #[cfg(any(libei_emulation, rdp_emulation))]
    return handle.map(|handle| match handle {
        lan_mouse_ipc::WindowIdentifier::Wayland(handle) => {
            input_emulation::WindowIdentifier::Wayland(handle)
        }
        lan_mouse_ipc::WindowIdentifier::X11(xid) => {
            input_emulation::WindowIdentifier::X11(xid.into())
        }
    });
    #[cfg(not(any(libei_emulation, rdp_emulation)))]
    handle.and(None)
}

/// `None` if there is no portal backend that could make use of the identifier
fn to_capture_window_id(
    handle: Option<lan_mouse_ipc::WindowIdentifier>,
) -> Option<input_capture::WindowIdentifier> {
    #[cfg(libei_capture)]
    return handle.map(|handle| match handle {
        lan_mouse_ipc::WindowIdentifier::Wayland(handle) => {
            input_capture::WindowIdentifier::Wayland(handle)
        }
        lan_mouse_ipc::WindowIdentifier::X11(xid) => {
            input_capture::WindowIdentifier::X11(xid.into())
        }
    });
    #[cfg(not(libei_capture))]
    handle.and(None)
}

impl Service {
    pub async fn new(config: Config) -> Result<Self, ServiceError> {
        let client_manager = ClientManager::default();
        for client in config.clients() {
            client_manager.add_with_config(client);
        }

        // load certificate
        let cert = crypto::load_or_generate_key_and_cert(config.cert_path())?;
        let public_key_fingerprint = crypto::certificate_fingerprint(&cert);

        // create frontend communication adapter, exit if already running
        let frontend_listener = AsyncFrontendListener::new().await?;

        let authorized_keys = Arc::new(RwLock::new(config.authorized_fingerprints()));
        let clipboard = Clipboard::new(
            authorized_keys.clone(),
            config.clipboard(),
            clipboard_sync::system(),
        );
        let (settings_sync, sync_events) = SettingsSync::new(authorized_keys.clone());
        let computer = device_names::computer();
        settings_sync
            .names()
            .set_own(config.name().or_else(|| computer.clone()));
        settings_sync.names().set_given(config.device_names());
        // listener + connection
        let listener = LanMouseListener::new(
            config.port(),
            cert.clone(),
            authorized_keys.clone(),
            clipboard.clone(),
            settings_sync.clone(),
        )
        .await?;
        let (refused_tx, refused_peers) = channel();
        let conn = LanMouseConnection::new(
            cert.clone(),
            client_manager.clone(),
            authorized_keys.clone(),
            refused_tx,
            clipboard.clone(),
            settings_sync.clone(),
        );
        let connector = conn.connector();

        // input capture + emulation
        let capture_backend = config.capture_backend().map(|b| b.into());
        let capture_window_id = Arc::new(Mutex::new(None));
        let emulation_window_id = Arc::new(Mutex::new(None));
        let notify_window_id = config.wait_for_window().then(CancellationToken::new);
        if let Some(startup) = notify_window_id.clone() {
            // fallback in case the frontend never reports a window id (e.g. it crashed)
            tokio::task::spawn_local(async move {
                tokio::select! {
                    _ = startup.cancelled() => {}
                    _ = tokio::time::sleep(WINDOW_ID_TIMEOUT) => {
                        log::warn!("no window identifier received after {WINDOW_ID_TIMEOUT:?}, starting without");
                        startup.cancel();
                    }
                }
            });
        }
        let capture = Capture::new(
            capture_backend,
            conn,
            config.release_bind(),
            Arc::clone(&capture_window_id),
            notify_window_id.clone(),
        );
        let emulation_backend = config.emulation_backend().map(|b| b.into());
        let files = settings_sync.files().clone();
        let emulation = Emulation::new(
            emulation_backend,
            listener,
            config.incoming(),
            files,
            Arc::clone(&emulation_window_id),
            notify_window_id.clone(),
        );

        // create dns resolver
        let resolver = DnsResolver::new()?;

        let port = config.port();
        let service = Self {
            config,
            capture,
            emulation,
            frontend_listener,
            resolver,
            authorized_keys,
            public_key_fingerprint,
            client_manager,
            frontend_event_pending: Default::default(),
            port,
            pending_frontend_events: Default::default(),
            capture_status: Default::default(),
            emulation_status: Default::default(),
            controlling: None,
            incoming_conn_info: Default::default(),
            incoming_conns: Default::default(),
            next_trigger_handle: 0,
            refused_peers,
            clipboard,
            settings_sync,
            sync_events,
            last_sync: None,
            last_sent: None,
            connector,
            remember_at: None,
            computer,
            redial: Redial::new(),
            neighbours: Default::default(),
            dragging: false,
            capture_window_id,
            emulation_window_id,
            notify_window_id,
        };
        Ok(service)
    }

    pub async fn run(&mut self) -> Result<(), ServiceError> {
        self.use_configured();

        // Created once: a fresh `ctrl_c()` per iteration has no listener while
        // a branch is being handled, so a SIGINT arriving then would be lost.
        let ctrl_c = signal::ctrl_c();
        tokio::pin!(ctrl_c);
        let files = self.settings_sync.files().clone();
        let media = self.settings_sync.media().clone();
        #[cfg(windows)]
        let close_requested = crate::close_request::listen()?;
        // other systems send signals
        #[cfg(not(windows))]
        let close_requested = CancellationToken::new();
        loop {
            tokio::select! {
                request = self.frontend_listener.next() => self.handle_frontend_request(request),
                _ = self.frontend_event_pending.notified() => self.handle_frontend_pending().await,
                event = self.emulation.event() => self.handle_emulation_event(event),
                event = self.capture.event() => self.handle_capture_event(event),
                event = self.resolver.event() => self.handle_resolver_event(event),
                Some(fingerprint) = self.refused_peers.recv() => {
                    self.notify_frontend(FrontendEvent::ConnectionAttempt { fingerprint });
                }
                Some(event) = self.sync_events.recv() => self.handle_sync_event(event),
                _ = files.changed() => self.notify_files_peers(),
                _ = media.changed() => self.notify_media_peers(),
                _ = self.clipboard.status_changed() => self.notify_clipboard(),
                Some(()) = until(self.remember_at) => self.remember(),
                Some(()) = until(self.redial.at()) => {
                    self.redial.dial(&self.connector, &self.authorized_keys).await;
                }
                reload = self.config.changed() => match reload {
                    Ok(Reload::Changed) => self.handle_config_change(),
                    Ok(Reload::Invalid(message)) => {
                        self.notify_frontend(FrontendEvent::Error(message))
                    }
                    Err(e) => log::warn!("config watcher: {e}"),
                },
                r = &mut ctrl_c => break r.expect("failed to wait for CTRL+C"),
                _ = close_requested.cancelled() => {
                    log::info!("asked to exit by the system");
                    break;
                }
            }
        }

        if self.remember_at.is_some() {
            self.remember();
        }
        log::info!("terminating service ...");
        self.end_drag().await;
        log::debug!("terminating capture ...");
        self.capture.terminate().await;
        log::debug!("terminating emulation ...");
        self.emulation.terminate().await;
        log::debug!("terminating dns resolver ...");
        self.resolver.terminate().await;

        Ok(())
    }

    /// The end of the emulation releases all buttons. Nothing must be dropped by that.
    async fn end_drag(&mut self) {
        if !self.dragging {
            return;
        }
        self.emulation.cancel_drag();
        let end = Instant::now() + CANCEL + CANCEL / 2;
        while self.dragging {
            tokio::select! {
                event = self.emulation.event() => self.handle_emulation_event(event),
                request = self.frontend_listener.next() => {
                    if let Some(Ok(FrontendRequest::DragEnded { drag })) = request {
                        self.emulation.file_helper(FileHelper::Ended(drag));
                    }
                }
                _ = tokio::time::sleep_until(end) => break,
            }
            self.handle_frontend_pending().await;
        }
    }

    fn handle_frontend_request(&mut self, request: Option<Result<FrontendRequest, IpcError>>) {
        let request = match request.expect("frontend listener closed") {
            Ok(r) => r,
            Err(e) => return log::error!("error receiving request: {e}"),
        };
        match request {
            FrontendRequest::Activate(handle, active) => {
                self.set_client_active(handle, active);
                self.arranged();
            }
            FrontendRequest::Arrange(devices) => {
                self.arrange(devices.into_iter().collect());
                self.arranged();
            }
            FrontendRequest::AuthorizeKey(desc, fp) => {
                self.add_authorized_key(desc, fp);
                self.save_config();
                self.introduce();
            }
            FrontendRequest::ChangePort(port) => self.change_port(port),
            FrontendRequest::Create => {
                self.add_client();
                self.save_config();
            }
            FrontendRequest::Delete(handle) => {
                self.remove_client(handle);
                self.arrange(self.client_manager.layout());
                self.arranged();
            }
            FrontendRequest::EnableCapture => self.capture.reenable(),
            FrontendRequest::EnableEmulation => self.emulation.reenable(),
            FrontendRequest::Enumerate() => self.enumerate(),
            FrontendRequest::UpdateFixIps(handle, fix_ips) => {
                self.update_fix_ips(handle, fix_ips);
                self.save_config();
            }
            FrontendRequest::UpdateHostname(handle, host) => {
                self.update_hostname(handle, host);
                self.save_config();
            }
            FrontendRequest::UpdatePort(handle, port) => {
                self.update_port(handle, port);
                self.save_config();
            }
            FrontendRequest::UpdatePosition(handle, pos) => {
                self.update_pos(handle, pos);
                self.arranged();
            }
            FrontendRequest::ResolveDns(handle) => self.resolve(handle),
            FrontendRequest::Sync => self.sync_frontend(),
            FrontendRequest::RemoveAuthorizedKey(key) => {
                self.remove_authorized_key(key);
                self.save_config();
            }
            FrontendRequest::UpdateEnterHook(handle, enter_hook) => {
                self.update_enter_hook(handle, enter_hook)
            }
            FrontendRequest::UpdateLeaveHook(handle, leave_hook) => {
                self.update_leave_hook(handle, leave_hook)
            }
            FrontendRequest::SaveConfiguration => {
                self.save_config();
            }
            FrontendRequest::ShareClipboard(enabled) => {
                self.config.set_clipboard(enabled);
                self.clipboard.set_enabled(enabled);
                self.save_config();
            }
            FrontendRequest::SetName(name) => {
                let name = name.as_deref().and_then(device_names::clean);
                let name = name.filter(|name| Some(name) != self.computer.as_ref());
                self.config.set_name(name.clone());
                let own = name.or_else(|| self.computer.clone());
                self.settings_sync.names().set_own(own);
                self.save_config();
                self.notify_names();
            }
            FrontendRequest::SetIncoming(settings) => {
                match self.config.set_incoming_default(settings) {
                    Ok(()) => {
                        self.emulation.set_incoming(self.config.incoming());
                        self.save_config();
                    }
                    Err(e) => self.notify_frontend(FrontendEvent::Error(e)),
                }
                self.notify_incoming();
            }
            FrontendRequest::FilesReady(port) => {
                log::info!(
                    "the file helper is {}",
                    if port.is_some() { "ready" } else { "gone" }
                );
                self.settings_sync.files().set_helper(port);
                self.emulation
                    .file_helper(FileHelper::Ready(port.is_some()));
            }
            FrontendRequest::MediaReady(port) => {
                log::info!(
                    "the helper for sound is {}",
                    if port.is_some() { "ready" } else { "gone" }
                );
                self.settings_sync.media().set_helper(port);
                self.redial.set_wanted(port.is_some());
            }
            FrontendRequest::TakeDrag { drag } => self.capture.take_drag(drag),
            FrontendRequest::LeaveDrag { drag } => self.capture.leave_drag(drag),
            FrontendRequest::DragReady { drag } => {
                self.emulation.file_helper(FileHelper::Card(drag))
            }
            FrontendRequest::DragRuns { drag } => {
                self.emulation.file_helper(FileHelper::Runs(drag))
            }
            FrontendRequest::DragEnded { drag } => {
                self.emulation.file_helper(FileHelper::Ended(drag))
            }
            FrontendRequest::SyncIncoming {
                id,
                settings,
                targets,
            } => {
                for target in targets {
                    let client = target.client;
                    // the same that activating it does, in case that failed
                    let state = self.client_manager.get_state(client);
                    if state.is_some_and(|(_, s)| s.active && s.ips.is_empty()) {
                        self.resolve(client);
                    }
                    // what the user chose, not whatever has the handle by now
                    let device = ClientConfig {
                        hostname: target.hostname,
                        port: target.port,
                        fix_ips: target.fix_ips,
                        ..Default::default()
                    };
                    let connector = self.connector.clone();
                    let sync = &self.settings_sync;
                    let device = (device, target.fingerprint);
                    sync.send(id, client, device, settings.clone(), connector);
                }
            }
            FrontendRequest::WindowIdentifier(handle) => {
                log::info!("window identifier: {handle:?}");
                self.update_window_identifier(handle);
            }
        }
    }

    fn update_window_identifier(&self, handle: Option<lan_mouse_ipc::WindowIdentifier>) {
        // `None` clears a previous identifier, e.g. when the frontend window was closed
        // and its handle is no longer valid
        *self.capture_window_id.lock().unwrap() = to_capture_window_id(handle.clone());
        *self.emulation_window_id.lock().unwrap() = to_emulation_window_id(handle);
        // release capture / emulation even if no identifier is available
        if let Some(ref startup) = self.notify_window_id {
            startup.cancel();
        }
    }

    fn handle_sync_event(&mut self, event: SyncEvent) {
        match event {
            SyncEvent::Opened => self.link_clients(),
            SyncEvent::Renamed => {
                log::info!("a device has another name now");
                self.notify_names();
                self.remember_soon();
            }
            SyncEvent::Arranged {
                fingerprint,
                arrangement,
            } => self.arranged_by(&fingerprint, &arrangement),
            SyncEvent::Received(received) => {
                let applied = self.receive_incoming(&received);
                if applied {
                    let name = self.names().of(&received.fingerprint);
                    self.synced(None, name, true);
                }
                self.settings_sync.answer(received, applied);
            }
            SyncEvent::Sent {
                id,
                client,
                device,
                result,
            } => {
                self.notify_frontend(FrontendEvent::IncomingSynced { id, client, result });
                let name = self.client_name(client, &device);
                self.synced(Some(id), name, result == SyncResult::Applied);
            }
        }
    }

    /// Settings were sent to the device with this name by `request`, or came from it.
    fn synced(&mut self, request: Option<u64>, name: String, applied: bool) {
        let at = SystemTime::now().duration_since(UNIX_EPOCH);
        let mut sync = match &self.last_sent {
            // one of several devices
            Some((last, sync)) if request == Some(*last) => sync.clone(),
            _ => LastSync::default(),
        };
        sync.received = request.is_none();
        sync.at = at.map_or(0, |d| d.as_secs());
        match applied {
            true => sync.synced.push(name),
            false => sync.failed.push(name),
        }
        if let Some(request) = request {
            self.last_sent = Some((request, sync.clone()));
        }
        self.last_sync = Some(sync);
        self.notify_last_sync();
    }

    /// Like [`FrontendRequest::SetIncoming`], but if the settings cannot be saved, nothing
    /// changes. Returns whether they are in use.
    fn receive_incoming(&mut self, received: &Received) -> bool {
        let device = received.device();
        let before = self.config.incoming_default();
        let set = |config: &mut Config, settings: &IncomingSettings| {
            config.set_incoming_default(settings.clone())
        };
        if let Err(e) = set(&mut self.config, &received.settings) {
            log::warn!("refusing settings from {device}: {e}");
            return false;
        }
        let saved = self.save_config();
        if saved {
            log::info!("received mouse and keyboard settings from {device}");
            self.emulation.set_incoming(self.config.incoming());
        } else {
            log::warn!("refusing settings from {device}: they cannot be saved");
            set(&mut self.config, &before).expect("they were in use");
        }
        self.notify_incoming();
        saved
    }

    fn names(&self) -> Names {
        Names {
            own_fingerprint: Some(self.public_key_fingerprint.clone()),
            own: self.config.name(),
            computer: self.computer.clone(),
            typed: self.authorized_keys.read().expect("lock").clone(),
            given: self.settings_sync.names().given(),
        }
    }

    /// what the user calls `device`, which had this handle
    fn client_name(&self, handle: ClientHandle, device: &ClientConfig) -> String {
        let client = self.client_manager.get_state(handle);
        let client = client.filter(|(config, _)| is_same_device(config, device));
        match client.and_then(|(_, state)| state.fingerprint) {
            Some(fingerprint) => self.names().of(&fingerprint),
            None => client_address(device),
        }
    }

    /// Find out which devices the clients are, by the connections there are.
    fn link_clients(&mut self) {
        let linked = link_clients(&self.client_manager, &self.settings_sync);
        for handle in &linked {
            log::info!("client {handle} is a known device now");
            self.broadcast_client(*handle);
            self.remember_soon();
        }
        // now the others can be told about it
        let layout = self.client_manager.layout();
        if self.config.arranged_at() > 0 && linked.iter().any(|h| layout.contains_key(h)) {
            self.arranged();
        }
    }

    fn remember_soon(&mut self) {
        self.remember_at
            .get_or_insert_with(|| Instant::now() + REMEMBER);
    }

    fn remember(&mut self) {
        self.remember_at = None;
        self.update_config();
        match self.config.write_found() {
            Ok(true) => {}
            // the user is editing the file
            Ok(false) => self.remember_at = Some(Instant::now() + REMEMBER_AGAIN),
            Err(e) => log::warn!("cannot remember the devices: {e}"),
        }
    }

    /// Returns whether it was saved.
    fn save_config(&mut self) -> bool {
        self.update_config();
        let written = self.config.write_back();
        let saved = written.is_ok();
        let problem = written.unwrap_or_else(|e| {
            log::warn!("failed to write config: {e}");
            Some(format!("The settings could not be saved: {e}"))
        });
        if let Some(problem) = problem {
            self.notify_frontend(FrontendEvent::Error(problem));
        }
        if saved {
            self.remember_at = None;
        }
        saved
    }

    /// what the config does not know yet
    fn update_config(&mut self) {
        let clients = self.client_manager.clients();
        let clients = clients
            .into_iter()
            .map(|(c, s)| ConfigClient {
                ips: HashSet::from_iter(c.fix_ips),
                hostname: c.hostname,
                port: c.port,
                pos: c.pos,
                cell: c.cell,
                active: s.active,
                enter_hook: c.cmd,
                leave_hook: c.leave_cmd,
                fingerprint: s.fingerprint,
            })
            .collect();
        self.config.set_clients(clients);
        let authorized_keys = self.authorized_keys.read().expect("lock").clone();
        self.config.set_authorized_keys(authorized_keys);
        let names = self.settings_sync.names().given();
        self.config.set_device_names(names);
        // the others are told what is saved
        self.share_layout();
    }

    fn handle_config_change(&mut self) {
        for h in self.client_manager.registered_clients() {
            self.remove_client(h);
        }
        for c in self.config.clients() {
            let handle = self.client_manager.add_with_config(c);
            log::info!("added client {handle}");
            let (c, s) = self.client_manager.get_state(handle).unwrap();
            self.notify_frontend(FrontendEvent::Created(handle, c, s));
        }
        self.use_configured();
        let release_bind = self.config.release_bind();
        self.capture.set_release_bind(release_bind);
        self.emulation.set_incoming(self.config.incoming());
        self.clipboard.set_enabled(self.config.clipboard());
        let authorized_keys = self.config.authorized_fingerprints();
        self.authorized_keys
            .write()
            .unwrap()
            .clone_from(&authorized_keys);
        self.settings_sync.helpers().iter().for_each(|h| h.check());
        let names = self.settings_sync.names();
        names.set_own(self.config.name().or_else(|| self.computer.clone()));
        names.set_given(self.config.device_names());
        self.link_clients();
        self.sync_frontend();
    }

    async fn handle_frontend_pending(&mut self) {
        while let Some(event) = self.pending_frontend_events.pop_front() {
            self.frontend_listener.broadcast(event).await;
        }
    }

    fn handle_emulation_event(&mut self, event: EmulationEvent) {
        match event {
            EmulationEvent::ConnectionAttempt { fingerprint } => {
                self.notify_frontend(FrontendEvent::ConnectionAttempt { fingerprint });
            }
            EmulationEvent::Entered {
                addr,
                pos,
                fingerprint,
            } => {
                // check if already registered
                if !self.incoming_conns.contains(&addr) {
                    self.add_incoming(addr, pos, fingerprint.clone());
                    self.notify_frontend(FrontendEvent::DeviceEntered {
                        fingerprint,
                        addr,
                        pos,
                    });
                } else {
                    self.update_incoming(addr, pos, fingerprint);
                }
            }
            EmulationEvent::Disconnected { addr } => {
                if let Some(addr) = self.remove_incoming(addr) {
                    self.notify_frontend(FrontendEvent::IncomingDisconnected(addr));
                }
            }
            EmulationEvent::PortChanged(port) => match port {
                Ok(port) => {
                    let changed = self.port != port;
                    self.port = port;
                    self.notify_frontend(FrontendEvent::PortChanged(port, None));
                    // keep a port set in the window across restarts
                    if changed {
                        self.config.set_port(port);
                        self.save_config();
                    }
                }
                Err(e) => self
                    .notify_frontend(FrontendEvent::PortChanged(self.port, Some(format!("{e}")))),
            },
            EmulationEvent::EmulationDisabled => {
                self.emulation_status = Status::Disabled;
                self.notify_frontend(FrontendEvent::EmulationStatus(self.emulation_status));
            }
            EmulationEvent::EmulationEnabled => {
                self.emulation_status = Status::Enabled;
                self.notify_frontend(FrontendEvent::EmulationStatus(self.emulation_status));
            }
            EmulationEvent::ReleaseNotify => self.capture.release(),
            EmulationEvent::DragArrived { drag, fingerprint } => {
                self.notify_frontend(FrontendEvent::DragArrived { drag, fingerprint });
            }
            EmulationEvent::DragCancelled { drag } => {
                self.notify_frontend(FrontendEvent::DragCancelled { drag });
            }
            EmulationEvent::Dragging(dragging) => {
                self.dragging = dragging;
                self.capture.hold(dragging);
            }
            EmulationEvent::Connected { addr, fingerprint } => {
                if let Some(handle) = self.client_manager.with_fingerprint(&fingerprint) {
                    if self.client_manager.set_found_ip(handle, addr.ip()) {
                        log::info!("client {handle} has connected from {}", addr.ip());
                        self.broadcast_client(handle);
                    }
                }
                self.notify_frontend(FrontendEvent::DeviceConnected { addr, fingerprint });
            }
            EmulationEvent::PeerHello { addr, commit } => {
                // Map the peer's source addr back to its client handle
                // and stamp the commit. Skip if we don't have an
                // outgoing client configured for this peer (incoming-
                // only setup) — there's nowhere to display the version
                // in that case anyway.
                if let Some(handle) = self.client_manager.get_client(addr) {
                    self.client_manager.set_peer_commit(handle, Some(commit));
                    self.broadcast_client(handle);
                }
            }
        }
    }

    fn handle_capture_event(&mut self, event: ICaptureEvent) {
        match event {
            ICaptureEvent::CaptureBegin(handle) => {
                // we entered the capture zone for an incoming connection
                // => notify it that its capture should be released
                if let Some(incoming) = self.incoming_conn_info.get(&handle) {
                    self.emulation.send_leave_event(incoming.addr);
                }
            }
            ICaptureEvent::DragAtEdge { drag, fingerprint } => {
                self.notify_frontend(FrontendEvent::DragAtEdge { drag, fingerprint });
            }
            ICaptureEvent::DragCancelled(drag) => {
                self.notify_frontend(FrontendEvent::DragCancelled { drag });
            }
            ICaptureEvent::Holds(holds) => self.emulation.own_hand(holds),
            ICaptureEvent::CaptureDisabled => {
                self.emulation.own_hand(None);
                self.capture_status = Status::Disabled;
                self.notify_frontend(FrontendEvent::CaptureStatus(self.capture_status));
                // a disabled capture controls nothing, whatever it reported before
                self.controlling = None;
                self.notify_controlling();
            }
            ICaptureEvent::CaptureEnabled => {
                self.capture_status = Status::Enabled;
                self.notify_frontend(FrontendEvent::CaptureStatus(self.capture_status));
            }
            ICaptureEvent::ClientEntered(handle) => {
                log::info!("entering client {handle} ...");
                self.controlling = Some(handle);
                self.notify_controlling();
                // the startup lookup may have failed (e.g. network / mDNS
                // not ready yet) => retry instead of staying unreachable
                if let Some((_, s)) = self.client_manager.get_state(handle) {
                    if s.ips.is_empty() && !s.resolving {
                        self.resolve(handle);
                    }
                }
                self.spawn_hook_command(handle, HookKind::Enter);
            }
            ICaptureEvent::ClientLeft(handle) => {
                log::info!("leaving client {handle} ...");
                // the leave of a client that was already replaced changes nothing
                if self.controlling == Some(handle) {
                    self.controlling = None;
                }
                self.notify_controlling();
                self.spawn_hook_command(handle, HookKind::Leave);
            }
        }
    }

    fn handle_resolver_event(&mut self, event: DnsEvent) {
        let handle = match event {
            DnsEvent::Resolving(handle) => {
                self.client_manager.set_resolving(handle, true);
                handle
            }
            DnsEvent::Resolved(handle, hostname, ips) => {
                self.client_manager.set_resolving(handle, false);
                if let Err(e) = &ips {
                    log::warn!("could not resolve {hostname}: {e}");
                }
                let ips = ips.unwrap_or_default();
                self.client_manager.set_dns_ips(handle, ips);
                self.link_clients();
                self.introduce();
                handle
            }
        };
        self.broadcast_client(handle);
    }

    fn resolve(&self, handle: ClientHandle) {
        if let Some(hostname) = self.client_manager.get_hostname(handle) {
            self.resolver.resolve(handle, hostname);
        }
    }

    fn sync_frontend(&mut self) {
        // first, or the devices would be shown without their names for a moment
        self.notify_frontend(FrontendEvent::PublicKeyFingerprint(
            self.public_key_fingerprint.clone(),
        ));
        self.notify_names();
        let keys = self.authorized_keys.read().expect("lock").clone();
        self.notify_frontend(FrontendEvent::AuthorizedUpdated(keys));
        self.enumerate();
        self.notify_frontend(FrontendEvent::EmulationStatus(self.emulation_status));
        self.notify_frontend(FrontendEvent::CaptureStatus(self.capture_status));
        self.notify_controlling();
        self.notify_clipboard();
        self.notify_incoming();
        self.notify_frontend(FrontendEvent::PortChanged(self.port, None));
        self.notify_last_sync();
        self.notify_files_peers();
        self.notify_media_peers();
        if let Some(problem) = self.config.problem() {
            self.notify_frontend(FrontendEvent::Error(problem.to_owned()));
        }
    }

    const ENTER_HANDLE_BEGIN: u64 = u64::MAX / 2 + 1;

    fn add_incoming(&mut self, addr: SocketAddr, pos: Position, fingerprint: String) {
        let handle = Self::ENTER_HANDLE_BEGIN + self.next_trigger_handle;
        self.next_trigger_handle += 1;
        self.capture.create(handle, pos, CaptureType::EnterOnly);
        self.incoming_conns.insert(addr);
        self.incoming_conn_info.insert(
            handle,
            Incoming {
                fingerprint,
                addr,
                pos,
            },
        );
    }

    fn update_incoming(&mut self, addr: SocketAddr, pos: Position, fingerprint: String) {
        let incoming = self
            .incoming_conn_info
            .iter_mut()
            .find(|(_, i)| i.addr == addr)
            .map(|(_, i)| i)
            .expect("no such client");
        let mut changed = false;
        if incoming.fingerprint != fingerprint {
            incoming.fingerprint = fingerprint.clone();
            changed = true;
        }
        if incoming.pos != pos {
            incoming.pos = pos;
            changed = true;
        }
        if changed {
            self.remove_incoming(addr);
            self.add_incoming(addr, pos, fingerprint.clone());
            self.notify_frontend(FrontendEvent::IncomingDisconnected(addr));
            self.notify_frontend(FrontendEvent::DeviceEntered {
                fingerprint,
                addr,
                pos,
            });
        }
    }

    fn remove_incoming(&mut self, addr: SocketAddr) -> Option<SocketAddr> {
        let handle = self
            .incoming_conn_info
            .iter()
            .find(|(_, incoming)| incoming.addr == addr)
            .map(|(k, _)| *k)?;
        self.capture.destroy(handle);
        self.incoming_conns.remove(&addr);
        self.incoming_conn_info
            .remove(&handle)
            .map(|incoming| incoming.addr)
    }

    fn notify_controlling(&mut self) {
        self.notify_frontend(FrontendEvent::Controlling(self.controlling.is_some()));
    }

    fn notify_files_peers(&mut self) {
        let peers = self.helper_peers(self.settings_sync.files());
        self.notify_frontend(FrontendEvent::FilesPeers(peers));
    }

    fn notify_media_peers(&mut self) {
        let peers = self.helper_peers(self.settings_sync.media());
        self.notify_frontend(FrontendEvent::MediaPeers(peers));
    }

    fn helper_peers(&self, helpers: &Helpers) -> Vec<HelperPeer> {
        let names = self.names();
        let peers = helpers.reported().into_iter().map(|peer| HelperPeer {
            name: names.of(&peer.fingerprint),
            fingerprint: peer.fingerprint,
            addr: peer.addr,
            port: peer.port,
        });
        peers.collect()
    }

    fn notify_names(&mut self) {
        let event = FrontendEvent::DeviceNames {
            own: self.config.name(),
            computer: self.computer.clone(),
            given: self.settings_sync.names().given(),
        };
        self.notify_frontend(event);
        if !self.settings_sync.files().reported().is_empty() {
            self.notify_files_peers();
        }
        if !self.settings_sync.media().reported().is_empty() {
            self.notify_media_peers();
        }
    }

    fn notify_incoming(&mut self) {
        self.notify_frontend(FrontendEvent::Incoming(self.config.incoming_default()));
    }

    fn notify_last_sync(&mut self) {
        if let Some(sync) = &self.last_sync {
            let event = FrontendEvent::LastSync(sync.clone());
            self.notify_frontend(event);
        }
    }

    fn notify_clipboard(&mut self) {
        self.notify_frontend(FrontendEvent::ClipboardStatus(self.clipboard.status()));
    }

    fn notify_frontend(&mut self, event: FrontendEvent) {
        self.pending_frontend_events.push_back(event);
        self.frontend_event_pending.notify_one();
    }

    fn add_authorized_key(&mut self, desc: String, fp: String) {
        self.authorized_keys.write().expect("lock").insert(fp, desc);
        self.settings_sync.helpers().iter().for_each(|h| h.check());
        let keys = self.authorized_keys.read().expect("lock").clone();
        self.notify_frontend(FrontendEvent::AuthorizedUpdated(keys));
    }

    fn remove_authorized_key(&mut self, fp: String) {
        self.authorized_keys.write().expect("lock").remove(&fp);
        self.settings_sync.helpers().iter().for_each(|h| h.check());
        // should it ask again, it is a stranger
        self.settings_sync.names().forget(&fp);
        self.notify_names();
        let keys = self.authorized_keys.read().expect("lock").clone();
        self.notify_frontend(FrontendEvent::AuthorizedUpdated(keys));
    }

    fn enumerate(&mut self) {
        let clients = self.client_manager.get_client_states();
        self.notify_frontend(FrontendEvent::Enumerate(clients));
    }

    fn add_client(&mut self) {
        let handle = self.client_manager.add_client();
        log::info!("added client {handle}");
        let (c, s) = self.client_manager.get_state(handle).unwrap();
        self.notify_frontend(FrontendEvent::Created(handle, c, s));
    }

    fn set_client_active(&mut self, handle: ClientHandle, active: bool) {
        if active {
            self.activate_client(handle);
        } else {
            self.deactivate_client(handle);
        }
    }

    fn deactivate_client(&mut self, handle: ClientHandle) {
        let mut layout = self.client_manager.layout();
        layout.remove(&handle);
        self.arrange(layout);
    }

    /// Use this client where it stood last, or next to that if another one is there now.
    fn activate_client(&mut self, handle: ClientHandle) {
        let Some((config, _)) = self.client_manager.get_state(handle) else {
            return;
        };
        let mut layout = self.client_manager.layout();
        if layout.contains_key(&handle) {
            return self.resolve(handle);
        }
        let cell = layout::free_near(&layout, config.cell());
        layout.insert(handle, cell);
        self.arrange(layout);
    }

    /// what the config file says, once its clients were added
    fn use_configured(&mut self) {
        for handle in self.client_manager.active_clients() {
            self.resolve(handle);
        }
        self.arrange(self.client_manager.layout());
        self.share_layout();
        self.introduce();
    }

    /// Use exactly these clients, and have them stand like this.
    fn arrange(&mut self, mut layout: Layout<ClientHandle>) {
        let clients = self.client_manager.get_client_states();
        layout.retain(|handle, _| clients.iter().any(|(h, ..)| h == handle));
        layout::settle(&mut layout);
        for (handle, ..) in clients {
            let changed = match layout.get(&handle) {
                Some(cell) => {
                    let moved = self.client_manager.set_cell(handle, *cell);
                    let activated = self.client_manager.activate_client(handle);
                    if activated {
                        log::info!("activated client {handle}");
                        self.resolve(handle);
                    }
                    moved || activated
                }
                None => {
                    let deactivated = self.client_manager.deactivate_client(handle);
                    if deactivated {
                        log::info!("deactivated client {handle}");
                    }
                    deactivated
                }
            };
            if changed {
                self.broadcast_client(handle);
            }
        }

        // the edges of the screen, first those that lead somewhere else now
        let neighbours = layout::neighbours(&layout);
        let before = std::mem::replace(&mut self.neighbours, neighbours.clone());
        for (handle, pos) in &before {
            if neighbours.get(handle) != Some(pos) {
                self.capture.destroy(*handle);
            }
        }
        for (handle, pos) in neighbours {
            if before.get(&handle) != Some(&pos) {
                log::info!("the {pos} edge leads to client {handle}");
                self.capture.create(handle, pos, CaptureType::Default);
            }
        }
    }

    /// The user has changed how the devices stand: save it and tell the others.
    fn arranged(&mut self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
        // the clock of another device may be ahead
        let time = now.max(self.config.arranged_at().saturating_add(1));
        self.config.set_arranged_at(time);
        self.save_config();
        self.introduce();
    }

    /// Another device says how they stand, and that is news.
    fn arranged_by(&mut self, sender: &str, arrangement: &Arrangement) {
        // it may have been changed here since
        if arrangement.time <= self.config.arranged_at() {
            return;
        }
        let clients = self.client_manager.get_client_states();
        let own = &self.public_key_fingerprint;
        let Some(merged) = shared_layout::merge(own, sender, &clients, &arrangement.devices) else {
            log::debug!("a device that does not use this one has arranged the others");
            return;
        };
        log::info!("taking over how another device has arranged them");
        let mut layout = merged.layout;
        for (cell, device) in merged.new {
            let mut config = ClientConfig {
                hostname: device.hostname,
                fix_ips: device.ips,
                port: device.port,
                ..Default::default()
            };
            config.set_cell(cell);
            let state = ClientState {
                ips: config.fix_ips.iter().copied().collect(),
                fingerprint: Some(device.fingerprint),
                ..Default::default()
            };
            let handle = self.client_manager.add_client();
            log::info!("added client {handle}, which another device knows");
            self.client_manager.set_config(handle, config.clone());
            self.client_manager.set_state(handle, state.clone());
            self.notify_frontend(FrontendEvent::Created(handle, config, state));
            layout.insert(handle, cell);
        }
        self.arrange(layout);
        self.config.set_arranged_at(arrangement.time);
        self.save_config();
    }

    fn share_layout(&self) {
        let clients = self.client_manager.get_client_states();
        let time = self.config.arranged_at();
        let own = &self.public_key_fingerprint;
        self.settings_sync.layout().set_own(time, own, &clients);
    }

    /// Get to know the devices that are used. One that the pointer only reaches through another
    /// device would never be connected otherwise, and so nobody would be asked to allow it.
    fn introduce(&self) {
        let allowed = self.authorized_keys.read().expect("lock");
        let clients = self.client_manager.get_client_states().into_iter();
        let handles: Vec<_> = clients
            .filter(|(_, _, state)| state.active && !state.ips.is_empty())
            // whoever was refused is asked about when the pointer goes there
            .filter(|(_, _, s)| (s.fingerprint.as_ref()).is_none_or(|f| allowed.contains_key(f)))
            .map(|(handle, ..)| handle)
            .collect();
        let connector = self.connector.clone();
        tokio::task::spawn_local(async move {
            for handle in handles {
                connector.connect(handle).await;
            }
        });
    }

    fn change_port(&mut self, port: u16) {
        if port == 0 {
            // binding to port 0 would listen on a random port chosen by the OS
            log::warn!("rejecting invalid listen port 0");
            self.notify_frontend(FrontendEvent::PortChanged(
                self.port,
                Some("port 0 is not a valid listen port".into()),
            ));
        } else if self.port != port {
            self.emulation.request_port_change(port);
        } else {
            self.notify_frontend(FrontendEvent::PortChanged(self.port, None));
        }
    }

    fn remove_client(&mut self, handle: ClientHandle) {
        self.client_manager.remove_client(handle);
        if self.neighbours.remove(&handle).is_some() {
            self.capture.destroy(handle);
        }
        self.notify_frontend(FrontendEvent::Deleted(handle));
    }

    fn update_fix_ips(&mut self, handle: ClientHandle, fix_ips: Vec<IpAddr>) {
        self.client_manager.set_fix_ips(handle, fix_ips);
        self.link_clients();
        self.broadcast_client(handle);
    }

    fn update_hostname(&mut self, handle: ClientHandle, hostname: Option<String>) {
        log::info!("hostname changed: {hostname:?}");
        if self.client_manager.set_hostname(handle, hostname.clone()) {
            self.resolve(handle);
        }
        self.broadcast_client(handle);
    }

    fn update_port(&mut self, handle: ClientHandle, port: u16) {
        self.client_manager.set_port(handle, port);
        self.broadcast_client(handle);
    }

    fn update_pos(&mut self, handle: ClientHandle, pos: Position) {
        let cell = layout::HERE.beside(pos);
        let mut layout = self.client_manager.layout();
        if layout.contains_key(&handle) {
            layout::put(&mut layout, handle, cell);
            self.arrange(layout);
        } else {
            self.client_manager.set_cell(handle, cell);
        }
        self.broadcast_client(handle);
    }

    fn update_enter_hook(&mut self, handle: ClientHandle, enter_hook: Option<String>) {
        self.client_manager.set_enter_hook(handle, enter_hook);
        self.broadcast_client(handle);
    }

    fn update_leave_hook(&mut self, handle: ClientHandle, leave_hook: Option<String>) {
        self.client_manager.set_leave_hook(handle, leave_hook);
        self.broadcast_client(handle);
    }

    fn broadcast_client(&mut self, handle: ClientHandle) {
        let event = self
            .client_manager
            .get_state(handle)
            .map(|(c, s)| FrontendEvent::State(handle, c, s))
            .unwrap_or(FrontendEvent::NoSuchClient(handle));
        self.notify_frontend(event);
    }

    fn spawn_hook_command(&self, handle: ClientHandle, kind: HookKind) {
        let cmd = match kind {
            HookKind::Enter => self.client_manager.get_enter_cmd(handle),
            HookKind::Leave => self.client_manager.get_leave_cmd(handle),
        };
        let Some(cmd) = cmd else { return };
        tokio::task::spawn_local(async move {
            log::info!("spawning {kind} hook for client {handle}");
            let mut command = Command::new("sh");
            command.arg("-c").arg(cmd.as_str());
            // without a console to share, the shell would open its own window
            #[cfg(windows)]
            if !crate::logging::has_stderr() {
                command.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
            }
            let mut child = match command.spawn() {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("could not execute {kind} hook for client {handle}: {e}");
                    return;
                }
            };
            match child.wait().await {
                Ok(s) => {
                    if s.success() {
                        log::info!("{kind} hook for client {handle} ({cmd}) exited successfully");
                    } else {
                        log::warn!("{kind} hook for client {handle} ({cmd}) exited with {s}");
                    }
                }
                Err(e) => log::warn!("{kind} hook for client {handle} ({cmd}): {e}"),
            }
        });
    }
}

/// never, if there is no time
async fn until(at: Option<Instant>) -> Option<()> {
    tokio::time::sleep_until(at?).await;
    Some(())
}

#[derive(Clone, Copy, Debug)]
enum HookKind {
    Enter,
    Leave,
}

impl std::fmt::Display for HookKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HookKind::Enter => f.write_str("enter"),
            HookKind::Leave => f.write_str("leave"),
        }
    }
}
