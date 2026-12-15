//! Clipboard text over the connections that carry the input (ADR 0004). The decisions and
//! the protocol are in [`clipboard_sync`]; this connects them to the sockets.

use crate::crypto::{self, AuthorizedKeys};
use clipboard_sync::{
    Access, Announcement, ConnectionId, Event, Exchange, Outcome, SystemClipboard, Watcher,
};
use lan_mouse_ipc::ClipboardStatus;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::{Instant, SystemTime},
};
use tokio::{
    sync::{Notify, mpsc},
    task::spawn_local,
};
use webrtc_util::Conn;

type ArcConn = Arc<dyn Conn + Send + Sync>;

/// Shares the clipboard with the peers at the other end of all connections, whichever
/// side opened them.
#[derive(Clone)]
pub(crate) struct Clipboard(Rc<Inner>);

struct Inner {
    exchange: RefCell<Exchange>,
    conns: RefCell<HashMap<ConnectionId, ArcConn>>,
    /// `None` where the clipboard is not supported
    watcher: Option<Watcher>,
    access: Cell<Access>,
    /// there may be something to send
    changed: Notify,
    status_changed: Notify,
}

impl Inner {
    fn carry_out(&self, outcome: Outcome) {
        let Some(watcher) = &self.watcher else {
            return;
        };
        match outcome {
            Outcome::NotOurs | Outcome::Nothing => {}
            Outcome::Write(text) => watcher.write(text),
            Outcome::Clear(text) => watcher.clear(text),
        }
    }
}

impl Clipboard {
    /// `system` is usually [`clipboard_sync::system`]
    pub(crate) fn new(
        authorized_keys: AuthorizedKeys,
        enabled: bool,
        system: Option<impl SystemClipboard>,
    ) -> Self {
        let (events_tx, events) = mpsc::unbounded_channel();
        let watcher = system.and_then(|system| {
            // the receiver is only gone during shutdown
            let report = move |event| drop(events_tx.send(event));
            Watcher::spawn(system, report)
                .inspect_err(|e| log::error!("cannot share the clipboard: {e}"))
                .ok()
        });
        let exchange = Exchange::new(false, move |fingerprint| {
            crypto::is_authorized(&authorized_keys, fingerprint)
        });
        let clipboard = Self(Rc::new(Inner {
            exchange: RefCell::new(exchange),
            conns: Default::default(),
            watcher,
            access: Cell::new(Access::Allowed),
            changed: Notify::new(),
            status_changed: Notify::new(),
        }));
        if clipboard.0.watcher.is_some() {
            spawn_local(clipboard.clone().run(events));
        }
        clipboard.set_enabled(enabled);
        clipboard
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        let Some(watcher) = &self.0.watcher else {
            return;
        };
        if self.0.exchange.borrow().is_enabled() == enabled {
            return;
        }
        log::info!("sharing clipboard text: {enabled}");
        let now = SystemTime::now();
        self.0.exchange.borrow_mut().set_enabled(enabled, now);
        watcher.set_enabled(enabled);
        self.0.changed.notify_one();
        self.0.status_changed.notify_one();
    }

    pub(crate) fn status(&self) -> ClipboardStatus {
        if self.0.watcher.is_none() {
            ClipboardStatus::Unsupported
        } else if !self.0.exchange.borrow().is_enabled() {
            ClipboardStatus::Disabled
        } else if self.0.access.get() == Access::Denied {
            ClipboardStatus::AccessDenied
        } else {
            ClipboardStatus::Enabled
        }
    }

    /// wait for a change of [`Self::status`]
    pub(crate) async fn status_changed(&self) {
        self.0.status_changed.notified().await
    }

    /// What to send along with every ping and its answer. Peers that don't know this
    /// message ignore it.
    pub(crate) fn announcement(&self) -> Option<Announcement> {
        self.0.watcher.as_ref()?;
        Some(self.0.exchange.borrow().announcement())
    }

    /// Use `conn` until the returned value is dropped. Its peer was authenticated with
    /// the certificate `fingerprint` belongs to.
    pub(crate) fn opened(&self, conn: ArcConn, fingerprint: String) -> ClipboardConnection {
        let id = self.0.exchange.borrow_mut().opened(fingerprint);
        self.0.conns.borrow_mut().insert(id, conn);
        ClipboardConnection {
            clipboard: self.clone(),
            id,
        }
    }

    async fn run(self, mut events: mpsc::UnboundedReceiver<Event>) {
        let inner = &*self.0;
        let mut wanted = false;
        loop {
            let now = Instant::now();
            let (due, deadline, has_recipient) = {
                let mut exchange = inner.exchange.borrow_mut();
                let due = exchange.due(now, SystemTime::now());
                let deadline = exchange.next_deadline(now);
                (due, deadline, exchange.has_recipient(now))
            };
            if wanted != has_recipient {
                wanted = has_recipient;
                if let Some(watcher) = &inner.watcher {
                    watcher.set_wanted(wanted);
                }
            }
            // a few small datagrams at most, so that input never waits for long
            for (id, datagram) in due {
                let conn = inner.conns.borrow().get(&id).cloned();
                if let Some(conn) = conn {
                    if let Err(e) = conn.send(&datagram).await {
                        // whoever receives from this connection notices as well
                        log::debug!("clipboard connection {id}: {e}");
                    }
                }
            }
            let pause = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = inner.changed.notified() => {}
                _ = pause => {}
                event = events.recv() => match event {
                    Some(event) => self.handle(event),
                    // the thread is gone
                    None => return,
                },
            }
        }
    }

    fn handle(&self, event: Event) {
        let mut exchange = self.0.exchange.borrow_mut();
        match event {
            Event::Copied { at } => exchange.copied(at),
            Event::Read { text, at } => exchange.read(text.as_deref(), at),
            Event::Emptied { at } => exchange.emptied(at),
            Event::NotCopied => self.0.carry_out(exchange.not_copied()),
            Event::Access(access) => {
                log::info!("reading the clipboard: {access:?}");
                if access == Access::Asks {
                    log::info!(
                        "the system may ask for each copied text; to allow it for good, see \
                         System Settings > Privacy & Security > Paste from Other Apps"
                    );
                }
                self.0.access.set(access);
                self.0.status_changed.notify_one();
            }
        }
    }
}

/// the use of a connection for the clipboard
pub(crate) struct ClipboardConnection {
    clipboard: Clipboard,
    id: ConnectionId,
}

impl ClipboardConnection {
    /// Returns whether `datagram` was a clipboard message.
    pub(crate) fn received(&self, datagram: &[u8]) -> bool {
        let inner = &*self.clipboard.0;
        let (now, wall) = (Instant::now(), SystemTime::now());
        let outcome = {
            let mut exchange = inner.exchange.borrow_mut();
            exchange.received(self.id, datagram, now, wall)
        };
        if matches!(outcome, Outcome::NotOurs) {
            return false;
        }
        inner.carry_out(outcome);
        inner.changed.notify_one();
        true
    }
}

impl Drop for ClipboardConnection {
    fn drop(&mut self) {
        let inner = &*self.clipboard.0;
        inner.exchange.borrow_mut().closed(self.id);
        inner.conns.borrow_mut().remove(&self.id);
        inner.changed.notify_one();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        connect::tests::{Local, Peer, certificate, enter, key, keys, local, lossy_relay, until},
        emulation::tests::{Remote, connect},
        listen::server_config,
    };
    use clipboard_sync::{ReadText, WriteError};
    use lan_mouse_proto::ProtoEvent;
    use std::{sync::Mutex, time::Duration};

    impl Clipboard {
        /// for tests about something else
        pub(crate) fn unsupported() -> Self {
            Self::new(Default::default(), true, None::<Fake>)
        }
    }

    /// in place of the clipboard of this computer, which tests must not touch
    #[derive(Clone, Default)]
    pub(crate) struct Fake(Arc<Mutex<FakeState>>);

    /// change count, text, access, and whether it is an image
    type FakeState = (i64, String, Option<Access>, bool);

    impl Fake {
        fn copy(&self, text: &str) {
            let mut state = self.0.lock().unwrap();
            state.0 += 1;
            state.1 = text.to_owned();
        }

        fn text(&self) -> String {
            self.0.lock().unwrap().1.clone()
        }

        fn count(&self) -> i64 {
            self.0.lock().unwrap().0
        }
    }

    impl SystemClipboard for Fake {
        fn change_count(&mut self) -> i64 {
            self.count()
        }

        fn access(&mut self) -> Access {
            self.0.lock().unwrap().2.unwrap_or(Access::Allowed)
        }

        fn read_text(&mut self) -> ReadText {
            match self.text() {
                // an image that was copied
                _ if self.0.lock().unwrap().3 => ReadText::Other,
                text if text.is_empty() => ReadText::Empty,
                text => ReadText::Text(text),
            }
        }

        fn write_text(&mut self, text: &str) -> Result<i64, WriteError> {
            self.copy(text);
            Ok(self.count())
        }

        fn clear_text(&mut self, text: &str, count: i64) -> Result<bool, WriteError> {
            // as on macOS
            if self.count() != count || self.text() != text {
                return Ok(false);
            }
            self.copy("");
            Ok(true)
        }
    }

    /// longer than the thread needs to notice a change and to read it
    const NOTICED: Duration = Duration::from_millis(600);

    struct Machine {
        clipboard: Clipboard,
        system: Fake,
        keys: AuthorizedKeys,
    }

    impl Machine {
        async fn new(authorized_keys: AuthorizedKeys) -> Self {
            let system = Fake::default();
            let keys = authorized_keys.clone();
            let clipboard = Clipboard::new(authorized_keys, true, Some(system.clone()));
            // until it has started
            tokio::time::sleep(NOTICED).await;
            Self {
                clipboard,
                system,
                keys,
            }
        }
    }

    /// the connecting and the listening side, over a link that loses `loss` percent
    async fn pair(loss: u32) -> (Local, Remote, Machine, Machine) {
        let (here, there) = (certificate(), certificate());
        let a = Machine::new(keys([&there])).await;
        let b = Machine::new(keys([&here])).await;
        let remote = Remote::start_with(there, b.keys.clone(), b.clipboard.clone()).await;
        let (relay, _) = lossy_relay(remote.addr, loss).await;
        let local = Local::with_clipboard(here, a.keys.clone(), relay, a.clipboard.clone());
        connect(&local).await;
        (local, remote, a, b)
    }

    #[tokio::test]
    async fn texts_cross_a_bad_link_in_both_directions() {
        local(async {
            let (_local, _remote, a, b) = pair(30).await;
            let long = "line\n".repeat(20_000);
            a.system.copy(&long);
            until(async || b.system.text() == long).await;
            b.system.copy("back");
            until(async || a.system.text() == "back").await;

            // neither comes back
            tokio::time::sleep(2 * NOTICED).await;
            assert_eq!((a.system.count(), b.system.count()), (2, 2));
        })
        .await
    }

    #[tokio::test]
    async fn an_emptied_clipboard_empties_the_other_one() {
        local(async {
            let (_local, _remote, a, b) = pair(30).await;
            a.system.copy("secret");
            until(async || b.system.text() == "secret").await;
            a.system.copy("");
            until(async || b.system.text().is_empty()).await;
            b.system.copy("back");
            until(async || a.system.text() == "back").await;
            b.system.copy("");
            until(async || a.system.text().is_empty()).await;

            // neither comes back, and clearing is not copying
            tokio::time::sleep(2 * NOTICED).await;
            assert_eq!((a.system.count(), b.system.count()), (4, 4));
        })
        .await
    }

    #[tokio::test]
    async fn only_the_text_that_came_from_there_is_emptied() {
        local(async {
            let (_local, _remote, a, b) = pair(0).await;
            // the user copies something on this side, another text or the same
            for mine in ["mine", "secret"] {
                a.system.copy("secret");
                until(async || b.system.text() == "secret").await;
                b.system.copy(mine);
                tokio::time::sleep(NOTICED).await;
                a.system.copy("");
                tokio::time::sleep(2 * NOTICED).await;
                assert_eq!(b.system.text(), mine);
            }

            // an image is not an empty clipboard: the text stays
            a.system.copy("secret");
            until(async || b.system.text() == "secret").await;
            a.system.0.lock().unwrap().3 = true;
            a.system.copy("");
            tokio::time::sleep(2 * NOTICED).await;
            assert_eq!(b.system.text(), "secret");
        })
        .await
    }

    #[tokio::test]
    async fn typing_goes_on_during_a_transfer() {
        local(async {
            let (local, mut remote, a, b) = pair(0).await;
            let long = "x".repeat(1_000_000);
            local.send(enter()).await.unwrap();
            a.system.copy(&long);
            for i in 0..100 {
                local.send(key(i)).await.unwrap();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            remote.inputs(100).await;
            until(async || b.system.text() == long).await;
        })
        .await
    }

    #[tokio::test]
    async fn the_switch_and_the_approval_end_it() {
        local(async {
            let (_local, _remote, a, b) = pair(0).await;
            assert_eq!(a.clipboard.status(), ClipboardStatus::Enabled);
            b.clipboard.set_enabled(false);
            assert_eq!(b.clipboard.status(), ClipboardStatus::Disabled);
            a.system.copy("one");
            b.system.copy("two");
            tokio::time::sleep(2 * NOTICED).await;
            assert_eq!(
                (a.system.text(), b.system.text()),
                ("one".into(), "two".into())
            );

            // "two" is newer than "one", which nobody here can know
            b.clipboard.set_enabled(true);
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert_eq!(b.system.text(), "two");
            // copied again, it is news
            a.system.copy("one");
            until(async || b.system.text() == "one").await;

            // the listening side keeps the connection
            b.keys.write().unwrap().clear();
            a.system.copy("three");
            tokio::time::sleep(NOTICED).await;
            b.system.copy("four");
            tokio::time::sleep(2 * NOTICED).await;
            assert_eq!(a.system.text(), "three");
            assert_eq!(b.system.text(), "four");
        })
        .await
    }

    #[tokio::test]
    async fn denied_access_is_reported() {
        local(async {
            let a = Machine::new(keys([])).await;
            a.system.0.lock().unwrap().2 = Some(Access::Denied);
            until(async || {
                a.clipboard.status_changed().await;
                a.clipboard.status() == ClipboardStatus::AccessDenied
            })
            .await;
            let unsupported = Clipboard::unsupported();
            assert_eq!(unsupported.status(), ClipboardStatus::Unsupported);
            assert!(unsupported.announcement().is_none());
        })
        .await
    }

    /// `Peer` is an older build: a long datagram would end its connection
    #[tokio::test]
    async fn a_peer_without_support_gets_no_clipboard_message() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let a = Machine::new(keys([&there])).await;
            let config = server_config(there, keys([&here]), |_| {});
            let peer = Peer::start(config).await;
            let local = Local::with_clipboard(here, a.keys.clone(), peer.addr, a.clipboard.clone());
            local.send_until_received(key(1), &peer).await;
            a.system.copy("secret");
            tokio::time::sleep(Duration::from_millis(2500)).await;
            local.send_until_received(key(2), &peer).await;

            assert_eq!(peer.attempts.borrow().len(), 1);
            let unknown = peer.unknown.borrow();
            assert!(unknown.iter().any(|d| d[0] == 0xFA));
            assert!(unknown.iter().all(|d| [0xF2, 0xFA, 0xFD].contains(&d[0])));
            assert!(peer.received(ProtoEvent::Ping));
        })
        .await
    }

    /// The other way round: the peer that connects is the older build.
    #[tokio::test]
    async fn an_older_peer_that_connects_is_left_alone() {
        local(async {
            let (here, there) = (certificate(), certificate());
            let b = Machine::new(keys([&here])).await;
            let mut remote =
                Remote::start_with(there.clone(), b.keys.clone(), b.clipboard.clone()).await;
            let local = Local::to(here, keys([&there]), remote.addr);
            connect(&local).await;
            b.system.copy("secret");
            tokio::time::sleep(2 * NOTICED).await;
            assert!(
                !b.clipboard
                    .0
                    .exchange
                    .borrow()
                    .has_recipient(Instant::now())
            );
            local.send(enter()).await.unwrap();
            local.send(key(1)).await.unwrap();
            remote.inputs(1).await;
        })
        .await
    }
}
