//! The service's part in dragging files to other devices (ADR 0008). It knows nothing about the
//! files: those are the business of the file helper, see [`crate::helpers`].
//!
//! - Here: which devices have a file helper that is ready, and who holds the button.
//! - [`source`]: a drag leaves this device.
//! - [`target`]: a drag arrives at it.

pub(crate) mod source;
pub(crate) mod target;

use crate::{
    crypto::AuthorizedKeys,
    helpers::{Helpers, Kind},
};
use std::{cell::RefCell, net::SocketAddr, ops::Deref, rc::Rc};

/// the file helpers, and who drags
#[derive(Clone)]
pub(crate) struct Files {
    helpers: Helpers,
    /// the peers that hold the left button of this device, in terms of connections
    holders: Rc<RefCell<Vec<(SocketAddr, String)>>>,
}

impl Deref for Files {
    type Target = Helpers;

    fn deref(&self) -> &Helpers {
        &self.helpers
    }
}

impl Files {
    pub(crate) fn new(authorized_keys: AuthorizedKeys) -> Self {
        Self {
            helpers: Helpers::new(Kind::Files, authorized_keys),
            holders: Default::default(),
        }
    }

    /// The peer with this certificate pressed the left button of this device over `addr`, or
    /// (`None`) does not hold it any more.
    pub(crate) fn set_holder(&self, addr: SocketAddr, fingerprint: Option<String>) {
        let mut holders = self.holders.borrow_mut();
        holders.retain(|(a, _)| *a != addr);
        holders.extend(fingerprint.map(|fingerprint| (addr, fingerprint)));
    }

    /// the peer that holds the left button of this device, if it is only one
    pub(crate) fn holder(&self) -> Option<String> {
        match &self.holders.borrow()[..] {
            [(_, fingerprint)] => Some(fingerprint.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
