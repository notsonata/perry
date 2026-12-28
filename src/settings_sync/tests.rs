use super::*;
use crate::{
    clipboard::Clipboard,
    config::{
        Config,
        tests::{TempDir, config_with},
    },
    connect::tests::{
        Local, Peer, certificate, enter, key, keys, local, lossy_relay, relay_to, until,
    },
    emulation::tests::{Remote, connect},
    listen::server_config,
};
use input_emulation::PeerSettings;
use lan_mouse_ipc::ModifierKey;
use lan_mouse_proto::ProtoEvent;
use tokio::time::timeout;
use wire::Id;

/// a machine's settings, and what its service would do with those it receives
struct Machine {
    sync: SettingsSync,
    keys: AuthorizedKeys,
    config: Rc<RefCell<Config>>,
    /// how often its settings were replaced
    applied: Rc<Cell<u32>>,
    results: Receiver<(u64, ClientHandle, SyncResult)>,
    /// the device the user saw when they chose the client
    expected: Option<String>,
    _dir: TempDir,
}

const OF_A_DEVICE: &str = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff";

impl Machine {
    fn new(name: &str, keys: AuthorizedKeys) -> Self {
        let dir = TempDir::new(&format!("sync-{name}"));
        let text = format!("port = 1000\n[incoming.\"{OF_A_DEVICE}\"]\nscroll_speed = 3.0\n");
        let config = Rc::new(RefCell::new(config_with(&dir, text)));
        let (sync, mut events) = SettingsSync::new(keys.clone());
        let (results_tx, results) = channel();
        let applied = Rc::new(Cell::new(0));
        let (service, used, count) = (sync.clone(), config.clone(), applied.clone());
        spawn_local(async move {
            while let Some(event) = events.recv().await {
                match event {
                    SyncEvent::Received(received) => {
                        let settings = received.settings.clone();
                        let result = used.borrow_mut().set_incoming_default(settings);
                        count.set(count.get() + u32::from(result.is_ok()));
                        service.answer(received, result.is_ok());
                    }
                    SyncEvent::Sent {
                        id, client, result, ..
                    } => {
                        let _ = results_tx.send((id, client, result));
                    }
                    SyncEvent::Opened | SyncEvent::Renamed | SyncEvent::Arranged { .. } => {}
                }
            }
        });
        Self {
            sync,
            keys,
            config,
            applied,
            results,
            expected: None,
            _dir: dir,
        }
    }

    fn settings(&self) -> IncomingSettings {
        self.config.borrow().incoming_default()
    }

    async fn result(&mut self) -> (u64, ClientHandle, SyncResult) {
        let result = timeout(Duration::from_secs(10), self.results.recv()).await;
        result.expect("no result").unwrap()
    }

    /// send `settings` to the only client of `local`, and wait for what becomes of it
    async fn send(&mut self, local: &Local, settings: &IncomingSettings) -> SyncResult {
        let connector = local.connection.connector();
        let device = device(local);
        (self.sync).send(
            7,
            local.handle,
            (device, self.expected.clone()),
            settings.clone(),
            connector,
        );
        let (id, client, result) = self.result().await;
        assert_eq!((id, client), (7, local.handle));
        result
    }
}

/// what the user saw when they chose the client
fn device(local: &Local) -> ClientConfig {
    let state = local.client_manager.get_state(local.handle);
    state.map(|(config, _)| config).unwrap_or_default()
}

fn wanted(pointer_speed: f64) -> IncomingSettings {
    IncomingSettings {
        remap: [(ModifierKey::Meta, ModifierKey::Ctrl)].into(),
        pointer_speed,
        invert_scroll_vertical: true,
        touchpad_scroll: false,
        smooth_drag: true,
        ..Default::default()
    }
}

fn local_side(
    cert: webrtc_dtls::crypto::Certificate,
    machine: &Machine,
    peer: SocketAddr,
) -> Local {
    let keys = machine.keys.clone();
    let sync = machine.sync.clone();
    let local = Local::syncing(cert, keys, peer, Clipboard::unsupported(), sync);
    local.client_manager.activate_client(local.handle);
    local
}

async fn remote_side(cert: webrtc_dtls::crypto::Certificate, machine: &Machine) -> Remote {
    let (keys, sync) = (machine.keys.clone(), machine.sync.clone());
    Remote::start_syncing(cert, keys, Clipboard::unsupported(), sync).await
}

/// the connecting and the listening side, over a link that loses `loss` percent
async fn pair(name: &str, loss: u32) -> (Local, Remote, Machine, Machine) {
    let (here, there) = (certificate(), certificate());
    let a = Machine::new(&format!("{name}-a"), keys([&there]));
    let b = Machine::new(&format!("{name}-b"), keys([&here]));
    let remote = remote_side(there, &b).await;
    let (relay, _) = lossy_relay(remote.addr, loss).await;
    let local = local_side(here, &a, relay);
    (local, remote, a, b)
}

/// As seen from the listening side: a client with the address of the peer, which cannot be
/// connected to from here.
fn client_behind(machine: &Machine) -> Local {
    let nobody = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let local = local_side(certificate(), machine, nobody.local_addr().unwrap());
    // it stays silent
    std::mem::forget(nobody);
    local
}

#[tokio::test]
async fn settings_cross_a_bad_link_from_both_sides_of_a_connection() {
    local(async {
        let (local, _remote, mut a, mut b) = pair("lossy", 40).await;
        for i in 1..=8 {
            // connects first
            let settings = wanted(f64::from(i));
            assert_eq!(a.send(&local, &settings).await, SyncResult::Applied);
            assert_eq!(b.settings(), settings);
            // repetitions that are still on their way change nothing
            assert_eq!(b.applied.get(), i);
        }
        assert_eq!(a.applied.get(), 0);

        // the listening side uses the connection the peer made
        let back = client_behind(&b);
        for i in 1..=8 {
            let settings = wanted(f64::from(i) / 2.);
            assert_eq!(b.send(&back, &settings).await, SyncResult::Applied);
            assert_eq!(a.settings(), settings);
            assert_eq!(a.applied.get(), i);
        }
        assert_eq!(b.applied.get(), 8);

        // nothing but the default has changed
        let incoming = b.config.borrow().incoming();
        let own = incoming.settings_for(OF_A_DEVICE);
        assert_eq!(own, PeerSettings::default().with_scroll_speed(3.));
        assert_eq!(b.config.borrow().port(), 1000);
    })
    .await
}

/// Another allowed device may have got the address since the user chose the client.
#[tokio::test]
async fn only_the_device_that_was_shown_gets_the_settings() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let mut a = Machine::new("shown-a", keys([&there]));
        let b = Machine::new("shown-b", keys([&here]));
        let answers = crypto::certificate_fingerprint(&there);
        let remote = remote_side(there, &b).await;
        let local = local_side(here, &a, remote.addr);
        a.expected = Some(OF_A_DEVICE.to_owned());
        let result = a.send(&local, &wanted(2.)).await;
        assert_eq!((result, b.applied.get()), (SyncResult::NotReachable, 0));
        a.expected = Some(answers);
        let result = a.send(&local, &wanted(2.)).await;
        assert_eq!((result, b.applied.get()), (SyncResult::Applied, 1));
    })
    .await
}

#[tokio::test]
async fn a_request_whose_answers_get_lost_is_applied_once() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let mut a = Machine::new("once-a", keys([&there]));
        let b = Machine::new("once-b", keys([&here]));
        let remote = remote_side(there, &b).await;
        // an answer is the only datagram with 18 bytes
        let (lost, requests) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (count, seen) = (lost.clone(), requests.clone());
        let relay = relay_to(
            remote.addr,
            Rc::new(move |datagram| {
                let is_data = datagram[0] == 23;
                seen.set(seen.get() + u32::from(is_data && datagram.len() > 100));
                let lose = is_data && datagram.len() == 13 + 24 + 18 && count.get() < 3;
                count.set(count.get() + u32::from(lose));
                lose
            }),
        )
        .await;
        let local = local_side(here, &a, relay);
        let settings = wanted(2.);
        assert_eq!(a.send(&local, &settings).await, SyncResult::Applied);
        assert_eq!(lost.get(), 3);
        assert!(requests.get() >= 4);
        assert_eq!(b.applied.get(), 1);
    })
    .await
}

/// `Peer` is an older build: a long datagram would end its connection
#[tokio::test]
async fn an_older_peer_gets_no_settings_and_keeps_its_connection() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let mut a = Machine::new("old", keys([&there]));
        let peer = Peer::start(server_config(there, keys([&here]), |_| {})).await;
        let local = local_side(here, &a, peer.addr);
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::TooOld);
        // at once, now that it is known
        let start = Instant::now();
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::TooOld);
        assert!(start.elapsed() < Duration::from_millis(500));

        local.send_until_received(key(2), &peer).await;
        assert_eq!(peer.attempts.borrow().len(), 1);
        let unknown = peer.unknown.borrow();
        assert!(unknown.iter().any(|d| d[..] == ANNOUNCEMENT));
        assert!(unknown.iter().all(|d| [0xF2, 0xFD].contains(&d[0])));
    })
    .await
}

/// The other way round: the peer that connects is the older build.
#[tokio::test]
async fn an_older_peer_that_connects_is_left_alone() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let mut b = Machine::new("old-connects", keys([&here]));
        let mut remote = remote_side(there.clone(), &b).await;
        // it ignores what it is told, and announces nothing
        let peer = old_client(here, remote.addr, usize::MAX).await;
        let back = client_behind(&b);
        until(async || !b.sync.0.conns.borrow().is_empty()).await;
        assert_eq!(b.send(&back, &wanted(2.)).await, SyncResult::TooOld);
        for event in [enter(), key(1)] {
            peer.send(&encoded(event)).await.unwrap();
        }
        remote.inputs(1).await;
    })
    .await
}

fn encoded(event: ProtoEvent) -> Vec<u8> {
    let (buf, len): ([u8; lan_mouse_proto::MAX_EVENT_SIZE], usize) = event.into();
    buf[..len].to_vec()
}

/// an older build that connects to `addr`: it only pings, `pings` times, and fails on long
/// datagrams
async fn old_client(
    cert: webrtc_dtls::crypto::Certificate,
    addr: SocketAddr,
    pings: usize,
) -> ArcConn {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(addr).await.unwrap();
    let config = webrtc_dtls::config::Config {
        certificates: vec![cert],
        insecure_skip_verify: true,
        extended_master_secret: webrtc_dtls::config::ExtendedMasterSecretType::Require,
        ..Default::default()
    };
    let conn = webrtc_dtls::conn::DTLSConn::new(Arc::new(socket), config, true, None);
    let conn: ArcConn = Arc::new(conn.await.unwrap());
    let (pinger, reads) = (conn.clone(), conn.clone());
    spawn_local(async move {
        for _ in 0..pings {
            if pinger.send(&encoded(ProtoEvent::Ping)).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    spawn_local(async move {
        let mut buf = [0; lan_mouse_proto::MAX_EVENT_SIZE];
        while reads.recv(&mut buf).await.is_ok() {}
        let _ = reads.close().await;
    });
    conn
}

#[tokio::test]
async fn a_device_that_is_not_allowed_is_refused() {
    local(async {
        let (local, _remote, mut a, mut b) = pair("refused", 0).await;
        connect(&local).await;
        until(async || a.sync.0.conns.borrow().iter().any(|c| c.supported.get())).await;
        // the listening side closes the connection at the next ping, half a second after the
        // last one
        tokio::time::sleep(Duration::from_millis(100)).await;
        let allowed = std::mem::take(&mut *b.keys.write().unwrap());
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::Refused);
        assert_eq!(b.settings(), IncomingSettings::default());
        assert_eq!(b.applied.get(), 0);

        // the other direction: the connecting side refuses, and sends nothing itself
        *b.keys.write().unwrap() = allowed;
        until(async || {
            let _ = local.send(ProtoEvent::Ping).await;
            b.sync.0.conns.borrow().iter().any(|c| c.supported.get())
        })
        .await;
        let back = client_behind(&b);
        a.keys.write().unwrap().clear();
        assert_eq!(b.send(&back, &wanted(2.)).await, SyncResult::Refused);
        assert_eq!(a.applied.get(), 0);
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::NotReachable);
        assert_eq!(b.applied.get(), 0);
    })
    .await
}

#[tokio::test]
async fn values_out_of_range_are_refused() {
    local(async {
        let (local, _remote, mut a, b) = pair("range", 0).await;
        for speed in [0., -1., 10.1, f64::NAN, f64::INFINITY] {
            let settings = wanted(speed);
            let result = a.send(&local, &settings).await;
            assert_eq!(result, SyncResult::Refused, "{speed}");
        }
        assert_eq!(b.settings(), IncomingSettings::default());
        assert_eq!(b.applied.get(), 0);
    })
    .await
}

#[tokio::test]
async fn a_device_that_does_not_answer_is_not_reachable() {
    local(async {
        let mut a = Machine::new("silent", keys([]));
        let local = client_behind(&a);
        let start = Instant::now();
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::NotReachable);
        let took = start.elapsed();
        assert!((4..7).contains(&took.as_secs()), "{took:?}");

        // switched off, changed or gone, which is known at once
        let start = Instant::now();
        local.client_manager.deactivate_client(local.handle);
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::NotReachable);
        local.client_manager.remove_client(local.handle);
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::NotReachable);
        assert!(start.elapsed() < Duration::from_secs(1));
    })
    .await
}

#[tokio::test]
async fn a_handle_that_becomes_another_device_gets_nothing() {
    local(async {
        let (local, _remote, mut a, b) = pair("reused", 0).await;
        let connector = local.connection.connector();
        let device = device(&local);
        a.sync
            .send(1, local.handle, (device, None), wanted(2.), connector);
        let other = Some("laptop".to_owned());
        local.client_manager.set_hostname(local.handle, other);
        assert_eq!(
            a.result().await,
            (1, local.handle, SyncResult::NotReachable)
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(b.applied.get(), 0);
    })
    .await
}

#[tokio::test]
async fn a_later_request_replaces_the_one_before() {
    local(async {
        let (local, _remote, mut a, b) = pair("later", 0).await;
        for (id, speed) in [(1, 2.), (2, 3.)] {
            let connector = local.connection.connector();
            let device = device(&local);
            a.sync
                .send(id, local.handle, (device, None), wanted(speed), connector);
        }
        assert_eq!(
            a.result().await,
            (1, local.handle, SyncResult::NotReachable)
        );
        assert_eq!(a.result().await, (2, local.handle, SyncResult::Applied));
        assert_eq!(b.settings(), wanted(3.));
        assert_eq!(b.applied.get(), 1);
    })
    .await
}

/// A connection that an older build opened and that has gone quiet since is no reason to say
/// that the peer is too old: it may be a newer build by now.
#[tokio::test]
async fn a_silent_connection_of_the_peer_does_not_make_it_too_old() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let a = Machine::new("quiet-a", keys([&there]));
        let mut b = Machine::new("quiet-b", keys([&here]));
        // this side only keeps what is accepted, so that nothing closes it for being silent
        let port = {
            let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.local_addr().unwrap().port()
        };
        let (keys, sync) = (b.keys.clone(), b.sync.clone());
        let _listener = crate::listen::LanMouseListener::new(
            port,
            there.clone(),
            keys,
            Clipboard::unsupported(),
            sync,
        )
        .await
        .unwrap();
        let _old = old_client(here.clone(), SocketAddr::from(([127, 0, 0, 1], port)), 1).await;
        until(async || b.sync.connection_count() == 1).await;

        // the peer, now with support
        let remote = remote_side(here, &a).await;
        let local = local_side(there, &b, remote.addr);
        tokio::time::sleep(ANNOUNCE + Duration::from_millis(200)).await;
        assert_eq!(b.send(&local, &wanted(2.)).await, SyncResult::Applied);
        assert_eq!(a.settings(), wanted(2.));
        assert_eq!(a.applied.get(), 1);
        assert_eq!(b.applied.get(), 0);
    })
    .await
}

#[tokio::test]
async fn a_connection_is_the_one_it_was_opened_for_wherever_it_connected() {
    local(async {
        let (local, _remote, mut a, b) = pair("moved", 0).await;
        connect(&local).await;
        until(async || a.sync.0.conns.borrow().iter().any(|c| c.supported.get())).await;
        // a look-up that gives other addresses than the one input is using
        let (_, mut state) = local.client_manager.get_state(local.handle).unwrap();
        state.ips = ["192.0.2.7".parse().unwrap()].into();
        local.client_manager.set_state(local.handle, state);
        assert_eq!(a.send(&local, &wanted(2.)).await, SyncResult::Applied);
        assert_eq!(b.settings(), wanted(2.));
    })
    .await
}

/// the connections that are known and the clients that exist
struct Lookup {
    sync: SettingsSync,
    conns: Vec<SettingsConnection>,
    clients: Vec<(ClientHandle, ClientConfig, ClientState)>,
}

fn client(
    handle: ClientHandle,
    name: &str,
    ips: &[&str],
) -> (ClientHandle, ClientConfig, ClientState) {
    let config = ClientConfig {
        hostname: Some(name.to_owned()),
        ..Default::default()
    };
    let ips = ips.iter().map(|ip| ip.parse().unwrap()).collect();
    (
        handle,
        config,
        ClientState {
            ips,
            ..Default::default()
        },
    )
}

impl Lookup {
    fn new(clients: &[(ClientHandle, &str, &[&str])]) -> Self {
        let keys = AuthorizedKeys::default();
        for fingerprint in ["x", "y"] {
            keys.write()
                .unwrap()
                .insert(fingerprint.to_owned(), String::new());
        }
        Self {
            sync: SettingsSync::new(keys).0,
            conns: vec![],
            clients: clients
                .iter()
                .map(|(h, n, ips)| client(*h, n, ips))
                .collect(),
        }
    }

    /// `opened_for`: the handle of the client, if this side connected
    async fn open(&mut self, addr: &str, opened_for: Option<ClientHandle>, fingerprint: &str) {
        let socket = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let opened_for = opened_for.map(|client| {
            let (_, device, _) = self.clients.iter().find(|(h, ..)| *h == client).unwrap();
            Opened {
                client,
                device: device.clone(),
            }
        });
        let addr = addr.parse().unwrap();
        let conn = self
            .sync
            .opened(socket, addr, opened_for, fingerprint.to_owned());
        self.conns.push(conn);
    }

    /// the ports of the connections that are used for a client
    fn of(&self, client: ClientHandle) -> Vec<u16> {
        let (handle, config, state) = self.clients.iter().find(|(h, ..)| *h == client).unwrap();
        let conns = self
            .sync
            .connections_to((*handle, config, state), &self.clients);
        let mut ports: Vec<_> = conns.iter().map(|c| c.addr.port()).collect();
        ports.sort();
        ports
    }
}

#[tokio::test]
async fn an_outgoing_connection_belongs_to_the_client_it_was_opened_for() {
    let mut lookup = Lookup::new(&[(1, "one", &["10.0.0.1"]), (2, "two", &["10.0.0.2"])]);
    // wherever it ended up
    lookup.open("10.9.9.9:1", Some(1), "x").await;
    assert_eq!(lookup.of(1), [1]);
    assert_eq!(lookup.of(2), Vec::<u16>::new());

    // another device has the handle, or this one has been set up differently
    lookup.clients[0].1.hostname = Some("other".to_owned());
    assert_eq!(lookup.of(1), Vec::<u16>::new());
    lookup.clients[0].1.hostname = Some("one".to_owned());
    lookup.clients[0].1.port += 1;
    assert_eq!(lookup.of(1), Vec::<u16>::new());
}

#[tokio::test]
async fn an_incoming_connection_is_not_taken_if_it_may_be_another_clients() {
    // alone with its address
    let mut lookup = Lookup::new(&[(1, "one", &["10.0.0.1"]), (2, "two", &["10.0.0.2"])]);
    lookup.open("10.0.0.1:5", None, "x").await;
    assert_eq!(lookup.of(1), [5]);
    assert_eq!(lookup.of(2), Vec::<u16>::new());

    // two clients with that address
    let mut lookup = Lookup::new(&[(1, "one", &["10.0.0.1"]), (2, "two", &["10.0.0.1"])]);
    lookup.open("10.0.0.1:5", None, "x").await;
    assert_eq!(lookup.of(1), Vec::<u16>::new());
    assert_eq!(lookup.of(2), Vec::<u16>::new());

    // the certificate is that of the connection to the other client
    let mut lookup = Lookup::new(&[(1, "one", &["10.0.0.1"]), (2, "two", &["10.0.0.2"])]);
    lookup.open("10.8.8.8:1", Some(1), "x").await;
    lookup.open("10.0.0.2:5", None, "x").await;
    assert_eq!(lookup.of(1), [1]);
    assert_eq!(lookup.of(2), Vec::<u16>::new());

    // both connections of a device, and not those of another one
    lookup.open("10.0.0.1:6", None, "x").await;
    lookup.open("10.0.0.1:7", None, "y").await;
    assert_eq!(lookup.of(1), [1, 6]);
}

fn request_of(run: u64, count: u64, speed: f64) -> Vec<u8> {
    wire::request(Id { run, count }, &wanted(speed))
}

#[tokio::test]
async fn an_older_request_is_refused_within_a_run_and_a_new_run_is_not() {
    local(async {
        let keys = AuthorizedKeys::default();
        keys.write().unwrap().insert("x".to_owned(), String::new());
        let (sync, mut events) = SettingsSync::new(keys);
        let socket = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr = socket.local_addr().unwrap();
        let conn = sync.opened(socket, addr, None, "x".to_owned());
        assert!(matches!(events.recv().await, Some(SyncEvent::Opened)));
        let mut received = async |datagram: Vec<u8>| {
            assert!(conn.received(&datagram));
            let event = timeout(Duration::from_millis(100), events.recv()).await;
            match event {
                Ok(Some(SyncEvent::Received(r))) => {
                    let speed = r.settings.pointer_speed;
                    sync.answer(r, true);
                    Some(speed)
                }
                Ok(_) => panic!("no event"),
                Err(_) => None,
            }
        };
        assert_eq!(received(request_of(1, 5, 5.)).await, Some(5.));
        // overtaken on another connection
        assert_eq!(received(request_of(1, 3, 3.)).await, None);
        assert_eq!(received(request_of(1, 4, 4.)).await, None);
        // the same one again is answered and not applied again
        assert_eq!(received(request_of(1, 5, 5.)).await, None);
        assert_eq!(received(request_of(1, 6, 6.)).await, Some(6.));
        // a sender that has started since, or whose clock was set back
        assert_eq!(received(request_of(2, 1, 1.)).await, Some(1.));
        assert_eq!(received(request_of(2, 1, 1.)).await, None);
        // what was still on its way from before is too late
        assert_eq!(received(request_of(1, 7, 7.)).await, None);
        // one that is not remembered any more is not applied again either
        for count in 8..=30 {
            assert!(received(request_of(2, count, 1.)).await.is_some());
        }
        for count in [2, 7, 13, 14] {
            assert_eq!(received(request_of(2, count, 9.)).await, None);
        }
        assert_eq!(received(request_of(2, 31, 9.)).await, Some(9.));
        // nor after the sender has started again
        assert_eq!(received(request_of(3, 1, 2.)).await, Some(2.));
        assert_eq!(received(request_of(2, 14, 9.)).await, None);
        assert_eq!(received(request_of(2, 32, 9.)).await, None);
    })
    .await
}
