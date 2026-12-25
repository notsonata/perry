//! The service's part in dragging files to other devices (ADR 0008). It knows nothing about the
//! files: those are the business of the file helper, a program of its own that talks to the
//! service like a frontend.
//!
//! - Here: which devices have a file helper that is ready.
//! - [`source`]: a drag leaves this device.
//! - [`target`]: a drag arrives at it.
//!
//! # Wire format
//!
//! ```text
//! announcement 0xF3, version u8, port u16 (big endian) of the sender's file helper, 0 if it
//!              only connects to others
//! ```
//!
//! An announcement answers each one of [`crate::settings_sync`], which come along with the pings
//! twice a second, as long as the helper is ready. When it is not any more, the announcements
//! stop, and the peer forgets it after [`FORGET`]. Older versions skip them.

pub(crate) mod source;
pub(crate) mod target;

use crate::crypto::{self, AuthorizedKeys};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const ANNOUNCEMENT: u8 = 0xF3;
const VERSION: u8 = 1;

/// How long a helper counts as ready after it was announced; some announcements may get lost.
const FORGET: Duration = Duration::from_secs(2);

/// tells connections apart
pub(crate) type ConnectionId = usize;

/// where the file helper of a device can be reached
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Peer {
    pub(crate) fingerprint: String,
    pub(crate) addr: IpAddr,
    pub(crate) port: u16,
}

struct Announced {
    conn: ConnectionId,
    peer: Peer,
    at: Instant,
}

/// Knows the file helpers, the one of this device and those of the others.
#[derive(Clone)]
pub(crate) struct Files(Rc<Inner>);

struct Inner {
    authorized_keys: AuthorizedKeys,
    /// the port of the helper here, if it is ready
    helper: Cell<Option<u16>>,
    /// of each connection, in the order in which they first announced one
    announced: RefCell<Vec<Announced>>,
    /// the peers that hold the left button of this device, in terms of connections
    holders: RefCell<Vec<(SocketAddr, String)>>,
    /// what [`Files::changed`] returned last
    reported: RefCell<Vec<Peer>>,
    changed: Notify,
}

impl Files {
    pub(crate) fn new(authorized_keys: AuthorizedKeys) -> Self {
        Self(Rc::new(Inner {
            authorized_keys,
            helper: Default::default(),
            announced: Default::default(),
            holders: Default::default(),
            reported: Default::default(),
            changed: Default::default(),
        }))
    }

    /// The helper of this device is ready and listens on this port, or is not any more.
    pub(crate) fn set_helper(&self, port: Option<u16>) {
        self.0.helper.set(port);
    }

    pub(crate) fn is_helper_ready(&self) -> bool {
        self.0.helper.get().is_some()
    }

    /// what to tell the peers from time to time, if anything
    pub(crate) fn announcement(&self) -> Option<Vec<u8>> {
        let [high, low] = self.0.helper.get()?.to_be_bytes();
        Some(vec![ANNOUNCEMENT, VERSION, high, low])
    }

    /// Returns whether `datagram` was an announcement.
    pub(crate) fn received(
        &self,
        datagram: &[u8],
        conn: ConnectionId,
        fingerprint: &str,
        addr: IpAddr,
        now: Instant,
    ) -> bool {
        let port = match *datagram {
            // newer versions are announced only by peers that still understand this one
            [ANNOUNCEMENT, version, high, low, ..] if version >= VERSION => {
                u16::from_be_bytes([high, low])
            }
            // a malformed one means nothing
            _ => return datagram.first() == Some(&ANNOUNCEMENT),
        };
        let peer = Peer {
            fingerprint: fingerprint.to_owned(),
            addr,
            port,
        };
        let mut announced = self.0.announced.borrow_mut();
        match announced.iter_mut().find(|a| a.conn == conn) {
            Some(known) => {
                let before = std::mem::replace(&mut known.at, now);
                // after a pause it counted as gone, also if it is the same as before
                let was_gone = now.saturating_duration_since(before) >= FORGET;
                if known.peer == peer && !was_gone {
                    return true;
                }
                known.peer = peer;
            }
            None => announced.push(Announced {
                conn,
                peer,
                at: now,
            }),
        }
        self.0.changed.notify_one();
        true
    }

    pub(crate) fn closed(&self, conn: ConnectionId) {
        self.0.announced.borrow_mut().retain(|a| a.conn != conn);
        self.0.changed.notify_one();
    }

    /// The helpers of the other devices that are allowed at this moment. One with several
    /// connections is listed with the oldest, so that the address does not change all the time.
    fn peers(&self, now: Instant) -> Vec<Peer> {
        let announced = self.0.announced.borrow();
        let mut peers = BTreeMap::new();
        for Announced { peer, at, .. } in announced.iter() {
            if now.saturating_duration_since(*at) < FORGET
                && crypto::is_authorized(&self.0.authorized_keys, &peer.fingerprint)
            {
                peers.entry(&peer.fingerprint).or_insert(peer);
            }
        }
        peers.into_values().cloned().collect()
    }

    /// those [`Self::changed`] has reported
    pub(crate) fn reported(&self) -> Vec<Peer> {
        self.0.reported.borrow().clone()
    }

    /// whether the device with this certificate has a helper that is ready
    pub(crate) fn is_ready_at(&self, fingerprint: &str) -> bool {
        let peers = self.peers(Instant::now());
        peers.iter().any(|p| p.fingerprint == fingerprint)
    }

    /// The peer with this certificate pressed the left button of this device over `addr`, or
    /// (`None`) does not hold it any more.
    pub(crate) fn set_holder(&self, addr: SocketAddr, fingerprint: Option<String>) {
        let mut holders = self.0.holders.borrow_mut();
        holders.retain(|(a, _)| *a != addr);
        holders.extend(fingerprint.map(|fingerprint| (addr, fingerprint)));
    }

    /// the peer that holds the left button of this device, if it is only one
    pub(crate) fn holder(&self) -> Option<String> {
        match &self.0.holders.borrow()[..] {
            [(_, fingerprint)] => Some(fingerprint.clone()),
            _ => None,
        }
    }

    /// Look again: which devices are allowed has changed.
    pub(crate) fn check(&self) {
        self.0.changed.notify_one();
    }

    /// wait until [`Self::reported`] changes
    pub(crate) async fn changed(&self) {
        loop {
            let now = Instant::now();
            let peers = self.peers(now);
            if *self.0.reported.borrow() != peers {
                self.0.reported.replace(peers);
                return;
            }
            let forget = {
                let announced = self.0.announced.borrow();
                let ends = announced.iter().map(|a| a.at + FORGET);
                ends.filter(|&end| end > now).min()
            };
            let forget = async {
                match forget {
                    Some(end) => tokio::time::sleep_until(end.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = self.0.changed.notified() => {}
                _ = forget => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
