//! The side that has the files.

use crate::{
    lock,
    offer::{End, Error, State},
    pace::{Amount, CHUNK, ProgressWatch, RateLimit, Tally},
    session::Shared,
    source::{self, Found, LeftOut, ListError, Location, Reason, Source, Sources},
    wire::{self, code, read_array, varint},
};
use peer_link::quinn::{RecvStream, SendStream};
use std::{
    collections::{HashMap, hash_map},
    io::{self, Read},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    task::spawn_blocking,
    time::{sleep, timeout},
};

/// files that are read at the same time; the number of open files is limited
const PARALLEL: usize = 16;
/// Batches of new entries that may wait for the connection.
const BACKLOG: usize = 4;
/// A pull can overtake the message that the files were dropped, as it is another stream.
const OVERTAKING: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct OfferOptions {
    /// until the files have to be dropped
    pub expires: Duration,
    /// How long nothing may be pulled after that. The receiving program may ask its user
    /// something in between.
    pub idle: Duration,
    pub limit: RateLimit,
    /// The files were copied at this time, and not dragged. The peer is told so, and may pull
    /// them any number of times, as they can be pasted again.
    pub copied: Option<SystemTime>,
}

impl Default for OfferOptions {
    fn default() -> Self {
        Self {
            expires: Duration::from_secs(2 * 60),
            idle: Duration::from_secs(10 * 60),
            limit: RateLimit::default(),
            copied: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pull {
    Running,
    Finished,
}

pub(crate) struct Outgoing {
    id: u64,
    state: State,
    options: OfferOptions,
    sources: Mutex<Sources>,
    left_out: Mutex<Vec<LeftOut>>,
    dropped: watch::Sender<bool>,
    pulls: Mutex<HashMap<u32, Pull>>,
    /// how many of them are running
    running: watch::Sender<usize>,
    last_activity: Mutex<Instant>,
    /// what was offered, but could not be sent
    failed: Mutex<HashMap<u32, Reason>>,
    permits: Arc<Semaphore>,
    tally: Arc<Tally>,
}

/// Files that are offered to the peer. Dropping it cancels the offer.
pub struct OutgoingOffer(Arc<Outgoing>);

impl OutgoingOffer {
    pub(crate) async fn new(
        shared: Arc<Shared>,
        id: u64,
        paths: Vec<PathBuf>,
        options: OfferOptions,
    ) -> Result<Self, Error> {
        let looked = spawn_blocking(move || source::look_at_items(&paths)).await;
        let (items, left_out) = looked.map_err(io::Error::from)?;
        if items.is_empty() {
            return Err(Error::Nothing);
        }
        let offer = Arc::new(Outgoing {
            id,
            state: State::new(&shared.token),
            options,
            sources: Mutex::default(),
            left_out: Mutex::new(left_out),
            dropped: watch::Sender::new(false),
            pulls: Mutex::default(),
            running: watch::Sender::new(0),
            last_activity: Mutex::new(Instant::now()),
            failed: Mutex::default(),
            permits: Arc::new(Semaphore::new(PARALLEL)),
            tally: Arc::default(),
        });
        let first = offer.add(items);
        match lock(&shared.outgoing).entry(id) {
            hash_map::Entry::Occupied(_) => return Err(Error::SameId),
            hash_map::Entry::Vacant(vacant) => vacant.insert(offer.clone()),
        };
        let handle = Self(offer.clone());
        tokio::spawn(async move {
            offer.run(&shared, first).await;
            lock(&shared.outgoing).remove(&offer.id);
        });
        Ok(handle)
    }

    /// The receiver has dropped the files. `false` if the offer ended before.
    pub async fn dropped(&self) -> bool {
        let mut dropped = self.0.dropped.subscribe();
        let dropped = self.0.state.run(dropped.wait_for(|dropped| *dropped));
        let dropped = dropped.await;
        matches!(dropped, Ok(Ok(_)))
    }

    /// waits for the end
    pub async fn ended(&self) -> End {
        self.0.state.ended().await
    }

    pub fn cancel(&self) {
        self.0.state.end(End::Cancelled);
    }

    pub fn progress(&self) -> ProgressWatch {
        ProgressWatch::new(self.0.tally.clone(), self.0.state.token().clone())
    }

    /// how much was received, as the receiver confirmed for each file
    pub fn amount(&self) -> Amount {
        self.0.tally.total()
    }

    /// the items, as the numbers of files and of folders
    pub fn chosen(&self) -> (u32, u32) {
        let sources = lock(&self.0.sources);
        let items = (0..).map_while(|index| sources.get(index).filter(|s| s.item == index));
        items.fold((0, 0), |(files, folders), item| match item.folder {
            true => (files, folders + 1),
            false => (files + 1, folders),
        })
    }

    /// where an entry comes from, for showing [`Progress::current`](crate::Progress)
    pub fn path(&self, entry: u32) -> Option<PathBuf> {
        Some(lock(&self.0.sources).locate(entry)?.path())
    }

    /// What could not be offered or sent so far. Complete after the end.
    pub fn left_out(&self) -> Vec<LeftOut> {
        let mut left_out = lock(&self.0.left_out).clone();
        let sources = lock(&self.0.sources);
        for (entry, reason) in &*lock(&self.0.failed) {
            left_out.extend(sources.locate(*entry).map(|location| LeftOut {
                path: location.path(),
                reason: *reason,
            }));
        }
        left_out
    }
}

impl Drop for OutgoingOffer {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A pull that is being answered. Unless it is finished, the file can be pulled again.
struct Running {
    offer: Arc<Outgoing>,
    entry: u32,
    item: u32,
    moved: u64,
    finished: bool,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.finished {
            lock(&self.offer.pulls).insert(self.entry, Pull::Finished);
            lock(&self.offer.failed).remove(&self.entry);
            self.offer.tally.finished(self.item);
        } else {
            lock(&self.offer.pulls).remove(&self.entry);
            self.offer.tally.lost(self.item, self.moved);
        }
        *lock(&self.offer.last_activity) = Instant::now();
        self.offer.running.send_modify(|running| *running -= 1);
    }
}

impl Outgoing {
    /// returns what has to be sent about them
    fn add(&self, found: Vec<Found>) -> Vec<u8> {
        let mut sources = lock(&self.sources);
        let mut entries = Vec::with_capacity(found.len());
        for found in found {
            let source = &found.source;
            self.tally
                .announced(source.item, source.folder, source.size);
            sources.push(found.source);
            entries.push(found.entry);
        }
        wire::encode_entries(&entries)
    }

    async fn run(self: &Arc<Self>, shared: &Shared, first: Vec<u8>) {
        let opened = self.state.run(shared.connection.quic().open_bi()).await;
        let (mut send, recv) = match opened {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => {
                self.state.end(e);
                return;
            }
            Err(_) => return,
        };
        let end = tokio::select! {
            end = self.state.ended() => end,
            end = self.listen(recv) => self.state.end(end),
            end = self.expire() => self.state.end(end),
            end = self.announce(&mut send, first) => self.state.end(end),
        };
        log::debug!("offer {}: {end}", self.id);
        if end == End::Done {
            let _ = send.finish();
        } else {
            let _ = send.reset(varint(end.code()));
        }
    }

    /// what the receiver says
    async fn listen(&self, mut recv: RecvStream) -> End {
        loop {
            match read_array(&mut recv).await {
                Ok([wire::DROPPED]) => {
                    *lock(&self.last_activity) = Instant::now();
                    self.dropped.send_replace(true);
                }
                Ok([wire::DONE]) => {
                    // The last confirmations may still be on their way.
                    let mut running = self.running.subscribe();
                    let _ = timeout(OVERTAKING, running.wait_for(|count| *count == 0)).await;
                    return End::Done;
                }
                Ok(_) => return End::Protocol,
                Err(e) => return e.into(),
            }
        }
    }

    async fn expire(&self) -> End {
        loop {
            let allowed = if *self.dropped.borrow() {
                self.options.idle
            } else {
                self.options.expires
            };
            let remaining = match *self.running.borrow() {
                0 => allowed.saturating_sub(lock(&self.last_activity).elapsed()),
                _ => allowed,
            };
            if remaining.is_zero() {
                return End::Expired;
            }
            // looks again often enough to notice a drop
            sleep(remaining.min(Duration::from_secs(1))).await;
        }
    }

    /// Returns only if something goes wrong.
    async fn announce(self: &Arc<Self>, send: &mut SendStream, first: Vec<u8>) -> End {
        let mut message = Vec::with_capacity(first.len() + 32);
        message.push(self.options.copied.map_or(wire::OFFER, |_| wire::COPIED));
        message.extend(self.id.to_be_bytes());
        if let Some(copied) = self.options.copied {
            let age = SystemTime::now().duration_since(copied).unwrap_or_default();
            let age = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
            message.extend(age.to_be_bytes());
        }
        message.extend(first);
        message.push(wire::ITEMS_LISTED);
        if let Err(e) = send.write_all(&message).await {
            return e.into();
        }
        let (sender, mut batches) = mpsc::channel(BACKLOG);
        let offer = self.clone();
        let listing = spawn_blocking(move || offer.list(&sender));
        while let Some(batch) = batches.recv().await {
            if let Err(e) = send.write_all(&batch).await {
                return e.into();
            }
        }
        if !matches!(listing.await, Ok(Ok(()))) {
            return End::TooMany;
        }
        let left_out = lock(&self.left_out).len() as u32;
        let mut message = vec![wire::ALL_LISTED];
        message.extend(left_out.to_be_bytes());
        match send.write_all(&message).await {
            Ok(()) => std::future::pending().await,
            Err(e) => e.into(),
        }
    }

    fn list(&self, batches: &mpsc::Sender<Vec<u8>>) -> Result<(), ListError> {
        let (count, folders) = {
            let sources = lock(&self.sources);
            let mut folders = Vec::new();
            let mut count = 0;
            while let Some(source) = sources.get(count) {
                if source.folder {
                    folders.extend(sources.locate(count).map(|location| (count, location)));
                }
                count += 1;
            }
            (count, folders)
        };
        source::list(folders, count, |found, left_out| {
            lock(&self.left_out).extend(left_out);
            let batch = self.add(found);
            batch.is_empty() || batches.blocking_send(batch).is_ok()
        })
    }

    /// Answers a pull. Whatever is wrong with it, only its own stream is reset.
    pub(crate) async fn serve(
        self: Arc<Self>,
        entry: u32,
        mut send: SendStream,
        mut recv: RecvStream,
    ) {
        let code = match self.begin(entry).await {
            Ok((mut running, source, location)) => {
                let reading = spawn_blocking({
                    let offer = self.clone();
                    let handle = Handle::current();
                    move || {
                        let result =
                            offer.send_file(&handle, &source, &location, &mut send, &mut running);
                        (result, send, running)
                    }
                });
                let Ok((result, returned, mut running)) = reading.await else {
                    return;
                };
                send = returned;
                match result {
                    Ok(()) => match self.state.run(read_array(&mut recv)).await {
                        Ok(Ok([wire::RECEIVED])) => {
                            running.finished = true;
                            return;
                        }
                        Ok(Ok(_)) => code::PROTOCOL,
                        Ok(Err(_)) => code::CANCELLED,
                        Err(_) => self.state.reason().code(),
                    },
                    Err(code) => {
                        let reason = match code {
                            code::CHANGED => Some(Reason::Changed),
                            code::UNREADABLE => Some(Reason::Unreadable),
                            _ => None,
                        };
                        if let Some(reason) = reason {
                            lock(&self.failed).insert(entry, reason);
                        }
                        code
                    }
                }
            }
            Err(code) => code,
        };
        let _ = send.reset(varint(code));
        let _ = recv.stop(varint(code));
    }

    /// Checks that a file may be pulled, and waits for its turn.
    async fn begin(self: &Arc<Self>, entry: u32) -> Result<(Running, Source, Location), u32> {
        let mut dropped = self.dropped.subscribe();
        let dropped = timeout(OVERTAKING, dropped.wait_for(|dropped| *dropped));
        match self.state.run(dropped).await {
            Ok(Ok(Ok(_))) => {}
            Ok(_) => return Err(code::NOT_DROPPED),
            Err(_) => return Err(self.state.reason().code()),
        }
        let (source, location) = {
            let sources = lock(&self.sources);
            let source = sources.get(entry).filter(|source| !source.folder);
            let location = sources.locate(entry);
            source.cloned().zip(location).ok_or(code::NO_SUCH_FILE)?
        };
        match lock(&self.pulls).entry(entry) {
            hash_map::Entry::Occupied(mut last)
                if self.options.copied.is_some() && *last.get() == Pull::Finished =>
            {
                last.insert(Pull::Running);
            }
            hash_map::Entry::Occupied(_) => return Err(code::ALREADY_SENT),
            hash_map::Entry::Vacant(vacant) => {
                vacant.insert(Pull::Running);
            }
        };
        self.running.send_modify(|running| *running += 1);
        let mut running = Running {
            offer: self.clone(),
            entry,
            item: source.item,
            moved: 0,
            finished: false,
            permit: None,
        };
        let permit = self.permits.clone().acquire_owned();
        match self.state.run(permit).await {
            Ok(permit) => running.permit = permit.ok(),
            Err(_) => return Err(self.state.reason().code()),
        }
        self.tally.begun(entry);
        Ok((running, source, location))
    }

    /// Reading can block, so this has a thread of its own.
    fn send_file(
        &self,
        handle: &Handle,
        source: &Source,
        location: &Location,
        send: &mut SendStream,
        running: &mut Running,
    ) -> Result<(), u32> {
        let opened = location.open_file(source).map_err(|e| {
            log::debug!("could not open a file: {e}");
            code::UNREADABLE
        })?;
        let mut file = opened.ok_or(code::CHANGED)?;
        let mut remaining = source.size;
        let mut buffer = vec![0; CHUNK.min(usize::try_from(remaining).unwrap_or(CHUNK))];
        while remaining > 0 {
            let most = usize::try_from(remaining).map_or(buffer.len(), |r| r.min(buffer.len()));
            let count = match file.file.read(&mut buffer[..most]) {
                Ok(0) => return Err(code::CHANGED),
                Ok(count) => count,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(code::UNREADABLE),
            };
            let mut rest = &buffer[..count];
            while !rest.is_empty() {
                let (piece, later) = rest.split_at(rest.len().min(self.options.limit.piece()));
                rest = later;
                let sent = handle.block_on(self.state.run(async {
                    self.options.limit.wait(piece.len()).await;
                    send.write_all(piece).await
                }));
                match sent {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return Err(code::CANCELLED),
                    Err(_) => return Err(self.state.reason().code()),
                }
                running.moved += piece.len() as u64;
                self.tally.moved(source.item, piece.len() as u64);
            }
            remaining -= count as u64;
        }
        if !file.is_unchanged().unwrap_or(false) {
            return Err(code::CHANGED);
        }
        send.finish().map_err(|_| code::CANCELLED)
    }
}
