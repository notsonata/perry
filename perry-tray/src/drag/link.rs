//! The connections to the file helpers of the other devices: made as soon as both are ready,
//! and kept.

use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};

use file_transfer::{IncomingOffer, Session};
use lan_mouse_ipc::HelperPeer;
use peer_link::{Config, Connection, Endpoint, Error, Fingerprint, Identity, Traffic};
use tokio::time::sleep;

use super::Events;
use crate::helper::Connector;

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
    connector: Connector,
    events: Events,
    /// with the number of the connection
    sessions: HashMap<Fingerprint, (usize, Arc<Session>)>,
}

impl Links {
    /// has to be called within a Tokio runtime
    pub fn start(
        identity: Identity,
        listen: SocketAddr,
        allowed: HashSet<Fingerprint>,
        events: Events,
    ) -> Result<Self, Error> {
        let config = Config {
            listen,
            identity,
            allowed,
            traffic: Traffic::Background,
        };
        let connected = events.clone();
        let connector = Connector::start(config, "files", move |connection| {
            connected.link(Event::Connected(connection));
        })?;
        Ok(Self {
            connector,
            events,
            sessions: HashMap::new(),
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.connector.fingerprint()
    }

    /// where it listens
    pub fn port(&self) -> u16 {
        self.connector.port()
    }

    /// Connections to others end at once.
    pub fn set_allowed(&mut self, allowed: HashSet<Fingerprint>) {
        self.connector.set_allowed(allowed);
    }

    /// Connect to these devices and stay connected. Connections to others remain while they
    /// last: something may still be copied.
    pub fn set_peers(&mut self, peers: &[HelperPeer]) {
        for device in self.connector.set_peers(peers) {
            if let Some((_, session)) = self.sessions.remove(&device) {
                session.connection().close();
            }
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
        self.connector.endpoint()
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        for (_, session) in self.sessions.values() {
            session.connection().close();
        }
    }
}
