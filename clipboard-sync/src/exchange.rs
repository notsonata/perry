use crate::{
    receiver::{Received, Receiver},
    sender::Sender,
    text::normalize,
    wire::{self, Announcement, MAX_TEXT_SIZE, Message},
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

/// How long an announcement counts. Peers repeat it with every ping, so one that has gone
/// without closing its connection is noticed.
const ANNOUNCEMENT_LIFETIME: Duration = Duration::from_secs(5);

/// later connections have higher numbers
pub type ConnectionId = u64;

/// what to do about a received datagram
pub enum Outcome {
    /// it is no message of this crate
    NotOurs,
    Nothing,
    /// put this text into the clipboard
    Write(Arc<str>),
    /// Empty the clipboard if it still holds this text, which was written here, and
    /// nothing was copied since.
    Clear(Arc<str>),
}

struct Connection {
    /// certificate fingerprint of the peer
    peer: String,
    /// when the peer last said that texts are welcome
    welcome: Option<Instant>,
    receiver: Receiver,
    /// something was received that has not been acknowledged
    acknowledge: bool,
    /// the text whose transfer over this connection failed
    failed: Option<Arc<str>>,
    /// the peer understands clearings
    clear: bool,
    /// the clearing over this connection failed
    clear_failed: bool,
}

impl Connection {
    fn is_welcome(&self, now: Instant) -> bool {
        self.welcome
            .is_some_and(|at| now < at + ANNOUNCEMENT_LIFETIME)
    }
}

/// What is in the local clipboard, as far as it matters here.
#[derive(Default)]
struct Contents {
    /// `None`: not known, or nothing that may be sent
    text: Option<Arc<str>>,
    /// when it was copied on this computer; `None` if it was received or is not known
    copied: Option<SystemTime>,
    /// the peer it was received from and written here by us, which may clear it again
    from: Option<String>,
}

struct Transfer {
    connection: ConnectionId,
    sender: Sender,
}

/// Decides which texts go where, and carries out the transfers.
///
/// A text copied on this computer is sent once to every authorized peer that welcomes it,
/// over the newest of its connections. Received texts are not passed on to anyone.
///
/// After every call, [`Self::due`] has to be called.
pub struct Exchange {
    is_authorized: Box<dyn Fn(&str) -> bool>,
    enabled: bool,
    connections: BTreeMap<ConnectionId, Connection>,
    last_connection: ConnectionId,
    clipboard: Contents,
    /// Something was copied on this computer that has not been read (yet).
    unread: Option<SystemTime>,
    /// When sharing was switched on. What the clipboard held then may be newer than any text
    /// copied elsewhere before, and nobody knows when it was copied.
    switched_on: Option<SystemTime>,
    /// the text each peer received or sent since the last copy on this computer, by
    /// fingerprint
    exchanged: HashMap<String, Arc<str>>,
    /// The text each peer may hold since the last copy on this computer: it received it
    /// from here, or a transfer to it started, which may have arrived without anyone
    /// noticing. By fingerprint.
    delivered: HashMap<String, Arc<str>>,
    /// Peers to ask to empty their clipboards, because ours was emptied at this time after
    /// it held what they received. Until they have confirmed, or something else was copied
    /// here or there.
    clears: HashMap<String, SystemTime>,
    /// The peer (fingerprint) that asked to empty the clipboard while a change was unread.
    /// If that turns out to be our own text noticed late, the request applies.
    clear_pending: Option<String>,
    /// by fingerprint
    transfers: HashMap<String, Transfer>,
    last_transfer: u32,
}

impl Exchange {
    /// `is_authorized` is asked about fingerprints before anything is sent or accepted
    pub fn new(enabled: bool, is_authorized: impl Fn(&str) -> bool + 'static) -> Self {
        Self {
            is_authorized: Box::new(is_authorized),
            enabled,
            connections: Default::default(),
            last_connection: 0,
            clipboard: Default::default(),
            unread: None,
            switched_on: None,
            exchanged: Default::default(),
            delivered: Default::default(),
            clears: Default::default(),
            clear_pending: None,
            transfers: Default::default(),
            last_transfer: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Switching off forgets all texts.
    pub fn set_enabled(&mut self, enabled: bool, wall: SystemTime) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        self.switched_on = Some(wall);
        self.clipboard = Default::default();
        self.unread = None;
        self.exchanged.clear();
        self.delivered.clear();
        self.clears.clear();
        self.clear_pending = None;
        self.transfers.clear();
        for connection in self.connections.values_mut() {
            connection.receiver = Default::default();
            connection.acknowledge = false;
            connection.failed = None;
            connection.clear_failed = false;
        }
    }

    /// To be sent over every connection regularly. Peers that don't know it ignore it.
    pub fn announcement(&self) -> Announcement {
        wire::announcement(self.enabled)
    }

    /// a connection to the peer with this certificate fingerprint was established
    pub fn opened(&mut self, fingerprint: String) -> ConnectionId {
        self.last_connection += 1;
        let connection = Connection {
            peer: fingerprint,
            welcome: None,
            receiver: Default::default(),
            acknowledge: false,
            failed: None,
            clear: false,
            clear_failed: false,
        };
        self.connections.insert(self.last_connection, connection);
        self.last_connection
    }

    pub fn closed(&mut self, id: ConnectionId) {
        self.connections.remove(&id);
        // what has not arrived is sent again over another connection
        self.transfers.retain(|_, t| t.connection != id);
    }

    /// Whether the clipboard's content is of interest to anyone.
    pub fn has_recipient(&self, now: Instant) -> bool {
        self.recipients(now).next().is_some()
    }

    /// the connections over which texts may be sent
    fn recipients(&self, now: Instant) -> impl Iterator<Item = (ConnectionId, &Connection)> {
        self.connections
            .iter()
            .filter(move |(_, c)| {
                self.enabled && c.is_welcome(now) && (self.is_authorized)(&c.peer)
            })
            .map(|(id, c)| (*id, c))
    }

    /// Something was copied on this computer at `at`, but is not known yet.
    pub fn copied(&mut self, at: SystemTime) {
        if self.enabled {
            self.unread = Some(at);
        }
    }

    /// The change reported last was not made by the user. A peer's clearing that was kept
    /// meanwhile is carried out now.
    pub fn not_copied(&mut self) -> Outcome {
        self.unread = None;
        match self.clear_pending.take() {
            Some(peer) if (self.is_authorized)(&peer) => self.clear_for(&peer),
            _ => Outcome::Nothing,
        }
    }

    /// What was copied on this computer at `at`; `None` if it is not to be sent.
    pub fn read(&mut self, text: Option<&str>, at: SystemTime) {
        if !self.enabled {
            return;
        }
        self.unread = None;
        self.clear_pending = None;
        let text = text.map(normalize).filter(|text| {
            if text.len() > MAX_TEXT_SIZE {
                log::info!(
                    "not sending the clipboard: {} bytes are too many",
                    text.len()
                );
            }
            (1..=MAX_TEXT_SIZE).contains(&text.len())
        });
        let is_same = text.is_some() && text.as_deref() == self.clipboard.text.as_deref();
        if is_same && self.clipboard.copied.is_none() {
            // that is the received text, noticed after it was written
            return;
        }
        // Also if it is the same text again: a peer may have something else by now that was
        // not sent here, like an image. One that still has it does not write it again.
        self.exchanged.clear();
        self.delivered.clear();
        self.transfers.clear();
        if text.is_some() {
            // it replaces what the peers hold; anything else leaves that as it is
            self.clears.clear();
        }
        self.clipboard = Contents {
            text: text.map(Arc::from),
            copied: Some(at),
            from: None,
        };
    }

    /// The clipboard of this computer was emptied at `at`: no content at all, or an empty
    /// text.
    pub fn emptied(&mut self, at: SystemTime) {
        if !self.enabled {
            return;
        }
        self.unread = None;
        self.clear_pending = None;
        // Only a text copied here is taken back. One that came from a peer and is emptied
        // here, say by a clipboard cleaner, has nothing to do with the peer any more.
        if self.clipboard.copied.is_some() && self.clipboard.text.is_some() {
            // includes those in the middle of a transfer, who may have it already
            for peer in self.delivered.keys() {
                self.clears.insert(peer.clone(), at);
            }
        }
        self.exchanged.clear();
        self.delivered.clear();
        self.transfers.clear();
        self.clipboard = Contents {
            text: None,
            copied: Some(at),
            from: None,
        };
    }

    pub fn received(
        &mut self,
        id: ConnectionId,
        datagram: &[u8],
        now: Instant,
        wall: SystemTime,
    ) -> Outcome {
        let Some(message) = Message::decode(datagram) else {
            return Outcome::NotOurs;
        };
        let Some(connection) = self.connections.get_mut(&id) else {
            return Outcome::Nothing;
        };
        if !(self.is_authorized)(&connection.peer) {
            return Outcome::Nothing;
        }
        match message {
            Message::Announcement { welcome, clear } => {
                if welcome && connection.welcome.is_none() {
                    log::info!("connection {id}: the peer takes part in sharing the clipboard");
                }
                connection.welcome = welcome.then_some(now);
                connection.clear = clear;
            }
            Message::Acknowledgement(ack) => {
                if let Some(transfer) = self.transfers.get_mut(&connection.peer) {
                    if transfer.connection == id {
                        transfer.sender.acknowledged(ack, now);
                    }
                }
            }
            Message::Chunk(chunk) if self.enabled => {
                connection.acknowledge = true;
                if let Some(received) = connection.receiver.chunk(chunk, wall) {
                    let peer = connection.peer.clone();
                    return self.complete(id, peer, received);
                }
            }
            Message::Chunk(_) | Message::Invalid => {}
        }
        Outcome::Nothing
    }

    fn complete(&mut self, id: ConnectionId, peer: String, received: Received) -> Outcome {
        let copied_here = self.unread.or(self.clipboard.copied).max(self.switched_on);
        let is_older = copied_here.is_some_and(|here| here > received.copied);
        // Whatever it is, the peer has copied something since it received our text. Unless
        // both were on their way at once: then ours is the later one there, too.
        if !is_older {
            self.delivered.remove(&peer);
            self.clears.remove(&peer);
        }
        if self.clear_pending.as_ref() == Some(&peer) {
            self.clear_pending = None;
        }
        if received.text.is_empty() {
            return self.cleared_by(id, peer);
        }
        let text: Arc<str> = normalize(&received.text).into();
        if text.is_empty() {
            return Outcome::Nothing;
        }
        log::debug!("connection {id}: received a text of {} bytes", text.len());
        self.exchanged.insert(peer.clone(), text.clone());
        if is_older {
            log::debug!("not using it: something was copied here since, or sharing was off");
            return Outcome::Nothing;
        }
        let is_known = self.unread.is_none() && self.clipboard.text.as_ref() == Some(&text);
        // What was there before, say copied here, belongs to whoever put it there and is not
        // ours to clear. Nor is what two peers have sent.
        let from = match is_known {
            true => self.clipboard.from.take().filter(|from| *from == peer),
            false => Some(peer),
        };
        self.unread = None;
        self.clear_pending = None;
        self.transfers.clear();
        self.delivered.clear();
        self.clipboard = Contents {
            text: Some(text.clone()),
            copied: None,
            from,
        };
        match is_known {
            true => Outcome::Nothing,
            false => Outcome::Write(text),
        }
    }

    /// The peer's clipboard was emptied.
    fn cleared_by(&mut self, id: ConnectionId, peer: String) -> Outcome {
        // An unread change may be a copy of the user, which wins, or our own text noticed
        // late: that is known after it was read.
        if self.unread.is_some() {
            log::debug!("connection {id}: the peer emptied its clipboard, waiting for a change");
            self.clear_pending = (self.clipboard.from.as_ref() == Some(&peer)).then_some(peer);
            return Outcome::Nothing;
        }
        log::debug!("connection {id}: the peer emptied its clipboard");
        self.clear_for(&peer)
    }

    /// Only what we wrote here for this peer. Anything copied here since is the user's and
    /// wins, whenever it was copied and whatever it says: a copy replaces `from`.
    fn clear_for(&mut self, peer: &str) -> Outcome {
        let ours = self.unread.is_none() && self.clipboard.from.as_deref() == Some(peer);
        let Some(text) = self.clipboard.text.clone().filter(|_| ours) else {
            log::debug!("not emptying: it is not what the peer sent");
            return Outcome::Nothing;
        };
        self.clipboard = Contents::default();
        Outcome::Clear(text)
    }

    /// The datagrams to send now.
    pub fn due(&mut self, now: Instant, wall: SystemTime) -> Vec<(ConnectionId, Vec<u8>)> {
        let mut due = vec![];
        for (&id, connection) in &mut self.connections {
            let acknowledge = std::mem::take(&mut connection.acknowledge);
            if !acknowledge || !(self.is_authorized)(&connection.peer) {
                continue;
            }
            if let Some(ack) = connection.receiver.acknowledgement() {
                due.push((id, ack.encode()));
            }
        }
        self.finish_transfers(now);
        self.start_transfers(now);
        self.start_clears(now);
        for transfer in self.transfers.values_mut() {
            for datagram in transfer.sender.datagrams(now, wall) {
                due.push((transfer.connection, datagram));
            }
        }
        due
    }

    fn finish_transfers(&mut self, now: Instant) {
        self.clears.retain(|peer, _| (self.is_authorized)(peer));
        self.delivered.retain(|peer, _| (self.is_authorized)(peer));
        let connections = &mut self.connections;
        self.transfers
            .retain(|peer, Transfer { connection, sender }| {
                if !(self.is_authorized)(peer) {
                    return false;
                }
                let Some(state) = connections.get_mut(connection) else {
                    return false;
                };
                // the peer has switched it off
                if state.welcome.is_none() {
                    return false;
                }
                let is_clear = sender.text().is_empty();
                if sender.is_finished() {
                    log::debug!("connection {connection}: the text has arrived");
                    if is_clear {
                        self.clears.remove(peer);
                    } else {
                        self.exchanged.insert(peer.clone(), sender.text().clone());
                    }
                    return false;
                }
                if sender.has_failed(now) {
                    log::debug!("connection {connection}: the peer does not confirm the text");
                    match is_clear {
                        true => state.clear_failed = true,
                        false => state.failed = Some(sender.text().clone()),
                    }
                    return false;
                }
                true
            });
    }

    /// send the latest text to everyone who does not have it
    fn start_transfers(&mut self, now: Instant) {
        // what is about to be read replaces it
        if self.unread.is_some() {
            return;
        }
        let Contents {
            text: Some(text),
            copied: Some(copied),
            ..
        } = &self.clipboard
        else {
            return;
        };
        let mut connections = BTreeMap::new();
        for (id, connection) in self.recipients(now) {
            let failed = connection.failed.as_ref();
            let peer = &connection.peer;
            if failed.is_none_or(|failed| !Arc::ptr_eq(failed, text))
                && self.exchanged.get(peer) != Some(text)
                && !self.transfers.contains_key(peer)
            {
                // the newest one is left
                connections.insert(peer.clone(), id);
            }
        }
        for (peer, connection) in connections {
            self.last_transfer = self.last_transfer.wrapping_add(1);
            log::debug!("connection {connection}: sending {} bytes", text.len());
            let sender = Sender::new(self.last_transfer, text.clone(), *copied, now);
            let transfer = Transfer { connection, sender };
            // from now on, whether or not it is confirmed
            self.delivered.insert(peer.clone(), text.clone());
            self.transfers.insert(peer, transfer);
        }
    }

    /// ask the peers that hold what was in the clipboard to empty theirs
    fn start_clears(&mut self, now: Instant) {
        // what is about to be read may replace the text they hold
        if self.unread.is_some() {
            return;
        }
        let mut connections = BTreeMap::new();
        for (id, connection) in self.recipients(now) {
            let peer = &connection.peer;
            if connection.clear
                && !connection.clear_failed
                && self.clears.contains_key(peer)
                && !self.transfers.contains_key(peer)
            {
                // the newest one is left
                connections.insert(peer.clone(), id);
            }
        }
        for (peer, connection) in connections {
            self.last_transfer = self.last_transfer.wrapping_add(1);
            log::debug!("connection {connection}: asking to empty the clipboard");
            let at = self.clears[&peer];
            let sender = Sender::new(self.last_transfer, Arc::from(""), at, now);
            let transfer = Transfer { connection, sender };
            self.transfers.insert(peer, transfer);
        }
    }

    /// When [`Self::due`] and [`Self::has_recipient`] have to be called next if nothing
    /// happens until then.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let transfers = self
            .transfers
            .values()
            .filter_map(|t| t.sender.next_deadline());
        let announcements = self
            .connections
            .values()
            .filter(|c| c.is_welcome(now))
            .filter_map(|c| Some(c.welcome? + ANNOUNCEMENT_LIFETIME));
        transfers.chain(announcements).min()
    }
}
