//! Two helpers that drag files to each other, over real connections on this computer. The
//! system, the service and the app are played by the tests.

use std::{
    collections::HashMap,
    fs,
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use file_transfer::RateLimit;
use lan_mouse_ipc::{ClipboardStatus, FrontendEvent, FrontendRequest, HelperPeer};
use peer_link::Identity;
use perry_tray::control::{FromFiles, ToFiles, Transfer, TransferState};
use tempfile::TempDir;
use tokio::{
    sync::{
        mpsc::{UnboundedReceiver, unbounded_channel},
        oneshot,
    },
    task::JoinHandle,
    time::{sleep, timeout},
};

use super::{
    Event, Events,
    clip::{
        Content, Kind, Watcher,
        tests::{FakeBoard, html},
    },
    contents::Listing,
    early::{Folder, KEEP},
    engine::{Engine, Options},
    flow::Drag,
    system::{
        self, Command, Contents, Item, List, Locate, Open, Place, Save, Shown, System, Unsaved,
    },
};
use crate::helper::service;

const DRAG: Drag = u64::MAX - 7;

/// in bytes per second
const RATE: u64 = 2_000_000;
/// a size that takes longer than any test
const SLOW: u64 = 100 * RATE;

/// the progress shown on each file: where, and how far it was at last
type Progress = Arc<Mutex<HashMap<PathBuf, (u64, u64)>>>;

struct FakeSystem {
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
    progress: Progress,
}

struct FakeShown(PathBuf, Progress);

impl Shown for FakeShown {
    fn set(&self, bytes: u64, total: u64) {
        let mut all = self.1.lock().unwrap();
        all.insert(self.0.clone(), (bytes, total));
    }
}

impl System for FakeSystem {
    fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    fn show_progress(&self, path: &Path, _: Box<dyn Fn() + Send + Sync>) -> Option<Box<dyn Shown>> {
        let shown = FakeShown(path.to_owned(), self.progress.clone());
        shown.set(0, 0);
        Some(Box::new(shown))
    }
}

struct Device {
    name: &'static str,
    fingerprint: String,
    events: Events,
    commands: UnboundedReceiver<Command>,
    requests: UnboundedReceiver<FrontendRequest>,
    app: UnboundedReceiver<FromFiles>,
    progress: Progress,
    port: u16,
    folder: TempDir,
    /// for apps that want the files before the drop
    copies: TempDir,
    clipboard: FakeBoard,
    /// for what was copied on another device
    copied: TempDir,
    engine: JoinHandle<()>,
}

async fn soon<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), future)
        .await
        .expect("in time")
}

impl Device {
    fn start(name: &'static str) -> Self {
        let certificate =
            webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
        let certificate = certificate.serialize_pem();
        let identity = move || Identity::from_pem(&certificate).map_err(io::Error::other);
        let fingerprint = identity().unwrap().fingerprint().to_string();
        let (sender, receiver) = unbounded_channel();
        let events = Events(sender);
        let (told, commands) = unbounded_channel();
        let (say, app) = unbounded_channel();
        let progress = Progress::default();
        let system = FakeSystem {
            commands: told,
            progress: progress.clone(),
        };
        let copies = tempfile::tempdir().unwrap();
        let copied = tempfile::tempdir().unwrap();
        let clipboard = FakeBoard::default();
        let options = Options {
            certificate: Box::new(identity),
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            announce: true,
            limit: RateLimit::new(Some(RATE)),
            dropped_files: Some(copies.path().to_owned()),
            copied_files: Some(copied.path().to_owned()),
            watch: Box::new({
                let clipboard = clipboard.clone();
                move |report| {
                    let clipboard = clipboard.clone();
                    Watcher::spawn(move || Ok(clipboard), report)
                }
            }),
            connect: Box::new(|_| Err(io::ErrorKind::Unsupported.into())),
        };
        let app_side = Box::new(move |message| {
            let _ = say.send(message);
        });
        let engine = Engine::new(options, Arc::new(system), app_side, events.clone());
        let engine = tokio::spawn(engine.run(receiver));
        Self {
            name,
            fingerprint,
            events,
            commands,
            requests: unbounded_channel().1,
            app,
            progress,
            port: 0,
            folder: tempfile::tempdir().unwrap(),
            copies,
            clipboard,
            copied,
            engine,
        }
    }

    /// the service is there and tells what it knows
    async fn connect(&mut self, allowed: &[&Device]) {
        let (sender, requests) = unbounded_channel();
        self.requests = requests;
        self.events.service(service::Event::Connected {
            session: 1,
            requests: Box::new(move |request| sender.send(request).is_ok()),
        });
        self.allow(allowed);
        let own = FrontendEvent::PublicKeyFingerprint(self.fingerprint.clone());
        self.service(own);
        assert_eq!(self.request().await, FrontendRequest::Sync);
        let FrontendRequest::FilesReady(Some(port)) = self.request().await else {
            panic!("not ready");
        };
        self.port = port;
    }

    fn allow(&self, devices: &[&Device]) {
        let allowed = devices
            .iter()
            .map(|device| (device.fingerprint.clone(), device.name.to_owned()));
        self.service(FrontendEvent::AuthorizedUpdated(allowed.collect()));
    }

    fn peer(&self, port: u16) -> HelperPeer {
        HelperPeer {
            fingerprint: self.fingerprint.clone(),
            addr: [127, 0, 0, 1].into(),
            port,
            name: self.name.to_owned(),
        }
    }

    fn service(&self, event: FrontendEvent) {
        let event = Box::new(event);
        let event = service::Event::Said { session: 1, event };
        assert!(self.events.service(event));
    }

    fn system(&self, event: system::Event) {
        self.events.system(event);
    }

    async fn request(&mut self) -> FrontendRequest {
        soon(self.requests.recv()).await.expect("runs")
    }

    async fn command(&mut self) -> Command {
        soon(self.commands.recv()).await.expect("runs")
    }

    /// until the app is told about a transfer that is like this
    async fn transfer(&mut self, wanted: impl Fn(&Transfer) -> bool) -> Transfer {
        soon(async {
            loop {
                if let FromFiles::Transfers(transfers) = self.app.recv().await.expect("runs") {
                    if let Some(transfer) = transfers.into_iter().rev().find(&wanted) {
                        return transfer;
                    }
                }
            }
        })
        .await
    }

    async fn over(&mut self) -> Transfer {
        self.transfer(|transfer| !transfer.is_running()).await
    }

    /// a button is held at the edge to `to`; returns whether our window was to be shown
    async fn at_edge(&mut self, to: &Device) -> bool {
        self.service(FrontendEvent::DragAtEdge {
            drag: DRAG,
            fingerprint: to.fingerprint.clone(),
        });
        tokio::select! {
            command = self.commands.recv() => {
                assert!(matches!(command, Some(Command::Catch(DRAG))));
                true
            }
            request = self.requests.recv() => {
                assert_eq!(request, Some(FrontendRequest::LeaveDrag { drag: DRAG }));
                false
            }
        }
    }

    async fn take(&mut self, to: &Device, paths: Vec<PathBuf>) {
        self.take_from(to, paths, None).await;
    }

    /// `folder`: where they are if they were only written for this
    async fn take_from(&mut self, to: &Device, paths: Vec<PathBuf>, folder: Option<Folder>) {
        // the connection may only just be made
        while !self.at_edge(to).await {
            sleep(Duration::from_millis(20)).await;
        }
        self.system(system::Event::Caught {
            drag: DRAG,
            paths,
            folder,
        });
        let take = FrontendRequest::TakeDrag { drag: DRAG };
        assert_eq!(self.request().await, take);
    }

    /// The pointer comes over, and the card is shown, filled and pressed.
    async fn arrive(&mut self, from: &Device) -> Vec<Item> {
        self.service(FrontendEvent::DragArrived {
            drag: DRAG,
            fingerprint: from.fingerprint.clone(),
        });
        let Command::Card { drag: DRAG, title } = self.command().await else {
            panic!("no card");
        };
        assert_eq!(title, format!("Files from {}", from.name));
        self.system(system::Event::CardShown { drag: DRAG });
        let Command::Fill { drag: DRAG, items } = self.command().await else {
            panic!("not filled");
        };
        let ready = FrontendRequest::DragReady { drag: DRAG };
        assert_eq!(self.request().await, ready);
        self.system(system::Event::Running { drag: DRAG });
        let runs = FrontendRequest::DragRuns { drag: DRAG };
        assert_eq!(self.request().await, runs);
        items
    }

    /// The target asks for an item at this place.
    fn save(&self, item: u32, path: &Path) -> oneshot::Receiver<Result<(), Unsaved>> {
        let (told, tell) = oneshot::channel();
        self.system(system::Event::Save(Save {
            drag: DRAG,
            item,
            path: path.to_owned(),
            done: Box::new(move |result| {
                let _ = told.send(result);
            }),
        }));
        tell
    }

    /// An app wants to have an item on the disk.
    fn locate(&self, item: u32) -> oneshot::Receiver<Option<PathBuf>> {
        let (told, tell) = oneshot::channel();
        self.system(system::Event::Locate(Locate {
            drag: DRAG,
            item,
            done: Box::new(move |path| {
                let _ = told.send(path);
            }),
        }));
        tell
    }

    /// An app only takes files on the disk, and need not wait before the drop, as on Windows.
    fn place(&self) -> (oneshot::Receiver<Vec<PathBuf>>, oneshot::Receiver<bool>) {
        let ((tell_places, placed), (tell, done)) = (oneshot::channel(), oneshot::channel());
        self.system(system::Event::Place(Place {
            drag: DRAG,
            placed: Box::new(move |places| {
                let _ = tell_places.send(places);
            }),
            done: Box::new(move |ok| {
                let _ = tell.send(ok);
            }),
        }));
        (placed, done)
    }

    /// until no copy for an app is left
    async fn no_copies(&self) {
        let is_empty = || fs::read_dir(self.copies.path()).unwrap().next().is_none();
        soon(async {
            while !is_empty() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    /// The system wants to know what is in the items, as Windows does.
    async fn list(&self) -> Result<Listing, Unsaved> {
        let (told, tell) = oneshot::channel();
        self.system(system::Event::List(List {
            drag: DRAG,
            done: Box::new(move |listing| {
                let _ = told.send(listing);
            }),
        }));
        soon(tell).await.unwrap()
    }

    /// The target wants to read a file by itself.
    async fn open(&self, entry: u32) -> Result<Contents, Unsaved> {
        let (told, tell) = oneshot::channel();
        self.system(system::Event::Open(Open {
            drag: DRAG,
            entry,
            done: Box::new(move |contents| {
                let _ = told.send(contents);
            }),
        }));
        soon(tell).await.unwrap()
    }

    /// The target is done with the drop.
    fn finished(&self, result: Result<(), Unsaved>) {
        self.system(system::Event::Finished { drag: DRAG, result });
    }

    async fn ended(&mut self, dropped: bool) {
        self.system(system::Event::Ended {
            drag: DRAG,
            dropped,
        });
        let ended = FrontendRequest::DragEnded { drag: DRAG };
        assert_eq!(self.request().await, ended);
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// a file of this size, of which nothing is written
    fn large(&self, name: &str, bytes: u64) -> PathBuf {
        let path = self.path(name);
        fs::File::create(&path).unwrap().set_len(bytes).unwrap();
        path
    }

    fn is_empty(&self) -> bool {
        fs::read_dir(self.folder.path()).unwrap().next().is_none()
    }
}

/// Two devices that know each other. Only the second one dials, as a PC does.
async fn pair() -> (Device, Device) {
    let (mut a, mut b) = (Device::start("Mac"), Device::start("Studio"));
    a.connect(&[&b]).await;
    b.connect(&[&a]).await;
    a.service(FrontendEvent::FilesPeers(vec![b.peer(0)]));
    b.service(FrontendEvent::FilesPeers(vec![a.peer(a.port)]));
    (a, b)
}

/// Read a file to its end, or until that fails.
async fn read(mut contents: Contents) -> (Vec<u8>, Result<(), Unsaved>) {
    let read = tokio::task::spawn_blocking(move || {
        let (mut all, mut buffer) = (Vec::new(), vec![0; 100_000]);
        loop {
            match contents(&mut buffer) {
                Ok(0) => return (all, Ok(())),
                Ok(count) => all.extend(&buffer[..count]),
                Err(why) => return (all, Err(why)),
            }
        }
    });
    soon(read).await.unwrap()
}

fn is_copied(transfer: &Transfer) -> bool {
    matches!(transfer.state, TransferState::Copied { missing: 0, .. })
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_folders_are_dragged_to_the_other_device() {
    let (mut source, mut target) = pair().await;
    let file = source.path("notes.txt");
    fs::write(&file, "some notes").unwrap();
    let folder = source.path("folder");
    fs::create_dir_all(folder.join("deep")).unwrap();
    fs::write(folder.join("deep/file"), vec![b'x'; 300_000]).unwrap();

    let started = Instant::now();
    source.take(&target, vec![file, folder]).await;
    let items = target.arrive(&source).await;
    println!("from the edge to the running drag: {:?}", started.elapsed());
    let item = |name: &str, folder| Item {
        name: name.to_owned(),
        folder,
    };
    assert_eq!(items, [item("notes.txt", false), item("folder", true)]);

    // the target may ask before the drag is said to have ended, and chooses the names
    let first = target.save(0, &target.path("notes 2.txt"));
    target.ended(true).await;
    let second = target.save(1, &target.path("folder"));
    assert_eq!(soon(first).await.unwrap(), Ok(()));
    assert_eq!(soon(second).await.unwrap(), Ok(()));
    let notes = fs::read(target.path("notes 2.txt")).unwrap();
    assert_eq!(notes, b"some notes");
    let deep = fs::read(target.path("folder/deep/file")).unwrap();
    assert_eq!(deep.len(), 300_000);

    let copied = target.over().await;
    assert!(is_copied(&copied), "{copied:?}");
    assert_eq!(
        (copied.receiving, copied.what().as_str()),
        (true, "2 items")
    );
    assert_eq!(copied.device, "Mac");
    let sent = source.over().await;
    assert!(is_copied(&sent), "{sent:?}");
    assert_eq!((sent.receiving, sent.what().as_str()), (false, "2 items"));
    assert_eq!(sent.device, "Studio");

    // and back, over the same connection
    source.folder.close().unwrap();
    source.folder = tempfile::tempdir().unwrap();
    let back = target.path("notes 2.txt");
    target.take(&source, vec![back]).await;
    source.arrive(&target).await;
    source.ended(true).await;
    let saved = source.save(0, &source.path("back.txt"));
    assert_eq!(soon(saved).await.unwrap(), Ok(()));
    assert!(is_copied(&source.over().await));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_were_only_written_for_the_drag_go_with_it() {
    for dropped in [true, false] {
        let (mut source, mut target) = pair().await;
        let folder = Folder::new(source.copies.path(), KEEP).unwrap();
        let picture = folder.path().join("picture.png");
        fs::write(&picture, "pixels").unwrap();
        let paths = vec![picture.clone()];
        source.take_from(&target, paths, Some(folder)).await;
        target.arrive(&source).await;
        assert!(picture.exists());
        if dropped {
            let place = target.path("picture.png");
            let saved = target.save(0, &place);
            target.ended(true).await;
            assert_eq!(soon(saved).await.unwrap(), Ok(()));
            assert_eq!(fs::read_to_string(&place).unwrap(), "pixels");
        } else {
            target.ended(false).await;
        }
        source.no_copies().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_were_written_too_late_are_removed() {
    let (mut source, target) = pair().await;
    while !source.at_edge(&target).await {
        sleep(Duration::from_millis(20)).await;
    }
    source.system(system::Event::NotCaught { drag: DRAG });
    let leave = FrontendRequest::LeaveDrag { drag: DRAG };
    assert_eq!(source.request().await, leave);
    let folder = Folder::new(source.copies.path(), KEEP).unwrap();
    let paths = vec![folder.path().join("picture.png")];
    source.system(system::Event::Caught {
        drag: DRAG,
        paths,
        folder: Some(folder),
    });
    source.no_copies().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_that_is_not_dropped_copies_nothing() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 1000);
    for cancelled_by_service in [false, true] {
        source.take(&target, vec![file.clone()]).await;
        target.arrive(&source).await;
        if cancelled_by_service {
            target.service(FrontendEvent::DragCancelled { drag: DRAG });
            assert!(matches!(
                target.command().await,
                Command::Cancel {
                    drag: DRAG,
                    release: false
                }
            ));
            let early = target.save(0, &target.path("file"));
            assert_eq!(soon(early).await.unwrap(), Err(Unsaved::Cancelled));
        }
        target.ended(false).await;
        let late = target.save(0, &target.path("file"));
        assert_eq!(soon(late).await.unwrap(), Err(Unsaved::Cancelled));
        assert!(target.is_empty());
        // until the offer is gone there as well, its number is taken
        sleep(Duration::from_millis(200)).await;
    }
    for device in [&mut source, &mut target] {
        while let Ok(message) = device.app.try_recv() {
            assert!(!matches!(message, FromFiles::Transfers(_)), "{message:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_source_can_take_the_files_back_until_they_are_dropped() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 1000);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    source.service(FrontendEvent::DragCancelled { drag: DRAG });
    assert!(matches!(
        target.command().await,
        Command::Cancel { drag: DRAG, .. }
    ));
    target.ended(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn copying_is_cancelled_from_either_side_and_leaves_nothing() {
    for by_source in [true, false] {
        let (mut source, mut target) = pair().await;
        // more than can arrive before it is cancelled
        let file = source.large("file", SLOW);
        source.take(&target, vec![file]).await;
        target.arrive(&source).await;
        target.ended(true).await;
        let saved = target.save(0, &target.path("file"));
        let running = |t: &Transfer| t.is_running();
        source.transfer(running).await;
        target.transfer(running).await;
        // the placeholder is there at once, with its progress
        soon(async {
            let progress = target.progress.clone();
            let place = target.path("file");
            let shown = || {
                progress
                    .lock()
                    .unwrap()
                    .get(&place)
                    .is_some_and(|p| p.0 > 0)
            };
            while !(shown() && place.exists()) {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;

        let side = if by_source { &source } else { &target };
        let cancel = Event::App(ToFiles::Cancel(DRAG));
        assert!(side.events.0.send(cancel).is_ok());
        assert_eq!(soon(saved).await.unwrap(), Err(Unsaved::Cancelled));
        assert!(target.is_empty());
        for device in [&mut source, &mut target] {
            let state = device.over().await.state;
            assert!(
                matches!(state, TransferState::Cancelled { .. }),
                "{state:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_not_allowed_any_more_is_cut_off() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", SLOW);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    target.ended(true).await;
    let saved = target.save(0, &target.path("file"));
    source.transfer(|t| t.is_running()).await;
    target.allow(&[]);
    let result = soon(saved).await.unwrap();
    assert!(matches!(result, Err(Unsaved::Failed(_))), "{result:?}");
    assert!(target.is_empty());
    let state = source.over().await.state;
    assert!(matches!(state, TransferState::Failed { .. }), "{state:?}");
    assert!(!target.at_edge(&source).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_sent_or_saved_is_said_in_words() {
    let (mut source, target) = pair().await;
    let missing = source.path("missing");
    source.take(&target, vec![missing]).await;
    let TransferState::Failed { reason, .. } = source.over().await.state else {
        panic!("not failed");
    };
    assert_eq!(reason, "they cannot be read");

    let (mut source, mut target) = pair().await;
    // a place that cannot be written to
    let file = source.large("file", 10);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    target.ended(true).await;
    let saved = target.save(0, &target.path("no folder/file"));
    assert!(matches!(
        soon(saved).await.unwrap(),
        Err(Unsaved::Failed(_))
    ));
    let state = source.over().await.state;
    let expected = "Studio could not save them";
    assert!(
        matches!(&state, TransferState::Failed { reason, .. } if reason == expected),
        "{state:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_helper_ends_in_order() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", SLOW);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    target.ended(true).await;
    let _saved = target.save(0, &target.path("file"));
    target.transfer(|t| t.is_running()).await;
    source.transfer(|t| t.is_running()).await;

    let started = Instant::now();
    assert!(target.events.0.send(Event::AppGone).is_ok());
    soon(&mut target.engine).await.unwrap();
    assert!(started.elapsed() < super::CLOSE, "{:?}", started.elapsed());
    assert_eq!(target.request().await, FrontendRequest::FilesReady(None));
    assert!(target.is_empty());
    let state = source.over().await.state;
    assert!(!matches!(state, TransferState::Copied { .. }), "{state:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_held_when_the_service_is_gone() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 10);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    target.events.service(service::Event::Lost { session: 1 });
    assert!(matches!(
        target.command().await,
        Command::Cancel {
            drag: DRAG,
            release: true
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn another_certificate_than_the_service_has_is_not_used() {
    let mut device = Device::start("Mac");
    assert_eq!(
        soon(device.app.recv()).await,
        Some(FromFiles::Problem(None))
    );
    device.events.service(service::Event::Connected {
        session: 1,
        requests: Box::new(|_| true),
    });
    let other = Device::start("other").fingerprint;
    device.service(FrontendEvent::PublicKeyFingerprint(other));
    let problem = soon(device.app.recv()).await;
    assert!(matches!(problem, Some(FromFiles::Problem(Some(_)))));
    // the right one
    let own = FrontendEvent::PublicKeyFingerprint(device.fingerprint.clone());
    device.service(own);
    assert_eq!(
        soon(device.app.recv()).await,
        Some(FromFiles::Problem(None))
    );
}

// --- a target that reads the files itself, as on Windows ---

#[tokio::test(flavor = "multi_thread")]
async fn a_target_reads_everything_in_the_items() {
    let (mut source, mut target) = pair().await;
    let folder = source.path("folder");
    fs::create_dir_all(folder.join("deep/empty")).unwrap();
    fs::write(folder.join("deep/file"), vec![b'x'; 300_000]).unwrap();
    fs::write(folder.join("nothing"), "").unwrap();
    let file = source.path("notes.txt");
    fs::write(&file, "some notes").unwrap();
    source.take(&target, vec![folder, file]).await;
    target.arrive(&source).await;

    let listing = target.list().await.unwrap();
    let mut listed: Vec<_> = listing
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.size))
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        [
            ("folder", None),
            ("folder\\deep", None),
            ("folder\\deep\\empty", None),
            ("folder\\deep\\file", Some(300_000)),
            ("folder\\nothing", Some(0)),
            ("notes.txt", Some(10)),
        ]
    );
    target.ended(true).await;
    let files = listing.entries.iter().filter(|e| e.size.is_some());
    for file in files {
        let contents = target.open(file.entry).await.unwrap();
        let (bytes, result) = read(contents).await;
        assert_eq!((bytes.len() as u64, result), (file.size.unwrap(), Ok(())));
        if file.path == "notes.txt" {
            assert_eq!(bytes, b"some notes");
        }
    }
    target.finished(Ok(()));
    for device in [&mut source, &mut target] {
        let copied = device.over().await;
        assert!(is_copied(&copied), "{copied:?}");
        assert_eq!(copied.what(), "2 items");
    }
    // nothing more is given after that
    assert!(target.open(listing.entries[0].entry).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_folders_and_files_are_copied_without_reading() {
    let (mut source, mut target) = pair().await;
    let folder = source.path("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("nothing"), "").unwrap();
    source.take(&target, vec![folder]).await;
    target.arrive(&source).await;
    assert_eq!(target.list().await.unwrap().entries.len(), 2);
    target.ended(true).await;
    target.finished(Ok(()));
    for device in [&mut source, &mut target] {
        let copied = device.over().await;
        assert!(is_copied(&copied), "{copied:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_is_cancelled_from_either_side() {
    #[derive(Debug, PartialEq)]
    enum By {
        Source,
        Target,
        /// in the window of the program that reads
        Program,
    }
    for by in [By::Source, By::Target, By::Program] {
        let (mut source, mut target) = pair().await;
        let file = source.large("file", SLOW);
        source.take(&target, vec![file]).await;
        target.arrive(&source).await;
        let entry = target.list().await.unwrap().entries[0].entry;
        target.ended(true).await;
        let mut contents = target.open(entry).await.unwrap();
        let begun = tokio::task::spawn_blocking(move || {
            let count = contents(&mut [0; 1000]);
            (contents, count)
        });
        let (contents, count) = soon(begun).await.unwrap();
        assert!(count.unwrap() > 0);
        source.transfer(|t| t.is_running()).await;

        if by == By::Program {
            drop(contents);
            target.finished(Err(Unsaved::Cancelled));
        } else {
            let side = if by == By::Source { &source } else { &target };
            let cancel = Event::App(ToFiles::Cancel(DRAG));
            assert!(side.events.0.send(cancel).is_ok());
            // an error, and not an end that looks like that of the file
            let (_, result) = read(contents).await;
            assert_eq!(result, Err(Unsaved::Cancelled), "{by:?}");
            target.finished(Err(Unsaved::Cancelled));
        }
        for device in [&mut source, &mut target] {
            let state = device.over().await.state;
            let cancelled = matches!(state, TransferState::Cancelled { .. });
            assert!(cancelled, "{by:?}: {} {state:?}", device.name);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_is_an_error_for_the_target() {
    for source_ends in [true, false] {
        let (mut source, mut target) = pair().await;
        let file = source.large("file", SLOW);
        source.take(&target, vec![file]).await;
        target.arrive(&source).await;
        let entry = target.list().await.unwrap().entries[0].entry;
        target.ended(true).await;
        let contents = target.open(entry).await.unwrap();
        let reading = tokio::spawn(read(contents));
        source.transfer(|t| t.is_running()).await;
        match source_ends {
            true => assert!(source.events.0.send(Event::AppGone).is_ok()),
            false => target.allow(&[]),
        }
        let (bytes, result) = soon(reading).await.unwrap();
        assert!((bytes.len() as u64) < SLOW);
        assert!(result.is_err());
        let state = target.over().await.state;
        assert!(!matches!(state, TransferState::Copied { .. }), "{state:?}");
        assert!(target.open(entry).await.is_err());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_that_asks_for_nothing_copies_nothing() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 1000);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    let entry = target.list().await.unwrap().entries[0].entry;
    target.ended(true).await;
    target.finished(Err(Unsaved::Cancelled));
    assert_eq!(target.open(entry).await.err(), Some(Unsaved::Cancelled));
    sleep(Duration::from_millis(200)).await;
    for device in [&mut source, &mut target] {
        while let Ok(message) = device.app.try_recv() {
            assert!(!matches!(message, FromFiles::Transfers(_)), "{message:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_that_does_not_read_all_is_not_taken_for_a_copy() {
    let (mut source, mut target) = pair().await;
    let files = [source.large("a", 1000), source.large("b", 1000)];
    source.take(&target, files.to_vec()).await;
    target.arrive(&source).await;
    let entry = target.list().await.unwrap().entries[0].entry;
    target.ended(true).await;
    let (_, result) = read(target.open(entry).await.unwrap()).await;
    assert_eq!(result, Ok(()));
    let failed = Unsaved::Failed("there is no space".into());
    target.finished(Err(failed));
    let state = target.over().await.state;
    let expected = "there is no space";
    assert!(
        matches!(&state, TransferState::Failed { reason, .. } if reason == expected),
        "{state:?}"
    );
    let state = source.over().await.state;
    assert!(!matches!(state, TransferState::Copied { .. }), "{state:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_read_but_not_written_is_not_copied() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 1000);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    let entry = target.list().await.unwrap().entries[0].entry;
    target.ended(true).await;
    let (_, result) = read(target.open(entry).await.unwrap()).await;
    assert_eq!(result, Ok(()));
    // it writes the last bytes only now
    sleep(Duration::from_millis(200)).await;
    let failed = Unsaved::Failed("the disk is full".into());
    target.finished(Err(failed));
    let state = target.over().await.state;
    let expected = "the disk is full";
    assert!(
        matches!(&state, TransferState::Failed { reason, .. } if reason == expected),
        "{state:?}"
    );
    let state = source.over().await.state;
    assert!(matches!(state, TransferState::Failed { .. }), "{state:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_that_never_says_that_it_is_done_has_copied_what_it_read() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 1000);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    let entry = target.list().await.unwrap().entries[0].entry;
    target.ended(true).await;
    let (_, result) = read(target.open(entry).await.unwrap()).await;
    assert_eq!(result, Ok(()));
    for device in [&mut source, &mut target] {
        let copied = device.over().await;
        assert!(is_copied(&copied), "{copied:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_does_not_count_once_the_file_is_there() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", RATE / 2);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    let entry = target.list().await.unwrap().entries[0].entry;
    target.ended(true).await;
    let mut first = target.open(entry).await.unwrap();
    // The request for the second read could overtake the one for the first.
    let begun = tokio::task::spawn_blocking(move || {
        let count = first(&mut [0; 1000]);
        (first, count)
    });
    let (first, count) = soon(begun).await.unwrap();
    assert!(count.unwrap() > 0);
    // refused, as it is being read already
    let second = match target.open(entry).await {
        Ok(contents) => read(contents).await.1,
        Err(why) => Err(why),
    };
    assert!(matches!(second, Err(Unsaved::Failed(_))), "{second:?}");
    let (_, result) = read(first).await;
    assert_eq!(result, Ok(()));
    target.finished(Ok(()));
    for device in [&mut source, &mut target] {
        let copied = device.over().await;
        assert!(is_copied(&copied), "{copied:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_lost_right_after_the_drop_is_told() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 1000);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    target.list().await.unwrap();
    target.ended(true).await;
    target.allow(&[]);
    let state = target.over().await.state;
    assert!(matches!(state, TransferState::Failed { .. }), "{state:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_gets_the_files_before_the_drop() {
    let (mut source, mut target) = pair().await;
    let file = source.path("notes.txt");
    fs::write(&file, "some notes").unwrap();
    let folder = source.path("folder");
    fs::create_dir_all(folder.join("deep")).unwrap();
    fs::write(folder.join("deep/file"), "more").unwrap();
    source.take(&target, vec![file, folder]).await;
    target.arrive(&source).await;

    let (notes, folder) = (target.locate(0), target.locate(1));
    let notes = soon(notes).await.unwrap().unwrap();
    let folder = soon(folder).await.unwrap().unwrap();
    assert!(notes.starts_with(target.copies.path()) && notes.ends_with("notes.txt"));
    assert_eq!(fs::read_to_string(&notes).unwrap(), "some notes");
    let deep = |folder: &Path| fs::read_to_string(folder.join("deep/file")).unwrap();
    assert_eq!(deep(&folder), "more");
    target.ended(true).await;
    for device in [&mut source, &mut target] {
        let copied = device.over().await;
        assert!(is_copied(&copied), "{copied:?}");
        assert_eq!((copied.files, copied.folders), (1, 1));
    }
    // The app may open them any time later, or want them at a place of its own after all.
    let place = target.path("folder");
    assert_eq!(soon(target.save(1, &place)).await.unwrap(), Ok(()));
    assert_eq!(deep(&place), "more");
    let again = soon(target.save(1, &place)).await.unwrap();
    assert!(matches!(again, Err(Unsaved::Failed(_))), "{again:?}");
    assert_eq!(deep(&place), "more");
    assert!(notes.exists() && folder.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_stays_of_files_that_an_app_got_but_that_were_not_dropped() {
    // it is cancelled before they are there, or after
    for size in [1000, SLOW / 4] {
        let (mut source, mut target) = pair().await;
        let file = source.large("file", size);
        source.take(&target, vec![file]).await;
        target.arrive(&source).await;
        let mut located = target.locate(0);
        if size == 1000 {
            assert!(soon(located).await.unwrap().unwrap().exists());
            target.ended(false).await;
        } else {
            let begun = source.transfer(|transfer| transfer.is_running());
            tokio::select! {
                _ = &mut located => panic!("too fast"),
                _ = begun => {}
            }
            target.ended(false).await;
            assert_eq!(soon(located).await, Ok(None));
        }
        target.no_copies().await;
        let state = source.over().await.state;
        assert!(
            matches!(state, TransferState::Cancelled { .. }),
            "{state:?}"
        );
        assert_eq!(soon(target.locate(0)).await, Ok(None), "the drag is over");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_that_takes_them_after_the_drop_gets_what_an_app_on_the_way_wanted() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", RATE / 2);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    let mut located = target.locate(0);
    let begun = source.transfer(|transfer| transfer.is_running());
    tokio::select! {
        _ = &mut located => panic!("too fast"),
        _ = begun => {}
    }
    let place = target.path("file");
    let saved = target.save(0, &place);
    target.ended(true).await;
    assert_eq!(soon(saved).await.unwrap(), Ok(()));
    assert_eq!(fs::metadata(&place).unwrap().len(), RATE / 2);
    for device in [&mut source, &mut target] {
        let copied = device.over().await;
        assert!(is_copied(&copied), "{copied:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_is_told_where_the_files_will_be_before_they_are_there() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", RATE / 2);
    let folder = source.path("folder");
    fs::create_dir_all(folder.join("deep")).unwrap();
    fs::write(folder.join("deep/file"), "more").unwrap();
    source.take(&target, vec![file, folder]).await;
    target.arrive(&source).await;
    target.list().await.unwrap();

    let (placed, mut done) = target.place();
    let places = soon(placed).await.unwrap();
    assert!(done.try_recv().is_err(), "too fast");
    let names: Vec<_> = places.iter().map(|p| p.file_name().unwrap()).collect();
    assert_eq!(names, ["file", "folder"]);
    // once more
    let (placed, again) = target.place();
    assert_eq!(soon(placed).await.unwrap(), places);
    // It is dropped into a program that reads the contents itself. They are not sent twice.
    let file = target.open(0);
    let (file, ()) = tokio::join!(file, async {
        sleep(Duration::from_millis(20)).await;
    });
    let (all, result) = read(file.unwrap()).await;
    assert_eq!((all.len() as u64, result), (RATE / 2, Ok(())));
    assert!(soon(done).await.unwrap() && soon(again).await.unwrap());
    target.ended(true).await;
    target.finished(Err(Unsaved::Cancelled));
    for device in [&mut source, &mut target] {
        let copied = device.over().await;
        assert!(is_copied(&copied), "{copied:?}");
    }
    let deep = fs::read_to_string(places[1].join("deep/file")).unwrap();
    assert_eq!(deep, "more");
    // and it may still read, also in folders
    let (all, _) = read(target.open(3).await.unwrap()).await;
    assert_eq!(all, b"more");
    assert!(target.open(9).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_take_too_long_are_only_copied_after_the_drop() {
    let (mut source, mut target) = pair().await;
    let file = source.large("file", 300_000_001);
    source.take(&target, vec![file]).await;
    target.arrive(&source).await;
    assert_eq!(soon(target.locate(0)).await, Ok(None));
    let (placed, done) = target.place();
    assert!(soon(placed).await.is_err() && !soon(done).await.unwrap());
    target.no_copies().await;
    let saved = target.save(0, &target.path("file"));
    target.ended(true).await;
    target.transfer(|transfer| transfer.is_running()).await;
    drop(source);
    assert!(soon(saved).await.unwrap().is_err());
}

// --- the clipboard ---

/// until the clipboard is like this
async fn until(device: &Device, wanted: impl Fn(&FakeBoard) -> bool) {
    soon(async {
        while !wanted(&device.clipboard) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

fn has(content: Content) -> impl Fn(&FakeBoard) -> bool {
    move |board| board.received().as_ref() == Some(&content)
}

fn has_files(board: &FakeBoard) -> bool {
    board.kind() == Kind::Own && !board.lock().files.is_empty()
}

/// Two devices that share the clipboard.
async fn sharing() -> (Device, Device) {
    let (a, b) = pair().await;
    for device in [&a, &b] {
        device.service(FrontendEvent::ClipboardStatus(ClipboardStatus::Enabled));
    }
    // it has begun; what is there before that is not shared
    sleep(Duration::from_millis(300)).await;
    (a, b)
}

/// The number of folders with copies of what was copied elsewhere.
fn folders(device: &Device) -> usize {
    fs::read_dir(device.copied.path()).unwrap().count()
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_copied_can_be_pasted_on_the_other_device() {
    let (a, b) = sharing().await;
    a.clipboard.copy(html("one"));
    until(&b, has(html("one"))).await;
    let image = Content {
        png: Some(vec![7; 3_000_000]),
        ..Default::default()
    };
    b.clipboard.copy(image.clone());
    until(&a, has(image)).await;
    // it does not come back
    sleep(Duration::from_millis(800)).await;
    assert_eq!(b.clipboard.kind(), Kind::Copied);

    b.clipboard.mark(Kind::Empty);
    until(&a, |board| board.received().is_none()).await;
    assert_eq!(a.clipboard.kind(), Kind::Own);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_are_copied_are_on_the_other_device_soon() {
    let (a, b) = sharing().await;
    let (file, folder) = (a.path("ä.txt"), a.path("folder"));
    fs::write(&file, "text").unwrap();
    fs::create_dir_all(folder.join("deep")).unwrap();
    fs::write(folder.join("deep/file"), vec![b'x'; 300_000]).unwrap();
    b.clipboard.copy(html("before"));
    sleep(Duration::from_millis(600)).await;
    a.clipboard.copy_files(vec![file, folder]);
    until(&b, has_files).await;
    let paths = b.clipboard.lock().files.clone();
    assert_eq!(paths.len(), 2);
    assert!(paths[0].starts_with(b.copied.path()));
    assert_eq!(fs::read(&paths[0]).unwrap(), b"text");
    assert_eq!(fs::read(paths[1].join("deep/file")).unwrap().len(), 300_000);

    // the next ones; those from before may still be used by the app they were pasted into
    a.clipboard.copy_files(vec![a.path("ä.txt")]);
    until(&b, |board| board.lock().files.len() == 1).await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(folders(&b), 2);
    assert!(paths[0].exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn something_that_is_copied_later_replaces_files_on_their_way() {
    let (mut a, mut b) = sharing().await;
    // on the device that they come to
    a.clipboard.copy_files(vec![a.large("large", 20 * RATE)]);
    let running = b.transfer(Transfer::is_running).await;
    assert!(running.receiving);
    assert_eq!((running.device.as_str(), running.files), ("Mac", 1));
    // what was there is not pasted instead
    assert_eq!(b.clipboard.kind(), Kind::Own);
    b.clipboard.copy(html("mine"));
    let over = b.over().await;
    assert!(matches!(over.state, TransferState::Cancelled { .. }));
    until(&a, has(html("mine"))).await;
    assert_eq!(b.clipboard.kind(), Kind::Copied);

    // and on the one that they come from
    a.clipboard.copy_files(vec![a.path("large")]);
    b.transfer(Transfer::is_running).await;
    a.clipboard.copy(html("other"));
    until(&b, has(html("other"))).await;
    b.over().await;
    soon(async {
        while folders(&b) > 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(a.app.try_recv().is_ok(), "only that there is no problem");
}

#[tokio::test(flavor = "multi_thread")]
async fn large_files_are_copied_when_they_are_pasted() {
    let (a, mut b) = sharing().await;
    let large = a.large("large", 400_000_000);
    fs::write(a.path("small"), "text").unwrap();
    a.clipboard.copy_files(vec![large, a.path("small")]);
    until(&b, |board| board.lock().later.is_some()).await;
    let later = b.clipboard.lock().later.clone().unwrap();
    assert_eq!(later.items.len(), 2);
    assert_eq!(later.listing.bytes(), 400_000_004);

    // by a system that reads them itself, any number of times
    for _ in 0..2 {
        let (told, tell) = oneshot::channel();
        b.system(system::Event::Open(Open {
            drag: later.id,
            entry: 1,
            done: Box::new(move |contents| {
                let _ = told.send(contents);
            }),
        }));
        let contents = soon(tell).await.unwrap();
        let (bytes, result) = read(contents.ok().unwrap()).await;
        assert_eq!((&bytes[..], result), (&b"text"[..], Ok(())));
    }

    // by one that wants to have them on the disk, where the user gives up
    let (told, tell) = oneshot::channel();
    b.system(system::Event::Locate(Locate {
        drag: later.id,
        item: 0,
        done: Box::new(move |path| {
            let _ = told.send(path);
        }),
    }));
    let running = b.transfer(Transfer::is_running).await;
    assert_eq!(running.id, later.id);
    let _ = b.events.0.send(Event::App(ToFiles::Cancel(running.id)));
    assert_eq!(soon(tell).await.unwrap(), None);
    let over = b.over().await;
    assert!(matches!(over.state, TransferState::Cancelled { .. }));
    until(&b, |board| board.lock().later.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_copied_while_nobody_was_there_comes_later() {
    let (mut a, mut b) = (Device::start("Mac"), Device::start("Studio"));
    a.connect(&[&b]).await;
    b.connect(&[&a]).await;
    let enabled = FrontendEvent::ClipboardStatus(ClipboardStatus::Enabled);
    a.service(enabled.clone());
    b.service(enabled);
    sleep(Duration::from_millis(300)).await;
    fs::write(a.path("file"), "text").unwrap();
    a.clipboard.copy_files(vec![a.path("file")]);
    sleep(Duration::from_millis(600)).await;
    a.service(FrontendEvent::FilesPeers(vec![b.peer(0)]));
    b.service(FrontendEvent::FilesPeers(vec![a.peer(a.port)]));
    until(&b, has_files).await;
    // after the connection was lost, nothing comes twice
    a.allow(&[]);
    sleep(Duration::from_millis(300)).await;
    a.allow(&[&b]);
    sleep(Duration::from_millis(1500)).await;
    assert!(has_files(&b.clipboard));
    assert_eq!(folders(&b), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_switch_only_counts_for_what_it_says() {
    let (mut a, mut b) = sharing().await;
    fs::write(a.path("file"), "text").unwrap();
    // no dragging; the clipboard goes on
    let _ = b.events.0.send(Event::App(ToFiles::Drag(false)));
    sleep(Duration::from_millis(300)).await;
    assert!(!a.at_edge(&b).await, "it is not welcome there");
    assert!(!b.at_edge(&a).await);
    a.clipboard.copy(html("one"));
    until(&b, has(html("one"))).await;

    // no clipboard; dragging goes on
    let _ = b.events.0.send(Event::App(ToFiles::Drag(true)));
    b.service(FrontendEvent::ClipboardStatus(ClipboardStatus::Disabled));
    sleep(Duration::from_millis(300)).await;
    a.clipboard.copy(html("two"));
    b.clipboard.copy(html("three"));
    sleep(Duration::from_millis(1200)).await;
    assert_eq!(a.clipboard.kind(), Kind::Copied);
    assert!(b.clipboard.kind() == Kind::Copied);
    assert!(a.at_edge(&b).await);
}
