use super::*;
use crate::{
    clipboard::Clipboard,
    connect::tests::{Local, certificate, keys, local, until},
    crypto::certificate_fingerprint,
    emulation::tests::{Remote, connect},
    settings_sync::SettingsSync,
};
use tokio::time::timeout;

const ADDR: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

fn files(allowed: &[&str]) -> Files {
    let keys = AuthorizedKeys::default();
    for fingerprint in allowed {
        let name = "peer".to_owned();
        keys.write().unwrap().insert(fingerprint.to_string(), name);
    }
    Files::new(keys)
}

fn peer(fingerprint: &str, port: u16) -> Peer {
    Peer {
        fingerprint: fingerprint.to_owned(),
        addr: ADDR,
        port,
    }
}

#[test]
fn a_helper_is_announced_only_while_it_is_ready() {
    let files = files(&["a"]);
    assert_eq!(files.announcement(), None);
    files.set_helper(Some(0x1234));
    assert_eq!(files.announcement(), Some(vec![0xF3, 1, 0x12, 0x34]));
    files.set_helper(Some(0));
    assert_eq!(files.announcement(), Some(vec![0xF3, 1, 0, 0]));
    files.set_helper(None);
    assert_eq!(files.announcement(), None);
    // older builds end the connection on longer datagrams
    const { assert!(4 <= lan_mouse_proto::MAX_EVENT_SIZE) };
}

#[test]
fn announcements_count_for_a_while_and_for_allowed_devices() {
    let files = files(&["a"]);
    let now = Instant::now();
    assert!(files.received(&[0xF3, 1, 0, 5], 1, "a", ADDR, now));
    assert!(files.received(&[0xF3, 1, 0, 6], 2, "b", ADDR, now));
    assert_eq!(files.peers(now), [peer("a", 5)]);
    assert_eq!(files.peers(now + FORGET), []);
    // a newer version, with more to say
    let newer = [0xF3, 2, 0, 7, 9];
    assert!(files.received(&newer, 1, "a", ADDR, now + FORGET));
    assert_eq!(files.peers(now + FORGET), [peer("a", 7)]);
    files.closed(1);
    assert_eq!(files.peers(now + FORGET), []);
    // not ours, or nothing of use
    assert!(!files.received(&[0xF2, 1, 0, 5], 1, "a", ADDR, now));
    assert!(!files.received(&[], 1, "a", ADDR, now));
    for malformed in [&[0xF3][..], &[0xF3, 1, 0], &[0xF3, 0, 0, 5]] {
        assert!(files.received(malformed, 1, "a", ADDR, now));
    }
    assert_eq!(files.peers(now), []);
}

#[test]
fn the_oldest_connection_of_a_device_counts() {
    let files = files(&["a"]);
    let now = Instant::now();
    for _ in 0..2 {
        files.received(&[0xF3, 1, 0, 5], 1, "a", ADDR, now);
        files.received(&[0xF3, 1, 0, 6], 2, "a", ADDR, now);
        assert_eq!(files.peers(now), [peer("a", 5)]);
    }
    files.closed(1);
    assert_eq!(files.peers(now), [peer("a", 6)]);
}

#[test]
fn only_a_single_peer_is_the_one_that_holds_the_button() {
    let files = files(&["a", "b"]);
    let [first, second] = [1, 2].map(|port| SocketAddr::new(ADDR, port));
    assert_eq!(files.holder(), None);
    files.set_holder(first, Some("a".to_owned()));
    files.set_holder(first, Some("a".to_owned()));
    assert_eq!(files.holder().as_deref(), Some("a"));
    files.set_holder(second, Some("b".to_owned()));
    assert_eq!(files.holder(), None);
    files.set_holder(first, None);
    assert_eq!(files.holder().as_deref(), Some("b"));
}

async fn changed(files: &Files) -> Vec<Peer> {
    let changed = timeout(Duration::from_secs(10), files.changed()).await;
    changed.expect("no change");
    files.reported()
}

#[tokio::test]
async fn both_sides_learn_about_the_helper_and_its_end() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let (here_keys, there_keys) = (keys([&there]), keys([&here]));
        let (here_sync, _) = SettingsSync::new(here_keys.clone());
        let (there_sync, _events) = SettingsSync::new(there_keys.clone());
        let (here_files, there_files) = (here_sync.files().clone(), there_sync.files().clone());
        let remote = Remote::start_syncing(
            there.clone(),
            there_keys.clone(),
            Clipboard::unsupported(),
            there_sync,
        )
        .await;
        let local = Local::syncing(
            here.clone(),
            here_keys,
            remote.addr,
            Clipboard::unsupported(),
            here_sync,
        );
        here_files.set_helper(Some(11));
        connect(&local).await;
        let here = certificate_fingerprint(&here);
        assert_eq!(changed(&there_files).await, [peer(&here, 11)]);
        // the other one has none yet
        assert!(local.connection.takes_files(local.handle).await.is_none());
        there_files.set_helper(Some(0));
        let there = certificate_fingerprint(&there);
        assert_eq!(changed(&here_files).await, [peer(&there, 0)]);
        until(async || local.connection.takes_files(local.handle).await.is_some()).await;

        // it is not announced any more
        there_files.set_helper(None);
        assert_eq!(changed(&here_files).await, []);
        assert!(local.connection.takes_files(local.handle).await.is_none());
        // not allowed any more
        there_keys.write().unwrap().clear();
        there_files.check();
        assert_eq!(changed(&there_files).await, []);
    })
    .await
}

#[tokio::test]
async fn a_helper_that_comes_back_as_it_was_is_told_again() {
    let files = files(&["a"]);
    let datagram = [ANNOUNCEMENT, VERSION, 0, 7];
    let old = Instant::now() - FORGET;
    assert!(files.received(&datagram, 1, "a", ADDR, Instant::now()));
    assert_eq!(changed(&files).await, [peer("a", 7)]);
    // nothing was heard of it for a while
    files.0.announced.borrow_mut()[0].at = old;
    files.check();
    assert_eq!(changed(&files).await, []);
    // somebody waits already when it is back
    let back = async {
        tokio::task::yield_now().await;
        assert!(files.received(&datagram, 1, "a", ADDR, Instant::now()));
    };
    let (peers, ()) = tokio::join!(changed(&files), back);
    assert_eq!(peers, [peer("a", 7)]);
}
