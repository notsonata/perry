use super::*;
use crate::{
    clipboard::Clipboard,
    config::ConfigClient,
    connect::tests::{Local, Peer, certificate, enter, key, keys, local, lossy_relay, until},
    crypto::{AuthorizedKeys, certificate_fingerprint},
    emulation::tests::{Remote, connect},
    listen::{decode_event, server_config},
    settings_sync::SyncEvent,
};
use lan_mouse_ipc::DEFAULT_PORT;
use local_channel::mpsc::Receiver;
use std::time::Duration;

const FP: &str = "aa:bb";

/// what comes of passing messages on until nothing is left to say
fn talk(a: &DeviceNames, b: &DeviceNames) -> usize {
    let mut names = 0;
    for (from, to) in [(a, b), (b, a)] {
        let Outcome::Send(name) = to.received(&from.announcement(FP), FP, true) else {
            continue;
        };
        names += 1;
        from.received(&name, FP, true);
        let again = to.received(&from.announcement(FP), FP, true);
        assert_eq!(again, Outcome::Nothing, "it is known now");
    }
    names
}

fn given(names: &DeviceNames) -> Option<String> {
    names.given().get(FP).cloned()
}

#[test]
fn a_name_is_sent_until_it_is_known() {
    let (a, b) = (DeviceNames::default(), DeviceNames::default());
    assert_eq!(talk(&a, &b), 0, "nobody was renamed");
    a.set_own(Some("Studio".to_owned()));
    assert_eq!(talk(&a, &b), 1);
    assert_eq!(given(&b).as_deref(), Some("Studio"));
    assert_eq!(given(&a), None);
    b.set_own(Some("Büro".to_owned()));
    a.set_own(Some("Desk".to_owned()));
    assert_eq!(talk(&a, &b), 2);
    assert_eq!(given(&a).as_deref(), Some("Büro"));
    // back to the generated name
    a.set_own(None);
    assert_eq!(talk(&a, &b), 1);
    assert_eq!(given(&b), None);
    // what one side has lost
    a.forget(FP);
    assert_eq!(talk(&a, &b), 1);
    assert_eq!(given(&a).as_deref(), Some("Büro"));
}

#[test]
fn what_a_device_calls_itself_is_not_trusted() {
    let names = DeviceNames::default();
    let received = |name: &[u8], allowed| {
        let datagram = [&[NAME], name].concat();
        names.received(&datagram, FP, allowed)
    };
    assert_eq!(received(b"Studio", false), Outcome::Nothing);
    assert_eq!(given(&names), None);
    let evil = format!("\u{202E}a\n{}", "x".repeat(1000));
    assert_eq!(received(evil.as_bytes(), true), Outcome::Renamed);
    let name = given(&names).unwrap();
    assert_eq!(name, format!("a {}", "x".repeat(30)));
    assert_eq!(received(evil.as_bytes(), true), Outcome::Nothing);
    assert_eq!(received(b"\xff\xfe", true), Outcome::Nothing);
    assert_eq!(given(&names), Some(name));
    // nothing is left of it
    assert_eq!(received(b" \x07", true), Outcome::Renamed);
    assert_eq!(given(&names), None);

    // who is not allowed is not told either
    names.set_own(Some("Studio".to_owned()));
    let asks = DeviceNames::default().announcement(FP);
    assert_eq!(names.received(&asks, FP, false), Outcome::Nothing);
    assert!(matches!(names.received(&asks, FP, true), Outcome::Send(_)));
}

#[test]
fn other_versions_and_protocols() {
    let names = DeviceNames::default();
    names.set_own(Some("Studio".to_owned()));
    let mut newer = DeviceNames::default().announcement(FP);
    newer[1] += 1;
    newer.extend([1, 2, 3]);
    assert!(matches!(names.received(&newer, FP, true), Outcome::Send(_)));
    for invalid in [
        &[ANNOUNCEMENT][..],
        &[ANNOUNCEMENT, VERSION, 1],
        &[ANNOUNCEMENT, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    ] {
        assert_eq!(names.received(invalid, FP, true), Outcome::Nothing);
    }
    for kind in 0..ANNOUNCEMENT {
        assert_eq!(names.received(&[kind, 1, 1], FP, true), Outcome::NotOurs);
    }
    assert_eq!(names.received(&[], FP, true), Outcome::NotOurs);

    let announcement = names.announcement(FP);
    assert_eq!(announcement.len(), ANNOUNCEMENT_SIZE);
    for datagram in [&announcement[..], &[NAME, b'a']] {
        assert!(decode_event(datagram).is_err());
        assert!(input_stream::Message::decode(datagram).is_none());
    }
}

struct Machine {
    sync: SettingsSync,
    keys: AuthorizedKeys,
    events: Receiver<SyncEvent>,
}

impl Machine {
    fn new(keys: AuthorizedKeys, name: Option<&str>) -> Self {
        let (sync, events) = SettingsSync::new(keys.clone());
        sync.names().set_own(name.map(str::to_owned));
        Self { sync, keys, events }
    }

    fn knows(&self, fingerprint: &str) -> Option<String> {
        self.sync.names().given().get(fingerprint).cloned()
    }

    async fn renamed(&mut self) {
        while !matches!(self.events.recv().await, Some(SyncEvent::Renamed)) {}
    }
}

#[tokio::test]
async fn names_cross_a_bad_link_in_both_directions() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let [fp_a, fp_b] = [&here, &there].map(certificate_fingerprint);
        let mut a = Machine::new(keys([&there]), Some("A name of thirty-two characters!"));
        let mut b = Machine::new(keys([&here]), None);
        let no_clipboard = Clipboard::unsupported;
        let remote =
            Remote::start_syncing(there, b.keys.clone(), no_clipboard(), b.sync.clone()).await;
        let (relay, _) = lossy_relay(remote.addr, 40).await;
        let local = Local::syncing(here, a.keys.clone(), relay, no_clipboard(), a.sync.clone());
        connect(&local).await;
        b.renamed().await;
        assert_eq!(b.knows(&fp_a).unwrap(), "A name of thirty-two characters!");
        assert_eq!(a.knows(&fp_b), None);

        // while they are connected
        b.sync.names().set_own(Some("Büro".to_owned()));
        a.renamed().await;
        assert_eq!(a.knows(&fp_b).unwrap(), "Büro");
        a.sync.names().set_own(None);
        b.renamed().await;
        assert_eq!(b.knows(&fp_a), None);

        // the device that was connected to is known
        let manager = &local.client_manager;
        assert_eq!(link_clients(manager, &a.sync), [local.handle]);
        assert!(link_clients(manager, &a.sync).is_empty());
        assert_eq!(manager.with_fingerprint(&fp_b), Some(local.handle));
    })
    .await
}

/// `Peer` is an older build: a long datagram would end its connection
#[tokio::test]
async fn an_older_peer_gets_no_name() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let a = Machine::new(keys([&there]), Some("A name of thirty-two characters!"));
        let peer = Peer::start(server_config(there, keys([&here]), |_| {})).await;
        let clipboard = Clipboard::unsupported();
        let local = Local::syncing(here, a.keys.clone(), peer.addr, clipboard, a.sync.clone());
        local.send_until_received(key(1), &peer).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        local.send_until_received(key(2), &peer).await;
        assert_eq!(peer.attempts.borrow().len(), 1);
        let unknown = peer.unknown.borrow();
        assert!(!unknown.is_empty());
        assert!(unknown.iter().all(|d| [0xF2, 0xFD].contains(&d[0])));
    })
    .await
}

#[tokio::test]
async fn typing_goes_on_while_names_are_exchanged() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let a = Machine::new(keys([&there]), Some("a"));
        let b = Machine::new(keys([&here]), Some("b"));
        let mut remote = Remote::start_syncing(
            there,
            b.keys.clone(),
            Clipboard::unsupported(),
            b.sync.clone(),
        )
        .await;
        let clipboard = Clipboard::unsupported();
        let local = Local::syncing(here, a.keys.clone(), remote.addr, clipboard, a.sync.clone());
        connect(&local).await;
        local.send(enter()).await.unwrap();
        for i in 0..50 {
            a.sync.names().set_own(Some(format!("name {i}")));
            local.send(key(i)).await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        remote.inputs(50).await;
        until(async || b.sync.names().given().values().any(|n| n == "name 49")).await;
    })
    .await
}

fn add(manager: &ClientManager, ip: &str, fingerprint: Option<&str>) -> ClientHandle {
    manager.add_with_config(ConfigClient {
        ips: [ip.parse().unwrap()].into(),
        hostname: None,
        port: DEFAULT_PORT,
        pos: Default::default(),
        cell: None,
        active: true,
        enter_hook: None,
        leave_hook: None,
        fingerprint: fingerprint.map(str::to_owned),
    })
}

#[tokio::test]
async fn a_device_that_connects_is_only_linked_if_it_is_clear_who_it_is() {
    let keys = AuthorizedKeys::default();
    for fingerprint in ["x", "y"] {
        let mut keys = keys.write().unwrap();
        keys.insert(fingerprint.to_owned(), String::new());
    }
    let (sync, _events) = SettingsSync::new(keys);
    let socket = std::sync::Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let open = |addr: &str, fingerprint: &str| {
        let addr = addr.parse().unwrap();
        sync.opened(socket.clone(), addr, None, fingerprint.to_owned())
    };
    let fingerprint = |manager: &ClientManager, handle| {
        let (_, state) = manager.get_state(handle).unwrap();
        state.fingerprint
    };
    let _x = open("192.0.2.1:5", "x");

    let manager = ClientManager::default();
    let (one, two) = (
        add(&manager, "192.0.2.1", None),
        add(&manager, "192.0.2.2", None),
    );
    assert_eq!(link_clients(&manager, &sync), [one]);
    assert_eq!(fingerprint(&manager, one).as_deref(), Some("x"));
    assert_eq!(fingerprint(&manager, two), None);

    // two clients have the address
    let manager = ClientManager::default();
    add(&manager, "192.0.2.1", None);
    add(&manager, "192.0.2.1", None);
    assert!(link_clients(&manager, &sync).is_empty());

    // the client was another device when it last answered, or the device is another client
    let manager = ClientManager::default();
    let one = add(&manager, "192.0.2.1", Some("y"));
    assert!(link_clients(&manager, &sync).is_empty());
    assert_eq!(fingerprint(&manager, one).as_deref(), Some("y"));
    let manager = ClientManager::default();
    add(&manager, "192.0.2.1", None);
    add(&manager, "192.0.2.2", Some("x"));
    assert!(link_clients(&manager, &sync).is_empty());
}

#[tokio::test]
async fn another_device_that_answers_at_the_address_is_followed() {
    local(async {
        let here = certificate();
        let allowed = keys([]);
        let a = Machine::new(allowed.clone(), None);
        let mut clients = None::<(ClientManager, ClientHandle)>;
        for _ in 0..2 {
            let there = certificate();
            let fingerprint = certificate_fingerprint(&there);
            allowed
                .write()
                .unwrap()
                .insert(fingerprint.clone(), String::new());
            let peer = Peer::start(server_config(there, keys([&here]), |_| {})).await;
            let (keys, sync) = (a.keys.clone(), a.sync.clone());
            let clipboard = Clipboard::unsupported();
            let local = Local::syncing(here.clone(), keys, peer.addr, clipboard, sync);
            if let Some((before, handle)) = &clients {
                let (_, state) = before.get_state(*handle).unwrap();
                let known = state.fingerprint.unwrap();
                assert!(local.client_manager.set_fingerprint(local.handle, known));
            }
            local.send_until_received(key(1), &peer).await;
            let manager = local.client_manager.clone();
            assert_eq!(link_clients(&manager, &a.sync), [local.handle]);
            assert_eq!(manager.with_fingerprint(&fingerprint), Some(local.handle));
            local.connection.close_connections().await;
            until(async || a.sync.connection_count() == 0).await;
            clients = Some((manager, local.handle));
        }
    })
    .await
}
