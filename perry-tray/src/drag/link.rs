//! The connections to the file helpers of the other devices: made as soon as both are ready,
//! and kept.

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::Arc,
    time::{Duration, Instant},
};

use file_transfer::{IncomingOffer, Session};
use lan_mouse_ipc::FilesPeer;
use peer_link::{Config, Connection, Endpoint, Error, Fingerprint, Identity, Traffic};
use perry_tray::backoff::Backoff;
use tokio::{task::JoinHandle, time::sleep};

use super::Events;

/// the pauses before a device is dialled again
const PAUSE: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));
/// a connection that lasted this long was no failed attempt
const STABLE: Duration = Duration::from_secs(30);
/// see [`Links::connected`]
const NOTICE: Duration = Duration::from_secs(2);

pub enum Event {
    /// opened by either side
    Connected(Connection),
    Lost {
        device: Fingerprint,
        id: usize,
    },
    Offer(IncomingOffer),
}

pub struct Links {
    endpoint: Arc<Endpoint>,
    events: Events,
    /// with the number of the connection
    sessions: HashMap<Fingerprint, (usize, Arc<Session>)>,
    dialling: HashMap<Fingerprint, Dialling>,
    accepting: JoinHandle<()>,
}

struct Dialling {
    to: SocketAddr,
    task: JoinHandle<()>,
}

impl Links {
    /// has to be called within a Tokio runtime
    pub fn start(
        identity: Identity,
        listen: SocketAddr,
        allowed: HashSet<Fingerprint>,
        events: Events,
    ) -> Result<Self, Error> {
        let endpoint = Arc::new(Endpoint::new(Config {
            listen,
            identity,
            allowed,
            traffic: Traffic::Background,
        })?);
        let accepting = tokio::spawn({
            let (endpoint, events) = (endpoint.clone(), events.clone());
            async move {
                while let Some(connection) = endpoint.accept().await {
                    events.link(Event::Connected(connection));
                }
            }
        });
        Ok(Self {
            endpoint,
            events,
            sessions: HashMap::new(),
            dialling: HashMap::new(),
            accepting,
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.endpoint.fingerprint()
    }

    /// where it listens
    pub fn port(&self) -> u16 {
        self.endpoint.local_addr().map_or(0, |addr| addr.port())
    }

    /// Connections to others end at once.
    pub fn set_allowed(&mut self, allowed: HashSet<Fingerprint>) {
        self.endpoint.set_allowed(allowed);
    }

    /// Connect to these devices and stay connected. Connections to others remain while they
    /// last: something may still be copied.
    pub fn set_peers(&mut self, peers: &[FilesPeer]) {
        let mut wanted: HashMap<_, _> = peers
            .iter()
            // the others connect by themselves
            .filter(|peer| peer.port != 0)
            .filter_map(|peer| {
                let device: Fingerprint = peer.fingerprint.parse().ok()?;
                Some((device, SocketAddr::new(peer.addr.to_canonical(), peer.port)))
            })
            .collect();
        wanted.remove(&self.endpoint.fingerprint());
        self.dialling.retain(|device, dialling| {
            let same = wanted.get(device) == Some(&dialling.to);
            if !same {
                dialling.task.abort();
                // Another port: the helper it was connected to is gone.
                if wanted
                    .get(device)
                    .is_some_and(|to| to.port() != dialling.to.port())
                {
                    if let Some((_, session)) = self.sessions.remove(device) {
                        session.connection().close();
                    }
                }
            }
            same
        });
        for (device, to) in wanted {
            self.dialling.entry(device).or_insert_with(|| {
                let (endpoint, events) = (self.endpoint.clone(), self.events.clone());
                let task = tokio::spawn(stay_connected(endpoint, events, device, to));
                Dialling { to, task }
            });
        }
    }

    pub fn connected(&mut self, connection: Connection) {
        let (device, id) = (connection.fingerprint(), connection.id());
        // the one that was dialled may also be reported as accepted, and late
        let known = self.sessions.get(&device).is_some_and(|(i, _)| *i == id);
        if known || connection.is_closed() {
            return;
        }
        log::info!("files can be exchanged with {}", device.short());
        let session = Arc::new(Session::new(connection.clone()));
        self.sessions.insert(device, (id, session.clone()));
        let events = self.events.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    offer = session.next_offer() => match offer {
                        Some(offer) => events.link(Event::Offer(offer)),
                        None => break,
                    },
                    _ = connection.closed() => break,
                }
            }
            connection.closed().await;
            events.link(Event::Lost { device, id });
            // Dropping the session cancels its offers, which first have to notice that the
            // connection is lost: that is what the user is told then.
            sleep(NOTICE).await;
            drop(session);
        });
    }

    pub fn lost(&mut self, device: Fingerprint, id: usize) {
        if self.sessions.get(&device).is_some_and(|(i, _)| *i == id) {
            log::info!("no files can be exchanged with {} any more", device.short());
            self.sessions.remove(&device);
        }
    }

    /// if it is connected
    pub fn session(&self, device: &str) -> Option<Arc<Session>> {
        let (_, session) = self.sessions.get(&device.parse().ok()?)?;
        (!session.connection().is_closed()).then(|| session.clone())
    }

    pub fn endpoint(&self) -> Arc<Endpoint> {
        self.endpoint.clone()
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        self.accepting.abort();
        self.dialling.values().for_each(|d| d.task.abort());
        for (_, session) in self.sessions.values() {
            session.connection().close();
        }
    }
}

/// Any port, over IPv6 and IPv4, or only the latter if there is no IPv6 here.
pub fn any_address() -> SocketAddr {
    let any = |ip: IpAddr| SocketAddr::new(ip, 0);
    let both = any(Ipv6Addr::UNSPECIFIED.into());
    match UdpSocket::bind(both) {
        Ok(_) => both,
        Err(_) => any(Ipv4Addr::UNSPECIFIED.into()),
    }
}

async fn stay_connected(
    endpoint: Arc<Endpoint>,
    events: Events,
    device: Fingerprint,
    to: SocketAddr,
) {
    let mut backoff = Backoff::new(PAUSE.0, PAUSE.1);
    // not again and again for a device that is asleep
    let mut complained = false;
    loop {
        let started = Instant::now();
        match endpoint.dial(to, device).await {
            Ok(connection) => {
                complained = false;
                events.link(Event::Connected(connection.clone()));
                connection.closed().await;
            }
            Err(e) if !std::mem::replace(&mut complained, true) => {
                log::warn!("cannot exchange files with {}: {e}", device.short());
            }
            Err(e) => log::debug!("cannot exchange files with {}: {e}", device.short()),
        }
        sleep(backoff.delay_after_run(started.elapsed(), STABLE)).await;
    }
}
