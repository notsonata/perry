//! The clipboard (ADR 0012): sends what is copied here to every device that wants it, and puts
//! in what comes from them.
//!
//! ```text
//! here   Read -> a message or an offer to every device -> until something else is copied
//! there  message: put in
//!        offer:   emptied -> listed -> copied to the disk -> put in
//!                                   -> too large: put in at once, copied when it is pasted
//! ```

use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use file_transfer::{End, IncomingOffer, OfferOptions, Session, Summary};
use lan_mouse_ipc::ClipboardStatus;
use peer_link::Fingerprint;
use tokio::{
    runtime::Handle,
    sync::watch,
    task::{JoinSet, spawn_blocking},
    time::sleep,
};

use super::{Copied, Engine, Event as Any, MAX_ITEMS, Report, chosen, contents, copies};
use crate::drag::{
    clip::{self, Content, Found, Later, Message, Put, TEXT_OF_SERVICE, Watcher},
    contents::{Listing, MAX_LISTED},
    early::{Copies, KEEP_COPIED, LIMIT, Store, sweep},
    system::{Item, Locate, Open, Unsaved},
    transfers,
};

/// More files and folders than this are only copied when they are pasted.
const MANY: u64 = 2000;
/// how long something that was copied can be pasted elsewhere
const OFFERED: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Copying that takes longer than this is shown.
const SLOW: Duration = Duration::from_secs(1);
/// After files were copied because they were pasted, until they are put in once more: the app
/// may still ask for the others.
const PASTED: Duration = Duration::from_secs(2);
/// The service sends the text by itself, and must not come after what has more than that.
const SERVICE: Duration = Duration::from_millis(500);
/// what the service sends in a second at least, in bytes
const SERVICE_RATE: u64 = 2_000_000;

/// starts to follow the clipboard; what happens is told to the argument
pub type Watch = Box<dyn Fn(Box<dyn Fn(clip::Event) + Send>) -> std::io::Result<Watcher> + Send>;

pub enum Event {
    Watched(clip::Event),
    /// what is in the files of the other device, or why that is not known
    Known {
        id: u64,
        result: Result<(Summary, Listing), Unsaved>,
    },
    /// copying them takes a while
    Slow {
        id: u64,
    },
    /// they are on the disk now, or not
    Fetched {
        id: u64,
        result: Result<Arc<Copies>, Unsaved>,
    },
    /// time to put them in
    Settled {
        id: u64,
    },
    /// their offer is over
    Gone {
        id: u64,
        end: End,
    },
}

/// what another device has said about itself
#[derive(Clone, Copy)]
struct Greeting {
    connection: usize,
    drags: bool,
    clips: bool,
}

#[derive(Default)]
pub struct Clips {
    watcher: Option<Watcher>,
    enabled: bool,
    greetings: HashMap<Fingerprint, Greeting>,
    own: Option<Own>,
    theirs: Option<Theirs>,
}

/// what was copied here last
struct Own {
    count: i64,
    id: u64,
    at: SystemTime,
    /// to whom it was sent, over which connection
    sent: HashMap<Fingerprint, usize>,
    /// Sending it, and offering it. That ends with this.
    tasks: JoinSet<()>,
}

/// what was copied on another device last
struct Theirs {
    id: u64,
    copied: SystemTime,
    files: Option<Files>,
}

struct Files {
    offer: Arc<IncomingOffer>,
    device: String,
    stage: Stage,
    /// once they are being copied to the disk
    fetched: Option<Copied>,
    /// in the window
    shown: bool,
}

enum Stage {
    /// the clipboard is being emptied
    Claiming,
    Listing,
    /// they are in the clipboard, but not here
    Later,
    Fetching {
        pasted: bool,
    },
    Fetched(Arc<Copies>),
    /// they are in the clipboard
    Done,
}

impl Drop for Files {
    /// What is being copied ends, and cleans up.
    fn drop(&mut self) {
        self.offer.cancel();
    }
}

impl Engine {
    pub(super) fn hello(&self) -> Vec<u8> {
        let (drags, clips) = (self.drags, self.clips.enabled);
        Message::Hello { drags, clips }.encode()
    }

    pub(super) fn clipboard(&mut self, status: ClipboardStatus) {
        use ClipboardStatus::{AccessDenied, Disabled, Enabled, Unsupported};
        let enabled = match status {
            Enabled | AccessDenied => true,
            Disabled | Unsupported => false,
        };
        if enabled == self.clips.enabled {
            return;
        }
        if enabled && self.clips.watcher.is_none() {
            let events = self.events.clone();
            let report = move |event| events.transfer(Any::Clip(Event::Watched(event)));
            match (self.options.watch)(Box::new(report)) {
                Ok(watcher) => self.clips.watcher = Some(watcher),
                Err(e) => return log::error!("the clipboard cannot be shared: {e}"),
            }
            if let Some(path) = self.options.copied_files.clone() {
                spawn_blocking(move || sweep(&path, KEEP_COPIED, SystemTime::now()));
            }
        }
        self.clips.enabled = enabled;
        if !enabled {
            self.clips.own = None;
            self.forget();
        }
        self.welcome();
    }

    /// Tell everyone what is welcome here, and whether somebody wants to have what is copied.
    pub(super) fn welcome(&mut self) {
        if let Some(links) = &self.links {
            links.set_hello(self.hello());
        }
        let wanted = !self.clip_peers().is_empty();
        if let Some(watcher) = &self.clips.watcher {
            watcher.watch(self.clips.enabled, wanted);
        }
    }

    /// who gets what is copied here
    fn clip_peers(&self) -> Vec<(Fingerprint, usize, Arc<Session>)> {
        let sessions = self.links.iter().flat_map(|links| links.sessions());
        let peers = sessions.filter(|(device, id, _)| {
            let greeting = self.clips.greetings.get(device);
            greeting.is_some_and(|greeting| greeting.connection == *id && greeting.clips)
        });
        peers
            .map(|(device, id, session)| (device, id, session.clone()))
            .collect()
    }

    /// Whether files can be dragged there. An earlier version does not say so.
    pub(super) fn takes_drags(&self, device: &str) -> bool {
        let device = device.parse().ok();
        let greeting = device.and_then(|device| self.clips.greetings.get(&device));
        greeting.is_none_or(|greeting| greeting.drags)
    }

    pub(super) fn message(
        &mut self,
        device: Fingerprint,
        connection: usize,
        message: file_transfer::Message,
    ) {
        let begun = message.begun;
        match Message::decode(&message.bytes) {
            None => log::debug!("an unknown message from {}", device.short()),
            Some(Message::Hello { drags, clips }) => {
                let greeting = Greeting {
                    connection,
                    drags,
                    clips,
                };
                self.clips.greetings.insert(device, greeting);
                self.welcome();
                if let Some(watcher) = self.clips.watcher.as_ref().filter(|_| clips) {
                    watcher.again();
                }
            }
            Some(Message::Copied { id, age, content }) => {
                let copied = begun.checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH);
                self.received(id, copied, content);
            }
            Some(Message::Emptied { id }) => {
                if self.is_clip(id) {
                    self.forget();
                    self.clear(id);
                }
            }
        }
    }

    pub(super) fn parted(&mut self, device: Fingerprint, connection: usize) {
        let greetings = &mut self.clips.greetings;
        if greetings
            .get(&device)
            .is_some_and(|greeting| greeting.connection == connection)
        {
            greetings.remove(&device);
            self.welcome();
        }
    }

    pub(super) fn end_clips(&mut self) {
        self.clips = Clips::default();
    }

    fn put(&self, id: u64, copied: Option<SystemTime>, put: Put) {
        if let Some(watcher) = &self.clips.watcher {
            watcher.put(id, copied, put);
        }
    }

    fn clear(&self, id: u64) {
        if let Some(watcher) = &self.clips.watcher {
            watcher.clear(id);
        }
    }

    pub(super) fn clip(&mut self, event: Event) {
        match event {
            Event::Watched(clip::Event::Read { count, at, found }) => self.copied(count, at, found),
            Event::Watched(clip::Event::Put { id, done }) => self.was_put(id, done),
            Event::Known { id, result } => self.known(id, result),
            Event::Slow { id } => {
                if self.is_fetching(id) {
                    self.show(id);
                    self.tell();
                }
            }
            Event::Fetched { id, result } => self.fetched(id, result),
            Event::Settled { id } => {
                if let Some(Stage::Fetched(copies)) = self.files(id).map(|files| &files.stage) {
                    let put = Put::Files(copies.paths().to_vec());
                    self.put(id, None, put);
                }
            }
            Event::Gone { id, end } => {
                let Some(files) = self.files(id) else {
                    return;
                };
                // what is being copied fails by itself, and says why
                if let Stage::Claiming | Stage::Listing | Stage::Later = files.stage {
                    log::info!("the files that were copied there are gone: {end:?}");
                    self.forget();
                    self.clear(id);
                }
            }
        }
    }

    // --- what is copied here ---

    fn copied(&mut self, count: i64, at: SystemTime, found: Found) {
        if !self.clips.enabled {
            return;
        }
        let peers = self.clip_peers();
        if self.clips.own.as_ref().is_none_or(|own| own.count != count) {
            let old = self.clips.own.take();
            self.forget();
            if let (Found::Empty, Some(old)) = (&found, old) {
                let message = Arc::new(Message::Emptied { id: old.id }.encode());
                for (device, connection, session) in &peers {
                    if old.sent.get(device) == Some(connection) {
                        let (session, message) = (session.clone(), message.clone());
                        tokio::spawn(async move { session.send(&message).await });
                    }
                }
            }
        }
        let sending = match found {
            Found::Empty | Found::Nothing => return,
            Found::Content(content) => Sending::Content(Arc::new(content)),
            Found::Files(paths) if paths.len() > MAX_ITEMS => {
                return log::warn!("too many files were copied for sharing them");
            }
            Found::Files(paths) => Sending::Files(paths),
        };
        let own = self.clips.own.get_or_insert_with(|| Own {
            count,
            id: RandomState::new().hash_one(count),
            at,
            sent: HashMap::new(),
            tasks: JoinSet::new(),
        });
        for (device, connection, session) in peers {
            if own.sent.insert(device, connection) == Some(connection) {
                continue;
            }
            let name = device.short();
            let (id, at) = (own.id, own.at);
            match &sending {
                Sending::Content(content) => {
                    log::info!("sending what was copied to {name}");
                    own.tasks.spawn(send(session, id, at, content.clone()));
                }
                Sending::Files(paths) => {
                    log::info!("{} item(s) that were copied go to {name}", paths.len());
                    let options = OfferOptions {
                        expires: OFFERED,
                        idle: OFFERED,
                        limit: self.options.limit.clone(),
                        copied: Some(at),
                    };
                    own.tasks.spawn(offer(session, id, paths.clone(), options));
                }
            }
        }
    }

    // --- what is copied elsewhere ---

    fn files(&mut self, id: u64) -> Option<&mut Files> {
        let theirs = self.clips.theirs.as_mut()?;
        theirs.files.as_mut().filter(|_| theirs.id == id)
    }

    /// What was copied elsewhere is not the last thing any more. Copying it ends.
    fn forget(&mut self) {
        let theirs = self.clips.theirs.take();
        if theirs.is_some_and(|theirs| self.transfers.unsaved(theirs.id, Unsaved::Cancelled)) {
            self.tell();
        }
    }

    fn is_fetching(&mut self, id: u64) -> bool {
        let files = self.files(id);
        files.is_some_and(|files| matches!(files.stage, Stage::Fetching { .. }))
    }

    /// whether these files are from the clipboard, and not dragged
    pub(super) fn is_clip(&self, id: u64) -> bool {
        self.clips.theirs.as_ref().is_some_and(|t| t.id == id)
    }

    /// Whether something else was copied after that. The clipboard itself knows what was
    /// copied here.
    fn is_old(&self, id: u64, copied: SystemTime) -> bool {
        let theirs = self.clips.theirs.as_ref();
        theirs.is_some_and(|theirs| theirs.id != id && theirs.copied > copied)
    }

    fn received(&mut self, id: u64, copied: SystemTime, content: Content) {
        // the same comes again after the connection was lost
        if !self.clips.enabled || self.is_clip(id) || self.is_old(id, copied) {
            return;
        }
        log::info!("received what was copied elsewhere");
        self.forget();
        let files = None;
        self.clips.theirs = Some(Theirs { id, copied, files });
        self.put(id, Some(copied), Put::Content(content));
    }

    pub(super) fn clip_offered(&mut self, offer: IncomingOffer, copied: SystemTime) {
        let id = offer.id();
        let is_here = self
            .files(id)
            .is_some_and(|files| matches!(files.stage, Stage::Fetched(_) | Stage::Done));
        let is_possible = self.clips.enabled && self.options.copied_files.is_some();
        if !is_possible || is_here || self.is_old(id, copied) {
            return offer.refuse();
        }
        if offer.summary().items as usize > MAX_ITEMS {
            log::warn!("too many files were copied on the other device");
            return offer.refuse();
        }
        log::info!("{} item(s) were copied elsewhere", offer.summary().items);
        let device = self.names.of(&offer.fingerprint().to_string());
        let offer = Arc::new(offer);
        tokio::spawn({
            let (offer, events) = (offer.clone(), self.events.clone());
            async move {
                let mut watch = offer.progress();
                while let Some(progress) = watch.next().await {
                    let percent = transfers::percent(progress.total);
                    events.transfer(Any::Progress { drag: id, percent });
                }
                let end = offer.ended().await;
                events.transfer(Any::Clip(Event::Gone { id, end }));
            }
        });
        let files = Some(Files {
            offer,
            device,
            stage: Stage::Claiming,
            fetched: None,
            shown: false,
        });
        self.forget();
        self.clips.theirs = Some(Theirs { id, copied, files });
        self.put(id, Some(copied), Put::Nothing);
    }

    fn was_put(&mut self, id: u64, done: bool) {
        if !done {
            // Something else was copied. The files are not needed, and go if they are here.
            if self.is_clip(id) {
                self.forget();
                log::info!("what was copied elsewhere is not needed any more");
            }
            return;
        }
        let events = self.events.clone();
        let Some(files) = self.files(id) else {
            return;
        };
        let (offer, device) = (files.offer.clone(), files.device.clone());
        match &files.stage {
            Stage::Claiming => {
                files.stage = Stage::Listing;
                tokio::spawn(async move {
                    let result = match offer.complete().await {
                        Ok(summary) => Ok((summary, Listing::new(&offer.entries(0..u32::MAX)))),
                        Err(e) => Err(transfers::failed(&e, &device)),
                    };
                    events.transfer(Any::Clip(Event::Known { id, result }));
                });
            }
            Stage::Fetched(copies) => {
                log::info!("the files can be pasted");
                copies.keep();
                files.stage = Stage::Done;
            }
            Stage::Listing | Stage::Later | Stage::Fetching { .. } | Stage::Done => {}
        }
    }

    fn known(&mut self, id: u64, result: Result<(Summary, Listing), Unsaved>) {
        let Some(files) = self.files(id) else {
            return;
        };
        let (summary, listing) = match result {
            Ok(known) => known,
            Err(why) => return self.not_fetched(id, why),
        };
        let count = summary.files + summary.folders;
        if summary.bytes <= LIMIT && count <= MANY {
            return self.fetch(id, false);
        }
        if count > MAX_LISTED as u64 {
            let why = transfers::ended(&End::TooMany, &files.device);
            return self.not_fetched(id, why);
        }
        log::info!("the files are only copied when they are pasted");
        files.stage = Stage::Later;
        let items = files.offer.entries(0..summary.items).into_iter();
        let items = items.map(|entry| Item {
            name: entry.name,
            folder: entry.folder,
        });
        let items = items.collect();
        self.put(id, None, Put::Later(Later { id, items, listing }));
    }

    /// Copy them to the disk; `pasted`: somebody waits for them.
    fn fetch(&mut self, id: u64, pasted: bool) {
        let (events, path) = (self.events.clone(), self.options.copied_files.clone());
        let (Some(files), Some(path)) = (self.files(id), path) else {
            return;
        };
        files.stage = Stage::Fetching { pasted };
        let (tell, fetched) = watch::channel(None);
        files.fetched = Some(fetched);
        let (offer, device) = (files.offer.clone(), files.device.clone());
        let store = Store {
            path,
            keep: KEEP_COPIED,
            limit: u64::MAX,
        };
        tokio::spawn(async move {
            let making = Copies::make(offer.clone(), store, &device, |_| {});
            tokio::pin!(making);
            let result = tokio::select! {
                result = &mut making => result,
                () = sleep(SLOW) => {
                    events.transfer(Any::Clip(Event::Slow { id }));
                    making.await
                }
            };
            let result = result.map(Arc::new);
            tell.send_replace(Some(result.clone()));
            let is_here = result.is_ok();
            events.transfer(Any::Clip(Event::Fetched { id, result }));
            if is_here {
                offer.done().await;
            }
        });
    }

    fn fetched(&mut self, id: u64, result: Result<Arc<Copies>, Unsaved>) {
        let events = self.events.clone();
        let Some(files) = self.files(id) else {
            return;
        };
        let copies = match result {
            Ok(copies) => copies,
            Err(why) => return self.not_fetched(id, why),
        };
        let pasted = matches!(files.stage, Stage::Fetching { pasted: true });
        let missing = copies.missing;
        files.stage = Stage::Fetched(copies);
        if missing > 0 {
            self.show(id);
        }
        if self.transfers.copied(id, missing) {
            self.tell();
        }
        let settled = Event::Settled { id };
        if !pasted {
            return self.clip(settled);
        }
        tokio::spawn(async move {
            sleep(PASTED).await;
            events.transfer(Any::Clip(settled));
        });
    }

    fn not_fetched(&mut self, id: u64, why: Unsaved) {
        if let Unsaved::Failed(_) = why {
            log::warn!("the files that were copied elsewhere cannot be pasted");
            self.show(id);
        }
        if self.transfers.unsaved(id, why) {
            self.tell();
        }
        self.forget();
        self.clear(id);
    }

    /// in the window
    fn show(&mut self, id: u64) {
        let Some(files) = self.files(id) else {
            return;
        };
        if !std::mem::replace(&mut files.shown, true) {
            let (device, chosen) = (files.device.clone(), chosen(&files.offer));
            self.transfers.start(id, device, true, chosen);
        }
    }

    // --- pasting what is not here yet ---

    /// The app needs them on the disk.
    pub(super) fn locate_clip(&mut self, locate: Locate) {
        let Locate { drag, item, done } = locate;
        if let Some(Stage::Later) = self.files(drag).map(|files| &files.stage) {
            log::info!("the files are pasted, so they are copied now");
            self.fetch(drag, true);
        }
        let Some(fetched) = self.files(drag).and_then(|files| files.fetched.clone()) else {
            return done(None);
        };
        tokio::spawn(async move {
            let copies = copies(fetched).await.ok();
            done(copies.and_then(|copies| copies.path(item).map(Path::to_owned)));
        });
    }

    /// The app reads them itself, any number of times, and shows how far it is.
    pub(super) fn open_clip(&mut self, open: Open) {
        let Open { drag, entry, done } = open;
        let Some(files) = self.files(drag) else {
            return done(Err(Unsaved::Cancelled));
        };
        let (offer, device) = (files.offer.clone(), files.device.clone());
        offer.dropped();
        let report = Report {
            drag,
            entry,
            events: None,
        };
        tokio::spawn(async move {
            let opened = offer.open(entry).await;
            done(match opened {
                Ok(reader) => Ok(contents(reader, report, Handle::current(), device)),
                Err(e) => Err(transfers::failed(&e, &device)),
            });
        });
    }

    pub(super) fn cancel_clip(&mut self, id: u64) {
        if let Some(files) = self.files(id) {
            // what is being copied ends, and cleans up
            files.offer.cancel();
        }
    }
}

enum Sending {
    Content(Arc<Content>),
    Files(Vec<PathBuf>),
}

async fn send(session: Arc<Session>, id: u64, at: SystemTime, content: Arc<Content>) {
    let age = || at.elapsed().unwrap_or_default();
    let text = content.text.as_ref().map(|text| text.len());
    if let Some(size) = text.filter(|size| *size <= TEXT_OF_SERVICE) {
        let service = SERVICE + Duration::from_micros(size as u64 * 1_000_000 / SERVICE_RATE);
        sleep(service.saturating_sub(age())).await;
    }
    let content = Arc::unwrap_or_clone(content);
    let age = age();
    let message = Message::Copied { id, age, content }.encode();
    if let Err(e) = session.send(&message).await {
        log::warn!("what was copied did not arrive: {e}");
    }
}

/// until it is over
async fn offer(session: Arc<Session>, id: u64, paths: Vec<PathBuf>, options: OfferOptions) {
    match session.offer_as(id, paths, options).await {
        Ok(offer) => {
            let end = offer.ended().await;
            log::debug!("the offer of what was copied is over: {end:?}");
        }
        Err(e) => log::warn!("the files that were copied cannot be offered: {e}"),
    }
}
