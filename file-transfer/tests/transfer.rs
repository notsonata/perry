use file_transfer::{
    End, Error, IncomingOffer, OfferOptions, OutgoingOffer, RateLimit, Reason, Saved, Session,
};
use peer_link::{Config, Connection, Endpoint, Identity, Traffic};
use std::{
    collections::HashSet,
    fs,
    future::Future,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use tempfile::TempDir;
use tokio::{
    runtime::Handle,
    time::{sleep, timeout},
};

struct Devices {
    _endpoints: (Endpoint, Endpoint),
    sender: Connection,
    receiver: Connection,
}

fn identity() -> Identity {
    let certificate =
        webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
    Identity::from_pem(&certificate.serialize_pem()).unwrap()
}

async fn connect() -> Devices {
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
    let sender = soon(a.dial(b.local_addr().unwrap(), fb)).await.unwrap();
    let receiver = soon(b.accept()).await.unwrap();
    Devices {
        _endpoints: (a, b),
        sender,
        receiver,
    }
}

async fn sessions() -> (Devices, Session, Session) {
    let devices = connect().await;
    let sender = Session::new(devices.sender.clone());
    let receiver = Session::new(devices.receiver.clone());
    (devices, sender, receiver)
}

async fn soon<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), future)
        .await
        .expect("in time")
}

async fn offer(
    (sender, receiver): (&Session, &Session),
    paths: &[PathBuf],
    options: OfferOptions,
) -> (OutgoingOffer, IncomingOffer) {
    let outgoing = sender.offer(paths.to_vec(), options).await.unwrap();
    let incoming = soon(receiver.next_offer()).await.unwrap();
    (outgoing, incoming)
}

fn temp() -> TempDir {
    tempfile::tempdir().unwrap()
}

/// everything below a folder, with contents; folders end with "/"
fn tree(folder: &Path) -> Vec<(String, Vec<u8>)> {
    fn add(folder: &Path, prefix: &str, tree: &mut Vec<(String, Vec<u8>)>) {
        let entries = match fs::read_dir(folder) {
            // removed since it was listed
            Err(e) if e.kind() == ErrorKind::NotFound && !prefix.is_empty() => return,
            entries => entries.unwrap(),
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_str().unwrap());
            if entry.file_type().unwrap().is_dir() {
                tree.push((format!("{name}/"), vec![]));
                add(&entry.path(), &format!("{name}/"), tree);
            } else {
                tree.push((name, fs::read(entry.path()).unwrap_or_default()));
            }
        }
    }
    let mut result = Vec::new();
    add(folder, "", &mut result);
    result.sort();
    result
}

fn contents(size: usize, seed: usize) -> Vec<u8> {
    (0..size)
        .map(|i| ((i * 31 + i / 251 + seed) % 256) as u8)
        .collect()
}

fn slow(rate: u64) -> OfferOptions {
    OfferOptions {
        limit: RateLimit::new(Some(rate)),
        ..Default::default()
    }
}

fn all_saved(saved: &[Saved]) -> bool {
    saved
        .iter()
        .all(|saved| saved.result.as_ref().is_ok_and(|s| s.missing.is_empty()))
}

#[tokio::test(flavor = "multi_thread")]
async fn folders_and_files_arrive_as_they_were() {
    let (source, target) = (temp(), temp());
    let top = source.path().join("Fotos 日本");
    fs::create_dir_all(top.join("a/b/empty folder")).unwrap();
    fs::write(top.join("empty"), "").unwrap();
    fs::write(top.join("a/large"), contents(3_000_000, 1)).unwrap();
    for i in 0..300 {
        fs::write(top.join(format!("a/b/{i}.txt")), contents(i * 10, i)).unwrap();
    }
    let single = source.path().join("single.bin");
    fs::write(&single, contents(1_000_000, 2)).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_millis(1_234_567_890_123);
    for path in [&single, &top.join("a/b/7.txt"), &top.join("a")] {
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        options.read(true);
        // Windows wants to write for that, and a flag for folders
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::custom_flags(options.write(true), 0x0200_0000);
        options.open(path).unwrap().set_modified(time).unwrap();
    }

    let (_devices, a, b) = sessions().await;
    let paths = [top.clone(), single.clone()];
    let (outgoing, incoming) = offer((&a, &b), &paths, OfferOptions::default()).await;
    assert_eq!(incoming.summary().items, 2);
    let names: Vec<_> = incoming.entries(0..2).into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["Fotos 日本", "single.bin"]);

    let mut progress = (incoming.progress(), outgoing.progress());
    let progress = tokio::spawn(async move {
        let (mut received, mut sent) = (None, None);
        while let Some(next) = progress.0.next().await {
            received = Some(next);
        }
        while let Some(next) = progress.1.next().await {
            sent = Some(next);
        }
        (received.unwrap(), sent.unwrap())
    });
    let saved = soon(incoming.save_into(target.path(), |summary, free| {
        summary.items == 2 && free > 0
    }))
    .await
    .unwrap();
    assert!(all_saved(&saved), "{saved:?}");
    assert_eq!(soon(outgoing.ended()).await, End::Done);
    assert_eq!(tree(source.path()), tree(target.path()));
    let modified = |path: &str| fs::metadata(target.path().join(path)).unwrap().modified();
    for path in ["single.bin", "Fotos 日本/a/b/7.txt", "Fotos 日本/a"] {
        assert_eq!(modified(path).unwrap(), time, "{path}");
    }

    let summary = incoming.summary();
    assert_eq!((summary.files, summary.folders), (303, 4));
    for amount in [incoming.amount(), outgoing.amount()] {
        assert_eq!((amount.files, amount.bytes), (303, summary.bytes));
        assert_eq!(
            (amount.total_files, amount.total_bytes),
            (303, summary.bytes)
        );
    }
    let (received, sent) = soon(progress).await.unwrap();
    assert_eq!(received.total, incoming.amount());
    assert_eq!(sent.total, outgoing.amount());
}

#[tokio::test(flavor = "multi_thread")]
async fn both_sides_can_offer_at_once() {
    let (source, at_a, at_b) = (temp(), temp(), temp());
    let file = source.path().join("file");
    fs::write(&file, contents(500_000, 3)).unwrap();
    let (_devices, a, b) = sessions().await;
    let (_o1, i1) = offer(
        (&a, &b),
        std::slice::from_ref(&file),
        OfferOptions::default(),
    )
    .await;
    let (_o2, i2) = offer((&b, &a), &[file], OfferOptions::default()).await;
    let (r1, r2) = soon(async {
        tokio::join!(
            i1.save_into(at_b.path(), |_, _| true),
            i2.save_into(at_a.path(), |_, _| true)
        )
    })
    .await;
    assert!(all_saved(&r1.unwrap()) && all_saved(&r2.unwrap()));
    assert_eq!(tree(at_a.path()), tree(source.path()));
    assert_eq!(tree(at_b.path()), tree(source.path()));
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_sent_before_the_drop_and_only_once() {
    let source = temp();
    let file = source.path().join("file");
    fs::write(&file, contents(600_000, 4)).unwrap();
    fs::create_dir(source.path().join("folder")).unwrap();
    let (devices, a, b) = sessions().await;
    let paths = [file, source.path().join("folder")];
    let (outgoing, incoming) = offer((&a, &b), &paths, OfferOptions::default()).await;
    assert!(matches!(incoming.open(0).await, Err(Error::NotDropped)));

    // also if the peer does not respect that; the first offer of a session has the id 1
    let (mut send, mut recv) = devices.receiver.quic().open_bi().await.unwrap();
    send.write_all(&[2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0])
        .await
        .unwrap();
    let early = timeout(Duration::from_millis(300), recv.read(&mut [0; 10])).await;
    assert!(early.is_err(), "{early:?}");
    send.reset(0_u32.into()).unwrap();
    drop(recv);
    assert_eq!(outgoing.amount().bytes, 0);

    incoming.dropped();
    assert!(soon(outgoing.dropped()).await);
    sleep(Duration::from_millis(200)).await;
    assert!(matches!(incoming.open(1).await, Err(Error::NoSuchFile)));
    assert!(matches!(incoming.open(2).await, Err(Error::NoSuchFile)));

    // given up in the middle, and begun again
    let mut reader = soon(incoming.open(0)).await.unwrap();
    let mut buffer = vec![0; 1000];
    assert!(soon(reader.read(&mut buffer)).await.unwrap() > 0);
    // not twice at the same time
    let mut second = soon(incoming.open(0)).await.unwrap();
    let refused = soon(second.read(&mut buffer)).await;
    assert!(matches!(refused, Err(Error::AlreadySent)), "{refused:?}");
    drop((reader, second));
    sleep(Duration::from_millis(200)).await;
    assert_eq!(incoming.amount().bytes, 0);

    let mut reader = soon(incoming.open(0)).await.unwrap();
    let mut all: Vec<u8> = Vec::new();
    loop {
        match soon(reader.read(&mut buffer)).await.unwrap() {
            0 => break,
            count => all.extend(&buffer[..count]),
        }
    }
    assert_eq!(all, contents(600_000, 4));
    sleep(Duration::from_millis(200)).await;
    let mut again = soon(incoming.open(0)).await.unwrap();
    let refused = soon(again.read(&mut buffer)).await;
    assert!(matches!(refused, Err(Error::AlreadySent)), "{refused:?}");
    assert_eq!(soon(incoming.done()).await, End::Done);
    assert_eq!(soon(outgoing.ended()).await, End::Done);
    assert!(matches!(
        incoming.open(0).await,
        Err(Error::Ended(End::Done))
    ));
}

/// as Explorer does it
#[tokio::test(flavor = "multi_thread")]
async fn several_files_can_be_read_by_threads_that_wait() {
    let source = temp();
    let mut paths = Vec::new();
    for i in 0..6 {
        paths.push(source.path().join(i.to_string()));
        fs::write(&paths[i], contents(2_000_000 + i, i)).unwrap();
    }
    let (_devices, a, b) = sessions().await;
    let (outgoing, incoming) = offer((&a, &b), &paths, OfferOptions::default()).await;
    incoming.dropped();
    let mut threads = Vec::new();
    for i in 0..6 {
        let reader = soon(incoming.open(i)).await.unwrap();
        let mut reader = reader.into_blocking(Handle::current());
        threads.push(std::thread::spawn(move || {
            let mut data: Vec<u8> = Vec::new();
            let mut piece = [0; 7777];
            while reader.remaining() > 0 {
                let count = reader.read(&mut piece).unwrap();
                data.extend(&piece[..count]);
            }
            data
        }));
    }
    for (i, thread) in threads.into_iter().enumerate() {
        let data = tokio::task::spawn_blocking(|| thread.join().unwrap());
        assert_eq!(soon(data).await.unwrap(), contents(2_000_000 + i, i));
    }
    incoming.done().await;
    assert_eq!(soon(outgoing.ended()).await, End::Done);
    assert_eq!(outgoing.amount().files, 6);
}

/// One that is not read must not hold up the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_reader_that_waits_gets_no_more_than_the_window() {
    let source = temp();
    let paths = [source.path().join("large"), source.path().join("other")];
    fs::write(&paths[0], contents(20_000_000, 1)).unwrap();
    fs::write(&paths[1], contents(5_000_000, 2)).unwrap();
    let (_devices, a, b) = sessions().await;
    let (outgoing, incoming) = offer((&a, &b), &paths, OfferOptions::default()).await;
    incoming.dropped();
    let _waiting = soon(incoming.open(0)).await.unwrap();
    sleep(Duration::from_millis(500)).await;
    assert!(outgoing.amount().bytes < 10_000_000);
    let mut other = soon(incoming.open(1)).await.unwrap();
    let mut buffer = vec![0; 100_000];
    while soon(other.read(&mut buffer)).await.unwrap() > 0 {}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_is_written_to_a_given_path() {
    let (source, target) = (temp(), temp());
    let file = source.path().join("file.bin");
    fs::write(&file, contents(400_000, 5)).unwrap();
    let (_devices, a, b) = sessions().await;
    let (outgoing, incoming) = offer((&a, &b), &[file], slow(400_000)).await;
    let path = target.path().join("other name.bin");
    let saving = async {
        let saved = soon(incoming.save_item(0, &path)).await.unwrap();
        assert_eq!(saved.path, path);
    };
    let watching = async {
        // The placeholder is there at once, and never contains a part of the file.
        sleep(Duration::from_millis(300)).await;
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(incoming.placeholder(0).unwrap(), path);
        assert!(incoming.amount().bytes > 0);
        // the limit is lifted while it runs
        assert!(soon(outgoing.dropped()).await);
    };
    tokio::join!(saving, watching);
    assert_eq!(fs::read(&path).unwrap(), contents(400_000, 5));
    assert_eq!(tree(target.path()).len(), 1);
    incoming.done().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_limit_can_be_changed_while_it_runs() {
    let (source, target) = (temp(), temp());
    let file = source.path().join("file");
    fs::write(&file, contents(30_000_000, 5)).unwrap();
    let (_devices, a, b) = sessions().await;
    let options = slow(1_000_000);
    let limit = options.limit.clone();
    let (outgoing, incoming) = offer((&a, &b), &[file], options).await;
    let start = Instant::now();
    let saving = incoming.save_into(target.path(), |_, _| true);
    let changing = async {
        sleep(Duration::from_secs(1)).await;
        let bytes = outgoing.amount().bytes;
        assert!((500_000..2_000_000).contains(&bytes), "{bytes}");
        limit.set(None);
    };
    let (saved, ()) = soon(async { tokio::join!(saving, changing) }).await;
    assert!(all_saved(&saved.unwrap()));
    assert!(start.elapsed() < Duration::from_secs(15));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_keeps_only_what_was_complete() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum How {
        Sender,
        Receiver,
        Connection,
        Future,
        SenderSession,
    }
    for how in [
        How::Sender,
        How::Receiver,
        How::Connection,
        How::Future,
        How::SenderSession,
    ] {
        let (source, target) = (temp(), temp());
        let folder = source.path().join("folder");
        fs::create_dir(&folder).unwrap();
        for i in 0..40 {
            fs::write(folder.join(i.to_string()), contents(100_000, i)).unwrap();
        }
        let small = source.path().join("small");
        fs::write(&small, "small").unwrap();
        let (devices, a, b) = sessions().await;
        let (outgoing, incoming) = offer((&a, &b), &[small, folder], slow(1_000_000)).await;
        let saving = incoming.save_into(target.path(), |_, _| true);
        let mut session = Some(a);
        let breaking = async {
            sleep(Duration::from_millis(700)).await;
            // it shares the rate with the others, so it can take longer
            let small = target.path().join("small");
            while fs::read(&small).unwrap_or_default() != b"small" {
                sleep(Duration::from_millis(10)).await;
            }
            assert!(target.path().join("folder").is_dir());
            match how {
                How::Sender => outgoing.cancel(),
                How::Receiver => incoming.cancel(),
                How::Connection => devices.sender.close(),
                How::SenderSession => drop(session.take()),
                How::Future => {}
            }
        };
        if how == How::Future {
            tokio::select! {
                _ = saving => panic!("too fast"),
                () = breaking => {}
            }
            // the threads that are still writing notice it on their own
            soon(async {
                while tree(target.path()).len() > 1 {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
        } else {
            let (saved, ()) = soon(async { tokio::join!(saving, breaking) }).await;
            let saved = saved.unwrap();
            assert!(saved[0].result.is_ok(), "{how:?}: {:?}", saved[0].result);
            let end = match &saved[1].result {
                Err(Error::Ended(end)) => end.clone(),
                other => panic!("{how:?}: {other:?}"),
            };
            match how {
                How::Receiver => assert_eq!(end, End::Cancelled),
                How::Connection => assert!(matches!(end, End::ConnectionLost(_)), "{end:?}"),
                _ => assert_eq!(end, End::CancelledByPeer, "{how:?}"),
            }
            let end = soon(outgoing.ended()).await;
            match how {
                How::Receiver => assert_eq!(end, End::CancelledByPeer),
                How::Connection => assert!(matches!(end, End::ConnectionLost(_)), "{end:?}"),
                _ => assert_eq!(end, End::Cancelled),
            }
        }
        let left = tree(target.path());
        assert_eq!(left, [("small".to_owned(), b"small".to_vec())], "{how:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_expires() {
    let source = temp();
    let file = source.path().join("file");
    fs::write(&file, "x").unwrap();
    let (_devices, a, b) = sessions().await;
    let options = OfferOptions {
        expires: Duration::from_millis(300),
        idle: Duration::from_millis(300),
        ..Default::default()
    };
    let (outgoing, incoming) = offer((&a, &b), std::slice::from_ref(&file), options.clone()).await;
    assert_eq!(soon(incoming.ended()).await, End::Expired);
    assert_eq!(soon(outgoing.ended()).await, End::Expired);
    assert!(!outgoing.dropped().await);

    let options = OfferOptions {
        expires: Duration::from_secs(60),
        ..options
    };
    let (outgoing, incoming) = offer((&a, &b), &[file], options).await;
    incoming.dropped();
    assert!(outgoing.dropped().await);
    assert_eq!(soon(incoming.ended()).await, End::Expired);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_can_be_refused_or_withdrawn() {
    let (source, target) = (temp(), temp());
    let file = source.path().join("file");
    fs::write(&file, "x").unwrap();
    let (_devices, a, b) = sessions().await;
    let paths = [file];
    let (outgoing, incoming) = offer((&a, &b), &paths, OfferOptions::default()).await;
    let refused = incoming.save_into(target.path(), |_, _| false).await;
    assert!(matches!(refused, Err(Error::Ended(End::Refused))));
    assert_eq!(soon(outgoing.ended()).await, End::Refused);

    let (outgoing, incoming) = offer((&a, &b), &paths, OfferOptions::default()).await;
    drop(outgoing);
    assert_eq!(soon(incoming.ended()).await, End::CancelledByPeer);
    let late = incoming.save_into(target.path(), |_, _| true).await;
    assert!(matches!(late, Err(Error::Ended(End::CancelledByPeer))));
    assert!(tree(target.path()).is_empty());

    let nothing = a.offer(vec![source.path().join("missing")], Default::default());
    assert!(matches!(nothing.await, Err(Error::Nothing)));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_change_are_reported_and_the_rest_arrives() {
    let (source, target) = (temp(), temp());
    let folder = source.path().join("folder");
    fs::create_dir(&folder).unwrap();
    for name in ["good", "grown", "gone"] {
        fs::write(folder.join(name), contents(10_000, 1)).unwrap();
    }
    let (_devices, a, b) = sessions().await;
    let (outgoing, incoming) = offer(
        (&a, &b),
        std::slice::from_ref(&folder),
        OfferOptions::default(),
    )
    .await;
    assert_eq!(soon(incoming.complete()).await.unwrap().files, 3);
    fs::write(folder.join("grown"), contents(20_000, 1)).unwrap();
    fs::remove_file(folder.join("gone")).unwrap();
    let saved = soon(incoming.save_into(target.path(), |_, _| true))
        .await
        .unwrap();
    let mut missing = saved[0].result.as_ref().unwrap().missing.clone();
    missing.sort();
    assert_eq!(missing, [["folder", "gone"], ["folder", "grown"]]);
    let left = tree(target.path());
    assert_eq!(left.len(), 2);
    assert_eq!(left[1], ("folder/good".to_owned(), contents(10_000, 1)));
    soon(outgoing.ended()).await;
    let mut left_out = outgoing.left_out();
    left_out.sort_by_key(|left| left.path.clone());
    assert_eq!(left_out.len(), 2);
    assert_eq!(
        (&left_out[0].path, left_out[0].reason),
        (&folder.join("gone"), Reason::Unreadable)
    );
    assert_eq!(
        (&left_out[1].path, left_out[1].reason),
        (&folder.join("grown"), Reason::Changed)
    );
}

/// a file that changes after a part of it was sent
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changes_in_the_middle_is_not_kept() {
    let (source, target) = (temp(), temp());
    let file = source.path().join("file");
    fs::write(&file, contents(1_000_000, 1)).unwrap();
    let (_devices, a, b) = sessions().await;
    let (_outgoing, incoming) = offer((&a, &b), std::slice::from_ref(&file), slow(1_000_000)).await;
    let saving = incoming.save_into(target.path(), |_, _| true);
    let changing = async {
        sleep(Duration::from_millis(400)).await;
        fs::write(&file, contents(1_000_000, 2)).unwrap();
    };
    let (saved, ()) = soon(async { tokio::join!(saving, changing) }).await;
    let saved = saved.unwrap();
    assert!(matches!(saved[0].result, Err(Error::Changed)), "{saved:?}");
    assert!(tree(target.path()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_can_have_an_id_that_both_sides_know() {
    let (_devices, sender, receiver) = sessions().await;
    let source = temp();
    fs::write(source.path().join("file"), "x").unwrap();
    fs::create_dir(source.path().join("folder")).unwrap();
    fs::write(source.path().join("folder/inside"), "y").unwrap();
    let paths = vec![source.path().join("file"), source.path().join("folder")];
    let id = u64::MAX - 1;
    let offer = || sender.offer_as(id, paths.clone(), OfferOptions::default());
    let outgoing = offer().await.unwrap();
    assert_eq!(outgoing.chosen(), (1, 1));
    let incoming = soon(receiver.next_offer()).await.unwrap();
    assert_eq!(incoming.id(), id);
    assert!(matches!(offer().await, Err(Error::SameId)));

    incoming.fail();
    assert_eq!(soon(outgoing.ended()).await, End::PeerFailed);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_were_copied_can_be_pasted_again() {
    let source = temp();
    let path = source.path().join("file");
    fs::write(&path, contents(300_000, 1)).unwrap();
    let (_devices, sender, receiver) = sessions().await;
    let copied = SystemTime::now() - Duration::from_secs(60);
    let options = OfferOptions {
        copied: Some(copied),
        ..Default::default()
    };
    let (_outgoing, incoming) = offer((&sender, &receiver), &[path], options).await;
    let told = incoming.copied().unwrap();
    let apart = told.duration_since(copied).unwrap_or_else(|e| e.duration());
    assert!(apart < Duration::from_secs(5), "{apart:?}");
    incoming.dropped();
    for _ in 0..3 {
        let mut reader = soon(incoming.open(0)).await.unwrap();
        let mut read: Vec<u8> = Vec::new();
        let mut buffer = vec![0; 65536];
        loop {
            match soon(reader.read(&mut buffer)).await.unwrap() {
                0 => break,
                count => read.extend(&buffer[..count]),
            }
        }
        assert_eq!(read, contents(300_000, 1));
        // the confirmation is on its way
        sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_arrive_whole_or_not_at_all() {
    let (_devices, a, b) = sessions().await;
    for size in [0, 1, 5_000_000] {
        let message = contents(size, 3);
        let (sent, received) = tokio::join!(soon(a.send(&message)), soon(b.next_message()));
        sent.unwrap();
        assert!(received.unwrap().bytes == message, "{size}");
    }
    // some that are given up, while the other side is still reading
    let large = vec![7; 100_000_000];
    for time in [1, 5, 10, 20, 40] {
        let given_up = timeout(Duration::from_millis(time), a.send(&large)).await;
        assert!(given_up.is_err());
        let next = timeout(Duration::from_millis(200), b.next_message()).await;
        let arrived = next.map(|message| message.unwrap().bytes.len());
        assert!(arrived.is_err(), "{time} ms: {arrived:?} bytes");
    }
    soon(b.send(b"other way")).await.unwrap();
    assert_eq!(soon(a.next_message()).await.unwrap().bytes, b"other way");
    soon(a.send(b"next")).await.unwrap();
    assert_eq!(soon(b.next_message()).await.unwrap().bytes, b"next");
    let too_large = vec![0; file_transfer::MAX_MESSAGE + 1];
    assert!(soon(a.send(&too_large)).await.is_err());
}
