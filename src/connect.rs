use crate::client::ClientManager;
use crate::clipboard::{Clipboard, ClipboardConnection};
use crate::config::local_commit;
use crate::crypto::{self, AuthorizedKeys};
use crate::files::Files;
use crate::listen::{LOCAL_IP, decode_event};
use crate::search;
use crate::settings_sync::{self, Opened, SettingsConnection, SettingsSync, is_same_device};
use input_event::Event;
use input_stream::{Acknowledgement, CAPABILITY, Message, RECEIVE_BUFFER_SIZE};
use lan_mouse_ipc::{ClientConfig, ClientHandle, ClientState, DEFAULT_PORT};
use lan_mouse_proto::{MAX_EVENT_SIZE, Position, ProtoEvent};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    rc::Rc,
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::{
    net::UdpSocket,
    sync::{Mutex, Notify},
    task::{JoinSet, spawn_local},
};
use tokio_util::sync::CancellationToken;
use webrtc_dtls::{
    config::{Config, ExtendedMasterSecretType},
    conn::DTLSConn,
    crypto::Certificate,
};
use webrtc_util::Conn;

#[derive(Debug, Error)]
pub(crate) enum LanMouseConnectionError {
    #[error(transparent)]
    Bind(#[from] io::Error),
    #[error(transparent)]
    Dtls(#[from] webrtc_dtls::Error),
    #[error(transparent)]
    Webrtc(#[from] webrtc_util::Error),
    #[error("not connected")]
    NotConnected,
    #[error("emulation is disabled on the target device")]
    TargetEmulationDisabled,
    #[error("Connection timed out")]
    Timeout,
    #[error("peer certificate `{0}` is not authorized")]
    Unauthorized(String),
    #[error("the target device does not confirm input")]
    Unconfirmed,
}

const DEFAULT_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// Minimum time between connection attempts to a client whose handshake failed, and between
/// reports of the same refused certificate (same as for incoming attempts).
/// Without it, every captured input event would start another handshake.
const REFUSED_INTERVAL: Duration = Duration::from_secs(2);

/// How long the known addresses of a device have before it is searched for. In a local
/// network, they need less if it is there.
const SEARCH_AFTER: Duration = Duration::from_millis(300);

type ArcConn = Arc<dyn Conn + Send + Sync>;

/// an open connection and the certificate fingerprint its peer was authorized with
#[derive(Clone)]
struct PeerConn {
    conn: ArcConn,
    fingerprint: String,
    /// Version of the input streams that the peer announced on this connection; 0 if it did
    /// not (yet).
    streams: Rc<Cell<u8>>,
    /// ends [`receive_loop`]
    closed: CancellationToken,
}

impl PeerConn {
    /// Tells the peer, which releases what it holds for us, and ends [`receive_loop`], which
    /// cleans up and ends the visit. The latter also works if the former does not: without a
    /// network, [`Conn::close`] fails and leaves `recv` waiting.
    async fn close(&self) {
        self.closed.cancel();
        let _ = self.conn.close().await;
    }
}

type Conns = Rc<Mutex<HashMap<SocketAddr, PeerConn>>>;

/// The visits of the pointer to peers. Those that support it get an input stream, see
/// [`input_stream`]. It is written to by the capture and sent by [`send_streams`], which also
/// takes care of repetitions.
#[derive(Clone)]
struct Streams {
    streams: Rc<RefCell<HashMap<ClientHandle, Visit>>>,
    /// number of the last epoch. Shared by all peers, so it rises on each connection.
    epoch: Rc<Cell<u32>>,
    /// there may be something to send
    changed: Rc<Notify>,
    /// takes a `Leave` with the number of each visit whose connection is lost
    lost_tx: Sender<(ClientHandle, ProtoEvent)>,
}

struct Visit {
    /// epoch of the stream; single events do not carry it
    number: u32,
    mode: Mode,
    addr: SocketAddr,
    peer: PeerConn,
}

/// Decided once per visit: if single events overtook frames or the other way round, input
/// could get lost or be applied twice.
enum Mode {
    /// the peer had not announced support for streams when it was entered
    Single,
    Stream(input_stream::Sender),
    /// the connection is gone, the capture has been told to end the visit
    Lost,
}

impl Visit {
    /// whether the capture ended the visit, and only the rest of the stream is being sent
    fn has_left(&self) -> bool {
        matches!(&self.mode, Mode::Stream(sender) if sender.has_left())
    }
}

impl Streams {
    fn new(lost_tx: Sender<(ClientHandle, ProtoEvent)>) -> Self {
        Self {
            streams: Default::default(),
            epoch: Default::default(),
            changed: Default::default(),
            lost_tx,
        }
    }

    /// Control enters the peer, or with single events the `Enter` is repeated. Whatever an
    /// earlier epoch still had to send is obsolete. Returns whether the visit uses a stream.
    fn begin(&self, handle: ClientHandle, pos: Position, addr: SocketAddr, peer: PeerConn) -> bool {
        let mut streams = self.streams.borrow_mut();
        if matches!(streams.get(&handle), Some(v) if matches!(v.mode, Mode::Single)) {
            return false;
        }
        // 0 stands for "no epoch" in `Leave`
        let number = self.epoch.get().checked_add(1).unwrap_or(1);
        self.epoch.set(number);
        let version = peer.streams.get();
        let streaming = version > 0;
        let mode = match streaming {
            true => Mode::Stream(input_stream::Sender::begin(number, pos).for_version(version)),
            false => Mode::Single,
        };
        let visit = Visit {
            number,
            mode,
            addr,
            peer,
        };
        streams.insert(handle, visit);
        self.changed.notify_one();
        streaming
    }

    /// Add input to the stream that is open over `conn`.
    fn push(
        &self,
        handle: ClientHandle,
        event: Event,
        conn: &ArcConn,
    ) -> Result<(), LanMouseConnectionError> {
        let mut streams = self.streams.borrow_mut();
        let sender = match streams.get_mut(&handle) {
            // after a reconnect, the peer has to be entered again
            Some(Visit {
                mode: Mode::Stream(sender),
                peer,
                ..
            }) if Arc::ptr_eq(&peer.conn, conn) => sender,
            _ => return Err(LanMouseConnectionError::NotConnected),
        };
        sender.push(event);
        self.changed.notify_one();
        match sender.has_failed() {
            true => Err(LanMouseConnectionError::Unconfirmed),
            false => Ok(()),
        }
    }

    /// Say that the pointer brings the files of `drag`, right after [`Self::begin`]. `yours`: the
    /// peer itself holds the button. Returns `false` if the visit does not use a stream.
    fn drag(&self, handle: ClientHandle, drag: u64, yours: bool) -> bool {
        let mut streams = self.streams.borrow_mut();
        match streams.get_mut(&handle).map(|visit| &mut visit.mode) {
            Some(Mode::Stream(sender)) => {
                sender.drag(drag, yours);
                self.changed.notify_one();
                true
            }
            _ => false,
        }
    }

    /// Control leaves the peer. With a stream, this is repeated in the background until
    /// confirmed. Returns whether that is the case.
    fn leave(&self, handle: ClientHandle) -> bool {
        let mut streams = self.streams.borrow_mut();
        match streams.get_mut(&handle).map(|visit| &mut visit.mode) {
            Some(Mode::Stream(sender)) => {
                sender.leave();
                self.changed.notify_one();
                true
            }
            Some(Mode::Single | Mode::Lost) => {
                streams.remove(&handle);
                false
            }
            None => false,
        }
    }

    fn remove(&self, handle: ClientHandle) {
        self.streams.borrow_mut().remove(&handle);
    }

    /// Ends the visits that use `conn`, and tells the capture about those still open.
    fn connection_lost(&self, conn: &ArcConn) {
        self.streams.borrow_mut().retain(|&handle, visit| {
            if !Arc::ptr_eq(&visit.peer.conn, conn) || matches!(visit.mode, Mode::Lost) {
                return true;
            }
            if visit.has_left() {
                return false;
            }
            log::warn!("lost client {handle} @ {} while controlling it", visit.addr);
            visit.mode = Mode::Lost;
            // the receiver is only gone during shutdown
            let _ = (self.lost_tx).send((handle, ProtoEvent::Leave(visit.number)));
            true
        });
    }

    /// Whether `handle` is being visited, but not over `conn`: that one has to be entered first.
    fn is_lost(&self, handle: ClientHandle, conn: &ArcConn) -> bool {
        self.streams.borrow().get(&handle).is_some_and(|visit| {
            matches!(visit.mode, Mode::Lost)
                || !visit.has_left() && !Arc::ptr_eq(&visit.peer.conn, conn)
        })
    }

    /// Returns whether the peer thereby accepted the current epoch.
    fn acknowledged(&self, handle: ClientHandle, conn: &ArcConn, ack: Acknowledgement) -> bool {
        let mut streams = self.streams.borrow_mut();
        match streams.get_mut(&handle) {
            Some(Visit {
                mode: Mode::Stream(sender),
                peer,
                ..
            }) if Arc::ptr_eq(&peer.conn, conn) => {
                self.changed.notify_one();
                sender.acknowledged(ack)
            }
            _ => false,
        }
    }

    /// The frames to send now, or `None` if the peer stopped confirming them. Forgets streams
    /// that have ended.
    fn due(&self, now: Instant) -> Vec<(ClientHandle, SocketAddr, PeerConn, Option<Vec<u8>>)> {
        let mut due = vec![];
        self.streams.borrow_mut().retain(|&handle, visit| {
            let Mode::Stream(sender) = &mut visit.mode else {
                return true;
            };
            let frame = sender.frame(now);
            if frame.is_some() || sender.has_failed() {
                due.push((handle, visit.addr, visit.peer.clone(), frame));
            }
            !sender.is_finished()
        });
        due
    }

    fn next_deadline(&self) -> Option<Instant> {
        let streams = self.streams.borrow();
        streams
            .values()
            .filter_map(|visit| match &visit.mode {
                Mode::Stream(sender) => sender.next_deadline(),
                Mode::Single | Mode::Lost => None,
            })
            .min()
    }
}

/// Sends the frames of all input streams. Input captured together was added before this
/// task runs and goes out in one frame.
async fn send_streams(streams: Streams, auth: PeerAuth) {
    loop {
        for (handle, addr, peer, frame) in streams.due(Instant::now()) {
            if !auth.is_authorized(&peer.fingerprint) {
                log::warn!("{addr}: certificate no longer authorized, closing connection");
                peer.close().await;
                continue;
            }
            let Some(frame) = frame else {
                // It may hold keys nobody can release any more, except by closing.
                log::warn!("{addr}: client {handle} does not confirm input, closing connection");
                peer.close().await;
                continue;
            };
            if let Err(e) = peer.conn.send(&frame).await {
                log::warn!("client {handle} failed to send: {e}, closing connection");
                peer.close().await;
            }
        }
        let deadline = streams.next_deadline();
        let repetition = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = streams.changed.notified() => {}
            _ = repetition => {}
        }
    }
}

struct Refusal {
    at: Instant,
    /// refused certificates, empty if the handshake failed for another reason
    fingerprints: Vec<String>,
}

/// decides which peers outgoing connections may talk to and reports the refused ones
#[derive(Clone)]
struct PeerAuth {
    authorized_keys: AuthorizedKeys,
    refused_tx: Sender<String>,
    refusals: Rc<RefCell<HashMap<ClientHandle, Refusal>>>,
    reported: Rc<RefCell<HashMap<String, Instant>>>,
}

impl PeerAuth {
    fn is_authorized(&self, fingerprint: &str) -> bool {
        crypto::is_authorized(&self.authorized_keys, fingerprint)
    }

    /// Whether a connection attempt would come too soon after a failed handshake.
    /// Approving a refused certificate ends the wait.
    fn must_wait(&self, handle: ClientHandle) -> bool {
        self.refusals.borrow().get(&handle).is_some_and(|r| {
            r.at.elapsed() < REFUSED_INTERVAL
                && !r.fingerprints.iter().any(|fp| self.is_authorized(fp))
        })
    }

    fn handshake_failed(&self, handle: ClientHandle, refused: Option<String>) {
        let mut refusals = self.refusals.borrow_mut();
        let refusal = refusals.entry(handle).or_insert_with(|| Refusal {
            at: Instant::now(),
            fingerprints: vec![],
        });
        refusal.at = Instant::now();
        refusal.fingerprints.extend(refused);
    }

    /// tell the frontends about a refused peer so that the user can approve it
    fn report(&self, addr: SocketAddr, fingerprint: &str) {
        let mut reported = self.reported.borrow_mut();
        reported.retain(|_, at| at.elapsed() < REFUSED_INTERVAL);
        if reported.contains_key(fingerprint) {
            return;
        }
        reported.insert(fingerprint.to_owned(), Instant::now());
        log::warn!(
            "refusing to send input to {addr}: the peer presented an unapproved certificate \
             ({fingerprint}). If this is the fingerprint of your other machine, approve it in \
             the Perry menu or run `lan-mouse cli authorize-key <name> {fingerprint}`"
        );
        // the receiver is only gone during shutdown
        let _ = self.refused_tx.send(fingerprint.to_owned());
    }
}

async fn connect(
    addr: SocketAddr,
    cert: Certificate,
    authorized_keys: AuthorizedKeys,
) -> Result<(PeerConn, SocketAddr), (SocketAddr, LanMouseConnectionError)> {
    log::info!("connecting to {addr} ...");
    let conn = Arc::new(
        UdpSocket::bind((LOCAL_IP, 0))
            .await
            .map_err(|e| (addr, e.into()))?,
    );
    conn.connect(addr).await.map_err(|e| (addr, e.into()))?;
    let refused = Arc::new(OnceLock::new());
    let verify_peer_certificate = {
        let refused = refused.clone();
        crypto::peer_verifier(authorized_keys, move |fingerprint| {
            let _ = refused.set(fingerprint);
        })
    };
    let config = Config {
        certificates: vec![cert],
        server_name: "ignored".to_owned(),
        // only skips the CA chain and host name check, which self-signed certificates
        // cannot pass; `verify_peer_certificate` still runs and checks the fingerprint
        insecure_skip_verify: true,
        verify_peer_certificate: Some(verify_peer_certificate),
        extended_master_secret: ExtendedMasterSecretType::Require,
        ..Default::default()
    };
    let timeout = tokio::time::sleep(DEFAULT_CONNECTION_TIMEOUT);
    tokio::select! {
        _ = timeout => Err((addr, LanMouseConnectionError::Timeout)),
        result = DTLSConn::new(conn, config, true, None) => match result {
            Ok(dtls_conn) => {
                let certs = dtls_conn.connection_state().await.peer_certificates;
                let Some(cert) = certs.first() else {
                    return Err((addr, webrtc_dtls::Error::ErrNoCertificates.into()));
                };
                let fingerprint = crypto::generate_fingerprint(cert);
                let conn = Arc::new(dtls_conn);
                let streams = Default::default();
                let peer = PeerConn {
                    conn,
                    fingerprint,
                    streams,
                    closed: CancellationToken::new(),
                };
                Ok((peer, addr))
            }
            Err(e) => Err((addr, match refused.get() {
                Some(fingerprint) => LanMouseConnectionError::Unauthorized(fingerprint.clone()),
                None => e.into(),
            })),
        }
    }
}

/// Connect to the device with this fingerprint at an address other than `known`.
async fn search_and_connect(
    fingerprint: &str,
    port: u16,
    known: &[SocketAddr],
    cert: Certificate,
) -> Option<(PeerConn, SocketAddr)> {
    tokio::time::sleep(SEARCH_AFTER).await;
    log::info!("searching for the device in the local network ...");
    let found = search::find(fingerprint, port).await;
    let ip = found.unwrap_or_else(|e| {
        log::warn!("cannot search in the local network: {e}");
        None
    })?;
    let addr = SocketAddr::new(ip, port);
    if known.contains(&addr) {
        return None;
    }
    // Anyone can claim to be it, so nobody else is accepted, or shown to the user.
    let only = HashMap::from([(fingerprint.to_owned(), String::new())]);
    match connect(addr, cert, Arc::new(RwLock::new(only))).await {
        Ok(conn) => Some(conn),
        Err((_, e)) => {
            log::warn!("failed to connect to {addr}, where the device seemed to be: `{e}`");
            None
        }
    }
}

/// `device`: the fingerprint of the device it is for and the port it listens on, if it is
/// known. It is searched for if it is not at one of the addresses. Another approved device
/// that has got its address is only taken if it is not found.
async fn connect_any(
    addrs: &[SocketAddr],
    device: Option<(String, u16)>,
    cert: Certificate,
    handle: ClientHandle,
    auth: &PeerAuth,
) -> Result<(PeerConn, SocketAddr), LanMouseConnectionError> {
    auth.refusals.borrow_mut().remove(&handle);
    let device = device.filter(|(fingerprint, _)| auth.is_authorized(fingerprint));
    let search = async {
        let (fingerprint, port) = device.as_ref()?;
        search_and_connect(fingerprint, *port, addrs, cert.clone()).await
    };
    tokio::pin!(search);
    let mut searching = device.is_some();
    let mut other: Option<(PeerConn, SocketAddr)> = None;
    let mut joinset = JoinSet::new();
    for &addr in addrs {
        joinset.spawn_local(connect(addr, cert.clone(), auth.authorized_keys.clone()));
    }
    let connected = loop {
        tokio::select! {
            Some(result) = joinset.join_next() => match result.expect("join error") {
                Ok(conn) => {
                    let is_other = |(fp, _): &(String, u16)| *fp != conn.0.fingerprint;
                    if !searching || !device.as_ref().is_some_and(is_other) {
                        break conn;
                    }
                    log::info!("{} is another device now", conn.1);
                    if let Some((unused, _)) = other.replace(conn) {
                        unused.close().await;
                    }
                }
                Err((a, LanMouseConnectionError::Unauthorized(fingerprint))) => {
                    auth.report(a, &fingerprint);
                    auth.handshake_failed(handle, Some(fingerprint));
                }
                Err((a, e)) => {
                    log::warn!("failed to connect to {a}: `{e}`");
                    if matches!(e, LanMouseConnectionError::Dtls(_)) {
                        auth.handshake_failed(handle, None);
                    }
                }
            },
            found = &mut search, if searching => {
                searching = false;
                if let Some(conn) = found.or_else(|| other.take()) {
                    break conn;
                }
            }
            else => return Err(LanMouseConnectionError::NotConnected),
        }
    };
    if let Some((unused, _)) = other {
        unused.close().await;
    }
    auth.refusals.borrow_mut().remove(&handle);
    Ok(connected)
}

/// Opens connections in the background: when there is input to send, for [`SettingsSync`], and
/// for [`crate::redial`].
#[derive(Clone)]
pub(crate) struct Connector {
    cert: Certificate,
    client_manager: ClientManager,
    auth: PeerAuth,
    conns: Conns,
    connecting: Rc<Mutex<HashSet<ClientHandle>>>,
    recv_tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
    streams: Streams,
    clipboard: Clipboard,
    settings: SettingsSync,
}

impl Connector {
    pub(crate) fn client(&self, handle: ClientHandle) -> Option<(ClientConfig, ClientState)> {
        self.client_manager.get_state(handle)
    }

    pub(crate) fn clients(&self) -> Vec<(ClientHandle, ClientConfig, ClientState)> {
        self.client_manager.get_client_states()
    }

    /// whether there is a connection that was opened from here
    pub(crate) async fn is_connected(&self, handle: ClientHandle) -> bool {
        match self.client_manager.active_addr(handle) {
            Some(addr) => self.conns.lock().await.contains_key(&addr),
            None => false,
        }
    }

    /// Does nothing if there is a connection, or an attempt is under way or has just failed.
    pub(crate) async fn connect(&self, handle: ClientHandle) {
        if self.is_connected(handle).await {
            return;
        }
        let mut connecting = self.connecting.lock().await;
        if !connecting.contains(&handle) && !self.auth.must_wait(handle) {
            connecting.insert(handle);
            // what it is dialled for, as of now
            let device = self.client_manager.get_state(handle).map(|(c, _)| c);
            spawn_local(connect_to_handle(self.clone(), handle, device));
        }
    }
}

pub(crate) struct LanMouseConnection {
    client_manager: ClientManager,
    auth: PeerAuth,
    conns: Conns,
    recv_rx: Receiver<(ClientHandle, ProtoEvent)>,
    streams: Streams,
    connector: Connector,
    /// runs [`send_streams`] as long as this exists
    _stream_task: JoinSet<()>,
}

impl LanMouseConnection {
    /// `refused_tx` receives the certificate fingerprint of every refused peer
    pub(crate) fn new(
        cert: Certificate,
        client_manager: ClientManager,
        authorized_keys: AuthorizedKeys,
        refused_tx: Sender<String>,
        clipboard: Clipboard,
        settings: SettingsSync,
    ) -> Self {
        let (recv_tx, recv_rx) = channel();
        let auth = PeerAuth {
            authorized_keys,
            refused_tx,
            refusals: Default::default(),
            reported: Default::default(),
        };
        let conns = Conns::default();
        let streams = Streams::new(recv_tx.clone());
        let mut stream_task = JoinSet::new();
        stream_task.spawn_local(send_streams(streams.clone(), auth.clone()));
        let connector = Connector {
            cert,
            client_manager: client_manager.clone(),
            auth: auth.clone(),
            conns: conns.clone(),
            connecting: Default::default(),
            recv_tx,
            ping_response: Default::default(),
            streams: streams.clone(),
            clipboard,
            settings,
        };
        Self {
            client_manager,
            auth,
            conns,
            recv_rx,
            streams,
            connector,
            _stream_task: stream_task,
        }
    }

    pub(crate) fn connector(&self) -> Connector {
        self.connector.clone()
    }

    pub(crate) fn files(&self) -> &Files {
        self.connector.settings.files()
    }

    /// The fingerprint of this client if it is connected and dragged files can go there: both
    /// file helpers are ready, and input can be sent.
    pub(crate) async fn takes_files(&self, handle: ClientHandle) -> Option<String> {
        let addr = self.client_manager.active_addr(handle)?;
        let peer = self.conns.lock().await.get(&addr).cloned()?;
        let possible = self.files().is_helper_ready()
            && self.files().is_ready_at(&peer.fingerprint)
            && peer.streams.get() > 0
            && self.client_manager.alive(handle);
        possible.then_some(peer.fingerprint)
    }

    /// see [`Streams::drag`]
    pub(crate) fn send_drag(&self, handle: ClientHandle, drag: u64, yours: bool) -> bool {
        self.streams.drag(handle, drag, yours)
    }

    /// Whether `handle` is being controlled over an input stream, so that input may be
    /// sent without waiting for the acknowledgement of `Enter`.
    pub(crate) fn is_streaming(&self, handle: ClientHandle) -> bool {
        let streams = self.streams.streams.borrow();
        streams
            .get(&handle)
            .is_some_and(|visit| matches!(visit.mode, Mode::Stream(_)) && !visit.has_left())
    }

    #[cfg(test)]
    pub(crate) async fn supports_streams(&self, handle: ClientHandle) -> bool {
        let Some(addr) = self.client_manager.active_addr(handle) else {
            return false;
        };
        let conns = self.conns.lock().await;
        conns.get(&addr).is_some_and(|peer| peer.streams.get() > 0)
            && self.client_manager.alive(handle)
    }

    /// as if the announcement had (not) arrived yet
    #[cfg(test)]
    pub(crate) async fn set_supports_streams(&self, supported: bool) {
        self.set_stream_version(if supported { CAPABILITY[1] } else { 0 })
            .await
    }

    /// as if the peer had announced this version
    #[cfg(test)]
    pub(crate) async fn set_stream_version(&self, version: u8) {
        for peer in self.conns.lock().await.values() {
            peer.streams.set(version);
        }
    }

    #[cfg(test)]
    pub(crate) async fn close_connections(&self) {
        let peers: Vec<PeerConn> = self.conns.lock().await.values().cloned().collect();
        for peer in peers {
            peer.close().await;
        }
    }

    /// send a single event, whatever the peer supports
    #[cfg(test)]
    pub(crate) async fn send_single(&self, event: ProtoEvent) {
        let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
        for peer in self.conns.lock().await.values() {
            peer.conn.send(&buf[..len]).await.expect("send");
        }
    }

    /// the other clients that are being controlled
    pub(crate) fn also_visited(&self, handle: ClientHandle) -> Vec<ClientHandle> {
        let streams = self.streams.streams.borrow();
        streams
            .iter()
            .filter(|&(&h, visit)| h != handle && !visit.has_left())
            .map(|(&h, _)| h)
            .collect()
    }

    /// Whether an `Ack` or `Leave` is about the current visit. With an input stream it
    /// carries the number of the epoch, and late repetitions must not affect the next one.
    /// Peers that get single events answer with 0, but a `Leave` because of a lost connection
    /// carries the number in any case.
    pub(crate) fn is_current(&self, handle: ClientHandle, serial: u32) -> bool {
        let streams = self.streams.streams.borrow();
        match streams.get(&handle).filter(|visit| !visit.has_left()) {
            Some(visit) => {
                serial == visit.number || serial == 0 && matches!(visit.mode, Mode::Single)
            }
            None => serial == 0,
        }
    }

    pub(crate) async fn recv(&mut self) -> (ClientHandle, ProtoEvent) {
        self.recv_rx.recv().await.expect("channel closed")
    }

    pub(crate) async fn send(
        &self,
        event: ProtoEvent,
        handle: ClientHandle,
    ) -> Result<(), LanMouseConnectionError> {
        let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
        let buf = &buf[..len];
        if let Some(addr) = self.client_manager.active_addr(handle) {
            let conn = {
                let conns = self.conns.lock().await;
                conns.get(&addr).cloned()
            };
            if let Some(peer) = conn {
                if !self.auth.is_authorized(&peer.fingerprint) {
                    log::warn!("{addr}: certificate no longer authorized, closing connection");
                    self.streams.remove(handle);
                    peer.close().await;
                    return Err(LanMouseConnectionError::Unauthorized(peer.fingerprint));
                }
                let lost = self.streams.is_lost(handle, &peer.conn);
                if let ProtoEvent::Leave(_) = event {
                    if self.streams.leave(handle) || lost {
                        return Ok(());
                    }
                } else if lost {
                    return Err(LanMouseConnectionError::NotConnected);
                }
                if !self.client_manager.alive(handle) {
                    return Err(LanMouseConnectionError::TargetEmulationDisabled);
                }
                match event {
                    ProtoEvent::Enter(pos)
                        if self.streams.begin(handle, pos, addr, peer.clone()) =>
                    {
                        return Ok(());
                    }
                    ProtoEvent::Input(event) if self.is_streaming(handle) => {
                        return self.streams.push(handle, event, &peer.conn);
                    }
                    _ => {}
                }
                if let Err(e) = peer.conn.send(buf).await {
                    log::warn!("client {handle} failed to send: {e}, closing connection");
                    peer.close().await;
                }
                log::trace!("{event} >->->->->- {addr}");
                return Ok(());
            }
        }

        // a stream does not survive its connection
        self.streams.remove(handle);

        self.connector.connect(handle).await;
        Err(LanMouseConnectionError::NotConnected)
    }
}

async fn connect_to_handle(
    connector: Connector,
    handle: ClientHandle,
    device: Option<ClientConfig>,
) -> Result<(), LanMouseConnectionError> {
    let Connector {
        cert,
        client_manager,
        auth,
        conns,
        connecting,
        recv_tx: tx,
        ping_response,
        streams,
        clipboard,
        settings,
    } = connector;
    log::info!("client {handle} connecting ...");
    // sending did not work, figure out active conn.
    if let Some(addrs) = client_manager.get_ips(handle) {
        let port = client_manager.get_port(handle).unwrap_or(DEFAULT_PORT);
        let addrs = addrs
            .into_iter()
            .map(|a| SocketAddr::new(a, port))
            .collect::<Vec<_>>();
        log::info!("client ({handle}) connecting ... (ips: {addrs:?})");
        let fingerprint = client_manager
            .get_state(handle)
            .and_then(|(_, s)| s.fingerprint);
        let known = fingerprint.map(|fingerprint| (fingerprint, port));
        let res = connect_any(&addrs, known, cert, handle, &auth).await;
        let (peer, addr) = match res {
            Ok(c) => c,
            Err(e) => {
                connecting.lock().await.remove(&handle);
                return Err(e);
            }
        };
        // It took a while. Switched off, removed or given to another device, the client is
        // not who this was for: no input goes there, and the clipboard must not.
        let wanted = client_manager
            .get_state(handle)
            .is_some_and(|(config, state)| {
                state.active && device.as_ref().is_some_and(|d| is_same_device(d, &config))
            });
        if !wanted {
            log::info!("client ({handle}) connected @ {addr}, but is not wanted any more");
            connecting.lock().await.remove(&handle);
            peer.close().await;
            return Err(LanMouseConnectionError::NotConnected);
        }
        log::info!("client ({handle}) connected @ {addr}");
        client_manager.set_active_addr(handle, Some(addr));
        if client_manager.set_found_ip(handle, addr.ip()) {
            log::info!("client ({handle}) has another address now");
        }
        conns.lock().await.insert(addr, peer.clone());
        connecting.lock().await.remove(&handle);

        // Do not initiate Hello from the connect side: v0.11.0 listeners break
        // their read loop on unknown EventType::Hello, tearing down the
        // connection (#559). Instead, modern listeners send Hello on Accept and
        // `receive_loop` replies with our commit hash once it receives one.

        let clipboard_conn = clipboard.opened(peer.conn.clone(), peer.fingerprint.clone());
        let opened_for = device.map(|device| Opened {
            client: handle,
            device,
        });
        let settings_conn = settings.opened(
            peer.conn.clone(),
            addr,
            opened_for,
            peer.fingerprint.clone(),
        );

        // poll connection for active
        spawn_local(ping_pong(
            addr,
            peer.clone(),
            auth,
            ping_response.clone(),
            clipboard,
        ));

        // receiver
        spawn_local(receive_loop(
            client_manager,
            handle,
            addr,
            peer,
            conns,
            tx,
            ping_response.clone(),
            streams,
            clipboard_conn,
            settings_conn,
        ));
        return Ok(());
    }
    connecting.lock().await.remove(&handle);
    Err(LanMouseConnectionError::NotConnected)
}

async fn ping_pong(
    addr: SocketAddr,
    peer: PeerConn,
    auth: PeerAuth,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
    clipboard: Clipboard,
) {
    loop {
        let (buf, len) = ProtoEvent::Ping.into();

        // send 4 pings, at least one must be answered
        for _ in 0..4 {
            // the key may have been removed since the handshake
            if !auth.is_authorized(&peer.fingerprint) {
                log::warn!("{addr}: certificate no longer authorized, closing connection");
                peer.close().await;
                return;
            }
            // peers that don't know this message ignore it
            let _ = peer.conn.send(&CAPABILITY).await;
            if let Some(announcement) = clipboard.announcement() {
                let _ = peer.conn.send(&announcement).await;
            }
            let _ = peer.conn.send(&settings_sync::ANNOUNCEMENT).await;
            if let Err(e) = peer.conn.send(&buf[..len]).await {
                log::warn!("{addr}: send error `{e}`, closing connection");
                peer.close().await;
                break;
            }
            log::trace!("PING >->->->->- {addr}");

            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        if !ping_response.borrow_mut().remove(&addr) {
            log::warn!("{addr} did not respond, closing connection");
            peer.close().await;
            return;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn receive_loop(
    client_manager: ClientManager,
    handle: ClientHandle,
    addr: SocketAddr,
    peer: PeerConn,
    conns: Conns,
    tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
    streams: Streams,
    clipboard: ClipboardConnection,
    settings: SettingsConnection,
) {
    let conn = &peer.conn;
    let mut buf = [0u8; RECEIVE_BUFFER_SIZE];
    let mut sent_hello = false;
    loop {
        let received = tokio::select! {
            received = conn.recv(&mut buf) => received,
            _ = peer.closed.cancelled() => break,
        };
        let Ok(len) = received else {
            log::warn!("recv error");
            break;
        };
        if clipboard.received(&buf[..len]) || settings.received(&buf[..len]) {
            continue;
        }
        match Message::decode(&buf[..len]) {
            Some(Message::Capability(version)) => {
                if peer.streams.replace(version) == 0 {
                    log::info!("{addr} supports input streams");
                }
                continue;
            }
            Some(Message::Acknowledgement(ack)) => {
                if streams.acknowledged(handle, conn, ack) {
                    // what older peers answer to `Enter`
                    tx.send((handle, ProtoEvent::Ack(ack.epoch)))
                        .expect("channel closed");
                }
                continue;
            }
            // input is only sent to the listening side
            Some(Message::Frame(_)) => continue,
            None => {}
        }
        match decode_event(&buf[..len]) {
            Ok(event) => {
                log::trace!("{addr} <==<==<== {event}");
                match event {
                    ProtoEvent::Pong(b) => {
                        client_manager.set_active_addr(handle, Some(addr));
                        client_manager.set_alive(handle, b);
                        ping_response.borrow_mut().insert(addr);
                    }
                    ProtoEvent::Hello { commit } => {
                        client_manager.set_peer_commit(handle, Some(commit));
                        if !sent_hello {
                            sent_hello = true;
                            let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = ProtoEvent::Hello {
                                commit: local_commit(),
                            }
                            .into();
                            if let Err(e) = conn.send(&buf[..len]).await {
                                log::debug!("hello reply to {addr} failed: {e}");
                            }
                        }
                    }
                    event => tx.send((handle, event)).expect("channel closed"),
                }
            }
            // Skip undecodable datagrams without dropping the
            // connection. Each DTLS recv is one framed message, so
            // skipping is safe and keeps us forward-compatible with
            // peers that send event types we don't yet know about.
            Err(e) => log::debug!("ignoring undecodable event from {addr}: {e}"),
        }
    }
    disconnect(&client_manager, handle, addr, conn, &conns).await;
    // after the connection was forgotten, so that no visit can begin on it any more
    streams.connection_lost(conn);
    peer.close().await;
}

async fn disconnect(
    client_manager: &ClientManager,
    handle: ClientHandle,
    addr: SocketAddr,
    conn: &ArcConn,
    conns: &Mutex<HashMap<SocketAddr, PeerConn>>,
) {
    log::warn!("client ({handle}) @ {addr} connection closed");
    {
        let mut conns = conns.lock().await;
        // not a newer connection to the same address
        if matches!(conns.get(&addr), Some(peer) if Arc::ptr_eq(&peer.conn, conn)) {
            conns.remove(&addr);
        }
    }
    client_manager.set_active_addr(handle, None);
    client_manager.set_peer_commit(handle, None);
    let active: Vec<SocketAddr> = conns.lock().await.keys().copied().collect();
    log::info!("active connections: {active:?}");
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::listen::server_config;
    use input_event::KeyboardEvent;
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr};
    use tokio::{task::LocalSet, time::timeout};
    use webrtc_dtls::config::ClientAuthType::RequireAnyClientCert;
    use webrtc_util::conn::Listener;

    const TIMEOUT: Duration = Duration::from_secs(10);
    /// DTLS record content type
    const APPLICATION_DATA: u8 = 23;

    pub(crate) fn certificate() -> Certificate {
        Certificate::generate_self_signed(["ignored".to_owned()]).expect("certificate")
    }

    pub(crate) fn keys<'a>(certs: impl IntoIterator<Item = &'a Certificate>) -> AuthorizedKeys {
        let keys = AuthorizedKeys::default();
        for cert in certs {
            authorize(&keys, cert);
        }
        keys
    }

    fn authorize(keys: &AuthorizedKeys, cert: &Certificate) {
        let fingerprint = crypto::certificate_fingerprint(cert);
        keys.write().unwrap().insert(fingerprint, "peer".to_owned());
    }

    /// a server that answers anyone, like an impostor would
    fn accept_all(cert: Certificate) -> Config {
        Config {
            certificates: vec![cert],
            extended_master_secret: ExtendedMasterSecretType::Require,
            client_auth: RequireAnyClientCert,
            ..Default::default()
        }
    }

    /// a remote machine on an ephemeral loopback port, behind a relay that inspects the traffic
    pub(crate) struct Peer {
        /// address of the relay
        pub(crate) addr: SocketAddr,
        events: Rc<RefCell<Vec<ProtoEvent>>>,
        /// datagrams that older builds skip
        pub(crate) unknown: Rc<RefCell<Vec<Vec<u8>>>>,
        /// content type of every DTLS record sent to the peer
        records: Rc<RefCell<Vec<u8>>>,
        /// number of outgoing sockets seen, i.e. connection attempts
        pub(crate) attempts: Rc<RefCell<HashSet<SocketAddr>>>,
    }

    impl Peer {
        pub(crate) async fn start(config: Config) -> Self {
            let own = config.certificates.first();
            let own = own
                .filter(|c| !c.certificate.is_empty())
                .map(crypto::certificate_fingerprint);
            Self::claiming(config, own.unwrap_or_default()).await
        }

        /// answers whoever looks for the device with the fingerprint `own`
        async fn claiming(config: Config, own: String) -> Self {
            let addr = SocketAddr::new(LOCAL_IP, 0);
            let listener = search::listen_as(addr, config, own.into())
                .await
                .expect("listen");
            let server = listener.addr().await.expect("addr");
            let front = Rc::new(UdpSocket::bind("127.0.0.1:0").await.expect("bind"));
            let peer = Self {
                addr: front.local_addr().expect("addr"),
                events: Default::default(),
                unknown: Default::default(),
                records: Default::default(),
                attempts: Default::default(),
            };
            spawn_local(relay(
                front,
                server,
                peer.records.clone(),
                peer.attempts.clone(),
                Rc::new(|_| false),
            ));
            let (events, unknown) = (peer.events.clone(), peer.unknown.clone());
            spawn_local(async move {
                loop {
                    if let Ok((conn, _)) = listener.accept().await {
                        spawn_local(serve(conn, events.clone(), unknown.clone()));
                    }
                }
            });
            peer
        }

        pub(crate) fn received(&self, event: ProtoEvent) -> bool {
            let event = event.to_string();
            self.events.borrow().iter().any(|e| e.to_string() == event)
        }

        fn assert_no_application_data(&self) {
            assert!(!self.records.borrow().is_empty(), "no handshake took place");
            assert!(!self.records.borrow().contains(&APPLICATION_DATA));
            assert!(self.events.borrow().is_empty());
        }
    }

    /// whether a datagram gets lost
    pub(crate) type Lose = Rc<dyn Fn(&[u8]) -> bool>;

    /// whether a datagram is larger than a ping: not part of what keeps the connection
    pub(crate) fn is_input(datagram: &[u8]) -> bool {
        // record header, nonce and tag
        datagram[0] == APPLICATION_DATA && datagram.len() >= 13 + 24 + 5
    }

    /// relay to `server` that loses what it is told to, in both directions
    pub(crate) async fn relay_to(server: SocketAddr, lose: Lose) -> SocketAddr {
        let front = Rc::new(UdpSocket::bind("127.0.0.1:0").await.expect("bind"));
        let addr = front.local_addr().expect("addr");
        spawn_local(relay(
            front,
            server,
            Default::default(),
            Default::default(),
            lose,
        ));
        addr
    }

    /// Relay to `server` that loses `percent` of the datagrams in both directions.
    /// Handshakes and pings are spared: the connection itself is not what is tested.
    /// Also returns the number of frames sent to the server.
    pub(crate) async fn lossy_relay(
        server: SocketAddr,
        percent: u32,
    ) -> (SocketAddr, Rc<Cell<u32>>) {
        let random = Rc::new(Cell::new(1u32));
        let lose = move |datagram: &[u8]| {
            // linear congruential generator
            random.set(
                random
                    .get()
                    .wrapping_mul(1_664_525)
                    .wrapping_add(1_013_904_223),
            );
            is_input(datagram) && (random.get() >> 16) % 100 < percent
        };
        let frames = Rc::new(Cell::new(0));
        let count = frames.clone();
        let forward = move |datagram: &[u8]| {
            count.set(count.get() + u32::from(is_input(datagram)));
            lose(datagram)
        };
        (relay_to(server, Rc::new(forward)).await, frames)
    }

    async fn relay(
        front: Rc<UdpSocket>,
        server: SocketAddr,
        records: Rc<RefCell<Vec<u8>>>,
        attempts: Rc<RefCell<HashSet<SocketAddr>>>,
        lose: Lose,
    ) {
        let mut upstreams: HashMap<SocketAddr, Rc<UdpSocket>> = HashMap::new();
        let mut buf = [0u8; 8192];
        loop {
            let Ok((len, client)) = front.recv_from(&mut buf).await else {
                continue;
            };
            let mut datagram = &buf[..len];
            while datagram.len() >= 13 {
                records.borrow_mut().push(datagram[0]);
                let record = 13 + u16::from_be_bytes([datagram[11], datagram[12]]) as usize;
                datagram = datagram.get(record..).unwrap_or_default();
            }
            attempts.borrow_mut().insert(client);
            let upstream = match upstreams.get(&client) {
                Some(upstream) => upstream.clone(),
                None => {
                    let upstream = Rc::new(UdpSocket::bind("127.0.0.1:0").await.expect("bind"));
                    upstream.connect(server).await.expect("connect");
                    upstreams.insert(client, upstream.clone());
                    spawn_local(relay_back(
                        upstream.clone(),
                        front.clone(),
                        client,
                        lose.clone(),
                    ));
                    upstream
                }
            };
            if !lose(&buf[..len]) {
                let _ = upstream.send(&buf[..len]).await;
            }
        }
    }

    async fn relay_back(
        upstream: Rc<UdpSocket>,
        front: Rc<UdpSocket>,
        client: SocketAddr,
        lose: Lose,
    ) {
        let mut buf = [0u8; 8192];
        while let Ok(len) = upstream.recv(&mut buf).await {
            if !lose(&buf[..len]) {
                let _ = front.send_to(&buf[..len], client).await;
            }
        }
    }

    /// record events and answer like the listening side does
    async fn serve(
        conn: ArcConn,
        events: Rc<RefCell<Vec<ProtoEvent>>>,
        unknown: Rc<RefCell<Vec<Vec<u8>>>>,
    ) {
        let mut buf = [0u8; MAX_EVENT_SIZE];
        while let Ok(len) = conn.recv(&mut buf).await {
            // an old peer skips what it doesn't know
            let Ok(event) = ProtoEvent::try_from(buf) else {
                unknown.borrow_mut().push(buf[..len].to_vec());
                continue;
            };
            events.borrow_mut().push(event);
            if matches!(event, ProtoEvent::Ping) {
                let (buf, len) = ProtoEvent::Pong(true).into();
                let _ = conn.send(&buf[..len]).await;
            }
        }
    }

    /// the local machine with `peer` as its only client
    pub(crate) struct Local {
        pub(crate) connection: LanMouseConnection,
        pub(crate) client_manager: ClientManager,
        pub(crate) handle: ClientHandle,
        refused: Receiver<String>,
        pub(crate) authorized_keys: AuthorizedKeys,
    }

    impl Local {
        fn new(cert: Certificate, authorized_keys: AuthorizedKeys, peer: &Peer) -> Self {
            Self::to(cert, authorized_keys, peer.addr)
        }

        pub(crate) fn to(
            cert: Certificate,
            authorized_keys: AuthorizedKeys,
            peer: SocketAddr,
        ) -> Self {
            Self::with_clipboard(cert, authorized_keys, peer, Clipboard::unsupported())
        }

        pub(crate) fn with_clipboard(
            cert: Certificate,
            authorized_keys: AuthorizedKeys,
            peer: SocketAddr,
            clipboard: Clipboard,
        ) -> Self {
            let (settings, _) = SettingsSync::new(authorized_keys.clone());
            Self::syncing(cert, authorized_keys, peer, clipboard, settings)
        }

        pub(crate) fn syncing(
            cert: Certificate,
            authorized_keys: AuthorizedKeys,
            peer: SocketAddr,
            clipboard: Clipboard,
            settings: SettingsSync,
        ) -> Self {
            let client_manager = ClientManager::default();
            let handle = client_manager.add_client();
            // connections are only wanted for clients that are on
            client_manager.activate_client(handle);
            client_manager.set_fix_ips(handle, vec![peer.ip()]);
            client_manager.set_port(handle, peer.port());
            let (refused_tx, refused) = channel();
            let connection = LanMouseConnection::new(
                cert,
                client_manager.clone(),
                authorized_keys.clone(),
                refused_tx,
                clipboard,
                settings,
            );
            Self {
                authorized_keys,
                connection,
                client_manager,
                handle,
                refused,
            }
        }

        pub(crate) async fn send(&self, event: ProtoEvent) -> Result<(), LanMouseConnectionError> {
            self.connection.send(event, self.handle).await
        }

        /// keep sending until the peer got the event, like moving the mouse would
        pub(crate) async fn send_until_received(&self, event: ProtoEvent, peer: &Peer) {
            until(async || {
                let _ = self.send(event).await;
                peer.received(event)
            })
            .await;
        }

        /// trigger a connection attempt and wait until it failed
        async fn attempt(&self) {
            assert!(self.send(enter()).await.is_err());
            until(async || self.connection.connector.connecting.lock().await.is_empty()).await;
            assert!(self.client_manager.active_addr(self.handle).is_none());
        }

        fn refusals(&self) -> Vec<Vec<String>> {
            let refusals = self.connection.auth.refusals.borrow();
            refusals.values().map(|r| r.fingerprints.clone()).collect()
        }

        async fn next_refused(&mut self) -> String {
            timeout(TIMEOUT, self.refused.recv())
                .await
                .expect("refusal was not reported")
                .expect("channel closed")
        }

        async fn assert_nothing_reported(&mut self) {
            let refused = timeout(Duration::from_millis(50), self.refused.recv()).await;
            assert!(refused.is_err(), "unexpected report: {refused:?}");
        }
    }

    pub(crate) async fn until(mut condition: impl AsyncFnMut() -> bool) {
        timeout(TIMEOUT, async {
            while !condition().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("condition not met in time");
    }

    pub(crate) fn enter() -> ProtoEvent {
        ProtoEvent::Enter(Position::Left)
    }

    pub(crate) fn key(key: u32) -> ProtoEvent {
        ProtoEvent::Input(Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state: 1,
        }))
    }

    pub(crate) async fn local(test: impl Future<Output = ()>) {
        LocalSet::new().run_until(test).await
    }

    #[tokio::test]
    async fn mutually_paired_peers_connect() {
        local(async {
            let (here, there) = (certificate(), certificate());
            // the configuration the real listener uses
            let config = server_config(there.clone(), keys([&here]), |fp| {
                panic!("listener refused {fp}")
            });
            let peer = Peer::start(config).await;
            let mut local = Local::new(here, keys([&there]), &peer);

            local.send_until_received(key(30), &peer).await;

            assert!(peer.records.borrow().contains(&APPLICATION_DATA));
            assert_eq!(peer.attempts.borrow().len(), 1);
            local.assert_nothing_reported().await;
        })
        .await
    }

    /// The handshake takes a while, and the client may be another by the time it is done.
    /// where no device is
    const OLD_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

    #[tokio::test]
    async fn a_device_with_another_address_is_found() {
        local(async {
            let (cert, peer_cert) = (certificate(), certificate());
            let peer = Peer::start(server_config(peer_cert.clone(), keys([&cert]), |_| {})).await;
            let mut local = Local::new(cert, keys([&peer_cert]), &peer);
            let manager = local.client_manager.clone();
            manager.set_fix_ips(local.handle, vec![OLD_IP]);

            // not known which device it is
            local.attempt().await;
            assert!(peer.attempts.borrow().is_empty());

            manager.set_fingerprint(local.handle, crypto::certificate_fingerprint(&peer_cert));
            local.send_until_received(enter(), &peer).await;
            assert_eq!(manager.active_addr(local.handle), Some(peer.addr));
            // it is tried at once the next time
            let ips = manager.get_ips(local.handle).unwrap();
            assert_eq!(ips, HashSet::from([OLD_IP, peer.addr.ip()]));
            let (config, _) = manager.get_state(local.handle).unwrap();
            assert_eq!(config.fix_ips, [OLD_IP]);
            local.assert_nothing_reported().await;
        })
        .await;
    }

    /// whom a client is connected with if `wanted` is not at its address, but `other` is
    async fn connected_instead(wanted: (&Certificate, u16), other: &Certificate) -> String {
        let cert = certificate();
        let peer = Peer::start(server_config(other.clone(), keys([&cert]), |_| {})).await;
        let local = Local::new(cert.clone(), keys([wanted.0, other]), &peer);
        let device = (crypto::certificate_fingerprint(wanted.0), wanted.1);
        let auth = &local.connection.auth;
        let conn = connect_any(&[peer.addr], Some(device), cert, local.handle, auth).await;
        conn.unwrap().0.fingerprint
    }

    #[tokio::test]
    async fn another_device_at_the_old_address_is_not_taken_for_the_wanted_one() {
        local(async {
            let (wanted, other) = (certificate(), certificate());
            let peer = Peer::start(accept_all(wanted.clone())).await;
            let connected = connected_instead((&wanted, peer.addr.port()), &other).await;
            assert_eq!(connected, crypto::certificate_fingerprint(&wanted));
        })
        .await;
    }

    #[tokio::test]
    async fn another_device_is_taken_if_the_wanted_one_is_gone() {
        local(async {
            let (wanted, other) = (certificate(), certificate());
            let unused = UdpSocket::bind((LOCAL_IP, 0)).await.unwrap();
            let port = unused.local_addr().unwrap().port();
            let connected = connected_instead((&wanted, port), &other).await;
            assert_eq!(connected, crypto::certificate_fingerprint(&other));
        })
        .await;
    }

    #[tokio::test]
    async fn an_impostor_that_answers_the_search_is_refused() {
        local(async {
            let (cert, wanted, impostor) = (certificate(), certificate(), certificate());
            let own = crypto::certificate_fingerprint(&wanted);
            let peer = Peer::claiming(accept_all(impostor.clone()), own.clone()).await;
            // not even another approved device
            for approved in [keys([&wanted]), keys([&wanted, &impostor])] {
                let mut local = Local::new(cert.clone(), approved, &peer);
                local.client_manager.set_fix_ips(local.handle, vec![OLD_IP]);
                (local.client_manager).set_fingerprint(local.handle, own.clone());
                local.attempt().await;
                local.assert_nothing_reported().await;
                let ips = local.client_manager.get_ips(local.handle).unwrap();
                assert_eq!(ips, HashSet::from([OLD_IP]));
            }
            peer.assert_no_application_data();
        })
        .await;
    }

    #[tokio::test]
    async fn a_client_that_is_not_wanted_any_more_is_not_connected() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let config = server_config(there.clone(), keys([&here]), |_| {});
            let peer = Peer::start(config).await;
            let local = Local::new(here, keys([&there]), &peer);
            let connector = local.connection.connector();
            let manager = &local.client_manager;
            let changes: [&dyn Fn(); 3] = [
                &|| assert!(manager.deactivate_client(local.handle)),
                &|| assert!(manager.set_hostname(local.handle, Some("other".to_owned()))),
                &|| assert!(manager.remove_client(local.handle).is_some()),
            ];
            for change in changes {
                let attempts = peer.attempts.borrow().len();
                connector.connect(local.handle).await;
                change();
                until(async || connector.connecting.lock().await.is_empty()).await;
                assert!(manager.active_addr(local.handle).is_none());
                assert!(local.connection.conns.lock().await.is_empty());
                // a client that is gone is not even dialled
                if manager.get_state(local.handle).is_none() {
                    break;
                }
                assert_eq!(peer.attempts.borrow().len(), attempts + 1);
                manager.set_hostname(local.handle, None);
                manager.activate_client(local.handle);
            }
            let handle = manager.add_client();
            manager.activate_client(handle);
            manager.set_fix_ips(handle, vec![peer.addr.ip()]);
            manager.set_port(handle, peer.addr.port());
            connector.connect(handle).await;
            until(async || manager.active_addr(handle).is_some()).await;
        })
        .await
    }

    /// `serve` is such a peer: it announces nothing, and a frame would end its connection
    #[tokio::test]
    async fn a_peer_without_support_for_streams_gets_single_events() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let peer = Peer::start(accept_all(there.clone())).await;
            let local = Local::new(here, keys([&there]), &peer);
            local.send_until_received(enter(), &peer).await;
            assert!(!local.connection.is_streaming(local.handle));
            peer.events.borrow_mut().clear();

            let sent = (0..50).map(key).chain([ProtoEvent::Leave(0)]);
            for event in sent.clone() {
                local.send(event).await.unwrap();
            }
            until(async || peer.received(ProtoEvent::Leave(0))).await;
            let events = peer.events.take();
            let received = events.iter().filter(|e| {
                // more than one Enter may have been on its way
                !matches!(e, ProtoEvent::Ping | ProtoEvent::Enter(_))
            });
            assert!(
                received
                    .map(|e| e.to_string())
                    .eq(sent.map(|e| e.to_string()))
            );

            // the announcements along with the pings did no harm
            tokio::time::sleep(Duration::from_millis(2500)).await;
            local.send_until_received(key(99), &peer).await;
            assert_eq!(peer.attempts.borrow().len(), 1);
            // its `Leave` has no epoch
            assert!(local.connection.is_current(local.handle, 0));
        })
        .await
    }

    #[tokio::test]
    async fn unauthorized_peer_is_refused_and_reported() {
        local(async {
            let (here, there, other) = (certificate(), certificate(), certificate());
            let peer = Peer::start(accept_all(there.clone())).await;
            let mut local = Local::new(here, keys([&other]), &peer);

            local.attempt().await;
            assert_eq!(
                local.next_refused().await,
                crypto::certificate_fingerprint(&there)
            );

            // further input must neither reach the peer nor start a handshake per event
            for i in 0..50 {
                assert!(local.send(key(i)).await.is_err());
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(peer.attempts.borrow().len(), 1);
            local.assert_nothing_reported().await;
            peer.assert_no_application_data();

            // the attempt is repeated and reported again after a pause
            tokio::time::sleep(REFUSED_INTERVAL).await;
            local.attempt().await;
            assert_eq!(peer.attempts.borrow().len(), 2);
            local.next_refused().await;
            peer.assert_no_application_data();
        })
        .await
    }

    #[tokio::test]
    async fn authorizing_at_runtime_lets_the_next_attempt_connect() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let authorized_keys = keys([]);
            let peer = Peer::start(accept_all(there.clone())).await;
            let mut local = Local::new(here, authorized_keys.clone(), &peer);

            local.attempt().await;
            local.next_refused().await;
            peer.assert_no_application_data();

            authorize(&authorized_keys, &there);
            // not delayed by the earlier refusal
            assert!(!local.connection.auth.must_wait(local.handle));
            local.send_until_received(key(30), &peer).await;
            assert_eq!(peer.attempts.borrow().len(), 2);
        })
        .await
    }

    #[tokio::test]
    async fn removing_a_key_closes_the_connection_and_refuses_the_next() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let authorized_keys = keys([&there]);
            let peer = Peer::start(accept_all(there.clone())).await;
            let mut local = Local::new(here, authorized_keys.clone(), &peer);
            local.send_until_received(key(30), &peer).await;

            authorized_keys.write().unwrap().clear();
            let refused = local.send(key(31)).await;
            assert!(matches!(
                refused,
                Err(LanMouseConnectionError::Unauthorized(_))
            ));
            until(async || local.connection.conns.lock().await.is_empty()).await;

            local.attempt().await;
            assert_eq!(
                local.next_refused().await,
                crypto::certificate_fingerprint(&there)
            );
            assert!(!peer.received(key(31)));
        })
        .await
    }

    #[tokio::test]
    async fn removing_a_key_closes_an_idle_connection() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let authorized_keys = keys([&there]);
            let peer = Peer::start(accept_all(there)).await;
            let local = Local::new(here, authorized_keys.clone(), &peer);
            local.send_until_received(key(30), &peer).await;

            authorized_keys.write().unwrap().clear();
            until(async || local.connection.conns.lock().await.is_empty()).await;
            assert!(local.client_manager.active_addr(local.handle).is_none());
        })
        .await
    }

    /// The certificates are sent in the clear, so an impostor can present an authorized one.
    #[tokio::test]
    async fn authorized_certificate_without_its_key_is_refused() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let stolen = Certificate {
                certificate: there.certificate.clone(),
                private_key: certificate().private_key,
            };
            let peer = Peer::start(accept_all(stolen)).await;
            let local = Local::new(here, keys([&there]), &peer);

            local.attempt().await;
            assert_eq!(local.refusals(), [Vec::<String>::new()]);
            peer.assert_no_application_data();
        })
        .await
    }

    #[tokio::test]
    async fn missing_or_unparsable_certificate_is_refused() {
        local(async {
            let garbage = Certificate {
                certificate: vec![vec![1, 2, 3].into()],
                private_key: certificate().private_key,
            };
            let missing = Certificate {
                certificate: vec![],
                private_key: certificate().private_key,
            };
            let authorized_keys = keys([&garbage]);
            for cert in [garbage, missing] {
                let peer = Peer::start(accept_all(cert)).await;
                let local = Local::new(certificate(), authorized_keys.clone(), &peer);
                local.attempt().await;
                assert_eq!(local.refusals(), [Vec::<String>::new()]);
                peer.assert_no_application_data();
            }
        })
        .await
    }

    #[test]
    fn verifier_fails_closed() {
        let cert = certificate();
        let authorized_keys = keys([&cert]);
        let verify = crypto::peer_verifier(authorized_keys.clone(), |_| {});
        let certs = [cert.certificate[0].to_vec()];
        assert!(verify(&certs, &[]).is_ok());
        assert!(verify(&[], &[]).is_err());

        // a panic while holding the lock poisons it
        let _ = std::thread::spawn(move || {
            let _guard = authorized_keys.write().unwrap();
            panic!("poison the lock");
        })
        .join();
        assert!(verify(&certs, &[]).is_err());
    }
}
