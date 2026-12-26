//! The connections to the file helpers of the other devices: made as soon as both are ready,
//! and kept.

use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};

use file_transfer::{IncomingOffer, Message, Session};
use lan_mouse_ipc::HelperPeer;
use peer_link::{Config, Connection, Endpoint, Error, Fingerprint, Identity, Traffic};
use tokio::{sync::watch, time::sleep};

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
    Message {
        device: Fingerprint,
        /// of the connection
        id: usize,
        message: Message,
    },
}

pub struct Links {
    connector: Connector,
    events: Events,
    /// with the number of the connection
    sessions: HashMap<Fingerprint, (usize, Arc<Session>)>,
    /// the first message for every device, and again when it changes
    hello: watch::Sender<Vec<u8>>,
}

impl Links {
    /// has to be called within a Tokio runtime
    pub fn start(
        identity: Identity,
        listen: SocketAddr,
        allowed: HashSet<Fingerprint>,
        hello: Vec<u8>,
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
            hello: watch::Sender::new(hello),
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.connector.fingerprint()
    }

    /// where it listens
    pub fn port(&self) -> u16 {
        self.connector.port()
    }

    pub fn set_hello(&self, hello: Vec<u8>) {
        self.hello.send_if_modified(|old| {
            let changed = *old != hello;
            *old = hello;
            changed
        });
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
        tokio::spawn(greet(session.clone(), self.hello.subscribe()));
        let events = self.events.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    offer = session.next_offer() => match offer {
                        Some(offer) => events.link(Event::Offer(offer)),
                        None => break,
                    },
                    message = session.next_message() => match message {
                        Some(message) => events.link(Event::Message { device, id, message }),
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

    /// all that are connected, with the number of the connection
    pub fn sessions(&self) -> impl Iterator<Item = (Fingerprint, usize, &Arc<Session>)> {
        let sessions = self.sessions.iter();
        let sessions = sessions.map(|(device, (id, session))| (*device, *id, session));
        sessions.filter(|(_, _, session)| !session.connection().is_closed())
    }

    pub fn endpoint(&self) -> Arc<Endpoint> {
        self.connector.endpoint()
    }
}

/// Tells the other side what is welcome here, one after the other, so that the last one counts.
async fn greet(session: Arc<Session>, mut hello: watch::Receiver<Vec<u8>>) {
    let connection = session.connection().clone();
    let greeting = async {
        loop {
            let message = hello.borrow_and_update().clone();
            // an earlier version knows no messages, and needs none
            if session.send(&message).await.is_err() || hello.changed().await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = greeting => {}
        _ = connection.closed() => {}
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        for (_, session) in self.sessions.values() {
            session.connection().close();
        }
    }
}
