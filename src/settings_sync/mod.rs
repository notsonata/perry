//! Gives other devices the `[incoming.default]` of this one, over the connections that
//! carry the input (ADR 0005).
//!
//! # Wire format
//!
//! All integers are big endian.
//!
//! ```text
//! request      0xFB, id, settings (JSON)
//! answer       0xFC, id, result u8       (0: applied and saved, others: refused)
//! announcement 0xFD, version u8
//! id           run u64, count u64
//! ```
//!
//! A sender picks a random `run` when it starts and counts its requests in `count`. The
//! clocks of the devices do not matter: only within a run, a request is older than another
//! if its `count` is lower.
//!
//! `settings` is an object with the names used in the config file. Unknown ones are ignored
//! and missing ones are at their default, so that versions with more or fewer settings
//! understand each other. A request fits one datagram.
//!
//! The announcement goes along with every ping and its answer; older versions skip it like
//! every short message they don't know. They end the connection on longer datagrams, so a
//! request is only sent to peers that announced support on this connection. It is repeated
//! until it is answered. The receiver applies each `id` once, and answers repetitions with
//! the result it had. Of a run, nothing that is not above the newest request accepted from
//! the device is accepted, because it was overtaken on another connection or applied before. Nor
//! is anything of a run that another one came after.
//!
//! The same connections carry the names of the devices, see [`crate::device_names`], and who
//! has a helper for files or sound, see [`crate::helpers`], and how the devices stand, see
//! [`crate::shared_layout`].
//!
//! An allowed device can control this computer anyway, so nobody is asked. The sender must
//! be allowed at the moment the request arrives, and can change nothing but
//! `[incoming.default]`.

mod wire;

use crate::{
    connect::Connector,
    crypto::{self, AuthorizedKeys},
    device_names::{DeviceNames, Outcome},
    files::Files,
    helpers::{Helpers, Kind},
    shared_layout::{self, Arrangement, SharedLayout},
};
use lan_mouse_ipc::{ClientConfig, ClientHandle, ClientState, IncomingSettings, SyncResult};
use local_channel::mpsc::{Receiver, Sender, channel};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, VecDeque, hash_map::RandomState},
    hash::{BuildHasher, Hasher},
    net::SocketAddr,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::spawn_local;
use webrtc_util::Conn;

pub(crate) use wire::ANNOUNCEMENT;
use wire::{Id, Message};

type ArcConn = Arc<dyn Conn + Send + Sync>;

/// how long to wait for a connection
const REACH: Duration = Duration::from_secs(5);
/// How long a new connection may take to announce support, which it does along with the
/// pings, twice a second. Once there is one, an answer may take this long in any case.
const ANNOUNCE: Duration = Duration::from_millis(2500);
const REPEAT: Duration = Duration::from_millis(200);
/// How recently something must have come in on a connection for it to be known to be alive.
/// Pings and their answers come twice a second.
const ALIVE: Duration = Duration::from_secs(2);
/// between attempts to connect
const CONNECT: Duration = Duration::from_secs(1);
/// how often to look for a change of all this
const TICK: Duration = Duration::from_millis(40);
/// how many requests of each device are remembered, to apply none of them twice
const REMEMBERED: usize = 16;

pub(crate) enum SyncEvent {
    /// There is a new connection, see [`SettingsSync::peer_of`].
    Opened,
    /// a device calls itself something else now, see [`SettingsSync::names`]
    Renamed,
    /// The device with this fingerprint says how they all stand. It is allowed to.
    Arranged {
        fingerprint: String,
        arrangement: Arrangement,
    },
    /// a device wants its settings to be used here; to be passed to [`SettingsSync::answer`]
    Received(Received),
    /// the end of [`SettingsSync::send`]
    Sent {
        id: u64,
        client: ClientHandle,
        /// as the caller gave it
        device: ClientConfig,
        result: SyncResult,
    },
}

pub(crate) struct Received {
    pub(crate) settings: IncomingSettings,
    pub(crate) fingerprint: String,
    id: Id,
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
    /// for whom this side opened it; `None` if the peer did
    opened_for: Option<Opened>,
    fingerprint: String,
    since: Instant,
    /// the peer announced support on this connection
    supported: Cell<bool>,
    /// when anything last came in
    heard: Cell<Instant>,
}

/// The client a connection was opened for, with what makes it the same device, see
/// [`is_same_device`]. The address may be another one by now, which does not matter.
pub(crate) struct Opened {
    pub(crate) client: ClientHandle,
    pub(crate) device: ClientConfig,
}

impl Connection {
    fn is_outgoing(&self) -> bool {
        self.opened_for.is_some()
    }

    /// whether it is of this device, as far as this side opened it
    fn is_opened_for(&self, client: ClientHandle, device: &ClientConfig) -> bool {
        let opened = self.opened_for.as_ref();
        opened.is_some_and(|o| o.client == client && is_same_device(&o.device, device))
    }

    /// What a peer that has gone quiet did not say means nothing.
    fn is_alive(&self) -> bool {
        self.heard.get().elapsed() < ALIVE
    }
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
    /// exchanged over the same connections
    names: DeviceNames,
    layout: SharedLayout,
    /// announced over the same connections
    files: Files,
    media: Helpers,
    events: Sender<SyncEvent>,
    conns: RefCell<Vec<Rc<Connection>>>,
    /// see [`Id`]
    run: u64,
    count: Cell<u64>,
    waiting: RefCell<HashMap<Id, Waiting>>,
    /// The last request to each client. It ends those before, which could otherwise arrive
    /// after it.
    current: RefCell<HashMap<ClientHandle, Id>>,
    /// the requests of each device, by fingerprint
    received: RefCell<HashMap<String, Requests>>,
}

#[derive(Default)]
struct Requests {
    /// the last ones, to answer repetitions
    recent: VecDeque<(Id, Progress)>,
    /// The newest that was accepted of each of the last runs, the current run last. Within
    /// it, nothing that is not above it is accepted any more, also if it is no longer in
    /// `recent`, and nothing at all of the runs before.
    newest: VecDeque<Id>,
}

impl SettingsSync {
    pub(crate) fn new(authorized_keys: AuthorizedKeys) -> (Self, Receiver<SyncEvent>) {
        let (events, events_rx) = channel();
        let inner = Inner {
            files: Files::new(authorized_keys.clone()),
            media: Helpers::new(Kind::Media, authorized_keys.clone()),
            authorized_keys,
            names: Default::default(),
            layout: Default::default(),
            events,
            conns: Default::default(),
            // every `RandomState` is seeded by the system
            run: RandomState::new().build_hasher().finish(),
            count: Default::default(),
            waiting: Default::default(),
            current: Default::default(),
            received: Default::default(),
        };
        (Self(Rc::new(inner)), events_rx)
    }

    /// Use `conn` until the returned value is dropped. Its peer was authenticated with the
    /// certificate `fingerprint` belongs to. `opened_for`: the client this side connected
    /// to, if it did.
    pub(crate) fn opened(
        &self,
        conn: ArcConn,
        addr: SocketAddr,
        opened_for: Option<Opened>,
        fingerprint: String,
    ) -> SettingsConnection {
        let now = Instant::now();
        let connection = Rc::new(Connection {
            conn,
            addr,
            opened_for,
            fingerprint,
            since: now,
            supported: Cell::new(false),
            heard: Cell::new(now),
        });
        self.0.conns.borrow_mut().push(connection.clone());
        // the receiver is only gone during shutdown
        let _ = self.0.events.send(SyncEvent::Opened);
        SettingsConnection {
            sync: self.clone(),
            connection,
        }
    }

    pub(crate) fn names(&self) -> &DeviceNames {
        &self.0.names
    }

    pub(crate) fn layout(&self) -> &SharedLayout {
        &self.0.layout
    }

    pub(crate) fn files(&self) -> &Files {
        &self.0.files
    }

    /// the helpers for sound
    pub(crate) fn media(&self) -> &Helpers {
        &self.0.media
    }

    /// of every kind
    pub(crate) fn helpers(&self) -> [&Helpers; 2] {
        [&self.0.files, &self.0.media]
    }

    /// The fingerprint of the device this client has turned out to be, and whether this side
    /// has connected to it. Otherwise the device has connected from the client's address.
    pub(crate) fn peer_of(
        &self,
        client: ClientHandle,
        clients: &[(ClientHandle, ClientConfig, ClientState)],
    ) -> Option<(String, bool)> {
        let (_, config, state) = clients.iter().find(|(h, ..)| *h == client)?;
        let conns = self.connections_to((client, config, state), clients);
        let fingerprint = conns.first()?.fingerprint.clone();
        Some((fingerprint, conns.iter().any(|c| c.is_outgoing())))
    }

    /// Have `client` use `settings`, if it is `device`, which is what makes it that, see
    /// [`is_same_device`]. Ends with a [`SyncEvent::Sent`] that carries `id`, the caller's own
    /// number for it.
    pub(crate) fn send(
        &self,
        id: u64,
        client: ClientHandle,
        (device, fingerprint): (ClientConfig, Option<String>),
        settings: IncomingSettings,
        connector: Connector,
    ) {
        let count = self.0.count.get() + 1;
        self.0.count.set(count);
        let request = Id {
            run: self.0.run,
            count,
        };
        self.0.current.borrow_mut().insert(client, request);
        let sync = self.clone();
        spawn_local(async move {
            let datagram = wire::request(request, &settings);
            let to = (client, &device, fingerprint.as_deref());
            let result = (sync.deliver(request, to, &datagram, &connector)).await;
            sync.0.waiting.borrow_mut().remove(&request);
            log::info!("settings for client {client}: {result:?}");
            // the receiver is only gone during shutdown
            let _ = sync.0.events.send(SyncEvent::Sent {
                id,
                client,
                device,
                result,
            });
        });
    }

    async fn deliver(
        &self,
        request: Id,
        (client, device, fingerprint): (ClientHandle, &ClientConfig, Option<&str>),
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

            let clients = connector.clients();
            let mut conns = self.connections_to((client, &config, &state), &clients);
            // not another device that answers at the address by now
            if let Some(recipient) = recipient.as_deref().or(fingerprint) {
                conns.retain(|c| c.fingerprint == recipient);
            }
            let now = Instant::now();
            let supported = conns.iter().any(|c| c.supported.get());
            // A connection of the peer that has gone quiet may be one of an older build that
            // is gone, and the peer may be able to be reached at once.
            let known = |c: &Rc<Connection>| c.since.elapsed() > ANNOUNCE && c.is_alive();
            if !conns.is_empty() && !supported && conns.iter().all(known) {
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
                    // not after a newer one, which may be on its way on another connection
                    if !self.is_current(client, request) {
                        return SyncResult::NotReachable;
                    }
                    if let Err(e) = c.conn.send(datagram).await {
                        // whoever receives from this connection notices as well
                        log::debug!("settings for client {client}: {e}");
                    }
                }
            }
            // the peer's own connection may be a leftover that nobody uses any more
            let waits_for_it = !conns.is_empty() && now - start < 3 * REPEAT;
            if !conns.iter().any(|c| c.is_outgoing())
                && !waits_for_it
                && (!state.ips.is_empty() || state.fingerprint.is_some())
                && is_due(last_connect, CONNECT)
            {
                last_connect = Some(now);
                connector.connect(client).await;
            }
            tokio::time::sleep(TICK).await;
        }
    }

    fn is_current(&self, client: ClientHandle, request: Id) -> bool {
        self.0.current.borrow().get(&client) == Some(&request)
    }

    /// The connections to this client, all with the same certificate, which is still
    /// authorized. `clients`: all there are.
    fn connections_to(
        &self,
        (client, config, state): (ClientHandle, &ClientConfig, &ClientState),
        clients: &[(ClientHandle, ClientConfig, ClientState)],
    ) -> Vec<Rc<Connection>> {
        let conns = self.0.conns.borrow();
        let authorized =
            |c: &&Rc<Connection>| crypto::is_authorized(&self.0.authorized_keys, &c.fingerprint);
        // what this side opened for the client is known by what it was opened for. The
        // address it got by now does not matter.
        let opened = |c: &&Rc<Connection>| c.is_opened_for(client, config);
        // what the peer opened is only known by its address, which must be the client's
        let incoming = |c: &&Rc<Connection>| {
            !c.is_outgoing() && state.ips.contains(&c.addr.ip()) && authorized(c)
        };
        let fingerprint = conns
            .iter()
            .filter(opened)
            .filter(authorized)
            .max_by_key(|c| c.since)
            .map(|c| &c.fingerprint)
            .or_else(|| {
                // there must be no doubt: no other client has the address, and the
                // certificate is not that of a connection to another client
                let shared = |c: &&Rc<Connection>| {
                    let ip = &c.addr.ip();
                    clients
                        .iter()
                        .any(|(h, _, s)| *h != client && s.ips.contains(ip))
                };
                let taken = |c: &&Rc<Connection>| {
                    conns
                        .iter()
                        .any(|o| o.is_outgoing() && o.fingerprint == c.fingerprint)
                };
                let fingerprints: BTreeSet<_> = conns
                    .iter()
                    .filter(incoming)
                    .filter(|c| !shared(c) && !taken(c))
                    .map(|c| &c.fingerprint)
                    .collect();
                fingerprints
                    .first()
                    .copied()
                    .filter(|_| fingerprints.len() == 1)
            });
        let of_client = |c: &&Rc<Connection>| Some(&c.fingerprint) == fingerprint;
        conns
            .iter()
            .filter(of_client)
            .filter(|c| opened(c) || incoming(c))
            .filter(authorized)
            .cloned()
            .collect()
    }

    /// The settings were applied and saved, or not.
    pub(crate) fn answer(&self, received: Received, applied: bool) {
        let mut all = self.0.received.borrow_mut();
        let of_device = all.get_mut(&received.fingerprint).map(|r| &mut r.recent);
        let of_device = of_device.into_iter().flatten();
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
    /// Returns whether `datagram` was a message about settings or names.
    pub(crate) fn received(&self, datagram: &[u8]) -> bool {
        self.connection.heard.set(Instant::now());
        match Message::decode(datagram) {
            None => {
                return self.received_name(datagram)
                    || self.received_layout(datagram)
                    || self.received_helper(datagram);
            }
            Some(Message::Announcement) => {
                self.connection.supported.set(true);
                let Connection {
                    conn, fingerprint, ..
                } = &*self.connection;
                if self.is_allowed() {
                    send(conn.clone(), self.sync.0.names.announcement(fingerprint));
                    let helpers = self.sync.helpers();
                    let helpers = helpers.into_iter().filter_map(|h| h.announcement());
                    for announcement in helpers.chain(self.sync.0.layout.announcement()) {
                        send(conn.clone(), announcement);
                    }
                }
            }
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

    /// Whether the peer is still allowed. The approval may have been removed since the handshake.
    fn is_allowed(&self) -> bool {
        crypto::is_authorized(&self.sync.0.authorized_keys, &self.connection.fingerprint)
    }

    /// Returns whether `datagram` was a message about names.
    fn received_name(&self, datagram: &[u8]) -> bool {
        let inner = &*self.sync.0;
        let fingerprint = &self.connection.fingerprint;
        let outcome = (inner.names).received(datagram, fingerprint, self.is_allowed());
        match outcome {
            Outcome::NotOurs => return false,
            Outcome::Nothing => {}
            Outcome::Send(name) => send(self.connection.conn.clone(), name),
            Outcome::Renamed => {
                // the receiver is only gone during shutdown
                let _ = inner.events.send(SyncEvent::Renamed);
            }
        }
        true
    }

    /// Returns whether `datagram` was a message about how the devices stand.
    fn received_layout(&self, datagram: &[u8]) -> bool {
        let inner = &*self.sync.0;
        let fingerprint = &self.connection.fingerprint;
        let is_allowed = self.is_allowed();
        match (inner.layout).received(datagram, fingerprint, is_allowed) {
            shared_layout::Outcome::NotOurs => return false,
            shared_layout::Outcome::Nothing => {}
            shared_layout::Outcome::Send(answer) => send(self.connection.conn.clone(), answer),
            shared_layout::Outcome::Received(arrangement) => {
                // the receiver is only gone during shutdown
                let _ = inner.events.send(SyncEvent::Arranged {
                    fingerprint: fingerprint.clone(),
                    arrangement,
                });
            }
        }
        true
    }

    /// Returns whether `datagram` was a message about a helper of the peer.
    fn received_helper(&self, datagram: &[u8]) -> bool {
        let Connection {
            addr, fingerprint, ..
        } = &*self.connection;
        let now = Instant::now();
        (self.sync.helpers().iter())
            .any(|h| h.received(datagram, self.id(), fingerprint, addr.ip(), now))
    }

    fn id(&self) -> usize {
        Rc::as_ptr(&self.connection) as usize
    }

    fn requested(&self, id: Id, settings: Result<IncomingSettings, String>) {
        let Connection {
            conn, fingerprint, ..
        } = &*self.connection;
        let inner = &*self.sync.0;
        if !self.is_allowed() {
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
        let requests = all.entry(fingerprint.clone()).or_default();
        match requests.recent.iter().find(|(known, _)| *known == id) {
            Some((_, Progress::Applying)) => return,
            Some((_, Progress::Answered { applied })) => {
                return reply(conn.clone(), id, *applied);
            }
            None => {}
        }
        // overtaken on another connection, or applied before; only the order within a run is
        // known
        let newest = requests.newest.iter().position(|n| n.run == id.run);
        // a run that another one came after is over
        let is_over = newest.is_some_and(|i| i + 1 < requests.newest.len());
        if is_over || newest.is_some_and(|i| requests.newest[i].count >= id.count) {
            log::debug!(
                "refusing settings from {}: an older request",
                short(fingerprint)
            );
            return reply(conn.clone(), id, false);
        }
        if let Some(i) = newest {
            requests.newest.remove(i);
        } else if requests.newest.len() == REMEMBERED {
            requests.newest.pop_front();
        }
        requests.newest.push_back(id);
        if requests.recent.len() == REMEMBERED {
            requests.recent.pop_front();
        }
        requests.recent.push_back((id, Progress::Applying));
        // the receiver is only gone during shutdown
        let _ = inner.events.send(SyncEvent::Received(Received {
            settings,
            fingerprint: fingerprint.clone(),
            id,
            conn: conn.clone(),
        }));
    }
}

#[cfg(test)]
impl SettingsSync {
    pub(crate) fn connection_count(&self) -> usize {
        self.0.conns.borrow().len()
    }
}

impl Drop for SettingsConnection {
    fn drop(&mut self) {
        let mut conns = self.sync.0.conns.borrow_mut();
        conns.retain(|c| !Rc::ptr_eq(c, &self.connection));
        self.sync.0.files.closed(self.id());
    }
}

/// If it gets lost, the request comes again.
fn reply(conn: ArcConn, id: Id, applied: bool) {
    send(conn, wire::answer(id, applied));
}

fn send(conn: ArcConn, datagram: Vec<u8>) {
    spawn_local(async move {
        let _ = conn.send(&datagram).await;
    });
}

/// what makes it this device, see `Device::identity` in `perry-tray`
pub(crate) fn is_same_device(a: &ClientConfig, b: &ClientConfig) -> bool {
    let ips = |c: &ClientConfig| c.fix_ips.iter().copied().collect::<BTreeSet<_>>();
    a.hostname == b.hostname && a.port == b.port && ips(a) == ips(b)
}

/// the start of a fingerprint
fn short(fingerprint: &str) -> String {
    fingerprint.split(':').take(4).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests;
