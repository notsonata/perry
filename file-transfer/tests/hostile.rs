//! A peer that is allowed, but does not follow the protocol.

use file_transfer::{End, Error, IncomingOffer, OfferOptions, Session};
use peer_link::{
    Config, Connection, Endpoint, Identity, Traffic,
    quinn::{RecvStream, SendStream},
};
use std::{collections::HashSet, fs, future::Future, time::Duration};
use tokio::time::{sleep, timeout};

async fn soon<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), future)
        .await
        .expect("in time")
}

fn identity() -> Identity {
    let certificate =
        webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
    Identity::from_pem(&certificate.serialize_pem()).unwrap()
}

/// the raw connection of the hostile device, and the session of the other one
async fn connect() -> ((Endpoint, Endpoint), Connection, Session) {
    let (a, b) = (identity(), identity());
    let (fa, fb) = (a.fingerprint(), b.fingerprint());
    let endpoint = |identity, allowed| {
        Endpoint::new(Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            identity,
            allowed: HashSet::from([allowed]),
            traffic: Traffic::Background,
        })
        .unwrap()
    };
    let (a, b) = (endpoint(a, fb), endpoint(b, fa));
    let hostile = soon(a.dial(b.local_addr().unwrap(), fb)).await.unwrap();
    let session = Session::new(soon(b.accept()).await.unwrap());
    ((a, b), hostile, session)
}

const FILE: u8 = 0;
const FOLDER: u8 = 1;

fn entry(flags: u8, parent: u32, size: u64, name: &str) -> Vec<u8> {
    let mut entry = vec![flags];
    entry.extend(parent.to_be_bytes());
    entry.extend(size.to_be_bytes());
    entry.extend(0_u64.to_be_bytes());
    entry.extend((name.len() as u16).to_be_bytes());
    entry.extend(name.as_bytes());
    entry
}

fn block(entries: &[Vec<u8>]) -> Vec<u8> {
    let entries = entries.concat();
    let mut block = vec![1];
    block.extend((entries.len() as u32).to_be_bytes());
    block.extend(entries);
    block
}

fn greeting() -> Vec<u8> {
    vec![1, 0, 0, 0, 0, 0, 0, 0, 9]
}

const ITEMS_LISTED: [u8; 1] = [2];
const ALL_LISTED: [u8; 5] = [3, 0, 0, 0, 0];

async fn send_offer(
    hostile: &Connection,
    session: &Session,
    items: &[Vec<u8>],
    rest: &[Vec<u8>],
) -> (SendStream, RecvStream, IncomingOffer) {
    let (mut send, recv) = hostile.quic().open_bi().await.unwrap();
    let mut message = greeting();
    message.extend(block(items));
    message.extend(ITEMS_LISTED);
    message.extend(block(rest));
    message.extend(ALL_LISTED);
    send.write_all(&message).await.unwrap();
    let offer = soon(session.next_offer()).await.unwrap();
    (send, recv, offer)
}

/// answers every pull with this, and ends the stream
fn answer(hostile: &Connection, contents: Vec<u8>) {
    let hostile = hostile.clone();
    tokio::spawn(async move {
        while let Ok((mut send, mut recv)) = hostile.quic().accept_bi().await {
            let contents = contents.clone();
            tokio::spawn(async move {
                let _ = recv.read_exact(&mut [0; 13]).await;
                let _ = send.write_all(&contents).await;
                let _ = send.finish();
                let _ = recv.read_to_end(10).await;
            });
        }
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn items_are_shown_before_folders_are_listed() {
    let (_endpoints, hostile, session) = connect().await;
    let (mut send, _recv) = hostile.quic().open_bi().await.unwrap();
    let mut message = greeting();
    message.extend(block(&[entry(FOLDER, 0, 0, "folder")]));
    send.write_all(&message).await.unwrap();
    let early = timeout(Duration::from_millis(200), session.next_offer()).await;
    assert!(early.is_err());
    send.write_all(&ITEMS_LISTED).await.unwrap();
    let offer = soon(session.next_offer()).await.unwrap();
    assert_eq!(offer.entries(0..10)[0].name, "folder");
    assert!(!offer.summary().complete);
    let more = block(&[entry(FILE, 1, 5, "a"), entry(FILE, 1, 6, "b")]);
    send.write_all(&more).await.unwrap();
    send.write_all(&ALL_LISTED).await.unwrap();
    let summary = soon(offer.complete()).await.unwrap();
    assert_eq!((summary.files, summary.bytes), (2, 11));
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_names_stay_in_the_folder() {
    let (_endpoints, hostile, session) = connect().await;
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("target");
    fs::create_dir(&target).unwrap();
    let items = [
        entry(FOLDER, 0, 0, ".."),
        entry(FILE, 0, 1, "../escaped"),
        entry(FILE, 0, 1, "/etc/escaped"),
        entry(FILE, 0, 1, "C:\\escaped"),
        entry(FILE, 0, 1, "a.txt:stream"),
        entry(FILE, 0, 1, "aux.txt"),
        entry(FILE, 0, 1, "same"),
        entry(FILE, 0, 1, "SAME"),
        entry(FILE, 0, 1, ""),
        entry(FILE, 0, 1, "nul\0l"),
    ];
    let rest = [
        entry(FOLDER, 1, 0, ".."),
        entry(FILE, 11, 1, "../../../escaped"),
        entry(FILE, 11, 1, "lock"),
    ];
    let (_send, _recv, offer) = send_offer(&hostile, &session, &items, &rest).await;
    answer(&hostile, vec![b'x']);
    let saved = soon(offer.save_into(&target, |_, _| true)).await.unwrap();
    assert!(saved.iter().all(|s| s.result.is_ok()), "{saved:?}");
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    let mut names: Vec<_> = fs::read_dir(&target)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ".._escaped",
            "C__escaped",
            "SAME (2)",
            "_",
            "_ (2)",
            "_aux.txt",
            "_etc_escaped",
            "a.txt_stream",
            "nul_l",
            "same"
        ]
    );
    assert!(target.join("_/_/.._.._.._escaped").is_file());
    assert!(target.join("_/_/lock").is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn other_lengths_than_announced_are_refused() {
    for length in [0, 9, 11, 100_000] {
        let (_endpoints, hostile, session) = connect().await;
        let target = tempfile::tempdir().unwrap();
        let items = [entry(FILE, 0, 10, "file")];
        let (_send, _recv, offer) = send_offer(&hostile, &session, &items, &[]).await;
        answer(&hostile, vec![b'x'; length]);
        let saved = soon(offer.save_into(target.path(), |_, _| true))
            .await
            .unwrap();
        assert!(
            matches!(saved[0].result, Err(Error::Ended(End::Protocol))),
            "{length}: {saved:?}"
        );
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_file_is_empty() {
    let (_endpoints, hostile, session) = connect().await;
    let target = tempfile::tempdir().unwrap();
    let items = [entry(FILE, 0, 0, "file")];
    let (_send, _recv, offer) = send_offer(&hostile, &session, &items, &[]).await;
    answer(&hostile, vec![b'x']);
    let saved = soon(offer.save_into(target.path(), |_, _| true))
        .await
        .unwrap();
    assert!(saved[0].result.is_err());
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_offers_end_without_harm() {
    let (_endpoints, hostile, session) = connect().await;
    let item = || block(&[entry(FILE, 0, 1, "x")]);
    let huge_block = [&[1][..], &u32::MAX.to_be_bytes()].concat();
    let messages: Vec<Vec<u8>> = vec![
        vec![],
        vec![9],
        ITEMS_LISTED.to_vec(),
        ALL_LISTED.to_vec(),
        huge_block,
        block(&[entry(FILE, 1, 1, "a child first")]),
        block(&[entry(FILE, 0, u64::MAX, "x"), entry(FILE, 0, u64::MAX, "y")]),
        block(&[entry(FOLDER, 0, 1, "folder with a size")]),
        block(&[vec![0xff; 30]]),
        [item(), ALL_LISTED.to_vec()].concat(),
    ];
    for message in messages {
        let (mut send, mut recv) = hostile.quic().open_bi().await.unwrap();
        send.write_all(&greeting()).await.unwrap();
        send.write_all(&message).await.unwrap();
        let _ = send.finish();
        assert!(soon(recv.read_to_end(10)).await.is_err(), "{message:?}");
    }
    // other streams that make no sense
    for first in [vec![], vec![0], vec![7; 100], vec![2, 0]] {
        let (mut send, mut recv) = hostile.quic().open_bi().await.unwrap();
        send.write_all(&first).await.unwrap();
        let _ = send.finish();
        assert!(soon(recv.read_to_end(10)).await.is_err());
    }
    let none = timeout(Duration::from_millis(100), session.next_offer()).await;
    assert!(none.is_err(), "nothing of this is an offer");

    // an error after the items: the offer ends
    let late = [entry(FILE, 77, 1, "no parent")];
    let items = [entry(FOLDER, 0, 0, "x")];
    let (_send, _recv, offer) = send_offer(&hostile, &session, &items, &late).await;
    assert_eq!(soon(offer.ended()).await, End::Protocol);

    // and the session still works
    let (_send, _recv, offer) = send_offer(&hostile, &session, &items, &[]).await;
    assert!(soon(offer.complete()).await.unwrap().complete);
}

#[tokio::test(flavor = "multi_thread")]
async fn more_than_fits_is_not_begun() {
    let (_endpoints, hostile, session) = connect().await;
    let target = tempfile::tempdir().unwrap();
    let items = [entry(FILE, 0, 1 << 59, "file")];
    let (_send, mut recv, offer) = send_offer(&hostile, &session, &items, &[]).await;
    let saved = soon(offer.save_into(target.path(), |_, _| true)).await;
    assert!(matches!(saved, Err(Error::NoSpace { .. })), "{saved:?}");
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    // not even asked for
    drop(offer);
    assert!(soon(recv.read_to_end(10)).await.is_err());

    // known only after the folder was begun
    let (mut send, _recv) = hostile.quic().open_bi().await.unwrap();
    let items = block(&[entry(FOLDER, 0, 0, "folder")]);
    let message = [greeting(), items, ITEMS_LISTED.to_vec()].concat();
    send.write_all(&message).await.unwrap();
    let offer = soon(session.next_offer()).await.unwrap();
    let saving = offer.save_into(target.path(), |_, _| true);
    let listing = async {
        sleep(Duration::from_millis(200)).await;
        let rest = block(&[entry(FILE, 1, 1 << 59, "file")]);
        let message = [rest, ALL_LISTED.to_vec()].concat();
        send.write_all(&message).await.unwrap();
    };
    let (saved, ()) = soon(async { tokio::join!(saving, listing) }).await;
    let saved = saved.unwrap();
    assert!(
        matches!(saved[0].result, Err(Error::NoSpace { .. })),
        "{saved:?}"
    );
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_number_of_offers_is_limited() {
    let (_endpoints, hostile, session) = connect().await;
    let items = [entry(FILE, 0, 1, "x")];
    let mut offers = Vec::new();
    for _ in 0..8 {
        offers.push(send_offer(&hostile, &session, &items, &[]).await);
    }
    let (mut send, mut recv) = hostile.quic().open_bi().await.unwrap();
    send.write_all(&greeting()).await.unwrap();
    assert!(soon(recv.read_to_end(10)).await.is_err());
    offers.pop();
    sleep(Duration::from_millis(100)).await;
    send_offer(&hostile, &session, &items, &[]).await;
}

/// Only what was offered can be had, whatever is asked.
#[tokio::test(flavor = "multi_thread")]
async fn pulls_get_nothing_else() {
    let (_endpoints, hostile, session) = connect().await;
    let source = tempfile::tempdir().unwrap();
    let file = source.path().join("offered");
    fs::write(&file, "offered").unwrap();
    fs::write(source.path().join("secret"), "secret").unwrap();
    let outgoing = session
        .offer(vec![file.clone()], OfferOptions::default())
        .await
        .unwrap();
    let (mut control, mut listing) = soon(hostile.quic().accept_bi()).await.unwrap();
    let mut greeting = [0; 9];
    listing.read_exact(&mut greeting).await.unwrap();
    control.write_all(&[1]).await.unwrap();
    assert!(soon(outgoing.dropped()).await);

    let pull = |offer: u64, entry: u32| {
        let hostile = hostile.clone();
        async move {
            let (mut send, mut recv) = hostile.quic().open_bi().await.unwrap();
            let mut request = vec![2];
            request.extend(offer.to_be_bytes());
            request.extend(entry.to_be_bytes());
            send.write_all(&request).await.unwrap();
            soon(recv.read_to_end(100)).await.ok()
        }
    };
    let id = u64::from_be_bytes(greeting[1..].try_into().unwrap());
    for (offer, entry) in [(id, 1), (id, u32::MAX), (id + 1, 0), (0, 0), (u64::MAX, 0)] {
        assert_eq!(pull(offer, entry).await, None);
    }
    assert_eq!(pull(id, 0).await.as_deref(), Some(&b"offered"[..]));

    // the file is replaced by a link to another one
    #[cfg(unix)]
    {
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(source.path().join("secret"), &file).unwrap();
        sleep(Duration::from_millis(100)).await;
        assert_eq!(pull(id, 0).await, None);
    }
    outgoing.cancel();
    assert_eq!(pull(id, 0).await, None);
}
