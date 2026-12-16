//! Which connection to each device is the one in use. Pure: connections are only compared.

use crate::Fingerprint;
use std::{
    collections::{HashMap, hash_map::RandomState},
    hash::{BuildHasher, Hasher},
};

/// a random number; only has to differ from the one before
pub(crate) fn random() -> u64 {
    RandomState::new().build_hasher().finish()
}

pub(crate) trait Link: Clone {
    fn id(&self) -> usize;
    fn is_closed(&self) -> bool;
}

struct Peer<L> {
    current: Option<L>,
    /// of this device, see the crate documentation
    own_epoch: u64,
    /// the peer's when `current` was chosen
    epoch: u64,
}

pub(crate) struct Registry<L> {
    peers: HashMap<Fingerprint, Peer<L>>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Choice<L> {
    /// the new one is in use, instead of this one
    Taken { replaced: Option<L> },
    /// both sides dialled at once, and this one remains
    Duplicate { of: L },
}

impl<L: Link> Registry<L> {
    pub(crate) fn new() -> Self {
        Self {
            peers: HashMap::new(),
        }
    }

    /// Forgets a connection that has ended, which begins a new epoch.
    fn peer(&mut self, device: Fingerprint) -> &mut Peer<L> {
        let peer = self.peers.entry(device).or_insert_with(|| Peer {
            current: None,
            own_epoch: random(),
            epoch: 0,
        });
        if peer.current.as_ref().is_some_and(L::is_closed) {
            peer.current = None;
            peer.own_epoch = random();
        }
        peer
    }

    pub(crate) fn current(&mut self, device: Fingerprint) -> Option<L> {
        self.peer(device).current.clone()
    }

    pub(crate) fn own_epoch(&mut self, device: Fingerprint) -> u64 {
        self.peer(device).own_epoch
    }

    /// on the deciding device: a connection is ready to be used
    pub(crate) fn decide(&mut self, device: Fingerprint, new: L, epoch: u64) -> Choice<L> {
        let peer = self.peer(device);
        match &peer.current {
            Some(current) if peer.epoch == epoch => Choice::Duplicate {
                of: current.clone(),
            },
            _ => {
                peer.epoch = epoch;
                Choice::Taken {
                    replaced: peer.current.replace(new),
                }
            }
        }
    }

    /// on the other device: this connection was chosen
    pub(crate) fn chosen(&mut self, device: Fingerprint, new: L) -> Option<L> {
        self.peer(device).current.replace(new)
    }

    /// On the other device: a connection ended before it was chosen, after the epoch was
    /// sent on it. The deciding one may have chosen it without this one knowing.
    pub(crate) fn lost_undecided(&mut self, device: Fingerprint) {
        let peer = self.peer(device);
        if peer.current.is_none() {
            peer.own_epoch = random();
        }
    }

    /// the connection has ended
    pub(crate) fn ended(&mut self, device: Fingerprint, id: usize) {
        if let Some(peer) = self.peers.get_mut(&device) {
            if peer.current.as_ref().is_some_and(|c| c.id() == id) {
                peer.current = None;
                peer.own_epoch = random();
            }
        }
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = (Fingerprint, &L)> {
        self.peers
            .iter()
            .filter_map(|(device, peer)| Some((*device, peer.current.as_ref()?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[derive(Clone, Debug)]
    struct Fake(usize, Rc<Cell<bool>>);

    impl PartialEq for Fake {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    impl Link for Fake {
        fn id(&self) -> usize {
            self.0
        }
        fn is_closed(&self) -> bool {
            self.1.get()
        }
    }

    fn link(id: usize) -> Fake {
        Fake(id, Rc::default())
    }

    fn device() -> Fingerprint {
        Fingerprint::of(b"peer")
    }

    #[test]
    fn the_first_of_two_simultaneous_connections_stays() {
        let mut registry = Registry::new();
        assert_eq!(
            registry.decide(device(), link(1), 7),
            Choice::Taken { replaced: None }
        );
        assert_eq!(
            registry.decide(device(), link(2), 7),
            Choice::Duplicate { of: link(1) }
        );
        assert_eq!(registry.current(device()), Some(link(1)));
    }

    #[test]
    fn a_peer_that_lost_its_connection_gets_a_new_one() {
        let mut registry = Registry::new();
        registry.decide(device(), link(1), 7);
        assert_eq!(
            registry.decide(device(), link(2), 8),
            Choice::Taken {
                replaced: Some(link(1))
            }
        );
        // the end of the old one does not matter any more
        registry.ended(device(), 1);
        assert_eq!(registry.current(device()), Some(link(2)));
    }

    #[test]
    fn a_closed_connection_is_no_duplicate() {
        let mut registry = Registry::new();
        let old = link(1);
        registry.decide(device(), old.clone(), 7);
        old.1.set(true);
        assert_eq!(
            registry.decide(device(), link(2), 7),
            Choice::Taken { replaced: None }
        );
    }

    #[test]
    fn the_epoch_changes_with_every_loss() {
        let mut registry = Registry::new();
        let first = registry.own_epoch(device());
        assert_eq!(registry.own_epoch(device()), first);

        let link1 = link(1);
        registry.chosen(device(), link1.clone());
        assert_eq!(registry.own_epoch(device()), first);
        link1.1.set(true);
        let second = registry.own_epoch(device());
        assert_ne!(second, first);

        registry.chosen(device(), link(2));
        registry.lost_undecided(device());
        assert_eq!(registry.own_epoch(device()), second, "still connected");
        registry.ended(device(), 2);
        let third = registry.own_epoch(device());
        assert_ne!(third, second);
        registry.lost_undecided(device());
        assert_ne!(registry.own_epoch(device()), third);
    }
}
