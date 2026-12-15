use crate::client::ClientManager;
use crate::config::local_commit;
use crate::crypto::{self, AuthorizedKeys};
use lan_mouse_ipc::{ClientHandle, DEFAULT_PORT};
use lan_mouse_proto::{MAX_EVENT_SIZE, ProtoEvent};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    rc::Rc,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::{
    net::UdpSocket,
    sync::Mutex,
    task::{JoinSet, spawn_local},
};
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
}

const DEFAULT_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// Minimum time between connection attempts to a client whose handshake failed, and between
/// reports of the same refused certificate (same as for incoming attempts).
/// Without it, every captured input event would start another handshake.
const REFUSED_INTERVAL: Duration = Duration::from_secs(2);

type ArcConn = Arc<dyn Conn + Send + Sync>;

/// an open connection and the certificate fingerprint its peer was authorized with
#[derive(Clone)]
struct PeerConn {
    conn: ArcConn,
    fingerprint: String,
}

type Conns = Rc<Mutex<HashMap<SocketAddr, PeerConn>>>;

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
        UdpSocket::bind("0.0.0.0:0")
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
                Ok((PeerConn { conn, fingerprint }, addr))
            }
            Err(e) => Err((addr, match refused.get() {
                Some(fingerprint) => LanMouseConnectionError::Unauthorized(fingerprint.clone()),
                None => e.into(),
            })),
        }
    }
}

async fn connect_any(
    addrs: &[SocketAddr],
    cert: Certificate,
    handle: ClientHandle,
    auth: &PeerAuth,
) -> Result<(PeerConn, SocketAddr), LanMouseConnectionError> {
    auth.refusals.borrow_mut().remove(&handle);
    let mut joinset = JoinSet::new();
    for &addr in addrs {
        joinset.spawn_local(connect(addr, cert.clone(), auth.authorized_keys.clone()));
    }
    loop {
        match joinset.join_next().await {
            None => return Err(LanMouseConnectionError::NotConnected),
            Some(r) => match r.expect("join error") {
                Ok(conn) => {
                    auth.refusals.borrow_mut().remove(&handle);
                    return Ok(conn);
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
        };
    }
}

pub(crate) struct LanMouseConnection {
    cert: Certificate,
    client_manager: ClientManager,
    auth: PeerAuth,
    conns: Conns,
    connecting: Rc<Mutex<HashSet<ClientHandle>>>,
    recv_rx: Receiver<(ClientHandle, ProtoEvent)>,
    recv_tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
}

impl LanMouseConnection {
    /// `refused_tx` receives the certificate fingerprint of every refused peer
    pub(crate) fn new(
        cert: Certificate,
        client_manager: ClientManager,
        authorized_keys: AuthorizedKeys,
        refused_tx: Sender<String>,
    ) -> Self {
        let (recv_tx, recv_rx) = channel();
        Self {
            cert,
            client_manager,
            auth: PeerAuth {
                authorized_keys,
                refused_tx,
                refusals: Default::default(),
                reported: Default::default(),
            },
            conns: Default::default(),
            connecting: Default::default(),
            recv_rx,
            recv_tx,
            ping_response: Default::default(),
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
            if let Some(PeerConn { conn, fingerprint }) = conn {
                if !self.auth.is_authorized(&fingerprint) {
                    log::warn!("{addr}: certificate no longer authorized, closing connection");
                    // `receive_loop` ends and cleans up
                    let _ = conn.close().await;
                    return Err(LanMouseConnectionError::Unauthorized(fingerprint));
                }
                if !self.client_manager.alive(handle) {
                    return Err(LanMouseConnectionError::TargetEmulationDisabled);
                }
                match conn.send(buf).await {
                    Ok(_) => {}
                    Err(e) => {
                        log::warn!("client {handle} failed to send: {e}");
                        disconnect(&self.client_manager, handle, addr, &self.conns).await;
                    }
                }
                log::trace!("{event} >->->->->- {addr}");
                return Ok(());
            }
        }

        // check if we are already trying to connect
        let mut connecting = self.connecting.lock().await;
        if !connecting.contains(&handle) && !self.auth.must_wait(handle) {
            connecting.insert(handle);
            // connect in the background
            spawn_local(connect_to_handle(
                self.client_manager.clone(),
                self.cert.clone(),
                self.auth.clone(),
                handle,
                self.conns.clone(),
                self.connecting.clone(),
                self.recv_tx.clone(),
                self.ping_response.clone(),
            ));
        }
        Err(LanMouseConnectionError::NotConnected)
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect_to_handle(
    client_manager: ClientManager,
    cert: Certificate,
    auth: PeerAuth,
    handle: ClientHandle,
    conns: Conns,
    connecting: Rc<Mutex<HashSet<ClientHandle>>>,
    tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
) -> Result<(), LanMouseConnectionError> {
    log::info!("client {handle} connecting ...");
    // sending did not work, figure out active conn.
    if let Some(addrs) = client_manager.get_ips(handle) {
        let port = client_manager.get_port(handle).unwrap_or(DEFAULT_PORT);
        let addrs = addrs
            .into_iter()
            .map(|a| SocketAddr::new(a, port))
            .collect::<Vec<_>>();
        log::info!("client ({handle}) connecting ... (ips: {addrs:?})");
        let res = connect_any(&addrs, cert, handle, &auth).await;
        let (peer, addr) = match res {
            Ok(c) => c,
            Err(e) => {
                connecting.lock().await.remove(&handle);
                return Err(e);
            }
        };
        log::info!("client ({handle}) connected @ {addr}");
        client_manager.set_active_addr(handle, Some(addr));
        conns.lock().await.insert(addr, peer.clone());
        connecting.lock().await.remove(&handle);

        // Best-effort version handshake. Send our commit hash once
        // immediately after the DTLS handshake; the listen side
        // mirrors a Hello back so the receive loop can populate
        // `peer_commit`. Old peers will silently skip this event
        // per the forward-compat handler in [`receive_loop`].
        let (buf, len) = ProtoEvent::Hello {
            commit: local_commit(),
        }
        .into();
        if let Err(e) = peer.conn.send(&buf[..len]).await {
            log::debug!("hello send to {addr} failed: {e}");
        }

        // poll connection for active
        spawn_local(ping_pong(addr, peer.clone(), auth, ping_response.clone()));

        // receiver
        spawn_local(receive_loop(
            client_manager,
            handle,
            addr,
            peer.conn,
            conns,
            tx,
            ping_response.clone(),
        ));
        return Ok(());
    }
    connecting.lock().await.remove(&handle);
    Err(LanMouseConnectionError::NotConnected)
}

async fn ping_pong(
    addr: SocketAddr,
    PeerConn { conn, fingerprint }: PeerConn,
    auth: PeerAuth,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
) {
    loop {
        let (buf, len) = ProtoEvent::Ping.into();

        // send 4 pings, at least one must be answered
        for _ in 0..4 {
            // the key may have been removed since the handshake
            if !auth.is_authorized(&fingerprint) {
                log::warn!("{addr}: certificate no longer authorized, closing connection");
                let _ = conn.close().await;
                return;
            }
            if let Err(e) = conn.send(&buf[..len]).await {
                log::warn!("{addr}: send error `{e}`, closing connection");
                let _ = conn.close().await;
                break;
            }
            log::trace!("PING >->->->->- {addr}");

            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        if !ping_response.borrow_mut().remove(&addr) {
            log::warn!("{addr} did not respond, closing connection");
            let _ = conn.close().await;
            return;
        }
    }
}

async fn receive_loop(
    client_manager: ClientManager,
    handle: ClientHandle,
    addr: SocketAddr,
    conn: ArcConn,
    conns: Conns,
    tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
) {
    let mut buf = [0u8; MAX_EVENT_SIZE];
    while conn.recv(&mut buf).await.is_ok() {
        match buf.try_into() {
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
    log::warn!("recv error");
    disconnect(&client_manager, handle, addr, &conns).await;
}

async fn disconnect(
    client_manager: &ClientManager,
    handle: ClientHandle,
    addr: SocketAddr,
    conns: &Mutex<HashMap<SocketAddr, PeerConn>>,
) {
    log::warn!("client ({handle}) @ {addr} connection closed");
    conns.lock().await.remove(&addr);
    client_manager.set_active_addr(handle, None);
    client_manager.set_peer_commit(handle, None);
    let active: Vec<SocketAddr> = conns.lock().await.keys().copied().collect();
    log::info!("active connections: {active:?}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listen::server_config;
    use input_event::{Event, KeyboardEvent};
    use lan_mouse_proto::Position;
    use std::future::Future;
    use tokio::{task::LocalSet, time::timeout};
    use webrtc_dtls::config::ClientAuthType::RequireAnyClientCert;
    use webrtc_util::conn::Listener;

    const TIMEOUT: Duration = Duration::from_secs(10);
    /// DTLS record content type
    const APPLICATION_DATA: u8 = 23;

    fn certificate() -> Certificate {
        Certificate::generate_self_signed(["ignored".to_owned()]).expect("certificate")
    }

    fn keys<'a>(certs: impl IntoIterator<Item = &'a Certificate>) -> AuthorizedKeys {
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
    struct Peer {
        /// address of the relay
        addr: SocketAddr,
        events: Rc<RefCell<Vec<ProtoEvent>>>,
        /// content type of every DTLS record sent to the peer
        records: Rc<RefCell<Vec<u8>>>,
        /// number of outgoing sockets seen, i.e. connection attempts
        attempts: Rc<RefCell<HashSet<SocketAddr>>>,
    }

    impl Peer {
        async fn start(config: Config) -> Self {
            let listener = webrtc_dtls::listener::listen("127.0.0.1:0", config)
                .await
                .expect("listen");
            let server = listener.addr().await.expect("addr");
            let front = Rc::new(UdpSocket::bind("127.0.0.1:0").await.expect("bind"));
            let peer = Self {
                addr: front.local_addr().expect("addr"),
                events: Default::default(),
                records: Default::default(),
                attempts: Default::default(),
            };
            spawn_local(relay(
                front,
                server,
                peer.records.clone(),
                peer.attempts.clone(),
            ));
            let events = peer.events.clone();
            spawn_local(async move {
                loop {
                    if let Ok((conn, _)) = listener.accept().await {
                        spawn_local(serve(conn, events.clone()));
                    }
                }
            });
            peer
        }

        fn received(&self, event: ProtoEvent) -> bool {
            let event = event.to_string();
            self.events.borrow().iter().any(|e| e.to_string() == event)
        }

        fn assert_no_application_data(&self) {
            assert!(!self.records.borrow().is_empty(), "no handshake took place");
            assert!(!self.records.borrow().contains(&APPLICATION_DATA));
            assert!(self.events.borrow().is_empty());
        }
    }

    async fn relay(
        front: Rc<UdpSocket>,
        server: SocketAddr,
        records: Rc<RefCell<Vec<u8>>>,
        attempts: Rc<RefCell<HashSet<SocketAddr>>>,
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
                    spawn_local(relay_back(upstream.clone(), front.clone(), client));
                    upstream
                }
            };
            let _ = upstream.send(&buf[..len]).await;
        }
    }

    async fn relay_back(upstream: Rc<UdpSocket>, front: Rc<UdpSocket>, client: SocketAddr) {
        let mut buf = [0u8; 8192];
        while let Ok(len) = upstream.recv(&mut buf).await {
            let _ = front.send_to(&buf[..len], client).await;
        }
    }

    /// record events and answer like the listening side does
    async fn serve(conn: ArcConn, events: Rc<RefCell<Vec<ProtoEvent>>>) {
        let mut buf = [0u8; MAX_EVENT_SIZE];
        while conn.recv(&mut buf).await.is_ok() {
            let event: ProtoEvent = buf.try_into().expect("event");
            events.borrow_mut().push(event);
            if matches!(event, ProtoEvent::Ping) {
                let (buf, len) = ProtoEvent::Pong(true).into();
                let _ = conn.send(&buf[..len]).await;
            }
        }
    }

    /// the local machine with `peer` as its only client
    struct Local {
        connection: LanMouseConnection,
        client_manager: ClientManager,
        handle: ClientHandle,
        refused: Receiver<String>,
    }

    impl Local {
        fn new(cert: Certificate, authorized_keys: AuthorizedKeys, peer: &Peer) -> Self {
            let client_manager = ClientManager::default();
            let handle = client_manager.add_client();
            client_manager.set_fix_ips(handle, vec![peer.addr.ip()]);
            client_manager.set_port(handle, peer.addr.port());
            let (refused_tx, refused) = channel();
            let connection =
                LanMouseConnection::new(cert, client_manager.clone(), authorized_keys, refused_tx);
            Self {
                connection,
                client_manager,
                handle,
                refused,
            }
        }

        async fn send(&self, event: ProtoEvent) -> Result<(), LanMouseConnectionError> {
            self.connection.send(event, self.handle).await
        }

        /// keep sending until the peer got the event, like moving the mouse would
        async fn send_until_received(&self, event: ProtoEvent, peer: &Peer) {
            until(async || {
                let _ = self.send(event).await;
                peer.received(event)
            })
            .await;
        }

        /// trigger a connection attempt and wait until it failed
        async fn attempt(&self) {
            assert!(self.send(enter()).await.is_err());
            until(async || self.connection.connecting.lock().await.is_empty()).await;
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

    async fn until(mut condition: impl AsyncFnMut() -> bool) {
        timeout(TIMEOUT, async {
            while !condition().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("condition not met in time");
    }

    fn enter() -> ProtoEvent {
        ProtoEvent::Enter(Position::Left)
    }

    fn key(key: u32) -> ProtoEvent {
        ProtoEvent::Input(Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state: 1,
        }))
    }

    async fn local(test: impl Future<Output = ()>) {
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
