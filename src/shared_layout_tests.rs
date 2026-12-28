use super::*;
use crate::{
    clipboard::Clipboard,
    connect::tests::{Local, certificate, keys, local, lossy_relay},
    crypto::certificate_fingerprint,
    emulation::tests::{Remote, connect},
    listen::decode_event,
    settings_sync::{SettingsSync, SyncEvent},
};
use lan_mouse_ipc::layout::{neighbours, ways};
use lan_mouse_ipc::{DEFAULT_PORT, Position};
use std::time::Duration;
use tokio::time::timeout;

fn fingerprint(byte: u8) -> String {
    vec![format!("{byte:02x}"); 32].join(":")
}

fn mac() -> String {
    fingerprint(0xa1)
}

fn first() -> String {
    fingerprint(0xb1)
}

fn second() -> String {
    fingerprint(0xb2)
}

fn client(handle: u64, fp: &str, cell: Option<(i32, i32)>) -> Client {
    let mut config = ClientConfig {
        hostname: Some(format!("pc-{handle}")),
        ..Default::default()
    };
    if let Some((x, y)) = cell {
        config.set_cell(Cell::new(x, y));
    }
    let state = ClientState {
        active: cell.is_some(),
        fingerprint: Some(fp.to_owned()),
        ..Default::default()
    };
    (handle, config, state)
}

/// the devices as they arrive somewhere else
fn sent(own: &str, clients: &[Client]) -> Vec<Entry> {
    let datagram = encode(5, entries(own, clients)).unwrap();
    assert!(datagram.len() <= MAX_DATAGRAM_SIZE);
    decode(&datagram[HEADER_SIZE..]).unwrap()
}

#[test]
fn a_row_of_three_is_set_on_one_of_them() {
    // Mac, first desktop, second desktop
    let on_the_mac = [
        client(1, &first(), Some((1, 0))),
        client(2, &second(), Some((2, 0))),
    ];
    let devices = sent(&mac(), &on_the_mac);

    // the first desktop knows the Mac, but has never heard of the second one
    let there = [client(7, &mac(), Some((0, -1)))];
    let merged = merge(&first(), &mac(), &there, &devices).unwrap();
    assert_eq!(merged.layout, [(7, Cell::new(-1, 0))].into());
    let [(cell, new)] = &merged.new[..] else {
        panic!("{merged:?}");
    };
    assert_eq!((*cell, &new.fingerprint), (Cell::new(1, 0), &second()));
    assert_eq!(new.hostname.as_deref(), Some("pc-2"));
    let mut layout = merged.layout.clone();
    layout.insert(8, *cell);
    let expected = [(7, Position::Left), (8, Position::Right)];
    assert_eq!(neighbours(&layout), expected.into());

    // the second one gets back to the Mac through the first
    let there = [client(3, &mac(), Some((1, 0))), client(4, &first(), None)];
    let merged = merge(&second(), &mac(), &there, &devices).unwrap();
    let expected = [(3, Cell::new(-2, 0)), (4, Cell::new(-1, 0))];
    assert_eq!(merged.layout, expected.into());
    assert!(merged.new.is_empty());
    assert_eq!(neighbours(&merged.layout), [(4, Position::Left)].into());
    assert_eq!(ways(&merged.layout)[&3].from, Some(4));
}

#[test]
fn nobody_is_made_to_control_the_sender() {
    let devices = sent(&mac(), &[client(1, &first(), Some((1, 0)))]);
    // switched off there, or not even known
    let off = [client(7, &mac(), None)];
    for there in [&off[..], &[]] {
        let merged = merge(&first(), &mac(), there, &devices).unwrap();
        assert_eq!(merged, Merged::default());
    }
}

#[test]
fn an_arrangement_without_this_device_changes_nothing() {
    let there = [client(7, &mac(), Some((-1, 0)))];
    for clients in [vec![], vec![client(1, &first(), None)]] {
        let devices = sent(&mac(), &clients);
        assert_eq!(merge(&first(), &mac(), &there, &devices), None);
    }
}

#[test]
fn what_the_sender_does_not_know_makes_room() {
    let devices = sent(
        &mac(),
        &[
            client(1, &first(), Some((1, 0))),
            client(2, &second(), None),
        ],
    );
    // a third one stands where the Mac belongs, and the second one is used here
    let there = [
        client(6, &fingerprint(0xc3), Some((-1, 0))),
        client(7, &mac(), Some((0, 1))),
        client(8, &second(), Some((1, 0))),
    ];
    let merged = merge(&first(), &mac(), &there, &devices).unwrap();
    assert_eq!(merged.layout[&7], Cell::new(-1, 0));
    assert_ne!(merged.layout[&6], Cell::new(-1, 0));
    // switched off for all
    assert_eq!(merged.layout.get(&8), None);
    assert_eq!(ways(&merged.layout).len(), 2);
}

#[test]
fn a_device_that_was_never_connected_is_known_by_its_address() {
    let mut on_the_mac = client(2, &second(), Some((2, 0)));
    on_the_mac.1.fix_ips = vec!["192.0.2.7".parse().unwrap(), "127.0.0.1".parse().unwrap()];
    let clients = [client(1, &first(), Some((1, 0))), on_the_mac];
    let devices = sent(&mac(), &clients);
    let mut there = client(8, "", None);
    there.1.hostname = None;
    there.2.fingerprint = None;
    there.2.ips = ["192.0.2.7".parse().unwrap()].into();
    let known = merge(&first(), &mac(), &[there.clone()], &devices).unwrap();
    assert_eq!(known.layout, [(8, Cell::new(1, 0))].into());
    assert!(known.new.is_empty());
    // an address that means something else on every device
    there.2.ips = ["127.0.0.1".parse().unwrap()].into();
    let merged = merge(&first(), &mac(), &[there], &devices).unwrap();
    assert_eq!(merged.new.len(), 1);
}

#[test]
fn many_devices_fit() {
    let long = |i: u8| {
        let mut client = client(i.into(), &fingerprint(i), Some((i.into(), 0)));
        client.1.hostname = Some("h".repeat(200));
        client
    };
    let clients: Vec<_> = (1..=8).map(long).collect();
    let devices = sent(&mac(), &clients);
    assert_eq!(devices.len(), 9);
    assert!(devices[1].hostname.is_some() && devices[8].hostname.is_none());
    // the ones that are not used are left out first
    let mut clients: Vec<_> = (1..=30).map(long).collect();
    assert_eq!(encode(5, entries(&mac(), &clients)), None);
    for (_, _, state) in &mut clients[5..] {
        state.active = false;
    }
    let devices = sent(&mac(), &clients);
    assert!(devices[..6].iter().all(|d| d.cell.is_some()));
}

#[test]
fn nonsense_is_ignored() {
    let id = "ab".repeat(32);
    let one = |at: &str| format!(r#"{{"devices":[{{"id":"{id}","at":{at},"new":1}}],"x":2}}"#);
    let devices = decode(one("[3,-4]").as_bytes()).unwrap();
    assert_eq!(devices[0].cell, Some(Cell::new(3, -4)));
    assert_eq!(devices[0].port, DEFAULT_PORT);
    let host = one("[1,0],\"host\":\"a b; rm\"");
    assert_eq!(decode(host.as_bytes()).unwrap()[0].hostname, None);
    let many = vec![format!(r#"{{"id":"{id}"}}"#); 33].join(",");
    let many = format!(r#"{{"devices":[{many}]}}"#);
    for text in [
        "",
        "[]",
        r#"{"devices":[{"id":"ab"}]}"#,
        &one("[2147483647,0]"),
        &one("[1]"),
        &many,
    ] {
        assert_eq!(decode(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn only_a_newer_one_is_asked_for_and_only_once() {
    let clients = [client(1, &first(), Some((1, 0)))];
    let (a, b) = (SharedLayout::default(), SharedLayout::default());
    // nothing was arranged yet
    a.set_own(0, &mac(), &clients);
    assert_eq!(a.announcement(), None);
    a.set_own(9, &mac(), &clients);
    let announcement = a.announcement().unwrap();
    assert!(decode_event(&announcement).is_err());
    assert!(input_stream::Message::decode(&announcement).is_none());

    assert_eq!(b.received(&announcement, &mac(), false), Outcome::Nothing);
    let Outcome::Send(wanted) = b.received(&announcement, &mac(), true) else {
        panic!("not asked for");
    };
    assert_eq!(a.received(&wanted, &first(), false), Outcome::Nothing);
    let Outcome::Send(answer) = a.received(&wanted, &first(), true) else {
        panic!("not sent");
    };
    assert_eq!(b.received(&answer, &mac(), false), Outcome::Nothing);
    let Outcome::Received(arrangement) = b.received(&answer, &mac(), true) else {
        panic!("not received");
    };
    assert_eq!((arrangement.time, arrangement.devices.len()), (9, 2));
    // whatever became of it
    assert_eq!(b.received(&answer, &mac(), true), Outcome::Nothing);
    assert_eq!(b.received(&announcement, &mac(), true), Outcome::Nothing);
    // the same one from another device is not news once it is in use here
    b.set_own(9, &first(), &[]);
    assert_eq!(b.received(&announcement, &second(), true), Outcome::Nothing);

    for malformed in [
        &[KIND][..],
        &[KIND, 1, 0, 3],
        &header(9, 50),
        &header(0, u64::MAX),
    ] {
        assert_eq!(b.received(malformed, &mac(), true), Outcome::Nothing);
    }
    assert_eq!(b.received(&[0xF4, 1, 0, 5], &mac(), true), Outcome::NotOurs);
}

#[tokio::test]
async fn an_arrangement_crosses_a_bad_link() {
    local(async {
        let (here, there) = (certificate(), certificate());
        let [fp_a, fp_b] = [&here, &there].map(certificate_fingerprint);
        let (keys_a, keys_b) = (keys([&there]), keys([&here]));
        let (a, mut events_a) = SettingsSync::new(keys_a.clone());
        let (b, mut events_b) = SettingsSync::new(keys_b.clone());
        a.layout()
            .set_own(5, &fp_a, &[client(1, &fp_b, Some((1, 0)))]);
        let no_clipboard = Clipboard::unsupported;
        let remote = Remote::start_syncing(there, keys_b, no_clipboard(), b.clone()).await;
        let (relay, _) = lossy_relay(remote.addr, 40).await;
        let local = Local::syncing(here, keys_a, relay, no_clipboard(), a.clone());
        connect(&local).await;
        let arranged = async |events: &mut local_channel::mpsc::Receiver<SyncEvent>| {
            let next = async {
                loop {
                    if let Some(SyncEvent::Arranged {
                        fingerprint,
                        arrangement,
                    }) = events.recv().await
                    {
                        return (fingerprint, arrangement.time);
                    }
                }
            };
            timeout(Duration::from_secs(20), next)
                .await
                .expect("nothing came")
        };
        assert_eq!(arranged(&mut events_b).await, (fp_a.clone(), 5));
        // and the other way
        b.layout()
            .set_own(6, &fp_b, &[client(1, &fp_a, Some((-1, 0)))]);
        assert_eq!(arranged(&mut events_a).await, (fp_b, 6));
    })
    .await
}
