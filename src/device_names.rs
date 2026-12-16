//! Tells the other devices what this one is called, and remembers what they are called, over
//! the connections that carry the input (ADR 0006). The names themselves are in
//! [`device_names`].
//!
//! # Wire format
//!
//! ```text
//! announcement 0xFE, version u8, digest u64 (big endian) of the name the sender of this
//!              knows the receiver by, [`digest`] of nothing if it knows none
//! name         0xFF, what the sender calls itself (UTF-8), or nothing if it has no name of
//!              its own
//! ```
//!
//! An announcement answers each one of [`crate::settings_sync`], which come along with the
//! pings. So peers that do not know that one, whose connection ends on datagrams longer than
//! 21 bytes, get nothing of this at all, and those that know it but not this one skip the 10
//! bytes. Whoever gets an announcement with another digest than that of its name sends the
//! name. That repeats what gets lost and needs no memory of who was told what; devices that
//! nobody renamed never send a name.
//!
//! Both sides must allow each other at that moment. A name decides nothing: devices are told
//! apart by their fingerprints.

use crate::{client::ClientManager, settings_sync::SettingsSync};
use device_names::{clean, digest};
use lan_mouse_ipc::ClientHandle;
use std::{cell::RefCell, collections::HashMap};

const ANNOUNCEMENT: u8 = 0xFE;
const NAME: u8 = 0xFF;

const VERSION: u8 = 1;

const ANNOUNCEMENT_SIZE: usize = 10;

// older builds end the connection if a datagram is longer
const _: () = assert!(ANNOUNCEMENT_SIZE <= lan_mouse_proto::MAX_EVENT_SIZE);

// four bytes are the longest character
const _: () = assert!(1 + 4 * device_names::MAX_CHARS < input_stream::RECEIVE_BUFFER_SIZE);

#[derive(Default)]
pub(crate) struct DeviceNames {
    own: RefCell<Option<String>>,
    /// what the others call themselves, by fingerprint
    given: RefCell<HashMap<String, String>>,
}

/// what a datagram was
#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    NotOurs,
    Nothing,
    /// the peer does not know the name of this device, which is to be sent
    Send(Vec<u8>),
    /// the peer has another name than before
    Renamed,
}

impl DeviceNames {
    pub(crate) fn set_own(&self, name: Option<String>) {
        *self.own.borrow_mut() = name;
    }

    pub(crate) fn given(&self) -> HashMap<String, String> {
        self.given.borrow().clone()
    }

    pub(crate) fn set_given(&self, names: HashMap<String, String>) {
        *self.given.borrow_mut() = names;
    }

    pub(crate) fn forget(&self, fingerprint: &str) {
        self.given.borrow_mut().remove(fingerprint);
    }

    /// what to tell the peer with this fingerprint from time to time
    pub(crate) fn announcement(&self, fingerprint: &str) -> Vec<u8> {
        let given = self.given.borrow();
        let known = given.get(fingerprint).map_or("", String::as_str);
        let mut out = vec![ANNOUNCEMENT, VERSION];
        out.extend(digest(known).to_be_bytes());
        out
    }

    /// `is_allowed`: whether the peer is, at this moment
    pub(crate) fn received(&self, datagram: &[u8], fingerprint: &str, is_allowed: bool) -> Outcome {
        match datagram {
            [ANNOUNCEMENT | NAME, ..] if !is_allowed => Outcome::Nothing,
            // newer versions are announced only by peers that still understand this one
            [ANNOUNCEMENT, version, known @ ..] if *version >= VERSION && known.len() >= 8 => {
                let own = self.own.borrow();
                let own = own.as_deref().unwrap_or_default();
                let is_known = known.starts_with(&digest(own).to_be_bytes());
                if is_known {
                    return Outcome::Nothing;
                }
                let mut out = vec![NAME];
                out.extend(own.as_bytes());
                Outcome::Send(out)
            }
            [ANNOUNCEMENT, ..] => Outcome::Nothing,
            [NAME, name @ ..] => {
                let Ok(name) = str::from_utf8(name) else {
                    return Outcome::Nothing;
                };
                let mut given = self.given.borrow_mut();
                let name = clean(name);
                if given.get(fingerprint) == name.as_ref() {
                    return Outcome::Nothing;
                }
                match name {
                    Some(name) => given.insert(fingerprint.to_owned(), name),
                    None => given.remove(fingerprint),
                };
                Outcome::Renamed
            }
            _ => Outcome::NotOurs,
        }
    }
}

/// Find out which devices the clients are, by the connections there are. Returns the clients
/// for which that is news.
///
/// The device that answers where this side connects to a client is the client, whoever it was
/// before. One that connects from the address of a client is, as long as nothing else is
/// known: it may have got the address from the device that was there.
pub(crate) fn link_clients(manager: &ClientManager, sync: &SettingsSync) -> Vec<ClientHandle> {
    let clients = manager.get_client_states();
    let mut linked = vec![];
    for (handle, _, state) in &clients {
        let Some((fingerprint, has_answered)) = sync.peer_of(*handle, &clients) else {
            continue;
        };
        let is_unknown =
            || state.fingerprint.is_none() && manager.with_fingerprint(&fingerprint).is_none();
        if (has_answered || is_unknown()) && manager.set_fingerprint(*handle, fingerprint) {
            linked.push(*handle);
        }
    }
    linked
}

#[cfg(test)]
mod tests;
