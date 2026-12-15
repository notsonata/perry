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

/// a machine's settings, and what its service would do with those it receives
struct Machine {
    sync: SettingsSync,
    keys: AuthorizedKeys,
    config: Rc<RefCell<Config>>,
    /// how often its settings were replaced
    applied: Rc<Cell<u32>>,
    results: Receiver<(u64, ClientHandle, SyncResult)>,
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
                    SyncEvent::Sent { id, client, result } => {
                        let _ = results_tx.send((id, client, result));
                    }
                }
            }
        });
        Self {
            sync,
            keys,
            config,
            applied,
            results,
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
        self.sync.send(7, local.handle, settings.clone(), connector);
        let (id, client, result) = self.result().await;
        assert_eq!((id, client), (7, local.handle));
        result
    }
}

fn wanted(pointer_speed: f64) -> IncomingSettings {
    IncomingSettings {
        remap: [(ModifierKey::Meta, ModifierKey::Ctrl)].into(),
        pointer_speed,
        invert_scroll_vertical: true,
        touchpad_scroll: false,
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

#[tokio::test]
async fn a_request_whose_answers_get_lost_is_applied_once() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let mut a = Machine::new("once-a", keys([&there]));
        let b = Machine::new("once-b", keys([&here]));
        let remote = remote_side(there, &b).await;
        // an answer is the only datagram with 10 bytes
        let (lost, requests) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (count, seen) = (lost.clone(), requests.clone());
        let relay = relay_to(
            remote.addr,
            Rc::new(move |datagram| {
                let is_data = datagram[0] == 23;
                seen.set(seen.get() + u32::from(is_data && datagram.len() > 100));
                let lose = is_data && datagram.len() == 13 + 24 + 10 && count.get() < 3;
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
        let peer = old_client(here, remote.addr).await;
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

/// an older build that connects to `addr`: it only pings, and fails on long datagrams
async fn old_client(cert: webrtc_dtls::crypto::Certificate, addr: SocketAddr) -> ArcConn {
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
    let (pings, reads) = (conn.clone(), conn.clone());
    spawn_local(async move {
        while pings.send(&encoded(ProtoEvent::Ping)).await.is_ok() {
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
        a.sync.send(1, local.handle, wanted(2.), connector);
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
            a.sync.send(id, local.handle, wanted(speed), connector);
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
