//! Carries out what [`Flow`] decides, and copies the files. [`clip`] does so for the clipboard.

pub mod clip;

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read as _},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use device_names::Names;
use file_transfer::{
    End, EntryReader, Error, IncomingOffer, OfferOptions, OutgoingOffer, RateLimit,
};
use lan_mouse_ipc::{FrontendEvent, FrontendRequest, HelperPeer};
use peer_link::{Fingerprint, Identity};
use perry_tray::{
    backoff::Backoff,
    control::{FromFiles, ToFiles},
};
use tokio::{
    runtime::Handle,
    sync::{mpsc::UnboundedReceiver, watch},
    task::spawn_blocking,
    time::{sleep, sleep_until, timeout},
};

use super::{
    Event as Any, Events,
    contents::{Listing, MAX_LISTED},
    early::{self, Copies, Folder, Store},
    flow::{Drag, Flow, Input, Output},
    link::{self, Links},
    system::{
        self, Command, Contents, Item, List, Locate, Open, Place, Save, Shown, System, Unsaved,
    },
    transfers::{self, Transfers},
};
use crate::{
    helper::service::{self, Requests},
    ipc,
};

/// More items than this are not dragged: the system would stop while it looks at them.
pub const MAX_ITEMS: usize = 1000;

/// How long the user may hold the files on the other device.
const HOLD: Duration = Duration::from_secs(10 * 60);
/// After a drop, how long the target may take to ask for the (next) contents. Some programs
/// take files of this kind, but never ask for them.
const ASK: Duration = Duration::from_secs(60);
/// Once something was saved, and nothing is being saved any more: the rest is not wanted.
const REST: Duration = Duration::from_secs(10);
/// how long what is cancelled gets to clean up when the helper ends
const FAREWELL: Duration = Duration::from_millis(500);
/// the pauses before the certificate is read again
const PAUSE: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(30));

/// what can be different in a test
pub struct Options {
    pub certificate: Box<dyn Fn() -> io::Result<Identity> + Send>,
    pub listen: SocketAddr,
    /// whether others are told where it listens
    pub announce: bool,
    /// how fast files are sent
    pub limit: RateLimit,
    /// where copies go for apps that want them before the drop
    pub dropped_files: Option<PathBuf>,
    /// and copies of what was copied on another device, for pasting it
    pub copied_files: Option<PathBuf>,
    pub watch: clip::Watch,
    pub connect: Box<dyn Fn(Events) -> io::Result<ipc::Reconnect> + Send>,
}

/// what tasks of the engine report
pub enum Event {
    Clip(clip::Event),
    /// our offer was made, or not
    Offered {
        drag: Drag,
        result: Result<OutgoingOffer, Error>,
    },
    /// our offer was dropped on the other device
    Dropped {
        drag: Drag,
    },
    /// our offer is over
    Over {
        drag: Drag,
        end: End,
    },
    /// the offer of the other device is over
    Gone {
        drag: Drag,
        end: End,
    },
    Progress {
        drag: Drag,
        percent: u8,
    },
    Saved {
        drag: Drag,
        result: Result<u32, Unsaved>,
    },
    /// the copies that an app wanted before the drop are there, or have failed
    Early {
        drag: Drag,
    },
    /// everything that is offered is known, and described to the system
    Listed {
        drag: Drag,
        about: About,
    },
    /// it cannot be described
    Unlisted {
        drag: Drag,
        why: Unsaved,
    },
    /// a file was read by the target
    Read {
        drag: Drag,
        entry: u32,
        read: Read,
    },
    /// the connection could not be set up; try again
    Retry,
    /// the waiting for contents may be over
    Look,
}

/// what was described to a target that reads the files itself
#[derive(Clone, Copy, Debug)]
pub struct About {
    files: usize,
    bytes: u64,
    /// files that could not be described
    left_out: u32,
}

/// how the reading of a file ended
pub enum Read {
    Whole,
    /// the target did not want the rest
    Partly,
    Failed(Unsaved),
}

struct Outgoing {
    /// the other device
    device: String,
    /// `None` while it is being made
    offer: Option<Arc<OutgoingOffer>>,
    dropped: bool,
    /// files that were only written for this, and go with it
    _folder: Option<Folder>,
}

impl Drop for Outgoing {
    /// Others may still hold it.
    fn drop(&mut self) {
        if let Some(offer) = &self.offer {
            offer.cancel();
        }
    }
}

struct Incoming {
    offer: Arc<IncomingOffer>,
    device: String,
    saves: Saves,
    /// the progress of each item that is being saved
    shown: AllShown,
    /// an app wanted to have the files before the drop
    early: Option<Early>,
}

/// `None` as long as they are being made
type Copied = watch::Receiver<Option<Result<Arc<Copies>, Unsaved>>>;

struct Early {
    /// where the items will be
    placed: watch::Receiver<Vec<PathBuf>>,
    copied: Copied,
    dropped: bool,
}

/// what became of the items of an offer that was dropped here
#[derive(Default)]
struct Saves {
    /// something was asked for
    begun: bool,
    running: u32,
    saved: u32,
    /// files that could not be read there
    missing: u32,
    failed: u32,
    /// the first reason
    why: Option<Unsaved>,
    /// the offer is over
    gone: bool,
    /// since when nothing is being saved, after the drop
    idle: Option<Instant>,
    /// The target reads the files itself, and says when it is done.
    reads: Option<Reads>,
}

#[derive(Default)]
struct Reads {
    about: Option<About>,
    whole: HashSet<u32>,
    /// not read to the end
    partly: HashSet<u32>,
    /// files that could not be read, unless that worked later
    failed: Vec<(u32, Unsaved)>,
    /// what the target says about it
    finished: Option<Result<(), Unsaved>>,
}

type AllShown = Arc<Mutex<HashMap<u32, Box<dyn Shown>>>>;

pub struct Engine {
    options: Options,
    system: Arc<dyn System>,
    app: Box<dyn Fn(FromFiles) + Send>,
    events: Events,
    flow: Flow,

    reconnect: Option<ipc::Reconnect>,
    service: Option<(u64, Requests)>,
    /// as the service has told
    names: Names,
    peers: Vec<HelperPeer>,

    links: Option<Links>,
    backoff: Backoff,
    problem: Option<String>,

    outgoing: HashMap<Drag, Outgoing>,
    /// where the files are that were just caught, until they are offered
    written: Option<Folder>,
    incoming: HashMap<Drag, Incoming>,
    /// the last ones that were dropped into an app, which may still ask for them otherwise
    kept: Option<(Drag, Copied)>,
    transfers: Transfers,

    /// whether files may be dragged
    drags: bool,
    clips: clip::Clips,
}

impl Engine {
    pub fn new(
        options: Options,
        system: Arc<dyn System>,
        app: Box<dyn Fn(FromFiles) + Send>,
        events: Events,
    ) -> Self {
        Self {
            options,
            system,
            app,
            events,
            flow: Flow::default(),
            reconnect: None,
            service: None,
            names: Names::default(),
            peers: Vec::new(),
            links: None,
            backoff: Backoff::new(PAUSE.0, PAUSE.1),
            problem: None,
            outgoing: HashMap::new(),
            written: None,
            incoming: HashMap::new(),
            kept: None,
            transfers: Transfers::default(),
            drags: true,
            clips: clip::Clips::default(),
        }
    }

    /// until the app is gone
    pub async fn run(mut self, mut events: UnboundedReceiver<Any>) {
        (self.app)(FromFiles::Problem(None));
        while self.step(&mut events).await {}
        self.end(events).await;
    }

    async fn step(&mut self, events: &mut UnboundedReceiver<Any>) -> bool {
        let deadline = self.flow.deadline();
        let tick = async {
            match deadline {
                Some(deadline) => sleep_until(deadline.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            // what has already happened counts before a time that is over
            biased;
            event = events.recv() => match event {
                None | Some(Any::AppGone) => return false,
                Some(event) => self.handle(event),
            },
            () = tick => self.flow(Input::Tick),
        }
        true
    }

    /// Nothing is dragged or copied any more; gives it some time to clean up.
    async fn end(mut self, mut events: UnboundedReceiver<Any>) {
        self.flow(Input::ServiceLost);
        self.request(FrontendRequest::FilesReady(None));
        self.outgoing.clear();
        self.end_clips();
        for incoming in self.incoming.values() {
            incoming.offer.cancel();
        }
        let saving = |engine: &Self| engine.incoming.values().any(Incoming::is_saving);
        let _ = timeout(FAREWELL, async {
            while (saving(&self) || !self.flow.is_idle()) && self.step(&mut events).await {}
            if let Some(links) = self.links.take() {
                let endpoint = links.endpoint();
                drop(links);
                endpoint.close().await;
            }
        })
        .await;
        // what was told to the service is written on another thread
        sleep(Duration::from_millis(20)).await;
    }

    fn handle(&mut self, event: Any) {
        match event {
            Any::App(ToFiles::Connect) => match &self.reconnect {
                Some(reconnect) => reconnect.soon(),
                None => match (self.options.connect)(self.events.clone()) {
                    Ok(reconnect) => self.reconnect = Some(reconnect),
                    Err(e) => self.set_problem(Some(format!("It cannot work: {e}."))),
                },
            },
            Any::App(ToFiles::Drag(drags)) => {
                self.drags = drags;
                self.welcome();
            }
            Any::App(ToFiles::Cancel(id)) => self.cancel(id),
            // see `step`
            Any::AppGone => {}
            Any::Service(event) => self.service(event),
            Any::System(event) => self.system(event),
            Any::Link(event) => self.link(event),
            Any::Transfer(event) => self.transfer(event),
        }
    }

    fn flow(&mut self, input: Input) {
        for output in self.flow.handle(input, Instant::now()) {
            self.carry_out(output);
        }
    }

    fn carry_out(&mut self, output: Output) {
        match output {
            Output::Service(request) => {
                log::debug!("{request:?}");
                self.request(request);
            }
            Output::Catch(drag) => self.system.command(Command::Catch(drag)),
            Output::LetGo(drag) => self.system.command(Command::LetGo(drag)),
            Output::Card { drag, device } => {
                let title = format!("Files from {}", self.names.of(&device));
                self.system.command(Command::Card { drag, title });
            }
            Output::Fill(drag) => match self.incoming.get(&drag) {
                Some(incoming) => {
                    let items = incoming.offer.summary().items;
                    let items = incoming.offer.entries(0..items).into_iter();
                    let items = items.map(|entry| Item {
                        name: entry.name,
                        folder: entry.folder,
                    });
                    let items = items.collect();
                    self.system.command(Command::Fill { drag, items });
                }
                None => self.flow(Input::OfferGone { drag }),
            },
            Output::Cancel { drag, release } => {
                self.system.command(Command::Cancel { drag, release });
            }
            Output::Offer {
                drag,
                device,
                paths,
            } => self.offer(drag, device, paths),
            // dropping it ends the offer
            Output::Withdraw(drag) => drop(self.outgoing.remove(&drag)),
            Output::Refuse(drag) => {
                if let Some(incoming) = self.incoming.remove(&drag) {
                    incoming.offer.refuse();
                }
            }
        }
    }

    // --- the service ---

    fn request(&mut self, request: FrontendRequest) {
        let Some((session, requests)) = &self.service else {
            return;
        };
        if !requests(request) {
            let session = *session;
            log::warn!("the service does not take requests");
            self.service_lost(session);
        }
    }

    fn service_lost(&mut self, session: u64) {
        if self.service.take_if(|(s, _)| *s == session).is_some() {
            if let Some(reconnect) = &self.reconnect {
                reconnect.session_over(session);
            }
            // Connections and copies go on: what is allowed cannot change without the service.
            self.flow(Input::ServiceLost);
        }
    }

    fn service(&mut self, event: service::Event) {
        match event {
            service::Event::Connected { session, requests } => {
                if let Some((old, _)) = self.service {
                    self.service_lost(old);
                }
                self.service = Some((session, requests));
                self.request(FrontendRequest::Sync);
                self.ready();
            }
            service::Event::Lost { session } => self.service_lost(session),
            service::Event::Said { session, event } => {
                if self.service.as_ref().is_some_and(|(s, _)| *s == session) {
                    self.service_event(*event);
                }
            }
        }
    }

    fn service_event(&mut self, event: FrontendEvent) {
        match event {
            FrontendEvent::AuthorizedUpdated(allowed) => {
                self.names.typed = allowed;
                let allowed = self.allowed();
                if let Some(links) = &mut self.links {
                    links.set_allowed(allowed);
                }
            }
            FrontendEvent::PublicKeyFingerprint(own) => {
                self.names.own_fingerprint = Some(own);
                self.connect();
            }
            FrontendEvent::DeviceNames {
                own,
                computer,
                given,
            } => {
                self.names.own = own;
                self.names.computer = computer;
                self.names.given = given;
            }
            FrontendEvent::FilesPeers(peers) => {
                self.peers = peers;
                if let Some(links) = &mut self.links {
                    links.set_peers(&self.peers);
                }
            }
            FrontendEvent::DragAtEdge {
                drag,
                fingerprint: device,
            } => {
                let reachable =
                    self.drags && self.session(&device).is_some() && self.takes_drags(&device);
                self.flow(Input::AtEdge {
                    drag,
                    device,
                    reachable,
                });
            }
            FrontendEvent::DragArrived {
                drag,
                fingerprint: device,
            } => self.flow(Input::Arrived { drag, device }),
            FrontendEvent::DragCancelled { drag } => self.flow(Input::Cancelled { drag }),
            FrontendEvent::ClipboardStatus(status) => self.clipboard(status),
            _ => {}
        }
    }

    /// tell the service, if it is
    fn ready(&mut self) {
        if let Some(links) = &self.links {
            let port = if self.options.announce {
                links.port()
            } else {
                0
            };
            self.request(FrontendRequest::FilesReady(Some(port)));
        }
    }

    // --- the other devices ---

    fn allowed(&self) -> HashSet<Fingerprint> {
        let allowed = self.names.typed.keys();
        allowed.filter_map(|device| device.parse().ok()).collect()
    }

    fn session(&self, device: &str) -> Option<Arc<file_transfer::Session>> {
        self.links.as_ref()?.session(device)
    }

    /// With the certificate that the service uses. Nothing is listened on before it has said
    /// which one that is.
    fn connect(&mut self) {
        let Some(own) = self.names.own_fingerprint.clone() else {
            return;
        };
        let is_own = |fingerprint: Fingerprint| own.parse().is_ok_and(|own| fingerprint == own);
        if self.links.as_ref().is_some_and(|l| is_own(l.fingerprint())) {
            return self.ready();
        }
        self.links = None;
        let identity = (self.options.certificate)().map_err(|e| e.to_string());
        let started = identity.and_then(|identity| {
            if !is_own(identity.fingerprint()) {
                return Err("it is not the one the service uses".to_owned());
            }
            Links::start(
                identity,
                self.options.listen,
                self.allowed(),
                self.hello(),
                self.events.clone(),
            )
            .map_err(|e| e.to_string())
        });
        match started {
            Ok(mut links) => {
                links.set_peers(&self.peers);
                self.links = Some(links);
                self.backoff.reset();
                self.set_problem(None);
                self.ready();
            }
            Err(e) => {
                log::error!("cannot connect to other devices with the certificate: {e}");
                let problem = format!("The certificate of this device cannot be used: {e}.");
                self.set_problem(Some(problem));
                // it may only just be written
                let (pause, events) = (self.backoff.next_delay(), self.events.clone());
                tokio::spawn(async move {
                    sleep(pause).await;
                    events.transfer(Event::Retry);
                });
            }
        }
    }

    fn link(&mut self, event: link::Event) {
        match event {
            link::Event::Connected(connection) => {
                if let Some(links) = &mut self.links {
                    links.connected(connection);
                }
            }
            link::Event::Lost { device, id } => {
                if let Some(links) = &mut self.links {
                    links.lost(device, id);
                }
                self.parted(device, id);
            }
            link::Event::Offer(offer) => match offer.copied() {
                Some(copied) => self.clip_offered(offer, copied),
                None => self.offered(offer),
            },
            link::Event::Message {
                device,
                id,
                message,
            } => self.message(device, id, message),
        }
    }

    // --- files that leave this device ---

    fn offer(&mut self, drag: Drag, device: String, paths: Vec<PathBuf>) {
        log::info!(
            "offering {} item(s) to {}",
            paths.len(),
            device_names::short(&device)
        );
        let session = self.session(&device);
        self.outgoing.insert(
            drag,
            Outgoing {
                device,
                offer: None,
                dropped: false,
                _folder: self.written.take(),
            },
        );
        let (events, limit) = (self.events.clone(), self.options.limit.clone());
        tokio::spawn(async move {
            let options = OfferOptions {
                expires: HOLD,
                limit,
                ..Default::default()
            };
            let result = match session {
                Some(session) => session.offer_as(drag, paths, options).await,
                None => Err(End::ConnectionLost("no connection".to_owned()).into()),
            };
            events.transfer(Event::Offered { drag, result });
        });
    }

    /// our offer was made
    fn follow(&mut self, drag: Drag, offer: OutgoingOffer) {
        // if it was withdrawn meanwhile, this ends it
        let Some(outgoing) = self.outgoing.get_mut(&drag) else {
            return;
        };
        let offer = Arc::new(offer);
        outgoing.offer = Some(offer.clone());
        let events = self.events.clone();
        tokio::spawn(async move {
            if offer.dropped().await {
                events.transfer(Event::Dropped { drag });
                let mut progress = offer.progress();
                while let Some(progress) = progress.next().await {
                    let percent = transfers::percent(progress.total);
                    events.transfer(Event::Progress { drag, percent });
                }
            }
            let end = offer.ended().await;
            events.transfer(Event::Over { drag, end });
        });
    }

    // --- files that come to this device ---

    fn offered(&mut self, offer: IncomingOffer) {
        let (drag, device) = (offer.id(), offer.fingerprint().to_string());
        if !self.drags {
            return offer.refuse();
        }
        if offer.summary().items as usize > MAX_ITEMS || self.incoming.contains_key(&drag) {
            log::warn!("refusing an offer of {}", device_names::short(&device));
            return offer.refuse();
        }
        let offer = Arc::new(offer);
        let shown = AllShown::default();
        tokio::spawn({
            let (offer, shown, events) = (offer.clone(), shown.clone(), self.events.clone());
            async move {
                let mut watch = offer.progress();
                // also ends when the offer is withdrawn before it was dropped
                while let Some(progress) = watch.next().await {
                    let percent = transfers::percent(progress.total);
                    events.transfer(Event::Progress { drag, percent });
                    let shown = lock(&shown);
                    for (item, amount) in progress.items {
                        if let Some(shown) = shown.get(&item) {
                            shown.set(amount.bytes, amount.total_bytes);
                        }
                    }
                }
                let end = offer.ended().await;
                events.transfer(Event::Gone { drag, end });
            }
        });
        let incoming = Incoming {
            offer,
            device: device.clone(),
            saves: Saves::default(),
            shown,
            early: None,
        };
        self.incoming.insert(drag, incoming);
        self.flow(Input::Offered { drag, device });
    }

    fn system(&mut self, event: system::Event) {
        match event {
            system::Event::Receiving { drag } => self.flow(Input::Receiving { drag }),
            system::Event::Caught {
                drag,
                paths,
                folder,
            } => {
                self.written = folder;
                self.flow(Input::Caught { drag, paths });
                // if it came too late, they are not needed
                self.written = None;
            }
            system::Event::NotCaught { drag } => self.flow(Input::NotCaught { drag }),
            system::Event::CardShown { drag } => self.flow(Input::CardShown { drag }),
            system::Event::Running { drag } => self.flow(Input::Running { drag }),
            system::Event::Ended { drag, dropped } => {
                log::info!("the drag has ended, dropped: {dropped}");
                self.flow(Input::Ended { drag, dropped });
                if dropped && self.dropped_early(drag) {
                    return;
                }
                // it would have been refused if that did not count
                if let Some(incoming) = self.incoming.get_mut(&drag).filter(|_| dropped) {
                    incoming.saves.rest();
                    if incoming.saves.reads.is_none() {
                        self.look_after(ASK);
                    }
                }
            }
            system::Event::Save(save) => self.save(save),
            system::Event::Locate(locate) => self.locate(locate),
            system::Event::Place(place) => self.place(place),
            system::Event::List(list) => self.list(list),
            system::Event::Open(open) => self.open(open),
            system::Event::Finished { drag, result } => self.finished(drag, result),
        }
    }

    /// Something is asked for: whether that is allowed. The first time, it is shown as being
    /// copied from now on. Also returns the name of the other device.
    fn begin(&mut self, drag: Drag) -> Option<(&mut Incoming, String)> {
        // the first one may come before the drag is said to have ended
        let allowed = self.flow.may_save(drag)
            || self.incoming.get(&drag).is_some_and(|incoming| {
                incoming.saves.idle.is_some() || incoming.saves.has_begun()
            });
        let incoming = self.incoming.get_mut(&drag).filter(|_| allowed)?;
        let name = self.names.of(&incoming.device);
        if !std::mem::replace(&mut incoming.saves.begun, true) {
            // the other device shows it from now on as well
            incoming.offer.dropped();
            let (files, folders) = incoming.chosen();
            log::info!(
                "copying {} item(s) from {}",
                files + folders,
                device_names::short(&incoming.device)
            );
            self.transfers
                .start(drag, name.clone(), true, (files, folders));
        }
        Some((incoming, name))
    }

    fn save(&mut self, save: Save) {
        let (drag, system) = (save.drag, self.system.clone());
        if let Some(copied) = self.early(drag) {
            return self.save_early(save, copied);
        }
        let Some((incoming, name)) = self.begin(drag) else {
            return (save.done)(Err(Unsaved::Cancelled));
        };
        incoming.saves.running += 1;
        incoming.saves.idle = None;
        let saving = save_item(
            incoming.offer.clone(),
            (save.item, save.path),
            system,
            incoming.shown.clone(),
        );
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = saving.await.map_err(|e| transfers::failed(&e, &name));
            (save.done)(result.clone().map(|_| ()));
            events.transfer(Event::Saved { drag, result });
        });
        self.tell();
    }

    // --- files that an app wants before the drop ---

    fn locate(&mut self, locate: Locate) {
        if self.is_clip(locate.drag) {
            return self.locate_clip(locate);
        }
        let Locate { drag, item, done } = locate;
        let Some(early) = self.begin_early(drag) else {
            return done(None);
        };
        let copied = early.copied.clone();
        tokio::spawn(async move {
            let copies = copies(copied).await.ok();
            done(copies.and_then(|copies| copies.path(item).map(Path::to_owned)));
        });
    }

    fn place(&mut self, place: Place) {
        let Place { drag, placed, done } = place;
        let Some(early) = self.begin_early(drag) else {
            return done(false);
        };
        let (mut places, copied) = (early.placed.clone(), early.copied.clone());
        tokio::spawn(async move {
            let places = places.wait_for(|places| !places.is_empty()).await;
            let Some(places) = places.ok().map(|places| places.clone()) else {
                return done(false);
            };
            placed(places.clone());
            // somebody else may have put something there meanwhile
            done(copies(copied).await.is_ok_and(|c| c.paths() == places));
        });
    }

    /// Everything is copied when an app asks for the first item. `None` if that is not possible.
    fn begin_early(&mut self, drag: Drag) -> Option<&Early> {
        let incoming = self.incoming.get_mut(&drag);
        let (Some(incoming), Some(base)) = (
            incoming.filter(|_| self.flow.is_running(drag)),
            &self.options.dropped_files,
        ) else {
            return None;
        };
        // the target has already asked for them in the other way, or they would take too long
        let bytes = incoming.offer.summary().bytes;
        if incoming.early.is_none() && (incoming.saves.has_begun() || bytes > early::LIMIT) {
            log::info!("an app wants files at once, but not these: {bytes} bytes");
            return None;
        }
        Some(incoming.early.get_or_insert_with(|| {
            log::info!("an app wants files that are on the disk");
            let (tell_places, placed) = watch::channel(Vec::new());
            let (tell, copied) = watch::channel(None);
            let offer = incoming.offer.clone();
            let store = Store {
                path: base.clone(),
                keep: early::KEEP,
                limit: early::LIMIT,
            };
            let name = self.names.of(&incoming.device);
            let events = self.events.clone();
            tokio::spawn(async move {
                let copies = Copies::make(offer, store, &name, |places| {
                    tell_places.send_replace(places);
                })
                .await;
                if let Err(Unsaved::Failed(why)) = &copies {
                    log::warn!("they could not be copied before the drop: {why}");
                }
                tell.send_replace(Some(copies.map(Arc::new)));
                events.transfer(Event::Early { drag });
            });
            Early {
                placed,
                copied,
                dropped: false,
            }
        }))
    }

    fn early(&self, drag: Drag) -> Option<Copied> {
        let early = self.incoming.get(&drag).and_then(|i| i.early.as_ref());
        let kept = self.kept.as_ref().filter(|(kept, _)| *kept == drag);
        early
            .map(|early| &early.copied)
            .or(kept.map(|(_, copied)| copied))
            .cloned()
    }

    /// The target names a place, although there are copies already. They are not sent twice.
    fn save_early(&mut self, save: Save, copied: Copied) {
        let drag = save.drag;
        if !self.is_early_dropped(drag) {
            return (save.done)(Err(Unsaved::Cancelled));
        }
        tokio::spawn(async move {
            let result = match copies(copied).await {
                Ok(copies) => {
                    let copying = spawn_blocking(move || copies.copy(save.item, &save.path));
                    let copied = copying.await.map_err(io::Error::from).flatten();
                    copied.map_err(|e| transfers::failed(&e.into(), "this device"))
                }
                Err(why) => Err(why),
            };
            (save.done)(result);
        });
        self.dropped_early(drag);
    }

    /// The target reads a file, although there are copies already.
    fn open_early(&mut self, open: Open, copied: Copied) {
        let Open { drag, entry, done } = open;
        if !self.is_early_dropped(drag) {
            return done(Err(Unsaved::Cancelled));
        }
        tokio::spawn(async move {
            let copies = match copies(copied).await {
                Ok(copies) => copies,
                Err(why) => return done(Err(why)),
            };
            let opening = spawn_blocking(move || {
                let path = copies.entry(entry).ok_or(io::ErrorKind::NotFound)?;
                fs::File::open(path)
            });
            let failed = |e: io::Error| transfers::failed(&e.into(), "this device");
            let opened = opening.await.map_err(io::Error::from).flatten();
            done(opened.map_err(failed).map(|mut file| {
                let read = move |buffer: &mut [u8]| file.read(buffer).map_err(failed);
                Box::new(read) as Contents
            }));
        });
        self.dropped_early(drag);
    }

    /// whether files with copies may be given to a target
    fn is_early_dropped(&mut self, drag: Drag) -> bool {
        self.flow.may_save(drag)
            || self.incoming.get(&drag).is_none_or(|incoming| {
                let early = incoming.early.as_ref();
                early.is_some_and(|early| early.dropped)
            })
    }

    /// Returns whether these are files that an app has asked for before.
    fn dropped_early(&mut self, drag: Drag) -> bool {
        let Some(incoming) = self.incoming.get_mut(&drag) else {
            return self.early(drag).is_some();
        };
        let Some(early) = &mut incoming.early else {
            return false;
        };
        if !std::mem::replace(&mut early.dropped, true) {
            let name = self.names.of(&incoming.device);
            self.transfers.start(drag, name, true, incoming.chosen());
            self.tell();
            self.copied_early(drag);
        }
        true
    }

    /// Dropped and copied, in either order.
    fn copied_early(&mut self, drag: Drag) {
        let Some(incoming) = self.incoming.get_mut(&drag) else {
            return;
        };
        let Some(early) = incoming.early.as_ref().filter(|early| early.dropped) else {
            return;
        };
        let copied = early.copied.clone();
        let result = copied.borrow().clone();
        match result {
            None => return,
            Some(Ok(copies)) => {
                log::info!("the files were dropped into an app");
                copies.keep();
                incoming.saves.missing = copies.missing;
                self.kept = Some((drag, copied));
            }
            Some(Err(why)) => incoming.saves.why = Some(why),
        }
        self.finish(drag);
    }

    /// describe everything that is in the items, once it is known
    fn list(&mut self, list: List) {
        let List { drag, done } = list;
        let Some(incoming) = self.incoming.get_mut(&drag) else {
            return done(Err(Unsaved::Cancelled));
        };
        incoming.saves.reads.get_or_insert_default();
        let name = self.names.of(&incoming.device);
        let (offer, events) = (incoming.offer.clone(), self.events.clone());
        tokio::spawn(async move {
            let summary = match offer.complete().await {
                Ok(summary) => summary,
                // the end of the offer is dealt with by itself
                Err(e) => return done(Err(transfers::failed(&e, &name))),
            };
            if summary.files + summary.folders > MAX_LISTED as u64 {
                let why = transfers::ended(&End::TooMany, &name);
                events.transfer(Event::Unlisted {
                    drag,
                    why: why.clone(),
                });
                return done(Err(why));
            }
            let listing = Listing::new(&offer.entries(0..u32::MAX));
            let about = About {
                files: listing.files(),
                bytes: listing.bytes(),
                left_out: listing.too_long,
            };
            // before anything can be read
            events.transfer(Event::Listed { drag, about });
            done(Ok(listing));
        });
    }

    /// the target wants to read a file
    fn open(&mut self, open: Open) {
        if self.is_clip(open.drag) {
            return self.open_clip(open);
        }
        if let Some(copied) = self.early(open.drag) {
            return self.open_early(open, copied);
        }
        let Open { drag, entry, done } = open;
        let Some((incoming, name)) = self.begin(drag) else {
            return done(Err(Unsaved::Cancelled));
        };
        incoming.saves.running += 1;
        incoming.saves.idle = None;
        let (offer, events) = (incoming.offer.clone(), self.events.clone());
        tokio::spawn(async move {
            // reports it, whatever becomes of it
            let mut report = Report {
                drag,
                entry,
                events: Some(events),
            };
            match offer.open(entry).await {
                Ok(reader) => done(Ok(contents(reader, report, Handle::current(), name))),
                Err(e) => {
                    let why = transfers::failed(&e, &name);
                    report.send(Read::Failed(why.clone()));
                    done(Err(why));
                }
            }
        });
        self.tell();
    }

    fn read(&mut self, drag: Drag, entry: u32, read: Read) {
        let Some(incoming) = self.incoming.get_mut(&drag) else {
            return;
        };
        let saves = &mut incoming.saves;
        saves.running = saves.running.saturating_sub(1);
        let reads = saves.reads.get_or_insert_default();
        match read {
            Read::Whole => {
                reads.partly.remove(&entry);
                reads.failed.retain(|(failed, _)| *failed != entry);
                reads.whole.insert(entry);
            }
            Read::Partly | Read::Failed(_) if reads.whole.contains(&entry) => {}
            Read::Partly => {
                reads.partly.insert(entry);
            }
            Read::Failed(why) => reads.failed.push((entry, why)),
        }
        if saves.running > 0 {
            return;
        }
        // The target may say that it is done before it lets go of the last file.
        if reads.finished.is_some() || saves.gone {
            return self.finish_reads(drag);
        }
        // What was read may still fail to be written, so the target has the last word. Some
        // never say it.
        let is_whole = reads.is_whole();
        saves.rest();
        if is_whole {
            self.look_after(REST);
        }
    }

    /// The target is done, or nothing is left of the drop.
    fn finished(&mut self, drag: Drag, result: Result<(), Unsaved>) {
        // It has got copies, or could have. Only whether they were dropped counts then.
        if self.early(drag).is_some() {
            return;
        }
        let Some(incoming) = self.incoming.get_mut(&drag) else {
            return;
        };
        let saves = &mut incoming.saves;
        let Some(reads) = &mut saves.reads else {
            return;
        };
        let was_read = saves.begun;
        // nothing has to be read of empty files and folders
        let empty = reads.about.is_some_and(|about| about.bytes == 0);
        let running = saves.running;
        reads.finished.get_or_insert(result.clone());
        if was_read || (empty && result.is_ok() && self.begin(drag).is_some()) {
            if running == 0 {
                self.finish_reads(drag);
            }
        } else if let Some(incoming) = self.incoming.remove(&drag) {
            log::info!("the files were dropped, but not asked for");
            incoming.offer.refuse();
        }
    }

    /// Decides what became of all files together, also if the system saved them itself.
    fn finish_reads(&mut self, drag: Drag) {
        let Some(incoming) = self.incoming.get_mut(&drag) else {
            return;
        };
        let saves = &mut incoming.saves;
        if let Some(reads) = &saves.reads {
            saves.missing = reads.about.map_or(0, |about| about.left_out);
            if saves.why.is_none() {
                let failed = reads.failed.first().map(|(_, why)| why.clone());
                let said = reads.finished.clone().and_then(Result::err);
                // without a word, but not everything was wanted
                let left = (!reads.partly.is_empty()).then_some(Unsaved::Cancelled);
                saves.why = failed.or(said).or(left);
            }
        }
        self.finish(drag);
    }

    /// The files cannot be described to the target.
    fn unlisted(&mut self, drag: Drag, why: Unsaved) {
        let Some(incoming) = self.incoming.remove(&drag) else {
            return;
        };
        log::warn!("the files cannot be described");
        if !incoming.saves.has_begun() {
            let name = self.names.of(&incoming.device);
            self.transfers.start(drag, name, true, incoming.chosen());
        }
        incoming.offer.fail();
        self.transfers.unsaved(drag, why);
        self.tell();
        self.flow(Input::OfferGone { drag });
    }

    fn saved(&mut self, drag: Drag, result: Result<u32, Unsaved>) {
        let Some(incoming) = self.incoming.get_mut(&drag) else {
            return;
        };
        let saves = &mut incoming.saves;
        saves.running = saves.running.saturating_sub(1);
        match result {
            Ok(missing) => {
                saves.saved += 1;
                saves.missing = saves.missing.saturating_add(missing);
            }
            Err(why) => {
                saves.failed += 1;
                saves.why.get_or_insert(why);
            }
        }
        saves.rest();
        if saves.running == 0 {
            let all = saves.saved + saves.failed >= incoming.offer.summary().items;
            match all || saves.gone {
                true => self.finish(drag),
                false => self.look_after(REST),
            }
        }
    }

    /// Everything that was asked for is saved or has failed.
    fn finish(&mut self, drag: Drag) {
        let Some(Incoming { offer, saves, .. }) = self.incoming.remove(&drag) else {
            return;
        };
        match saves.why {
            None => {
                self.transfers.copied(drag, saves.missing);
                tokio::spawn(async move { offer.done().await });
            }
            Some(why) => {
                match &why {
                    Unsaved::Cancelled => {
                        log::info!("copying was cancelled");
                        offer.cancel();
                    }
                    // the reason has no names in it but that of the device
                    Unsaved::Failed(_) => {
                        log::warn!("not everything could be copied");
                        offer.fail();
                    }
                }
                self.transfers.unsaved(drag, why);
            }
        }
        self.tell();
    }

    fn look_after(&self, pause: Duration) {
        let events = self.events.clone();
        tokio::spawn(async move {
            sleep(pause + Duration::from_millis(10)).await;
            events.transfer(Event::Look);
        });
    }

    /// end offers that nothing is asked of any more
    fn look(&mut self) {
        let waited = |(drag, incoming): (&Drag, &Incoming)| {
            let saves = &incoming.saves;
            // a target that reads says when it is done, or has at least read everything
            let is_awaited = |reads: &Reads| !saves.has_begun() || !reads.is_whole();
            if saves.running > 0 || saves.reads.as_ref().is_some_and(is_awaited) {
                return None;
            }
            let limit = if saves.has_begun() { REST } else { ASK };
            saves.idle.filter(|idle| idle.elapsed() >= limit)?;
            Some((*drag, saves.has_begun()))
        };
        let over: Vec<_> = self.incoming.iter().filter_map(waited).collect();
        for (drag, has_begun) in over {
            if has_begun {
                self.finish_reads(drag);
            } else if let Some(incoming) = self.incoming.remove(&drag) {
                log::info!("the files were dropped, but not asked for");
                incoming.offer.refuse();
            }
        }
    }

    // --- both ---

    fn transfer(&mut self, event: Event) {
        match event {
            Event::Clip(event) => self.clip(event),
            Event::Offered {
                drag,
                result: Ok(offer),
            } => self.follow(drag, offer),
            Event::Offered {
                drag,
                result: Err(e),
            } => {
                if let Some(outgoing) = self.outgoing.remove(&drag) {
                    let name = self.names.of(&outgoing.device);
                    let why = transfers::failed(&e, &name);
                    log::warn!("the files cannot be offered");
                    self.transfers.start(drag, name, false, (0, 0));
                    self.transfers.unsaved(drag, why);
                    self.tell();
                }
                self.flow(Input::OfferFailed { drag });
            }
            Event::Dropped { drag } => {
                self.flow(Input::OfferDone { drag });
                if let Some(outgoing) = self.outgoing.get_mut(&drag) {
                    outgoing.dropped = true;
                    let chosen = outgoing.offer.as_ref().map(|offer| offer.chosen());
                    let name = self.names.of(&outgoing.device);
                    self.transfers
                        .start(drag, name, false, chosen.unwrap_or_default());
                    self.tell();
                }
            }
            Event::Progress { drag, percent } => {
                if self.transfers.progress(drag, percent) {
                    self.tell();
                }
            }
            Event::Over { drag, end } => {
                self.flow(Input::OfferDone { drag });
                let Some(mut outgoing) = self.outgoing.remove(&drag) else {
                    return;
                };
                let name = self.names.of(&outgoing.device);
                // The end can overtake the message that they were dropped, and nothing fails or is
                // done there before that.
                if !outgoing.dropped && matches!(end, End::PeerFailed | End::Done) {
                    outgoing.dropped = true;
                    let chosen = outgoing.offer.as_ref().map(|offer| offer.chosen());
                    let chosen = chosen.unwrap_or_default();
                    self.transfers.start(drag, name.clone(), false, chosen);
                }
                let changed = match end {
                    // before the drop, it is only a drag that was cancelled
                    _ if !outgoing.dropped => false,
                    End::Done => {
                        // the links and special files among them are never offered
                        let failed = |left: &file_transfer::LeftOut| {
                            use file_transfer::Reason::{Changed, Unreadable};
                            matches!(left.reason, Changed | Unreadable)
                        };
                        let left_out = outgoing.offer.as_ref().map(|offer| offer.left_out());
                        let left_out = left_out.unwrap_or_default();
                        let missing = left_out.iter().filter(|left| failed(left)).count();
                        self.transfers.copied(drag, missing as u32)
                    }
                    end => self.transfers.unsaved(drag, transfers::ended(&end, &name)),
                };
                if changed {
                    self.tell();
                }
            }
            Event::Gone { drag, end } => {
                let Some(incoming) = self.incoming.get_mut(&drag) else {
                    return;
                };
                incoming.saves.gone = true;
                // the copies fail by themselves, and say why
                if incoming.early.as_ref().is_some_and(|early| early.dropped) {
                    return;
                }
                // What is being saved fails by itself, and says why. A target that reads only
                // notices it when it goes on.
                if incoming.saves.running > 0 && incoming.saves.reads.is_none() {
                    return;
                }
                let has_begun = incoming.saves.has_begun();
                // dropped, but nothing was asked for yet: the user still waits for the files
                if has_begun || incoming.saves.idle.is_some() {
                    let name = self.names.of(&incoming.device);
                    // nothing more is needed from there once everything was read
                    if !incoming.saves.reads.as_ref().is_some_and(Reads::is_whole) {
                        let why = transfers::ended(&end, &name);
                        incoming.saves.why.get_or_insert(why);
                    }
                    if !has_begun {
                        self.transfers.start(drag, name, true, incoming.chosen());
                    }
                    return self.finish_reads(drag);
                }
                self.incoming.remove(&drag);
                self.flow(Input::OfferGone { drag });
            }
            Event::Saved { drag, result } => self.saved(drag, result),
            Event::Early { drag } => self.copied_early(drag),
            Event::Listed { drag, about } => {
                let incoming = self.incoming.get_mut(&drag);
                if let Some(reads) = incoming.and_then(|i| i.saves.reads.as_mut()) {
                    reads.about = Some(about);
                }
            }
            Event::Unlisted { drag, why } => self.unlisted(drag, why),
            Event::Read { drag, entry, read } => self.read(drag, entry, read),
            Event::Retry => self.connect(),
            Event::Look => self.look(),
        }
    }

    /// wanted by the user, in the window
    fn cancel(&mut self, drag: Drag) {
        self.cancel_clip(drag);
        if self.outgoing.get(&drag).is_some_and(|o| o.dropped) {
            // not shown as running any more at once; the offer ends as it is dropped
            self.outgoing.remove(&drag);
            self.transfers.unsaved(drag, Unsaved::Cancelled);
            self.tell();
        }
        if let Some(incoming) = self.incoming.get(&drag) {
            // what is being saved ends, and cleans up
            incoming.offer.cancel();
        }
    }

    fn tell(&self) {
        (self.app)(FromFiles::Transfers(self.transfers.list().to_vec()));
    }

    fn set_problem(&mut self, problem: Option<String>) {
        if self.problem != problem {
            self.problem.clone_from(&problem);
            (self.app)(FromFiles::Problem(problem));
        }
    }
}

impl Saves {
    fn has_begun(&self) -> bool {
        self.begun
    }

    /// wait for the next one from now on, unless something is being saved
    fn rest(&mut self) {
        if self.running == 0 {
            self.idle = Some(Instant::now());
        }
    }
}

impl Reads {
    /// every file was read to its end
    fn is_whole(&self) -> bool {
        self.about
            .is_some_and(|about| self.whole.len() >= about.files)
    }
}

/// once they are there
async fn copies(mut copied: Copied) -> Result<Arc<Copies>, Unsaved> {
    let copies = copied.wait_for(Option::is_some).await;
    let copies = copies.ok().and_then(|copies| copies.clone());
    copies.unwrap_or(Err(Unsaved::Cancelled))
}

impl Incoming {
    fn is_saving(&self) -> bool {
        let early = self.early.as_ref();
        self.saves.running > 0 || early.is_some_and(|early| early.copied.borrow().is_none())
    }

    /// how many files and folders were chosen
    fn chosen(&self) -> (u32, u32) {
        chosen(&self.offer)
    }
}

fn chosen(offer: &IncomingOffer) -> (u32, u32) {
    let items = offer.entries(0..offer.summary().items);
    let folders = items.iter().filter(|item| item.folder).count() as u32;
    (items.len() as u32 - folders, folders)
}

/// Tells how the reading of a file has ended, once, and at the latest when it is dropped.
struct Report {
    drag: Drag,
    entry: u32,
    /// `None`: nobody wants to know, or it was told
    events: Option<Events>,
}

impl Report {
    fn send(&mut self, read: Read) {
        if let Some(events) = self.events.take() {
            let (drag, entry) = (self.drag, self.entry);
            events.transfer(Event::Read { drag, entry, read });
        }
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        self.send(Read::Partly);
    }
}

/// For the target, which reads on a thread that may wait.
fn contents(
    mut reader: EntryReader,
    mut report: Report,
    runtime: Handle,
    device: String,
) -> Contents {
    // an empty file is complete once it is open
    if reader.remaining() == 0 {
        report.send(Read::Whole);
    }
    Box::new(move |buffer| match runtime.block_on(reader.read(buffer)) {
        Ok(count) => {
            if reader.remaining() == 0 {
                report.send(Read::Whole);
            }
            Ok(count)
        }
        Err(e) => {
            let why = transfers::failed(&e, &device);
            report.send(Read::Failed(why.clone()));
            Err(why)
        }
    })
}

/// Returns how many files are missing.
async fn save_item(
    offer: Arc<IncomingOffer>,
    (item, path): (u32, PathBuf),
    system: Arc<dyn System>,
    all: AllShown,
) -> Result<u32, Error> {
    /// its progress is hidden when the saving ends, however it does
    struct Hide(AllShown, u32);
    impl Drop for Hide {
        fn drop(&mut self) {
            lock(&self.0).remove(&self.1);
        }
    }
    let _hide = Hide(all.clone(), item);
    let saving = offer.save_item(item, &path);
    tokio::pin!(saving);
    let mut is_shown = false;
    let saved = loop {
        tokio::select! {
            saved = &mut saving => break saved?,
            // until it is known where the placeholder is
            () = sleep(Duration::from_millis(20)), if !is_shown => {
                if let Some(placeholder) = offer.placeholder(item) {
                    is_shown = true;
                    let weak = Arc::downgrade(&offer);
                    // one item is not cancelled alone: they were dropped together
                    let cancel = Box::new(move || {
                        if let Some(offer) = weak.upgrade() {
                            offer.cancel();
                        }
                    });
                    if let Some(shown) = system.show_progress(&placeholder, cancel) {
                        lock(&all).insert(item, shown);
                    }
                }
            }
        }
    };
    Ok(u32::try_from(saved.missing.len()).unwrap_or(u32::MAX))
}

/// only plain inserts and removals happen while it is locked
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
