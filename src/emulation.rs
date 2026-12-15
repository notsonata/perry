use crate::config::{IncomingConfig, local_commit};
use crate::listen::{LanMouseListener, ListenEvent, ListenerCreationError};
use futures::StreamExt;
use input_emulation::{EmulationHandle, InputEmulation, InputEmulationError, PeerSettings};
use input_event::Event;
use lan_mouse_proto::{Position, ProtoEvent};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    net::SocketAddr,
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::{
    select,
    task::{JoinHandle, spawn_local},
};

/// emulation handling events received from a listener
pub(crate) struct Emulation {
    task: JoinHandle<()>,
    request_tx: Sender<EmulationRequest>,
    event_rx: Receiver<EmulationEvent>,
}

pub(crate) enum EmulationEvent {
    Connected {
        addr: SocketAddr,
        fingerprint: String,
    },
    ConnectionAttempt {
        fingerprint: String,
    },
    /// new connection
    Entered {
        /// address of the connection
        addr: SocketAddr,
        /// position of the connection
        pos: lan_mouse_ipc::Position,
        /// certificate fingerprint of the connection
        fingerprint: String,
    },
    /// connection closed
    Disconnected {
        addr: SocketAddr,
    },
    /// the port of the listener has changed
    PortChanged(Result<u16, ListenerCreationError>),
    /// emulation was disabled
    EmulationDisabled,
    /// emulation was enabled
    EmulationEnabled,
    /// capture should be released
    ReleaseNotify,
    /// peer sent us a Hello with its build commit hash. Used to
    /// populate `client_manager.peer_commit` from the listen side
    /// too — without this, peer-version visibility silently fails
    /// whenever the outgoing connection in the *other* direction is
    /// broken (one-way setups, asymmetric NAT, peer's TCP listener
    /// down). The connect-side path stays as the primary source;
    /// this is the defensive fallback.
    PeerHello {
        addr: SocketAddr,
        commit: [u8; 8],
    },
}

enum EmulationRequest {
    Reenable,
    Release(SocketAddr),
    ChangePort(u16),
    /// the `[incoming]` config was (re)loaded
    SetIncoming(IncomingConfig),
    Terminate,
}

impl Emulation {
    pub(crate) fn new(
        backend: Option<input_emulation::Backend>,
        listener: LanMouseListener,
        incoming: IncomingConfig,
    ) -> Self {
        let emulation_proxy = EmulationProxy::new(backend);
        let (request_tx, request_rx) = channel();
        let (event_tx, event_rx) = channel();
        let emulation_task = ListenTask {
            listener,
            emulation_proxy,
            request_rx,
            event_tx,
            incoming,
            fingerprints: HashMap::new(),
            input_gate: Default::default(),
        };
        let task = spawn_local(emulation_task.run());
        Self {
            task,
            request_tx,
            event_rx,
        }
    }

    pub(crate) fn send_leave_event(&self, addr: SocketAddr) {
        self.request_tx
            .send(EmulationRequest::Release(addr))
            .expect("channel closed");
    }

    pub(crate) fn reenable(&self) {
        self.request_tx
            .send(EmulationRequest::Reenable)
            .expect("channel closed");
    }

    /// Apply a new `[incoming]` config. Connected peers pick it up immediately;
    /// input they are holding down is released first if their settings changed.
    pub(crate) fn set_incoming(&self, incoming: IncomingConfig) {
        self.request_tx
            .send(EmulationRequest::SetIncoming(incoming))
            .expect("channel closed");
    }

    pub(crate) fn request_port_change(&self, port: u16) {
        self.request_tx
            .send(EmulationRequest::ChangePort(port))
            .expect("channel closed")
    }

    pub(crate) async fn event(&mut self) -> EmulationEvent {
        self.event_rx.recv().await.expect("channel closed")
    }

    /// wait for termination
    pub(crate) async fn terminate(&mut self) {
        log::debug!("terminating emulation");
        self.request_tx
            .send(EmulationRequest::Terminate)
            .expect("channel closed");
        if let Err(e) = (&mut self.task).await {
            log::warn!("{e}");
        }
    }
}

struct ListenTask {
    listener: LanMouseListener,
    emulation_proxy: EmulationProxy,
    request_rx: Receiver<EmulationRequest>,
    event_tx: Sender<EmulationEvent>,
    /// per sending peer input transformation
    incoming: IncomingConfig,
    /// certificate fingerprint of every connected peer, by address
    fingerprints: HashMap<SocketAddr, String>,
    input_gate: InputGate,
}

impl ListenTask {
    /// resolve the settings of a connected peer and hand them to the emulation
    fn apply_incoming(&self, addr: SocketAddr) {
        let Some(fingerprint) = self.fingerprints.get(&addr) else {
            return;
        };
        let settings = self.incoming.settings_for(fingerprint);
        if !settings.is_identity() {
            log::info!("{addr}: input from this peer is transformed: {settings:?}");
        }
        self.emulation_proxy.set_settings(addr, Some(settings));
    }

    /// forget peers whose connection is gone
    async fn prune_fingerprints(&mut self) {
        let addrs = self.fingerprints.keys().copied().collect::<Vec<_>>();
        for addr in addrs {
            if self
                .listener
                .get_certificate_fingerprint(addr)
                .await
                .is_none()
            {
                self.fingerprints.remove(&addr);
                self.input_gate.forget(addr);
                self.emulation_proxy.set_settings(addr, None);
            }
        }
    }

    async fn run(mut self) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        let mut last_response = HashMap::new();
        let mut rejected_connections = HashMap::new();
        loop {
            select! {
                e = self.listener.next() => {match e {
                    Some(ListenEvent::Msg { event, addr }) => {
                        log::trace!("{event} <-<-<-<-<- {addr}");
                        // a connection that has gone must not act any more
                        if !self.fingerprints.contains_key(&addr) {
                            log::debug!("ignoring {event} from {addr}: no longer connected");
                            continue;
                        }
                        last_response.insert(addr, Instant::now());
                        match event {
                            ProtoEvent::Enter(pos) => {
                                if let Some(fingerprint) = self.listener.get_certificate_fingerprint(addr).await {
                                    log::info!("releasing capture: {addr} entered this device");
                                    for other in self.input_gate.enter(&self.fingerprints, addr) {
                                        log::debug!("releasing keys: the peer now uses {addr}, not {other}");
                                        self.emulation_proxy.remove(other);
                                    }
                                    self.emulation_proxy.new_session(addr);
                                    self.event_tx.send(EmulationEvent::ReleaseNotify).expect("channel closed");
                                    self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                                    self.event_tx.send(EmulationEvent::Entered{addr, pos: to_ipc_pos(pos), fingerprint}).expect("channel closed");
                                }
                            }
                            ProtoEvent::Leave(_) => {
                                self.input_gate.close(addr);
                                self.emulation_proxy.remove(addr);
                                self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                            }
                            ProtoEvent::Input(event) if self.input_gate.is_open(addr) => self.emulation_proxy.consume(event, addr),
                            ProtoEvent::Input(_) => {}
                            ProtoEvent::Ping => self.listener.reply(addr, ProtoEvent::Pong(self.emulation_proxy.emulation_active.get())).await,
                            // Peer's version handshake. Echo our own
                            // commit back so the peer's connect-side
                            // receive_loop populates its `peer_commit`,
                            // AND publish a PeerHello upward so our
                            // service can populate ours from the listen
                            // side too — the connect side is the primary
                            // path, but if the outbound direction is
                            // broken (one-way setup, NAT, peer's TCP
                            // listener down) the version display would
                            // otherwise silently say "unknown" while
                            // the peer is in fact happily talking to us.
                            ProtoEvent::Hello { commit } => {
                                self.listener.reply(addr, ProtoEvent::Hello { commit: local_commit() }).await;
                                self.event_tx.send(EmulationEvent::PeerHello { addr, commit }).expect("channel closed");
                            }
                            _ => {}
                        }
                    }
                    Some(ListenEvent::Accept { addr, fingerprint }) => {
                        self.input_gate.forget(addr);
                        self.fingerprints.insert(addr, fingerprint.clone());
                        self.apply_incoming(addr);
                        self.event_tx.send(EmulationEvent::Connected { addr, fingerprint }).expect("channel closed");
                    }
                    Some(ListenEvent::Rejected { fingerprint }) => {
                        if rejected_connections.insert(fingerprint.clone(), Instant::now())
                            .is_none_or(|i| i.elapsed() >= Duration::from_secs(2)) {
                                self.event_tx.send(EmulationEvent::ConnectionAttempt { fingerprint }).expect("channel closed");
                            }
                    }
                    None => break
                }}
                event = self.emulation_proxy.event() => {
                    self.event_tx.send(event).expect("channel closed");
                }
                request = self.request_rx.recv() => match request.expect("channel closed") {
                    // reenable emulation
                    EmulationRequest::Reenable => self.emulation_proxy.reenable(),
                    // notify the other end that we hit a barrier (should release capture)
                    EmulationRequest::Release(addr) => {
                        // we initiate the handoff: whatever the peer holds is released
                        // here right away instead of when its Leave arrives (if it does)
                        self.input_gate.close(addr);
                        self.emulation_proxy.release_keys(addr);
                        self.listener.reply(addr, ProtoEvent::Leave(0)).await;
                    }
                    EmulationRequest::ChangePort(port) => {
                        self.listener.request_port_change(port);
                        let result = self.listener.port_changed().await;
                        self.event_tx.send(EmulationEvent::PortChanged(result)).expect("channel closed");
                    }
                    EmulationRequest::SetIncoming(incoming) => {
                        self.incoming = incoming;
                        for addr in self.fingerprints.keys().copied().collect::<Vec<_>>() {
                            self.apply_incoming(addr);
                        }
                    }
                    EmulationRequest::Terminate => break,
                },
                _ = interval.tick() => {
                    self.prune_fingerprints().await;
                    last_response.retain(|&addr,instant| {
                        if instant.elapsed() > Duration::from_secs(1) {
                            log::warn!("releasing keys: {addr} not responding!");
                            self.emulation_proxy.remove(addr);
                            self.event_tx.send(EmulationEvent::Disconnected { addr }).expect("channel closed");
                            false
                        } else {
                            true
                        }
                    });
                }
            }
        }
        self.listener.terminate().await;
        self.emulation_proxy.terminate().await;
    }
}

/// proxy handling the actual input emulation,
/// discarding events when it is disabled
pub(crate) struct EmulationProxy {
    emulation_active: Rc<Cell<bool>>,
    exit_requested: Rc<Cell<bool>>,
    request_tx: Sender<ProxyRequest>,
    event_rx: Receiver<EmulationEvent>,
    task: JoinHandle<()>,
}

enum ProxyRequest {
    Input(Event, SocketAddr),
    Remove(SocketAddr),
    /// release every key and button the peer holds, keeping its handle
    ReleaseKeys(SocketAddr),
    /// the peer entered this device (again)
    NewSession(SocketAddr),
    /// how input from this peer is transformed; `None` once the peer is gone
    Settings(SocketAddr, Option<PeerSettings>),
    Terminate,
    Reenable,
}

impl EmulationProxy {
    fn new(backend: Option<input_emulation::Backend>) -> Self {
        let (request_tx, request_rx) = channel();
        let (event_tx, event_rx) = channel();
        let emulation_active = Rc::new(Cell::new(false));
        let exit_requested = Rc::new(Cell::new(false));
        let emulation_task = EmulationTask {
            backend,
            exit_requested: exit_requested.clone(),
            request_rx,
            event_tx,
            handles: Default::default(),
            settings: Default::default(),
            next_id: 0,
        };
        let task = spawn_local(emulation_task.run());
        Self {
            emulation_active,
            exit_requested,
            request_tx,
            task,
            event_rx,
        }
    }

    async fn event(&mut self) -> EmulationEvent {
        let event = self.event_rx.recv().await.expect("channel closed");
        if let EmulationEvent::EmulationEnabled = event {
            self.emulation_active.replace(true);
        }
        if let EmulationEvent::EmulationDisabled = event {
            self.emulation_active.replace(false);
        }
        event
    }

    fn consume(&self, event: Event, addr: SocketAddr) {
        // ignore events if emulation is currently disabled
        if self.emulation_active.get() {
            self.request_tx
                .send(ProxyRequest::Input(event, addr))
                .expect("channel closed");
        }
    }

    fn remove(&self, addr: SocketAddr) {
        self.request_tx
            .send(ProxyRequest::Remove(addr))
            .expect("channel closed");
    }

    fn release_keys(&self, addr: SocketAddr) {
        self.request_tx
            .send(ProxyRequest::ReleaseKeys(addr))
            .expect("channel closed");
    }

    fn new_session(&self, addr: SocketAddr) {
        self.request_tx
            .send(ProxyRequest::NewSession(addr))
            .expect("channel closed");
    }

    /// Set (or, with `None`, forget) the settings for input from `addr`. Sent
    /// even while emulation is disabled; they are cached and applied once a
    /// handle exists.
    fn set_settings(&self, addr: SocketAddr, settings: Option<PeerSettings>) {
        self.request_tx
            .send(ProxyRequest::Settings(addr, settings))
            .expect("channel closed");
    }

    fn reenable(&self) {
        self.request_tx
            .send(ProxyRequest::Reenable)
            .expect("channel closed");
    }

    async fn terminate(&mut self) {
        self.exit_requested.replace(true);
        self.request_tx
            .send(ProxyRequest::Terminate)
            .expect("channel closed");
        let _ = (&mut self.task).await;
    }
}

struct EmulationTask {
    backend: Option<input_emulation::Backend>,
    exit_requested: Rc<Cell<bool>>,
    request_rx: Receiver<ProxyRequest>,
    event_tx: Sender<EmulationEvent>,
    handles: HashMap<SocketAddr, EmulationHandle>,
    /// settings by peer address; survives handle removal and backend restarts
    settings: HashMap<SocketAddr, PeerSettings>,
    next_id: EmulationHandle,
}

impl EmulationTask {
    async fn run(mut self) {
        loop {
            if let Err(e) = self.do_emulation().await {
                log::warn!("input emulation exited: {e}");
            }
            if self.exit_requested.get() {
                break;
            }
            // wait for reenable request
            loop {
                match self.request_rx.recv().await.expect("channel closed") {
                    ProxyRequest::Reenable => break,
                    ProxyRequest::Terminate => return,
                    ProxyRequest::Input(..) => { /* emulation inactive => ignore */ }
                    ProxyRequest::Remove(..) => { /* emulation inactive => ignore */ }
                    ProxyRequest::ReleaseKeys(..) | ProxyRequest::NewSession(..) => { /* emulation inactive => ignore */
                    }
                    ProxyRequest::Settings(addr, settings) => {
                        cache_settings(&mut self.settings, addr, settings)
                    }
                }
            }
        }
    }

    async fn do_emulation(&mut self) -> Result<(), InputEmulationError> {
        log::info!("creating input emulation ...");
        let mut emulation = tokio::select! {
            r = InputEmulation::new(self.backend) => r?,
            // allow termination event while requesting input emulation
            _ = wait_for_termination(&mut self.request_rx, &mut self.settings) => return Ok(()),
        };

        // used to send enabled and disabled events
        let _emulation_guard = DropGuard::new(
            self.event_tx.clone(),
            EmulationEvent::EmulationEnabled,
            EmulationEvent::EmulationDisabled,
        );

        // create active handles
        if let Err(e) = self.create_clients(&mut emulation).await {
            emulation.terminate().await;
            return Err(e);
        }

        let res = self.do_emulation_session(&mut emulation).await;
        // FIXME replace with async drop when stabilized
        emulation.terminate().await;
        res
    }

    async fn create_clients(
        &mut self,
        emulation: &mut InputEmulation,
    ) -> Result<(), InputEmulationError> {
        for handle in self.handles.values() {
            tokio::select! {
                _ = emulation.create(*handle) => {},
                _ = wait_for_termination(&mut self.request_rx, &mut self.settings) => return Ok(()),
            }
        }
        // A fresh backend knows nothing about the peers' settings. Applied
        // after the loop so updates received while creating are included.
        for (addr, handle) in self.handles.iter() {
            if let Some(settings) = self.settings.get(addr) {
                emulation.set_settings(*handle, settings.clone()).await?;
            }
        }
        Ok(())
    }

    async fn do_emulation_session(
        &mut self,
        emulation: &mut InputEmulation,
    ) -> Result<(), InputEmulationError> {
        loop {
            tokio::select! {
                e = self.request_rx.recv() => match e.expect("channel closed") {
                    ProxyRequest::Input(event, addr) => {
                        let handle = match self.handles.get(&addr) {
                            Some(&handle) => handle,
                            None => {
                                let handle = self.next_id;
                                self.next_id += 1;
                                emulation.create(handle).await;
                                if let Some(settings) = self.settings.get(&addr) {
                                    emulation.set_settings(handle, settings.clone()).await?;
                                }
                                self.handles.insert(addr, handle);
                                handle
                            }
                        };
                        emulation.consume(event, handle).await?;
                    },
                    ProxyRequest::Remove(addr) => {
                        if let Some(handle) = self.handles.remove(&addr) {
                            emulation.destroy(handle).await;
                        }
                    }
                    ProxyRequest::ReleaseKeys(addr) => {
                        if let Some(&handle) = self.handles.get(&addr) {
                            emulation.release_keys(handle).await?;
                        }
                    }
                    ProxyRequest::NewSession(addr) => {
                        if let Some(&handle) = self.handles.get(&addr) {
                            emulation.new_session(handle);
                        }
                    }
                    ProxyRequest::Settings(addr, settings) => {
                        cache_settings(&mut self.settings, addr, settings);
                        if let Some(&handle) = self.handles.get(&addr) {
                            // releases whatever the peer holds if this changes anything
                            let settings = self.settings.get(&addr).cloned().unwrap_or_default();
                            emulation.set_settings(handle, settings).await?;
                        }
                    }
                    ProxyRequest::Terminate => break Ok(()),
                    ProxyRequest::Reenable => continue,
                },
            }
        }
    }
}

/// Decides which connections may send input.
///
/// A peer can have several connections at once: it reconnected from a new port
/// before the old one timed out, or it dialed two of our addresses and kept one.
/// Which one it uses shows only when it enters through it. Closing a connection's
/// input (instead of the connection) keeps its pings answered either way.
#[derive(Default)]
struct InputGate {
    closed: HashSet<SocketAddr>,
}

impl InputGate {
    /// The peer entered through `addr`: only this one of its connections may
    /// send input. Returns the others, whose held input has to be released.
    fn enter(
        &mut self,
        fingerprints: &HashMap<SocketAddr, String>,
        addr: SocketAddr,
    ) -> Vec<SocketAddr> {
        self.closed.remove(&addr);
        let Some(peer) = fingerprints.get(&addr) else {
            return vec![];
        };
        let mut others = fingerprints
            .iter()
            .filter(|&(&other, fp)| other != addr && fp == peer)
            .map(|(&other, _)| other)
            .filter(|other| !self.closed.contains(other))
            .collect::<Vec<_>>();
        others.sort();
        self.closed.extend(&others);
        others
    }

    /// Control was handed over: input still on its way must not press anything
    /// again. The next `Enter` reopens the connection.
    fn close(&mut self, addr: SocketAddr) {
        self.closed.insert(addr);
    }

    fn is_open(&self, addr: SocketAddr) -> bool {
        !self.closed.contains(&addr)
    }

    /// the address is gone or belongs to a new connection
    fn forget(&mut self, addr: SocketAddr) {
        self.closed.remove(&addr);
    }
}

fn to_ipc_pos(pos: Position) -> lan_mouse_ipc::Position {
    match pos {
        Position::Left => lan_mouse_ipc::Position::Left,
        Position::Right => lan_mouse_ipc::Position::Right,
        Position::Top => lan_mouse_ipc::Position::Top,
        Position::Bottom => lan_mouse_ipc::Position::Bottom,
    }
}

/// Wait for a termination request, caching settings updates that arrive in
/// the meantime (everything else is dropped, emulation being inactive).
async fn wait_for_termination(
    rx: &mut Receiver<ProxyRequest>,
    settings: &mut HashMap<SocketAddr, PeerSettings>,
) {
    loop {
        match rx.recv().await.expect("channel closed") {
            ProxyRequest::Terminate => return,
            ProxyRequest::Input(_, _) => continue,
            ProxyRequest::Remove(_) => continue,
            ProxyRequest::ReleaseKeys(_) | ProxyRequest::NewSession(_) => continue,
            ProxyRequest::Reenable => continue,
            ProxyRequest::Settings(addr, s) => cache_settings(settings, addr, s),
        }
    }
}

fn cache_settings(
    cache: &mut HashMap<SocketAddr, PeerSettings>,
    addr: SocketAddr,
    settings: Option<PeerSettings>,
) {
    match settings {
        Some(settings) => cache.insert(addr, settings),
        None => cache.remove(&addr),
    };
}

struct DropGuard<T> {
    tx: Sender<T>,
    on_drop: Option<T>,
}

impl<T> DropGuard<T> {
    fn new(tx: Sender<T>, on_new: T, on_drop: T) -> Self {
        tx.send(on_new).expect("channel closed");
        let on_drop = Some(on_drop);
        Self { tx, on_drop }
    }
}

impl<T> Drop for DropGuard<T> {
    fn drop(&mut self) {
        self.tx
            .send(self.on_drop.take().expect("item"))
            .expect("channel closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from(([192, 168, 1, 7], port))
    }

    #[test]
    fn only_the_connection_entered_through_may_send_input() {
        let fingerprints = HashMap::from([
            (addr(1000), "mac".to_string()),
            (addr(1001), "mac".to_string()),
            (addr(2000), "other".to_string()),
        ]);
        let mut gate = InputGate::default();
        assert_eq!(gate.enter(&fingerprints, addr(1000)), [addr(1001)]);
        assert!(gate.is_open(addr(1000)) && !gate.is_open(addr(1001)));
        assert!(gate.is_open(addr(2000)), "other peers are unaffected");
        // a repeated `Enter` releases nothing again
        assert!(gate.enter(&fingerprints, addr(1000)).is_empty());
        // the peer moves on to its other connection
        assert_eq!(gate.enter(&fingerprints, addr(1001)), [addr(1000)]);
        assert!(gate.is_open(addr(1001)) && !gate.is_open(addr(1000)));
    }

    #[test]
    fn late_input_after_a_handoff_is_dropped_until_the_next_enter() {
        let fingerprints = HashMap::from([(addr(1000), "mac".to_string())]);
        let mut gate = InputGate::default();
        assert!(gate.is_open(addr(1000)));
        gate.close(addr(1000));
        assert!(!gate.is_open(addr(1000)));
        assert!(gate.enter(&fingerprints, addr(1000)).is_empty());
        assert!(gate.is_open(addr(1000)));
        // a new connection may reuse the address of a closed one
        gate.close(addr(1000));
        gate.forget(addr(1000));
        assert!(gate.is_open(addr(1000)));
    }
}
