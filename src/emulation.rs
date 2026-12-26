use crate::config::{IncomingConfig, local_commit};
use crate::files::{
    Files,
    target::{self, End, Output, Target},
};
use crate::listen::{LanMouseListener, ListenEvent, ListenerCreationError};
use futures::StreamExt;
use input_emulation::{
    EmulationHandle, InputEmulation, InputEmulationError, PeerSettings, WindowIdentifier,
};
use input_event::{BTN_LEFT, Event, KeyboardEvent, PointerEvent, scancode};
use input_stream::{CAPABILITY, StreamEvent};
use lan_mouse_proto::{Position, ProtoEvent};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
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
use tokio_util::sync::CancellationToken;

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
    /// a peer brings dragged files, see [`crate::files`]
    DragArrived {
        drag: u64,
        fingerprint: String,
    },
    DragCancelled {
        drag: u64,
    },
    /// whether such a drag is under way, so that the pointer has to stay here
    Dragging(bool),
}

/// what the file helper says about a drag that arrived, see [`crate::files::target`]
pub(crate) enum FileHelper {
    /// it is ready or not, whatever the drag
    Ready(bool),
    Card(u64),
    Runs(u64),
    Ended(u64),
}

enum EmulationRequest {
    Reenable,
    Release(SocketAddr),
    ChangePort(u16),
    /// the `[incoming]` config was (re)loaded
    SetIncoming(IncomingConfig),
    FileHelper(FileHelper),
    /// see [`input_capture::CaptureEvent::Holds`]
    OwnHand(Option<bool>),
    CancelDrag,
    Terminate,
}

impl Emulation {
    pub(crate) fn new(
        backend: Option<input_emulation::Backend>,
        listener: LanMouseListener,
        incoming: IncomingConfig,
        files: Files,
        window_id: Arc<Mutex<Option<WindowIdentifier>>>,
        notify_startup: Option<CancellationToken>,
    ) -> Self {
        let emulation_proxy = EmulationProxy::new(backend, window_id, notify_startup);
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
            streams: Default::default(),
            files,
            drag: Default::default(),
            dragging: false,
            own_drag: false,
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

    pub(crate) fn file_helper(&self, message: FileHelper) {
        self.request_tx
            .send(EmulationRequest::FileHelper(message))
            .expect("channel closed");
    }

    /// Whether the user holds the left button of this computer's own mouse, `None` if that is
    /// not known. Reported while [`EmulationEvent::Dragging`] is `true`.
    pub(crate) fn own_hand(&self, holds: Option<bool>) {
        self.request_tx
            .send(EmulationRequest::OwnHand(holds))
            .expect("channel closed");
    }

    /// Give up the drag that arrived, if there is one. Ends with `Dragging(false)`.
    pub(crate) fn cancel_drag(&self) {
        self.request_tx
            .send(EmulationRequest::CancelDrag)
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
    /// input stream of every connected peer that uses one, by address
    streams: HashMap<SocketAddr, input_stream::Receiver>,
    /// is told who holds the left button
    files: Files,
    /// everything for `emulation_proxy` goes through this
    drag: Target,
    /// what was reported last
    dragging: bool,
    /// what the emulation was told last about [`Target::is_own`]
    own_drag: bool,
}

impl ListenTask {
    /// Hand something to the emulation, which may have to wait for a drag of files.
    fn emulate(&mut self, input: target::Input) {
        self.drag.input(input, Instant::now());
        self.carry_out();
    }

    fn file_helper(&mut self, message: FileHelper) {
        let now = Instant::now();
        match message {
            FileHelper::Ready(ready) => self.drag.set_helper(ready, now),
            FileHelper::Card(drag) => self.drag.ready(drag, now),
            FileHelper::Runs(drag) => self.drag.runs(drag, now),
            FileHelper::Ended(drag) => self.drag.ended(drag, now),
        }
        self.carry_out();
    }

    /// do what `drag` says; to be called after each use of it
    fn carry_out(&mut self) {
        use target::Input;
        let proxy = &self.emulation_proxy;
        for output in self.drag.take_output() {
            let event = match output {
                Output::Emulate(input) => {
                    // before it is emulated, because the capture sees it then
                    match &input {
                        Input::Event(
                            addr,
                            Event::Pointer(PointerEvent::Button { button, state, .. }),
                        ) if *button == BTN_LEFT => {
                            let holder = self.fingerprints.get(addr).filter(|_| *state != 0);
                            self.files.set_holder(*addr, holder.cloned());
                        }
                        Input::End(addr, _) | Input::Settings(addr, None) => {
                            self.files.set_holder(*addr, None)
                        }
                        _ => {}
                    }
                    match input {
                        Input::Enter(addr) => proxy.new_session(addr),
                        Input::Event(addr, event) => proxy.consume(event, addr),
                        Input::End(addr, End::Remove) => proxy.remove(addr),
                        Input::End(addr, End::ReleaseKeys) => proxy.release_keys(addr),
                        Input::Settings(addr, settings) => proxy.set_settings(addr, settings),
                        Input::Drag { .. } => {}
                    }
                    continue;
                }
                Output::Arrived { addr, drag } => EmulationEvent::DragArrived {
                    drag,
                    fingerprint: self.fingerprints.get(&addr).cloned().unwrap_or_default(),
                },
                Output::Cancelled { drag } => EmulationEvent::DragCancelled { drag },
            };
            self.event_tx.send(event).expect("channel closed");
        }
        // at the arrival, long before anything is pressed, and after the release
        let own_drag = self.drag.is_own();
        if std::mem::replace(&mut self.own_drag, own_drag) != own_drag {
            proxy.permit_own_mouse(own_drag);
        }
        let dragging = self.drag.is_dragging();
        if std::mem::replace(&mut self.dragging, dragging) != dragging {
            self.event_tx
                .send(EmulationEvent::Dragging(dragging))
                .expect("channel closed");
        }
    }

    /// resolve the settings of a connected peer and hand them to the emulation
    fn apply_incoming(&mut self, addr: SocketAddr) {
        let Some(fingerprint) = self.fingerprints.get(&addr) else {
            return;
        };
        let settings = self.incoming.settings_for(fingerprint);
        if !settings.is_identity() {
            log::info!("{addr}: input from this peer is transformed: {settings:?}");
        }
        self.emulate(target::Input::Settings(addr, Some(settings)));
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
                self.disconnected(addr);
            }
        }
    }

    /// the connection is gone: release what is held there and forget it
    fn disconnected(&mut self, addr: SocketAddr) {
        self.leave(addr);
        self.fingerprints.remove(&addr);
        self.streams.remove(&addr);
        self.emulate(target::Input::Settings(addr, None));
    }

    /// Whether the peer behind `addr` may act, i.e. is still connected and approved. Closes
    /// the connection if the approval was removed since it was accepted.
    async fn may_act(&mut self, addr: SocketAddr) -> bool {
        let Some(fingerprint) = self.fingerprints.get(&addr) else {
            return false;
        };
        if self.listener.is_authorized(fingerprint) {
            return true;
        }
        log::warn!("{addr}: certificate no longer authorized, closing connection");
        self.disconnected(addr);
        self.listener.close(addr).await;
        false
    }

    /// The peer took control through `addr`. Returns `false` if the connection is gone.
    async fn enter(&mut self, addr: SocketAddr, pos: Position) -> bool {
        let Some(fingerprint) = self.listener.get_certificate_fingerprint(addr).await else {
            return false;
        };
        log::info!("releasing capture: {addr} entered this device");
        for other in self.input_gate.enter(&self.fingerprints, addr) {
            log::debug!("releasing keys: the peer now uses {addr}, not {other}");
            self.emulate(target::Input::End(other, End::Remove));
        }
        self.emulate(target::Input::Enter(addr));
        self.event_tx
            .send(EmulationEvent::ReleaseNotify)
            .expect("channel closed");
        self.event_tx
            .send(EmulationEvent::Entered {
                addr,
                pos: to_ipc_pos(pos),
                fingerprint,
            })
            .expect("channel closed");
        true
    }

    /// the peer gave up control
    fn leave(&mut self, addr: SocketAddr) {
        self.input_gate.close(addr);
        self.emulate(target::Input::End(addr, End::Remove));
    }

    /// The pointer of the peer brings dragged files. `yours`: they are held here.
    fn drag(&mut self, addr: SocketAddr, drag: u64, yours: bool) {
        if self.input_gate.is_open(addr) {
            let possible = self.emulation_proxy.emulation_active.get();
            self.emulate(target::Input::Drag {
                addr,
                drag,
                yours,
                possible,
            });
        }
    }

    fn input(&mut self, addr: SocketAddr, event: Event) {
        if !is_known(&event) {
            log::debug!("ignoring an unknown key or button from {addr}");
        } else if self.input_gate.is_open(addr) {
            self.emulate(target::Input::Event(addr, event));
        }
    }

    /// apply and confirm a frame of the peer's input stream
    async fn stream_frame(&mut self, addr: SocketAddr, frame: &[u8]) {
        let stream = self.streams.entry(addr).or_default();
        let received = match stream.frame(frame, Instant::now()) {
            Ok(received) => received,
            Err(e) => {
                log::debug!("ignoring frame from {addr}: {e}");
                return;
            }
        };
        for event in received.events {
            match event {
                StreamEvent::Enter(pos) => {
                    // The visit before used single events and its Leave was lost. The end of
                    // an earlier epoch is always reported.
                    if self.input_gate.is_open(addr) {
                        self.leave(addr);
                    }
                    if !self.enter(addr, pos).await {
                        return;
                    }
                }
                StreamEvent::Drag { drag, yours } => self.drag(addr, drag, yours),
                StreamEvent::Input(event) => self.input(addr, event),
                StreamEvent::Leave => self.leave(addr),
            }
        }
        if let Some(ack) = received.acknowledgement {
            self.listener.reply_raw(addr, &ack.encode()).await;
        }
        if let Some(epoch) = received.repeat_leave {
            log::debug!("{addr} still sends input, telling it to leave again");
            self.listener.reply(addr, ProtoEvent::Leave(epoch)).await;
        }
    }

    /// tell peers again to leave that have not done so yet
    async fn repeat_leaves(&mut self) {
        let now = Instant::now();
        for (&addr, stream) in self.streams.iter_mut() {
            if let Some(epoch) = stream.repeat_leave(now) {
                self.listener.reply(addr, ProtoEvent::Leave(epoch)).await;
            }
        }
    }

    async fn run(mut self) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        let mut last_response = HashMap::new();
        let mut rejected_connections = HashMap::new();
        loop {
            let deadline = self
                .streams
                .values()
                .filter_map(|s| s.next_deadline())
                .min();
            let repeat_leaves = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                    None => std::future::pending().await,
                }
            };
            let drag_deadline = self.drag.next_deadline();
            let drag_deadline = async {
                match drag_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                    None => std::future::pending().await,
                }
            };
            select! {
                _ = drag_deadline => {
                    self.drag.tick(Instant::now());
                    self.carry_out();
                }
                _ = repeat_leaves => self.repeat_leaves().await,
                e = self.listener.next() => {match e {
                    Some(ListenEvent::Msg { event, addr }) => {
                        log::trace!("{event} <-<-<-<-<- {addr}");
                        // a connection that has gone must not act any more
                        if !self.may_act(addr).await {
                            log::debug!("ignoring a message from {addr}: no longer connected");
                            continue;
                        }
                        last_response.insert(addr, Instant::now());
                        let uses_stream = self.streams.get(&addr).is_some_and(|s| s.has_started());
                        match event {
                            // overtaken by the stream of a later visit
                            ProtoEvent::Enter(_) | ProtoEvent::Leave(_) | ProtoEvent::Input(_)
                                if uses_stream =>
                            {
                                log::debug!("ignoring a single event from {addr}: it uses a stream");
                            }
                            ProtoEvent::Enter(pos) => {
                                if self.enter(addr, pos).await {
                                    self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                                }
                            }
                            ProtoEvent::Leave(_) => {
                                self.leave(addr);
                                self.listener.reply(addr, ProtoEvent::Ack(0)).await;
                            }
                            ProtoEvent::Input(event) => self.input(addr, event),
                            ProtoEvent::Ping => {
                                // First, so that the peer usually knows before it may send
                                // input. Peers that don't know this message ignore it.
                                self.listener.reply_raw(addr, &CAPABILITY).await;
                                self.listener.announce_clipboard(addr).await;
                                self.listener.announce_settings(addr).await;
                                self.listener.reply(addr, ProtoEvent::Pong(self.emulation_proxy.emulation_active.get())).await
                            }
                            // Peer's version handshake reply (or proactive Hello
                            // from an older main build). We already sent our own
                            // Hello on Accept, so record the peer's commit without
                            // echoing again.
                            ProtoEvent::Hello { commit } => {
                                self.event_tx.send(EmulationEvent::PeerHello { addr, commit }).expect("channel closed");
                            }
                            _ => {}
                        }
                    }
                    Some(ListenEvent::Frame { frame, addr }) => {
                        if !self.may_act(addr).await {
                            log::debug!("ignoring frame from {addr}: no longer connected");
                            continue;
                        }
                        last_response.insert(addr, Instant::now());
                        self.stream_frame(addr, &frame).await;
                    }
                    Some(ListenEvent::Accept { addr, fingerprint }) => {
                        // it has to enter first, also if the address was used before
                        self.input_gate.close(addr);
                        self.streams.remove(&addr);
                        self.fingerprints.insert(addr, fingerprint.clone());
                        self.apply_incoming(addr);
                        // Initiate the version handshake from the listen side: v0.11.0
                        // connect-side receive_loop silently skips unknown EventType::Hello,
                        // whereas v0.11.0 listeners would drop the connection (#559).
                        self.listener.reply(addr, ProtoEvent::Hello { commit: local_commit() }).await;
                        self.event_tx.send(EmulationEvent::Connected { addr, fingerprint }).expect("channel closed");
                    }
                    Some(ListenEvent::Closed { addr }) => {
                        self.disconnected(addr);
                        if last_response.remove(&addr).is_some() {
                            self.event_tx.send(EmulationEvent::Disconnected { addr }).expect("channel closed");
                        }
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
                    if matches!(event, EmulationEvent::EmulationDisabled) {
                        self.drag.emulation_lost(Instant::now());
                        self.carry_out();
                    }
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
                        self.emulate(target::Input::End(addr, End::ReleaseKeys));
                        // the peer has to tell this one from the next time it enters
                        let epoch = self.streams.get_mut(&addr).and_then(|s| s.close(Instant::now()));
                        self.listener.reply(addr, ProtoEvent::Leave(epoch.unwrap_or(0))).await;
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
                    EmulationRequest::FileHelper(message) => self.file_helper(message),
                    EmulationRequest::OwnHand(holds) => {
                        self.drag.own_hand(holds, Instant::now());
                        self.carry_out();
                    }
                    EmulationRequest::CancelDrag => {
                        self.drag.cancel(Instant::now());
                        self.carry_out();
                    }
                    EmulationRequest::Terminate => break,
                },
                _ = interval.tick() => {
                    self.prune_fingerprints().await;
                    let silent = last_response
                        .iter()
                        .filter(|(_, at)| at.elapsed() > SILENCE_LIMIT)
                        .map(|(&addr, _)| addr)
                        .collect::<Vec<_>>();
                    for addr in silent {
                        last_response.remove(&addr);
                        log::warn!("releasing keys: {addr} not responding!");
                        // the whole visit ends, not just what is held at the moment
                        self.disconnected(addr);
                        self.event_tx.send(EmulationEvent::Disconnected { addr }).expect("channel closed");
                        self.listener.close(addr).await;
                    }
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
    /// see [`InputEmulation::permit_own_mouse`]
    PermitOwnMouse(bool),
    Terminate,
    Reenable,
}

impl EmulationProxy {
    fn new(
        backend: Option<input_emulation::Backend>,
        window_id: Arc<Mutex<Option<WindowIdentifier>>>,
        notify_startup: Option<CancellationToken>,
    ) -> Self {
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
            window_id,
            notify_startup,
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

    fn permit_own_mouse(&self, permit: bool) {
        self.request_tx
            .send(ProxyRequest::PermitOwnMouse(permit))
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
    window_id: Arc<Mutex<Option<input_emulation::WindowIdentifier>>>,
    notify_startup: Option<CancellationToken>,
}

impl EmulationTask {
    async fn run(mut self) {
        if let Some(startup) = self.notify_startup.clone() {
            tokio::select! {
                _ = startup.cancelled() => {}
                // emulation is not active yet -> other requests are ignored
                _ = wait_for_termination(&mut self.request_rx, &mut self.settings) => return,
            }
        }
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
                    ProxyRequest::ReleaseKeys(..)
                    | ProxyRequest::NewSession(..)
                    | ProxyRequest::PermitOwnMouse(_) => { /* emulation inactive => ignore */ }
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
            r = InputEmulation::new(self.backend, self.window_id.clone()) => r?,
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
                    ProxyRequest::PermitOwnMouse(permit) => emulation.permit_own_mouse(permit),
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
/// Which one it uses shows only when it enters through it, so every connection starts
/// closed. Closing a connection's input (instead of the connection) keeps its pings
/// answered either way.
#[derive(Default)]
struct InputGate {
    open: HashSet<SocketAddr>,
}

impl InputGate {
    /// The peer entered through `addr`: only this one of its connections may
    /// send input. Returns the others, whose held input has to be released.
    fn enter(
        &mut self,
        fingerprints: &HashMap<SocketAddr, String>,
        addr: SocketAddr,
    ) -> Vec<SocketAddr> {
        let Some(peer) = fingerprints.get(&addr) else {
            return vec![];
        };
        let mut others = fingerprints
            .iter()
            .filter(|&(&other, fp)| other != addr && fp == peer)
            .map(|(&other, _)| other)
            .filter(|other| self.open.remove(other))
            .collect::<Vec<_>>();
        others.sort();
        self.open.insert(addr);
        others
    }

    /// Control was handed over: input still on its way must not press anything
    /// again. The next `Enter` reopens the connection.
    fn close(&mut self, addr: SocketAddr) {
        self.open.remove(&addr);
    }

    fn is_open(&self, addr: SocketAddr) -> bool {
        self.open.contains(&addr)
    }
}

/// How long a connected peer may be silent. It pings twice a second and gives up on us after
/// two seconds without an answer, so a short gap in the network must not end a visit here that
/// goes on there.
const SILENCE_LIMIT: Duration = Duration::from_secs(3);

/// Whether some backend can emulate this. A key or button that none knows must not be
/// tracked as held either.
fn is_known(event: &Event) -> bool {
    match *event {
        Event::Keyboard(KeyboardEvent::Key { key, .. }) => scancode::Linux::try_from(key).is_ok(),
        // the mouse buttons of evdev; Linux backends pass on more than the named ones
        Event::Pointer(PointerEvent::Button { button, .. }) => (0x110..=0x117).contains(&button),
        _ => true,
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
            ProxyRequest::ReleaseKeys(_)
            | ProxyRequest::NewSession(_)
            | ProxyRequest::PermitOwnMouse(_) => continue,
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
pub(crate) mod tests {
    use super::*;
    use crate::clipboard::Clipboard;
    use crate::connect::tests::{
        Local, Lose, certificate, enter, key, keys, local, lossy_relay, relay_to, until,
    };
    use crate::settings_sync::SettingsSync;
    use input_event::BTN_FORWARD;
    use std::net::UdpSocket;
    use tokio::time::timeout;

    /// the real receiving side, with a recorder in place of the emulation
    pub(crate) struct Remote {
        pub(crate) addr: SocketAddr,
        /// what would be emulated
        emulated: Receiver<ProxyRequest>,
        requests: Sender<EmulationRequest>,
        events: Receiver<EmulationEvent>,
        authorized_keys: crate::crypto::AuthorizedKeys,
        _proxy_events: Sender<EmulationEvent>,
    }

    impl Remote {
        async fn start(
            cert: webrtc_dtls::crypto::Certificate,
            keys: crate::crypto::AuthorizedKeys,
        ) -> Self {
            Self::start_with(cert, keys, Clipboard::unsupported()).await
        }

        pub(crate) async fn start_with(
            cert: webrtc_dtls::crypto::Certificate,
            keys: crate::crypto::AuthorizedKeys,
            clipboard: Clipboard,
        ) -> Self {
            let (settings, _) = SettingsSync::new(keys.clone());
            Self::start_syncing(cert, keys, clipboard, settings).await
        }

        pub(crate) async fn start_syncing(
            cert: webrtc_dtls::crypto::Certificate,
            keys: crate::crypto::AuthorizedKeys,
            clipboard: Clipboard,
            settings: SettingsSync,
        ) -> Self {
            let files = settings.files().clone();
            // The listener does not reveal which port it got, so find a free one. Another test
            // may take it before the listener does.
            let mut attempts = 0;
            let (port, listener) = loop {
                let port = {
                    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind");
                    socket.local_addr().expect("addr").port()
                };
                let (cert, keys) = (cert.clone(), keys.clone());
                let (clipboard, settings) = (clipboard.clone(), settings.clone());
                match LanMouseListener::new(port, cert, keys, clipboard, settings).await {
                    Ok(listener) => break (port, listener),
                    Err(e) => assert!(attempts < 20, "listen: {e}"),
                }
                attempts += 1;
            };
            let (proxy_tx, emulated) = channel();
            let (proxy_events, proxy_event_rx) = channel();
            let (requests, request_rx) = channel();
            let (event_tx, events) = channel();
            let task = ListenTask {
                listener,
                emulation_proxy: EmulationProxy {
                    emulation_active: Rc::new(Cell::new(true)),
                    exit_requested: Default::default(),
                    request_tx: proxy_tx,
                    event_rx: proxy_event_rx,
                    task: spawn_local(async {}),
                },
                request_rx,
                event_tx,
                incoming: IncomingConfig::default(),
                fingerprints: Default::default(),
                input_gate: Default::default(),
                streams: Default::default(),
                files,
                drag: Default::default(),
                dragging: false,
                own_drag: false,
            };
            spawn_local(task.run());
            Self {
                addr: SocketAddr::from(([127, 0, 0, 1], port)),
                emulated,
                requests,
                events,
                authorized_keys: keys,
                _proxy_events: proxy_events,
            }
        }

        async fn next(&mut self) -> ProxyRequest {
            timeout(Duration::from_secs(10), self.emulated.recv())
                .await
                .expect("nothing emulated in time")
                .expect("channel closed")
        }

        /// the next `count` input events; they must not be interrupted by a release
        pub(crate) async fn inputs(&mut self, count: usize) -> Vec<Event> {
            let mut inputs = vec![];
            while inputs.len() < count {
                match self.next().await {
                    ProxyRequest::Input(event, _) => inputs.push(event),
                    ProxyRequest::Settings(..)
                    | ProxyRequest::NewSession(_)
                    | ProxyRequest::PermitOwnMouse(_) => {}
                    _ => panic!("released after {} events", inputs.len()),
                }
            }
            inputs
        }

        /// what the file helper of the remote device would say
        pub(crate) fn file_helper(&self, message: FileHelper) {
            let request = EmulationRequest::FileHelper(message);
            self.requests.send(request).unwrap();
        }

        /// what the capture of the remote device would say about its own left button
        pub(crate) fn own_hand(&self, holds: Option<bool>) {
            self.requests
                .send(EmulationRequest::OwnHand(holds))
                .unwrap();
        }

        /// the next thing its file helper is told: a drag, and whether it arrived
        pub(crate) async fn drag(&mut self) -> (u64, bool) {
            let mut released = false;
            loop {
                let event = timeout(Duration::from_secs(10), self.events.recv()).await;
                match event.expect("no drag").expect("channel closed") {
                    EmulationEvent::ReleaseNotify => released = true,
                    EmulationEvent::DragArrived { drag, fingerprint } => {
                        assert!(!fingerprint.is_empty());
                        // before the capture is told to hold the pointer and to report the button
                        assert!(released, "the capture is not given up yet");
                        return (drag, true);
                    }
                    EmulationEvent::DragCancelled { drag } => return (drag, false),
                    _ => {}
                }
            }
        }

        /// give up the drag, as before the end of the service
        pub(crate) fn cancel_drag(&self) {
            self.requests.send(EmulationRequest::CancelDrag).unwrap();
        }

        /// a visit has begun, and nothing was emulated before
        pub(crate) async fn new_session(&mut self) {
            loop {
                match self.next().await {
                    ProxyRequest::NewSession(_) => break,
                    ProxyRequest::Settings(..) | ProxyRequest::PermitOwnMouse(_) => {}
                    _ => panic!("expected a visit to begin"),
                }
            }
        }

        /// the peer has left
        pub(crate) async fn removed(&mut self) {
            assert!(matches!(self.next().await, ProxyRequest::Remove(_)));
        }

        /// the local user takes control back from the peer that entered last
        pub(crate) async fn take_back(&mut self) {
            let addr = self.entered().await;
            self.requests.send(EmulationRequest::Release(addr)).unwrap();
            loop {
                match self.next().await {
                    ProxyRequest::ReleaseKeys(_) => break,
                    ProxyRequest::Settings(..) | ProxyRequest::NewSession(_) => {}
                    _ => panic!("expected the keys to be released"),
                }
            }
        }

        /// wait until a connection of the peer enters
        async fn entered(&mut self) -> SocketAddr {
            loop {
                let event = timeout(Duration::from_secs(10), self.events.recv()).await;
                if let Some(EmulationEvent::Entered { addr, .. }) = event.expect("not entered") {
                    return addr;
                }
            }
        }

        /// nothing is emulated or released; connecting is all that may have happened
        pub(crate) async fn assert_no_input(&mut self) {
            let quiet = timeout(Duration::from_millis(200), async {
                while let Some(ProxyRequest::Settings(..) | ProxyRequest::PermitOwnMouse(_)) =
                    self.emulated.recv().await
                {}
            });
            assert!(quiet.await.is_err());
        }

        async fn assert_nothing_emulated(&mut self) {
            let next = timeout(Duration::from_millis(200), self.emulated.recv()).await;
            assert!(next.is_err());
        }
    }

    /// wait until the peer is known to support streams, without entering it
    pub(crate) async fn connect(local: &Local) {
        until(async || {
            let _ = local.send(ProtoEvent::Ping).await;
            local.connection.supports_streams(local.handle).await
        })
        .await;
    }

    /// Both sides over a link that loses `loss` percent of the packets. Also returns the
    /// number of frames sent so far.
    pub(crate) async fn connected(loss: u32) -> (Local, Remote, Rc<Cell<u32>>) {
        let (here, there) = (certificate(), certificate());
        let remote = Remote::start(there.clone(), keys([&here])).await;
        let (relay, frames) = lossy_relay(remote.addr, loss).await;
        let local = Local::to(here, keys([&there]), relay);
        connect(&local).await;
        (local, remote, frames)
    }

    /// both sides over a link that loses what it is told to
    pub(crate) async fn connected_via(lose: Lose) -> (Local, Remote) {
        let (here, there) = (certificate(), certificate());
        let remote = Remote::start(there.clone(), keys([&here])).await;
        let local = Local::to(here, keys([&there]), relay_to(remote.addr, lose).await);
        connect(&local).await;
        (local, remote)
    }

    pub(crate) fn key_event(key: u32, state: u8) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state,
        })
    }

    #[tokio::test]
    async fn events_arrive_with_their_times_unless_the_peer_is_older() {
        local(async {
            let (local, mut remote, _) = connected(0).await;
            let scroll = |time| {
                Event::Pointer(PointerEvent::Axis {
                    time,
                    axis: 0,
                    value: 3.,
                })
            };
            let motion = |time| {
                Event::Pointer(PointerEvent::Motion {
                    time,
                    dx: 1.,
                    dy: 2.,
                })
            };
            // decided when entering: older versions reject frames with times they don't know
            for (version, scrolled, moved) in [(CAPABILITY[1], 12, 34), (2, 12, 0), (1, 0, 0)] {
                local.connection.set_stream_version(version).await;
                local.send(enter()).await.unwrap();
                local.send(ProtoEvent::Input(motion(34))).await.unwrap();
                local.send(ProtoEvent::Input(scroll(12))).await.unwrap();
                let wanted = [motion(moved), scroll(scrolled)];
                assert_eq!(remote.inputs(2).await, wanted);
                local.send(ProtoEvent::Leave(0)).await.unwrap();
                remote.removed().await;
            }
        })
        .await
    }

    #[tokio::test]
    async fn typing_over_a_bad_link_loses_nothing() {
        local(async {
            let (mut local, mut remote, _) = connected(30).await;
            local.send(enter()).await.unwrap();
            let mut typed = vec![];
            for i in (0..300u32).map(|i| i % 200) {
                for event in [key_event(i, 1), key_event(i, 0)] {
                    typed.push(event);
                    local.send(ProtoEvent::Input(event)).await.unwrap();
                    let motion = PointerEvent::Motion {
                        time: 0,
                        dx: 1.,
                        dy: -2.,
                    };
                    local
                        .send(ProtoEvent::Input(Event::Pointer(motion)))
                        .await
                        .unwrap();
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            local.send(ProtoEvent::Leave(0)).await.unwrap();

            let (mut keys, mut distance) = (vec![], (0., 0.));
            loop {
                match remote.next().await {
                    ProxyRequest::Input(Event::Pointer(PointerEvent::Motion { dx, dy, .. }), _) => {
                        distance.0 += dx;
                        distance.1 += dy;
                    }
                    ProxyRequest::Input(event, _) => keys.push(event),
                    ProxyRequest::Remove(_) => break,
                    _ => {}
                }
            }
            assert_eq!(keys, typed);
            assert_eq!(distance, (600., -1200.));
            // reported like the acknowledgement of an older peer, once
            let (handle, event) = local.connection.recv().await;
            assert_eq!(handle, local.handle);
            assert!(matches!(event, ProtoEvent::Ack(_)));
            let more = timeout(Duration::from_millis(200), local.connection.recv()).await;
            assert!(more.is_err());
        })
        .await
    }

    #[tokio::test]
    async fn events_captured_together_are_sent_together() {
        local(async {
            let (local, mut remote, frames) = connected(0).await;
            local.send(enter()).await.unwrap();
            remote.entered().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            let before = frames.get();
            for i in 0..40 {
                local.send(key(i)).await.unwrap();
            }
            remote.inputs(40).await;
            // one, but a busy machine may cause a repetition
            let sent = frames.get() - before;
            assert!((1..=3).contains(&sent), "{sent} frames");
        })
        .await
    }

    #[tokio::test]
    async fn after_a_handoff_input_is_ignored_until_the_next_enter() {
        local(async {
            let (mut local, mut remote, _) = connected(0).await;
            let handle = local.handle;
            local.send(enter()).await.unwrap();
            local.send(key(1)).await.unwrap();
            let addr = remote.entered().await;
            assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);
            assert!(matches!(
                local.connection.recv().await.1,
                ProtoEvent::Ack(_)
            ));

            remote
                .requests
                .send(EmulationRequest::Release(addr))
                .unwrap();
            assert!(matches!(remote.next().await, ProxyRequest::ReleaseKeys(_)));
            // the peer did not get the message and keeps sending: it is repeated
            let mut leaves = vec![];
            while leaves.len() < 3 {
                local.send(key(2)).await.unwrap();
                let received = timeout(Duration::from_millis(10), local.connection.recv()).await;
                if let Ok((_, ProtoEvent::Leave(epoch))) = received {
                    assert!(local.connection.is_current(handle, epoch));
                    leaves.push(epoch);
                }
            }
            assert!(!local.connection.is_current(handle, 0));
            remote.assert_nothing_emulated().await;

            // it leaves and enters again right away
            local.send(ProtoEvent::Leave(0)).await.unwrap();
            local.send(enter()).await.unwrap();
            local.send(key(3)).await.unwrap();
            assert!(!local.connection.is_current(handle, leaves[0]));
            assert_eq!(remote.entered().await, addr);
            assert_eq!(remote.inputs(1).await, [key_event(3, 1)]);

            // again, without the Leave getting through: what is held is released first
            local.send(enter()).await.unwrap();
            local.send(key(4)).await.unwrap();
            remote.removed().await;
            assert_eq!(remote.inputs(1).await, [key_event(4, 1)]);
        })
        .await
    }

    #[tokio::test]
    async fn only_the_connection_entered_last_controls() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let mut remote = Remote::start(there.clone(), keys([&here])).await;
            let first = Local::to(here.clone(), keys([&there]), remote.addr);
            let second = Local::to(here, keys([&there]), remote.addr);
            connect(&first).await;
            connect(&second).await;

            first.send(enter()).await.unwrap();
            first.send(key(1)).await.unwrap();
            let first_addr = remote.entered().await;
            // entering closed the other connection
            while !matches!(remote.next().await, ProxyRequest::NewSession(a) if a == first_addr) {}
            assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);

            second.send(enter()).await.unwrap();
            second.send(key(2)).await.unwrap();
            assert_ne!(remote.entered().await, first_addr);
            assert!(matches!(remote.next().await, ProxyRequest::Remove(a) if a == first_addr));
            assert_eq!(remote.inputs(1).await, [key_event(2, 1)]);

            first.send(key(3)).await.unwrap();
            remote.assert_nothing_emulated().await;
            first.send(enter()).await.unwrap();
            first.send(key(4)).await.unwrap();
            assert_eq!(remote.entered().await, first_addr);
            // its earlier visit has ended, and the other connection is closed
            assert!(matches!(remote.next().await, ProxyRequest::Remove(a) if a == first_addr));
            assert!(matches!(remote.next().await, ProxyRequest::Remove(a) if a != first_addr));
            assert_eq!(remote.inputs(1).await, [key_event(4, 1)]);
        })
        .await
    }

    #[tokio::test]
    async fn a_connection_that_has_not_entered_cannot_send_input() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let mut remote = Remote::start(there.clone(), keys([&here])).await;
            let first = Local::to(here.clone(), keys([&there]), remote.addr);
            connect(&first).await;
            first.connection.send_single(key(1)).await;
            remote.assert_no_input().await;
            first.send(enter()).await.unwrap();
            first.send(key(2)).await.unwrap();
            assert_eq!(remote.inputs(1).await, [key_event(2, 1)]);

            let second = Local::to(here, keys([&there]), remote.addr);
            connect(&second).await;
            second.connection.send_single(key(3)).await;
            remote.assert_no_input().await;
            first.send(key(4)).await.unwrap();
            assert_eq!(remote.inputs(1).await, [key_event(4, 1)]);

            // a peer that only knows single events gets in with its Enter
            second.connection.set_supports_streams(false).await;
            second.send(enter()).await.unwrap();
            remote.removed().await;
            second.connection.send_single(key(5)).await;
            assert_eq!(remote.inputs(1).await, [key_event(5, 1)]);
        })
        .await
    }

    #[tokio::test]
    async fn single_events_after_a_streamed_enter_are_ignored() {
        local(async {
            let (local, mut remote, _) = connected(0).await;
            local.send(enter()).await.unwrap();
            local.send(key(1)).await.unwrap();
            assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);
            for event in [enter(), key(2), ProtoEvent::Leave(0)] {
                local.connection.send_single(event).await;
            }
            remote.assert_no_input().await;
            local.send(key(3)).await.unwrap();
            assert_eq!(remote.inputs(1).await, [key_event(3, 1)]);

            // also between two visits
            local.send(ProtoEvent::Leave(0)).await.unwrap();
            remote.removed().await;
            for event in [enter(), key(2)] {
                local.connection.send_single(event).await;
            }
            remote.assert_no_input().await;
        })
        .await
    }

    #[tokio::test]
    async fn a_stream_releases_what_single_events_left_behind() {
        local(async {
            let (local, mut remote, _) = connected(0).await;
            local.connection.send_single(enter()).await;
            local.connection.send_single(key(1)).await;
            assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);
            // the Leave is lost
            local.send(enter()).await.unwrap();
            local.send(key(2)).await.unwrap();
            remote.removed().await;
            assert_eq!(remote.inputs(1).await, [key_event(2, 1)]);
        })
        .await
    }

    #[tokio::test]
    async fn removing_the_approval_ends_a_visit_at_once() {
        local(async {
            for idle in [false, true] {
                let (mut local, mut remote, _) = connected(0).await;
                local.send(enter()).await.unwrap();
                local.send(key(1)).await.unwrap();
                assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);

                remote.authorized_keys.write().unwrap().clear();
                if !idle {
                    local.send(key(2)).await.unwrap();
                }
                // nothing more is applied, and the peer learns about it
                remote.removed().await;
                loop {
                    let event = timeout(Duration::from_secs(1), local.connection.recv()).await;
                    let (handle, event) = event.expect("not told");
                    if let ProtoEvent::Leave(serial) = event {
                        assert!(local.connection.is_current(handle, serial));
                        break;
                    }
                }
                // neither does it get in any other way
                let _ = local.send(enter()).await;
                let _ = local.send(key(3)).await;
                while let Ok(request) =
                    timeout(Duration::from_millis(200), remote.emulated.recv()).await
                {
                    assert!(!matches!(request, Some(ProxyRequest::Input(..))));
                }
            }
        })
        .await
    }

    #[tokio::test]
    async fn a_closed_connection_releases_what_it_holds_at_once() {
        local(async {
            let (local, mut remote, _) = connected(0).await;
            local.send(enter()).await.unwrap();
            local.send(key(1)).await.unwrap();
            assert_eq!(remote.inputs(1).await, [key_event(1, 1)]);
            let addr = remote.entered().await;
            // noticed along with the next ping
            local.authorized_keys.write().unwrap().clear();
            let start = Instant::now();
            remote.removed().await;
            assert!(start.elapsed() < Duration::from_secs(2));
            let event = timeout(Duration::from_secs(1), remote.events.recv()).await;
            assert!(matches!(
                event,
                Ok(Some(EmulationEvent::Disconnected { addr: a })) if a == addr
            ));
        })
        .await
    }

    #[tokio::test]
    async fn a_lost_connection_is_reported_for_its_visit_only() {
        local(async {
            for streams in [true, false] {
                let (mut local, _remote, _) = connected(0).await;
                let handle = local.handle;
                local.connection.set_supports_streams(streams).await;
                local.send(enter()).await.unwrap();
                local.connection.close_connections().await;
                let lost = loop {
                    let event = timeout(Duration::from_secs(1), local.connection.recv()).await;
                    if let ProtoEvent::Leave(serial) = event.expect("not reported").1 {
                        break serial;
                    }
                };
                assert!(local.connection.is_current(handle, lost));

                // the capture ended already, and entered again before it read the report
                let _ = local.send(ProtoEvent::Leave(0)).await;
                connect(&local).await;
                local.connection.set_supports_streams(streams).await;
                local.send(enter()).await.unwrap();
                assert!(!local.connection.is_current(handle, lost));
            }
        })
        .await
    }

    #[tokio::test]
    async fn unknown_keys_and_buttons_are_ignored() {
        local(async {
            let (local, mut remote, _) = connected(0).await;
            local.send(enter()).await.unwrap();
            let button = |button| {
                Event::Pointer(PointerEvent::Button {
                    time: 0,
                    button,
                    state: 1,
                })
            };
            let unknown = [
                key_event(250, 1),
                key_event(u32::MAX, 1),
                button(0),
                button(0x118),
            ];
            let known = [key_event(248, 1), button(BTN_LEFT), button(BTN_FORWARD)];
            for event in unknown.into_iter().chain(known) {
                local.send(ProtoEvent::Input(event)).await.unwrap();
            }
            assert_eq!(remote.inputs(3).await, known);
        })
        .await
    }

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
        assert!(gate.enter(&fingerprints, addr(1000)).is_empty());
        assert!(gate.is_open(addr(1000)) && !gate.is_open(addr(1001)));
        assert!(!gate.is_open(addr(2000)), "nobody entered through it yet");
        assert!(gate.enter(&fingerprints, addr(2000)).is_empty());
        assert!(gate.is_open(addr(1000)), "other peers are unaffected");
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
        assert!(!gate.is_open(addr(1000)), "a new connection has to enter");
        assert!(gate.enter(&fingerprints, addr(1000)).is_empty());
        assert!(gate.is_open(addr(1000)));
        gate.close(addr(1000));
        assert!(!gate.is_open(addr(1000)));
        assert!(gate.enter(&fingerprints, addr(1000)).is_empty());
        assert!(gate.is_open(addr(1000)));
        // an unknown connection never gets in
        gate.enter(&fingerprints, addr(3000));
        assert!(!gate.is_open(addr(3000)));
    }
}
