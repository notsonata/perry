use crate::{
    Fingerprint, Identity, Traffic, code,
    registry::{Choice, Link, Registry},
    socket::{Marker, bind},
    steady::Steady,
    tls::{self, Allowed},
};
use quinn::{
    ConnectionError, EndpointConfig, IdleTimeout, TokioRuntime, TransportConfig, VarInt,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::pki_types::CertificateDer;
use std::{
    collections::HashSet,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{Notify, Semaphore, mpsc},
    time::timeout,
};

/// Until a silent connection counts as broken. Wi-Fi has gaps of 100 ms and, while it
/// roams, of seconds. A computer that went to sleep is noticed after this time; if the
/// other one wakes up and goes on, it is told at once that the connection is gone.
const IDLE: Duration = Duration::from_secs(15);
/// several may get lost before the connection breaks
const KEEP_ALIVE: Duration = Duration::from_secs(4);
/// for a dial as a whole, and for how long an accepted connection may take to be ready
const SETUP: Duration = Duration::from_secs(10);
/// Only for the first packets; the default of 333 ms makes a lost one costly.
const INITIAL_RTT: Duration = Duration::from_millis(100);

/// How much may arrive for one stream, and for all, before it is read. What is on its way
/// at 1 Gbit/s during a gap of 30 ms, or at 300 Mbit/s during one of 100 ms.
const STREAM_WINDOW: u32 = 4 * 1024 * 1024;
const RECEIVE_WINDOW: u32 = 32 * 1024 * 1024;
/// Limits what is still sent after the program slows down.
const SEND_WINDOW: u64 = 4 * 1024 * 1024;
const STREAMS: u32 = 64;
/// how much sound may wait to be sent, in bytes: a quarter of a second, uncompressed
const VOICE_BUFFER: usize = 48 * 1024;

/// connections that are being set up at the same time
const PENDING: usize = 32;
/// accepted ones that wait for [`Endpoint::accept`]
const BACKLOG: usize = 32;

/// not sent, but the library wants one
const SERVER_NAME: &str = "perry.invalid";

#[derive(Debug, Error)]
pub enum Error {
    #[error("could not open the UDP socket: {0}")]
    Socket(#[from] io::Error),
    #[error("the certificate cannot be used: {0}")]
    Certificate(#[from] rustls::Error),
    #[error("this device is not allowed here")]
    NotAllowed,
    #[error("the fingerprint is the one of this device")]
    Self_,
    /// One of the two devices does not know the other's certificate.
    #[error("the devices do not accept each other's certificate")]
    Refused,
    #[error("no answer")]
    TimedOut,
    #[error("invalid address: {0}")]
    Address(#[from] quinn::ConnectError),
    #[error("the peer does not follow the protocol")]
    Protocol,
    #[error("connection lost: {0}")]
    Connection(ConnectionError),
}

impl From<ConnectionError> for Error {
    fn from(e: ConnectionError) -> Self {
        let transport_code = match &e {
            ConnectionError::TimedOut => return Self::TimedOut,
            ConnectionError::ApplicationClosed(close)
                if close.error_code == VarInt::from_u32(code::NOT_ALLOWED) =>
            {
                return Self::Refused;
            }
            ConnectionError::TransportError(e) => u64::from(e.code),
            ConnectionError::ConnectionClosed(close) => u64::from(close.error_code),
            _ => 0,
        };
        // RFC 9001, 4.8: a TLS alert
        match transport_code {
            0x100..=0x1ff => Self::Refused,
            _ => Self::Connection(e),
        }
    }
}

pub struct Config {
    /// port 0: any
    pub listen: SocketAddr,
    pub identity: Identity,
    pub allowed: HashSet<Fingerprint>,
    pub traffic: Traffic,
}

/// A connection to an allowed device. Clones are the same connection.
///
/// The endpoint keeps it open until one side calls [`Self::close`].
#[derive(Clone, Debug)]
pub struct Connection {
    quic: quinn::Connection,
    device: Fingerprint,
}

impl Connection {
    /// of the peer, proven in the handshake
    pub fn fingerprint(&self) -> Fingerprint {
        self.device
    }

    pub fn remote_address(&self) -> SocketAddr {
        let address = self.quic.remote_address();
        SocketAddr::new(address.ip().to_canonical(), address.port())
    }

    /// the same for all clones
    pub fn id(&self) -> usize {
        self.quic.stable_id()
    }

    /// for streams and datagrams
    pub fn quic(&self) -> &quinn::Connection {
        &self.quic
    }

    pub fn is_closed(&self) -> bool {
        self.quic.close_reason().is_some()
    }

    /// waits until it has ended, for whatever reason
    pub async fn closed(&self) -> ConnectionError {
        self.quic.closed().await
    }

    pub fn close(&self) {
        self.close_with(code::CLOSED);
    }

    fn close_with(&self, code: u32) {
        self.quic.close(VarInt::from_u32(code), b"");
    }
}

impl Link for Connection {
    fn id(&self) -> usize {
        self.id()
    }
    fn is_closed(&self) -> bool {
        self.is_closed()
    }
}

struct Shared {
    identity: Identity,
    own: Fingerprint,
    allowed: Arc<Allowed>,
    transport: Arc<TransportConfig>,
    /// `allowed` is only changed, and connections are only taken in, while this is locked
    registry: Mutex<Registry<Connection>>,
    /// a connection was taken in
    changed: Notify,
    marker: Marker,
}

/// One UDP socket for the connections to all devices. Dropping it closes them.
pub struct Endpoint {
    quic: quinn::Endpoint,
    shared: Arc<Shared>,
    accepted: tokio::sync::Mutex<mpsc::Receiver<Connection>>,
}

impl Endpoint {
    /// has to be called within a Tokio runtime
    pub fn new(config: Config) -> Result<Self, Error> {
        let Config {
            listen,
            identity,
            allowed: devices,
            traffic,
        } = config;
        let allowed = Arc::new(Allowed::default());
        allowed.set(devices);
        let transport = Arc::new(transport(traffic));

        let tls = tls::server(&identity, allowed.clone())?;
        let tls = QuicServerConfig::try_from(tls)
            .map_err(|_| rustls::Error::General("no cipher for QUIC".into()))?;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(tls));
        server.transport_config(transport.clone());

        let socket = bind(listen, traffic)?;
        let marker = Marker::new(&socket, traffic);
        let quic = quinn::Endpoint::new(
            EndpointConfig::default(),
            Some(server),
            socket,
            Arc::new(TokioRuntime),
        )?;
        let shared = Arc::new(Shared {
            own: identity.fingerprint(),
            identity,
            allowed,
            transport,
            registry: Mutex::new(Registry::new()),
            changed: Notify::new(),
            marker,
        });
        let (sender, accepted) = mpsc::channel(BACKLOG);
        tokio::spawn(accept(quic.clone(), shared.clone(), sender));
        Ok(Self {
            quic,
            shared,
            accepted: accepted.into(),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.quic.local_addr()
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.shared.own
    }

    /// Connects to a device, or returns the connection there already is. If the device
    /// dials at the same time, that may also be the one it opened, which
    /// [`Self::accept`] returns as well ([`Connection::id`] tells).
    pub async fn dial(
        &self,
        addr: SocketAddr,
        fingerprint: Fingerprint,
    ) -> Result<Connection, Error> {
        if fingerprint == self.shared.own {
            return Err(Error::Self_);
        }
        if !self.shared.allowed.contains(&fingerprint) {
            return Err(Error::NotAllowed);
        }
        if let Some(connection) = self.shared.registry().current(fingerprint) {
            return Ok(connection);
        }
        let shared = self.shared.clone();
        let tls = tls::client(&shared.identity, shared.allowed.clone(), fingerprint)?;
        let tls = QuicClientConfig::try_from(tls)
            .map_err(|_| rustls::Error::General("no cipher for QUIC".into()))?;
        let mut config = quinn::ClientConfig::new(Arc::new(tls));
        config.transport_config(shared.transport.clone());
        let connecting = self.quic.connect_with(config, addr, SERVER_NAME)?;

        // Goes on if the caller gives up, because the peer may already use the connection.
        let task = tokio::spawn(async move {
            timeout(SETUP, async {
                let quic = connecting.await?;
                let (connection, _) = shared.set_up(quic).await?;
                Ok(connection)
            })
            .await
            .unwrap_or(Err(Error::TimedOut))
        });
        task.await.unwrap_or(Err(Error::TimedOut))
    }

    /// The next connection that a device opened. `None` after [`Self::close`].
    pub async fn accept(&self) -> Option<Connection> {
        self.accepted.lock().await.recv().await
    }

    /// Replaces the list of allowed devices. Connections to others end at once.
    pub fn set_allowed(&self, devices: HashSet<Fingerprint>) {
        let registry = self.shared.registry();
        self.shared.allowed.set(devices);
        for (device, connection) in registry.all() {
            if !self.shared.allowed.contains(&device) {
                log::info!("{} is not allowed any more", device.short());
                connection.close_with(code::NOT_ALLOWED);
            }
        }
    }

    /// Closes all connections, and waits until the peers were told.
    pub async fn close(&self) {
        self.quic.close(VarInt::from_u32(code::CLOSED), b"");
        self.quic.wait_idle().await;
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.quic.close(VarInt::from_u32(code::CLOSED), b"");
    }
}

fn transport(traffic: Traffic) -> TransportConfig {
    let mut config = TransportConfig::default();
    config
        .max_idle_timeout(Some(IdleTimeout::try_from(IDLE).expect("is a few seconds")))
        .keep_alive_interval(Some(KEEP_ALIVE))
        .initial_rtt(INITIAL_RTT)
        .stream_receive_window(STREAM_WINDOW.into())
        .receive_window(RECEIVE_WINDOW.into())
        .send_window(SEND_WINDOW)
        .max_concurrent_bidi_streams(STREAMS.into())
        .max_concurrent_uni_streams(STREAMS.into());
    if traffic == Traffic::Voice {
        // what is late is of no use: the oldest go first
        config
            .datagram_send_buffer_size(VOICE_BUFFER)
            .congestion_controller_factory(Arc::new(Steady));
    }
    config
}

async fn accept(quic: quinn::Endpoint, shared: Arc<Shared>, accepted: mpsc::Sender<Connection>) {
    let pending = Arc::new(Semaphore::new(PENDING));
    while let Some(incoming) = quic.accept().await {
        let Ok(permit) = pending.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let (shared, accepted) = (shared.clone(), accepted.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let result = timeout(SETUP, async { shared.set_up(incoming.await?).await }).await;
            match result.unwrap_or(Err(Error::TimedOut)) {
                Ok((connection, true)) => {
                    if let Err(e) = accepted.try_send(connection) {
                        log::warn!("too many new connections");
                        let (mpsc::error::TrySendError::Full(connection)
                        | mpsc::error::TrySendError::Closed(connection)) = e;
                        connection.close_with(code::BUSY);
                    }
                }
                Ok((_, false)) => {}
                Err(e) => log::debug!("a connection was not set up: {e}"),
            }
        });
    }
}

impl Shared {
    /// The registry is consistent after every single change, so a panic does not matter.
    fn registry(&self) -> MutexGuard<'_, Registry<Connection>> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Agrees with the peer on the connection to use, see the crate documentation. That is
    /// this one if the second value is true.
    async fn set_up(
        self: &Arc<Self>,
        quic: quinn::Connection,
    ) -> Result<(Connection, bool), Error> {
        let device = peer_fingerprint(&quic).ok_or(Error::Protocol)?;
        if device == self.own {
            quic.close(VarInt::from_u32(code::NOT_ALLOWED), b"");
            return Err(Error::Self_);
        }
        let connection = Connection { quic, device };
        if self.own < device {
            self.decide(connection).await
        } else {
            self.ask(connection).await
        }
    }

    async fn decide(self: &Arc<Self>, connection: Connection) -> Result<(Connection, bool), Error> {
        let mut epoch = [0; 8];
        receive(&connection, &mut epoch).await?;
        {
            let mut registry = self.registry();
            self.check_allowed(&connection)?;
            let new = connection.clone();
            match registry.decide(connection.device, new, u64::from_be_bytes(epoch)) {
                Choice::Taken { replaced } => {
                    if let Some(old) = replaced {
                        old.close_with(code::REPLACED);
                    }
                }
                Choice::Duplicate { of } => {
                    connection.close_with(code::DUPLICATE);
                    return Ok((of, false));
                }
            }
        }
        self.taken(&connection);
        send(&connection, &[1]).await?;
        Ok((connection, true))
    }

    async fn ask(self: &Arc<Self>, connection: Connection) -> Result<(Connection, bool), Error> {
        let device = connection.device;
        let epoch = self.registry().own_epoch(device);
        let mut answer = [0];
        let result = match send(&connection, &epoch.to_be_bytes()).await {
            Ok(()) => receive(&connection, &mut answer).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            let duplicate = matches!(&e, Error::Connection(ConnectionError::ApplicationClosed(c))
                if c.error_code == VarInt::from_u32(code::DUPLICATE));
            if !duplicate {
                self.registry().lost_undecided(device);
                return Err(e);
            }
            // the other one was chosen, and the answer on it is on its way
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(current) = self.registry().current(device) {
                    return Ok((current, false));
                }
                changed.await;
            }
        }
        if answer != [1] {
            connection.close_with(code::PROTOCOL);
            return Err(Error::Protocol);
        }
        {
            let mut registry = self.registry();
            self.check_allowed(&connection)?;
            if let Some(old) = registry.chosen(device, connection.clone()) {
                old.close_with(code::REPLACED);
            }
        }
        self.taken(&connection);
        Ok((connection, true))
    }

    /// The list may have changed since the handshake. Only valid while the registry is
    /// locked.
    fn check_allowed(&self, connection: &Connection) -> Result<(), Error> {
        if self.allowed.contains(&connection.device) {
            return Ok(());
        }
        connection.close_with(code::NOT_ALLOWED);
        Err(Error::NotAllowed)
    }

    fn taken(self: &Arc<Self>, connection: &Connection) {
        log::info!("connected to {}", connection.device.short());
        self.changed.notify_waiters();
        self.marker.connected(connection.quic.remote_address());
        let (shared, connection) = (self.clone(), connection.clone());
        tokio::spawn(async move {
            let reason = connection.closed().await;
            log::info!("{}: {reason}", connection.device.short());
            shared.registry().ended(connection.device, connection.id());
        });
    }
}

fn peer_fingerprint(quic: &quinn::Connection) -> Option<Fingerprint> {
    let certificates = quic.peer_identity()?;
    let certificates = certificates.downcast::<Vec<CertificateDer>>().ok()?;
    Some(Fingerprint::of(certificates.first()?))
}

/// The errors of the stream say less than the reason why the connection was closed.
fn reason(connection: &Connection) -> Error {
    match connection.quic.close_reason() {
        Some(reason) => reason.into(),
        None => {
            connection.close_with(code::PROTOCOL);
            Error::Protocol
        }
    }
}

async fn send(connection: &Connection, message: &[u8]) -> Result<(), Error> {
    let mut stream = connection.quic.open_uni().await?;
    let sent = stream.write_all(message).await;
    sent.map_err(|_| reason(connection))?;
    stream.finish().map_err(|_| reason(connection))
}

async fn receive(connection: &Connection, message: &mut [u8]) -> Result<(), Error> {
    let mut stream = connection.quic.accept_uni().await?;
    let received = stream.read_exact(message).await;
    received.map_err(|_| reason(connection))
}
