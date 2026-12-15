//! Gives other devices the `[incoming.default]` of this one, over the connections that
//! carry the input (ADR 0005).
//!
//! # Wire format
//!
//! All integers are big endian.
//!
//! ```text
//! request      0xFB, id u64, settings (JSON)
//! answer       0xFC, id u64, result u8       (0: applied and saved, others: refused)
//! announcement 0xFD, version u8
//! ```
//!
//! `settings` is an object with the names used in the config file. Unknown ones are ignored
//! and missing ones are at their default, so that versions with more or fewer settings
//! understand each other. A request fits one datagram.
//!
//! The announcement goes along with every ping and its answer; older versions skip it like
//! every short message they don't know. They end the connection on longer datagrams, so a
//! request is only sent to peers that announced support on this connection. It is repeated
//! until it is answered. The receiver applies each `id` once, and answers repetitions with
//! the result it had.
//!
//! An allowed device can control this computer anyway, so nobody is asked. The sender must
//! be allowed at the moment the request arrives, and can change nothing but
//! `[incoming.default]`.

mod wire;

use crate::{
    connect::Connector,
    crypto::{self, AuthorizedKeys},
};
use lan_mouse_ipc::{ClientConfig, ClientHandle, ClientState, IncomingSettings, SyncResult};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, VecDeque},
    net::SocketAddr,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::task::spawn_local;
use webrtc_util::Conn;

pub(crate) use wire::ANNOUNCEMENT;
use wire::Message;

type ArcConn = Arc<dyn Conn + Send + Sync>;

/// how long to wait for a connection
const REACH: Duration = Duration::from_secs(5);
/// How long a new connection may take to announce support, which it does along with the
/// pings, twice a second. Once there is one, an answer may take this long in any case.
const ANNOUNCE: Duration = Duration::from_millis(2500);
const REPEAT: Duration = Duration::from_millis(200);
/// between attempts to connect
const CONNECT: Duration = Duration::from_secs(1);
/// how often to look for a change of all this
const TICK: Duration = Duration::from_millis(40);
/// how many requests of each device are remembered, to apply none of them twice
const REMEMBERED: usize = 16;

pub(crate) enum SyncEvent {
    /// a device wants its settings to be used here; to be passed to [`SettingsSync::answer`]
    Received(Received),
    /// the end of [`SettingsSync::send`]
    Sent {
        id: u64,
        client: ClientHandle,
        result: SyncResult,
    },
}

pub(crate) struct Received {
    pub(crate) settings: IncomingSettings,
    fingerprint: String,
    id: u64,
    conn: ArcConn,
}

impl Received {
    /// the sender, for the log
    pub(crate) fn device(&self) -> String {
        short(&self.fingerprint)
    }
}

/// what a request of another device has come to
#[derive(Clone, Copy)]
enum Progress {
    Applying,
    Answered { applied: bool },
}

struct Connection {
    conn: ArcConn,
    addr: SocketAddr,
    /// opened by this side, so that `addr` has the port that is configured
    outgoing: bool,
    fingerprint: String,
    since: Instant,
    /// the peer announced support on this connection
    supported: Cell<bool>,
}

/// a request that waits for its answer
struct Waiting {
    /// the only device whose answer counts
    fingerprint: String,
    applied: Option<bool>,
}

/// Knows the connections to all peers, whichever side opened them.
#[derive(Clone)]
pub(crate) struct SettingsSync(Rc<Inner>);

struct Inner {
    authorized_keys: AuthorizedKeys,
    events: Sender<SyncEvent>,
    conns: RefCell<Vec<Rc<Connection>>>,
    last_id: Cell<u64>,
    waiting: RefCell<HashMap<u64, Waiting>>,
    /// The last request to each client. It ends those before, which could otherwise arrive
    /// after it.
    current: RefCell<HashMap<ClientHandle, u64>>,
    /// the last requests of each device, by fingerprint
    received: RefCell<HashMap<String, VecDeque<(u64, Progress)>>>,
}

impl SettingsSync {
    pub(crate) fn new(authorized_keys: AuthorizedKeys) -> (Self, Receiver<SyncEvent>) {
        let (events, events_rx) = channel();
        let inner = Inner {
            authorized_keys,
            events,
            conns: Default::default(),
            last_id: Default::default(),
            waiting: Default::default(),
            current: Default::default(),
            received: Default::default(),
        };
        (Self(Rc::new(inner)), events_rx)
    }

    /// Use `conn` until the returned value is dropped. Its peer was authenticated with the
    /// certificate `fingerprint` belongs to.
    pub(crate) fn opened(
        &self,
        conn: ArcConn,
        addr: SocketAddr,
        outgoing: bool,
        fingerprint: String,
    ) -> SettingsConnection {
        let connection = Rc::new(Connection {
            conn,
            addr,
            outgoing,
            fingerprint,
            since: Instant::now(),
            supported: Cell::new(false),
        });
        self.0.conns.borrow_mut().push(connection.clone());
        SettingsConnection {
            sync: self.clone(),
            connection,
        }
    }

    /// Have `client` use `settings`. Ends with a [`SyncEvent::Sent`] that carries `id`, the
    /// caller's own number for it.
    pub(crate) fn send(
        &self,
        id: u64,
        client: ClientHandle,
        settings: IncomingSettings,
        connector: Connector,
    ) {
        // not the one of an earlier run, which the receiver may remember
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_nanos() as u64);
        let request = now.max(self.0.last_id.get().wrapping_add(1));
        self.0.last_id.set(request);
        self.0.current.borrow_mut().insert(client, request);
        // now, because its handle can be given to another device at any time
        let device = connector.client(client).map(|(config, _)| config);
        let sync = self.clone();
        spawn_local(async move {
            let datagram = wire::request(request, &settings);
            let result = match device {
                Some(device) => {
                    let client = (client, &device);
                    sync.deliver(request, client, &datagram, &connector).await
                }
                None => SyncResult::NotReachable,
            };
            sync.0.waiting.borrow_mut().remove(&request);
            log::info!("settings for client {client}: {result:?}");
            // the receiver is only gone during shutdown
            let _ = sync.0.events.send(SyncEvent::Sent { id, client, result });
        });
    }

    async fn deliver(
        &self,
        request: u64,
        (client, device): (ClientHandle, &ClientConfig),
        datagram: &[u8],
        connector: &Connector,
    ) -> SyncResult {
        let start = Instant::now();
        let mut end = start + REACH;
        let mut connected = false;
        let (mut last_sent, mut last_connect) = (None::<Instant>, None::<Instant>);
        loop {
            let recipient = {
                let waiting = self.0.waiting.borrow();
                let waiting = waiting.get(&request);
                match waiting.and_then(|w| w.applied) {
                    Some(true) => return SyncResult::Applied,
                    Some(false) => return SyncResult::Refused,
                    None => waiting.map(|w| w.fingerprint.clone()),
                }
            };
            // switched off, gone, or another device has its handle by now
            let state = connector.client(client).filter(|(config, state)| {
                state.active && is_same_device(config, device) && self.is_current(client, request)
            });
            let Some((config, state)) = state else {
                return SyncResult::NotReachable;
            };

            let mut conns = self.connections_to(&config, &state);
            if let Some(recipient) = recipient {
                conns.retain(|c| c.fingerprint == recipient);
            }
            let now = Instant::now();
            let supported = conns.iter().any(|c| c.supported.get());
            if !conns.is_empty() && !supported && conns.iter().all(|c| c.since.elapsed() > ANNOUNCE)
            {
                return SyncResult::TooOld;
            }
            if !conns.is_empty() && !connected {
                connected = true;
                end = end.max(now + ANNOUNCE + TICK);
            }
            if now >= end {
                return SyncResult::NotReachable;
            }

            let is_due = |last: Option<Instant>, pause| last.is_none_or(|at| now - at >= pause);
            if supported && is_due(last_sent, REPEAT) {
                last_sent = Some(now);
                let waiting = Waiting {
                    fingerprint: conns[0].fingerprint.clone(),
                    applied: None,
                };
                (self.0.waiting.borrow_mut())
                    .entry(request)
                    .or_insert(waiting);
                for c in conns.iter().filter(|c| c.supported.get()) {
                    if let Err(e) = c.conn.send(datagram).await {
                        // whoever receives from this connection notices as well
                        log::debug!("settings for client {client}: {e}");
                    }
                }
            }
            // the peer's own connection may be a leftover that nobody uses any more
            let waits_for_it = !conns.is_empty() && now - start < 3 * REPEAT;
            if !conns.iter().any(|c| c.outgoing)
                && !waits_for_it
                && !state.ips.is_empty()
                && is_due(last_connect, CONNECT)
            {
                last_connect = Some(now);
                connector.connect(client).await;
            }
            tokio::time::sleep(TICK).await;
        }
    }

    fn is_current(&self, client: ClientHandle, request: u64) -> bool {
        self.0.current.borrow().get(&client) == Some(&request)
    }

    /// The connections to this client, all with the same certificate, which is still
    /// authorized.
    fn connections_to(&self, config: &ClientConfig, state: &ClientState) -> Vec<Rc<Connection>> {
        let conns = self.0.conns.borrow();
        let here = |c: &&Rc<Connection>| {
            state.ips.contains(&c.addr.ip())
                && crypto::is_authorized(&self.0.authorized_keys, &c.fingerprint)
        };
        let outgoing = conns
            .iter()
            .filter(|c| c.outgoing && c.addr.port() == config.port)
            .filter(here)
            .max_by_key(|c| c.since);
        let fingerprint = outgoing.map(|c| &c.fingerprint).or_else(|| {
            // only the address tells which client it is, so there must be no doubt
            let incoming = conns.iter().filter(|c| !c.outgoing).filter(here);
            let fingerprints: BTreeSet<_> = incoming.map(|c| &c.fingerprint).collect();
            fingerprints
                .first()
                .copied()
                .filter(|_| fingerprints.len() == 1)
        });
        let of_client = |c: &&Rc<Connection>| Some(&c.fingerprint) == fingerprint;
        conns
            .iter()
            .filter(of_client)
            .filter(here)
            .cloned()
            .collect()
    }

    /// The settings were applied and saved, or not.
    pub(crate) fn answer(&self, received: Received, applied: bool) {
        let mut all = self.0.received.borrow_mut();
        let of_device = all.get_mut(&received.fingerprint).into_iter().flatten();
        for (_, progress) in of_device.filter(|(id, _)| *id == received.id) {
            *progress = Progress::Answered { applied };
        }
        reply(received.conn, received.id, applied);
    }
}

/// the use of a connection for the settings
pub(crate) struct SettingsConnection {
    sync: SettingsSync,
    connection: Rc<Connection>,
}

impl SettingsConnection {
    /// Returns whether `datagram` was a message about settings.
    pub(crate) fn received(&self, datagram: &[u8]) -> bool {
        match Message::decode(datagram) {
            None => return false,
            Some(Message::Announcement) => self.connection.supported.set(true),
            Some(Message::Answer { id, applied }) => {
                let mut waiting = self.sync.0.waiting.borrow_mut();
                let waiting = waiting.get_mut(&id);
                if let Some(w) = waiting.filter(|w| w.fingerprint == self.connection.fingerprint) {
                    w.applied.get_or_insert(applied);
                }
            }
            Some(Message::Request { id, settings }) => self.requested(id, settings),
            Some(Message::Invalid) => log::debug!("ignoring an invalid message about settings"),
        }
        true
    }

    fn requested(&self, id: u64, settings: Result<IncomingSettings, String>) {
        let Connection {
            conn, fingerprint, ..
        } = &*self.connection;
        let inner = &*self.sync.0;
        // the approval may have been removed since the handshake
        if !crypto::is_authorized(&inner.authorized_keys, fingerprint) {
            log::warn!("refusing settings from {}: not allowed", short(fingerprint));
            return reply(conn.clone(), id, false);
        }
        let settings = match settings {
            Ok(settings) => settings,
            Err(e) => {
                log::warn!("refusing settings from {}: {e}", short(fingerprint));
                return reply(conn.clone(), id, false);
            }
        };
        let mut all = inner.received.borrow_mut();
        let of_device = all.entry(fingerprint.clone()).or_default();
        match of_device.iter().find(|(known, _)| *known == id) {
            Some((_, Progress::Applying)) => return,
            Some((_, Progress::Answered { applied })) => {
                return reply(conn.clone(), id, *applied);
            }
            None => {}
        }
        if of_device.len() == REMEMBERED {
            of_device.pop_front();
        }
        of_device.push_back((id, Progress::Applying));
        // the receiver is only gone during shutdown
        let _ = inner.events.send(SyncEvent::Received(Received {
            settings,
            fingerprint: fingerprint.clone(),
            id,
            conn: conn.clone(),
        }));
    }
}

impl Drop for SettingsConnection {
    fn drop(&mut self) {
        let mut conns = self.sync.0.conns.borrow_mut();
        conns.retain(|c| !Rc::ptr_eq(c, &self.connection));
    }
}

/// If it gets lost, the request comes again.
fn reply(conn: ArcConn, id: u64, applied: bool) {
    spawn_local(async move {
        let _ = conn.send(&wire::answer(id, applied)).await;
    });
}

/// what makes it this device, see `Device::identity` in `perry-tray`
fn is_same_device(a: &ClientConfig, b: &ClientConfig) -> bool {
    let ips = |c: &ClientConfig| c.fix_ips.iter().copied().collect::<BTreeSet<_>>();
    a.hostname == b.hostname && a.port == b.port && ips(a) == ips(b)
}

/// the start of a fingerprint
fn short(fingerprint: &str) -> String {
    fingerprint.split(':').take(4).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests;
