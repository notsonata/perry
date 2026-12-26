//! Keeps the devices connected while the helper for sound is ready (ADR 0010). Otherwise a
//! connection is opened when the pointer goes there, and sound must not wait for that.

use crate::{
    connect::Connector,
    crypto::{self, AuthorizedKeys},
};
use std::time::Duration;
use tokio::time::Instant;

/// how long to wait after a look at the connections, at first
const FIRST: Duration = Duration::from_secs(5);
/// and at most, for a device that stays away
const LONGEST: Duration = Duration::from_secs(60);

pub(crate) struct Redial {
    at: Option<Instant>,
    wait: Duration,
}

impl Redial {
    pub(crate) fn new() -> Self {
        Self {
            at: None,
            wait: FIRST,
        }
    }

    pub(crate) fn set_wanted(&mut self, wanted: bool) {
        self.at = wanted.then(Instant::now);
        self.wait = FIRST;
    }

    /// when to call [`Self::dial`]
    pub(crate) fn at(&self) -> Option<Instant> {
        self.at
    }

    /// Connect to the devices that are not connected. Only to those that were before: another
    /// one may be nobody's, and the user would be asked about it again and again.
    pub(crate) async fn dial(&mut self, connector: &Connector, allowed: &AuthorizedKeys) {
        let mut missing = false;
        for (handle, _, state) in connector.clients() {
            let known = (state.fingerprint).is_some_and(|f| crypto::is_authorized(allowed, &f));
            if state.active && known && !connector.is_connected(handle).await {
                missing = true;
                connector.connect(handle).await;
            }
        }
        if !missing {
            self.wait = FIRST;
        }
        self.at = Some(Instant::now() + self.wait);
        if missing {
            self.wait = (self.wait * 2).min(LONGEST);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        connect::tests::{Local, Peer, certificate, keys, local, until},
        crypto::certificate_fingerprint,
        listen::server_config,
    };

    #[tokio::test]
    async fn a_known_device_is_connected_without_any_input() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let config = server_config(there.clone(), keys([&here]), |_| {});
            let peer = Peer::start(config).await;
            let local = Local::to(here, keys([&there]), peer.addr);
            let connector = local.connection.connector();
            let mut redial = Redial::new();
            assert!(redial.at().is_none());
            redial.set_wanted(true);
            assert!(redial.at().unwrap() <= Instant::now());

            // it is not known which device this is, or it is not allowed, or switched off
            let own = certificate_fingerprint(&there);
            redial.dial(&connector, &local.authorized_keys).await;
            let manager = &local.client_manager;
            manager.set_fingerprint(local.handle, own);
            redial.dial(&connector, &AuthorizedKeys::default()).await;
            manager.deactivate_client(local.handle);
            redial.dial(&connector, &local.authorized_keys).await;
            manager.activate_client(local.handle);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(peer.attempts.borrow().is_empty());

            redial.dial(&connector, &local.authorized_keys).await;
            until(async || connector.is_connected(local.handle).await).await;
            redial.dial(&connector, &local.authorized_keys).await;
            assert_eq!(redial.wait, FIRST);
            assert_eq!(peer.attempts.borrow().len(), 1);
            redial.set_wanted(false);
            assert!(redial.at().is_none());
        })
        .await
    }

    #[tokio::test]
    async fn a_device_that_stays_away_is_tried_less_and_less_often() {
        local(async {
            let there = certificate();
            let nobody = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = nobody.local_addr().unwrap();
            let local = Local::to(certificate(), keys([&there]), addr);
            let own = certificate_fingerprint(&there);
            local.client_manager.set_fingerprint(local.handle, own);
            let connector = local.connection.connector();
            let mut redial = Redial::new();
            redial.set_wanted(true);
            for seconds in [5, 10, 20, 40, 60, 60] {
                let now = Instant::now();
                redial.dial(&connector, &local.authorized_keys).await;
                let wait = redial.at().unwrap() - now;
                assert_eq!(wait.as_secs(), seconds);
            }
            // switched on again, or the service of the other device was asked for anew
            redial.set_wanted(true);
            assert_eq!(redial.wait, FIRST);
        })
        .await
    }
}
