//! The side that gets the files.

use crate::{
    lock,
    manifest::{Entry, Manifest, Summary},
    offer::{End, Error, State},
    pace::{Amount, CHUNK, ProgressWatch, RateLimit, Tally},
    session::Shared,
    staging::{Claim, NewFile, Place},
    system,
    wire::{self, Listing, ReadError, code, read_listing, varint},
};
use peer_link::{
    Fingerprint,
    quinn::{RecvStream, SendStream},
};
use std::{
    collections::HashMap,
    future::Future,
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    runtime::Handle,
    sync::{Semaphore, mpsc, watch},
    task::{JoinError, JoinSet, spawn_blocking},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

/// files that are pulled at the same time when they are written to disk
const PARALLEL: usize = 16;
/// until the items of a new offer have to be known
const LISTING: Duration = Duration::from_secs(30);
/// for the last message to arrive
const FAREWELL: Duration = Duration::from_secs(2);

/// a file, and whether it arrived
type Pulled = (u32, Result<(), Error>);

struct Incoming {
    shared: Arc<Shared>,
    id: u64,
    /// see [`IncomingOffer::copied`]
    age: Option<(Duration, SystemTime)>,
    state: State,
    manifest: Mutex<Manifest>,
    summary: watch::Sender<Summary>,
    dropped: watch::Sender<bool>,
    /// the peer knows about the end
    closed: watch::Sender<bool>,
    permits: Arc<Semaphore>,
    tally: Arc<Tally>,
    limit: Mutex<RateLimit>,
    /// of the items that are or were being saved
    placeholders: Mutex<HashMap<u32, PathBuf>>,
}

/// Files that the peer offers. Nothing but their names is here until they are pulled.
/// Dropping it cancels the offer.
pub struct IncomingOffer(Arc<Incoming>);

/// what became of an item that was to be saved
#[derive(Debug)]
pub struct Saved {
    pub item: u32,
    pub result: Result<SavedItem, Error>,
}

#[derive(Debug)]
pub struct SavedItem {
    /// where it is now, which may be another name than the one that was asked for
    pub path: PathBuf,
    /// Files of a folder that could not be sent, as names from the item on. Everything else
    /// in the folder is complete.
    pub missing: Vec<Vec<String>>,
}

/// Runs an offer from after its greeting to its end.
pub(crate) async fn run(
    shared: Arc<Shared>,
    (id, age): (u64, Option<(Duration, SystemTime)>),
    offers: mpsc::Sender<IncomingOffer>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let offer = Arc::new(Incoming {
        state: State::new(&shared.token),
        shared,
        id,
        age,
        manifest: Mutex::default(),
        summary: watch::Sender::new(Summary::default()),
        dropped: watch::Sender::new(false),
        closed: watch::Sender::new(false),
        permits: Arc::new(Semaphore::new(PARALLEL)),
        tally: Arc::default(),
        limit: Mutex::default(),
        placeholders: Mutex::default(),
    });
    let end = tokio::select! {
        end = offer.state.ended() => end,
        end = offer.listen(&mut recv, offers) => offer.state.end(end),
        end = offer.talk(&mut send) => offer.state.end(end),
    };
    log::debug!("offer {id} of {}: {end}", offer.device());
    if end == End::Done {
        let said = send.write_all(&[wire::DONE]).await.is_ok() && send.finish().is_ok();
        if said {
            // until it has arrived
            let _ = timeout(FAREWELL, send.stopped()).await;
        }
    } else {
        let _ = send.reset(varint(end.code()));
    }
    let _ = recv.stop(varint(end.code()));
    offer.closed.send_replace(true);
}

impl Incoming {
    fn device(&self) -> String {
        self.shared.connection.fingerprint().short()
    }

    /// what the sender says
    async fn listen(
        self: &Arc<Self>,
        recv: &mut RecvStream,
        offers: mpsc::Sender<IncomingOffer>,
    ) -> End {
        let items = timeout(LISTING, async {
            while self.listing(recv).await? {}
            Ok::<_, End>(())
        });
        match items.await {
            Ok(Ok(())) => {}
            Ok(Err(end)) => return end,
            Err(_) => return End::Protocol,
        }
        if let Err(e) = offers.try_send(IncomingOffer(self.clone())) {
            // before the offer is dropped, which would be another reason
            let end = self.state.end(End::Busy);
            drop(e);
            return end;
        }
        loop {
            if let Err(end) = self.listing(recv).await {
                return end;
            }
        }
    }

    /// Takes one message. Returns false after the one that says that all items were listed.
    async fn listing(&self, recv: &mut RecvStream) -> Result<bool, End> {
        let listing = read_listing(recv).await?;
        let mut manifest = lock(&self.manifest);
        let mut more = true;
        let result = match listing {
            Listing::Entries(entries) => entries.into_iter().try_for_each(|entry| {
                let entry = manifest.add(entry)?;
                self.tally.announced(entry.item, entry.folder, entry.size);
                Ok(())
            }),
            Listing::ItemsListed => {
                more = false;
                manifest.items_listed()
            }
            Listing::AllListed { left_out } => manifest.all_listed(left_out),
        };
        self.summary.send_replace(manifest.summary());
        result.map(|()| more).map_err(|e| ReadError::from(e).into())
    }

    /// Tells the sender that the files were dropped. Returns only if that fails.
    async fn talk(&self, send: &mut SendStream) -> End {
        let mut dropped = self.dropped.subscribe();
        // cannot fail, as the sender lives as long as this
        let _ = dropped.wait_for(|dropped| *dropped).await;
        match send.write_all(&[wire::DROPPED]).await {
            Ok(()) => std::future::pending().await,
            Err(e) => e.into(),
        }
    }

    /// `future`, unless it is cancelled before. `token` ends with the offer at the latest.
    async fn run<T>(
        &self,
        token: &CancellationToken,
        future: impl Future<Output = T>,
    ) -> Result<T, Error> {
        tokio::select! {
            biased;
            result = future => Ok(result),
            () = token.cancelled() => Err(self.state.reason().into()),
        }
    }

    async fn open(
        self: &Arc<Self>,
        index: u32,
        token: CancellationToken,
    ) -> Result<EntryReader, Error> {
        if token.is_cancelled() {
            return Err(self.state.reason().into());
        }
        if !*self.dropped.borrow() {
            return Err(Error::NotDropped);
        }
        let (item, size) = match lock(&self.manifest).get(index) {
            Some(entry) if !entry.folder => (entry.item, entry.size),
            _ => return Err(Error::NoSuchFile),
        };
        let opened = self.run(&token, self.shared.connection.quic().open_bi());
        let (send, recv) = opened.await?.map_err(|e| self.state.end(e))?;
        self.tally.begun(index);
        let mut reader = EntryReader {
            offer: self.clone(),
            token,
            send,
            recv,
            item,
            size,
            remaining: size,
            complete: false,
            broken: false,
        };
        let mut request = vec![wire::PULL];
        request.extend(self.id.to_be_bytes());
        request.extend(index.to_be_bytes());
        // If this fails, reading says why.
        let _ = reader.send.write_all(&request).await;
        if size == 0 {
            reader.finish().await?;
        }
        Ok(reader)
    }

    fn pull_error(&self, e: ReadError) -> Error {
        match e {
            ReadError::Reset(code::CHANGED) => Error::Changed,
            ReadError::Reset(code::UNREADABLE) => Error::Unreadable,
            ReadError::Reset(code::ALREADY_SENT) => Error::AlreadySent,
            ReadError::Reset(code::NO_SUCH_FILE) => Error::NoSuchFile,
            ReadError::Reset(code::NOT_DROPPED) => Error::NotDropped,
            // the sender says so on the stream of the offer, too
            ReadError::Reset(_) => Error::Ended(e.into()),
            ReadError::Malformed | ReadError::ConnectionLost(_) => self.state.end(e).into(),
        }
    }
}

/// The contents of one file, in order. Nothing is sent faster than it is read, apart from
/// a few MB.
///
/// If it is dropped before the end, the file can be opened again.
pub struct EntryReader {
    offer: Arc<Incoming>,
    token: CancellationToken,
    send: SendStream,
    recv: RecvStream,
    item: u32,
    size: u64,
    remaining: u64,
    complete: bool,
    broken: bool,
}

impl EntryReader {
    /// What is still to be read. The size is certain: either as much arrives, or an error.
    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    /// Returns how much was read; 0 at the end. The last bytes are only returned after the
    /// sender has confirmed that the file did not change, so who has read all of it without
    /// an error has a complete file.
    ///
    /// If the future is dropped, the file cannot be read any further.
    pub async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
        if buffer.is_empty() || self.complete {
            return Ok(0);
        }
        if std::mem::replace(&mut self.broken, true) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
        }
        let most = usize::try_from(self.remaining).map_or(buffer.len(), |r| r.min(buffer.len()));
        let limit = lock(&self.offer.limit).clone();
        let most = most.min(limit.piece());
        let reading = self.recv.read(&mut buffer[..most]);
        let count = match self.offer.run(&self.token, reading).await? {
            Ok(Some(count)) => count,
            // less than announced
            Ok(None) => return Err(self.offer.pull_error(ReadError::Malformed)),
            Err(e) => return Err(self.offer.pull_error(e.into())),
        };
        self.remaining -= count as u64;
        self.offer.tally.moved(self.item, count as u64);
        self.offer.run(&self.token, limit.wait(count)).await?;
        if self.remaining == 0 {
            self.finish().await?;
        }
        self.broken = false;
        Ok(count)
    }

    /// as much as fits, or the rest
    async fn fill(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
        let mut filled = 0;
        while filled < buffer.len() && !self.complete {
            filled += self.read(&mut buffer[filled..]).await?;
        }
        Ok(filled)
    }

    /// all has been read, and nothing more may come
    async fn finish(&mut self) -> Result<(), Error> {
        let mut more = [0];
        match self
            .offer
            .run(&self.token, self.recv.read(&mut more))
            .await?
        {
            Ok(None) => {}
            Ok(Some(_)) => return Err(self.offer.pull_error(ReadError::Malformed)),
            Err(e) => return Err(self.offer.pull_error(e.into())),
        }
        // If this does not arrive, the sender only does not know that it worked.
        if self.send.write_all(&[wire::RECEIVED]).await.is_ok() {
            let _ = self.send.finish();
        }
        self.offer.tally.finished(self.item);
        self.complete = true;
        Ok(())
    }

    /// For programs that can only wait. `handle` is the runtime of the session, and the
    /// reader must not be used on one of its own threads.
    pub fn into_blocking(self, handle: Handle) -> BlockingReader {
        BlockingReader {
            reader: self,
            handle,
        }
    }
}

impl Drop for EntryReader {
    fn drop(&mut self) {
        if !self.complete {
            // and the other direction stops by itself
            let _ = self.send.reset(varint(code::CANCELLED));
            self.offer.tally.lost(self.item, self.size - self.remaining);
        }
    }
}

/// see [`EntryReader::into_blocking`]
pub struct BlockingReader {
    reader: EntryReader,
    handle: Handle,
}

impl BlockingReader {
    pub fn remaining(&self) -> u64 {
        self.reader.remaining()
    }
}

/// Errors contain an [`Error`].
impl io::Read for BlockingReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.handle.block_on(self.reader.read(buffer));
        read.map_err(io::Error::other)
    }
}

impl IncomingOffer {
    /// the device that offers
    pub fn fingerprint(&self) -> Fingerprint {
        self.0.shared.connection.fingerprint()
    }

    /// as chosen by the sender, see [`Session::offer_as`](crate::Session::offer_as)
    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// When the files were copied, for an offer with [`OfferOptions::copied`], by the clock of
    /// this device.
    ///
    /// [`OfferOptions::copied`]: crate::OfferOptions::copied
    pub fn copied(&self) -> Option<SystemTime> {
        let (age, begun) = self.0.age?;
        Some(begun.checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH))
    }

    /// How much it is. The number of items is final, and the rest if it is complete.
    pub fn summary(&self) -> Summary {
        *self.0.summary.borrow()
    }

    /// changes while the sender still reads folders
    pub fn watch_summary(&self) -> watch::Receiver<Summary> {
        self.0.summary.subscribe()
    }

    /// Waits until everything is listed.
    pub async fn complete(&self) -> Result<Summary, Error> {
        let mut summary = self.0.summary.subscribe();
        let complete = self.0.state.run(summary.wait_for(|s| s.complete)).await?;
        complete
            .map(|summary| *summary)
            .map_err(|_| self.0.state.reason().into())
    }

    /// The entries that are known so far; the first [`Summary::items`] are the items.
    pub fn entries(&self, range: Range<u32>) -> Vec<Entry> {
        let manifest = lock(&self.0.manifest);
        let entries = manifest.entries();
        let end = entries.len().min(range.end as usize);
        let start = end.min(range.start as usize);
        entries[start..end].to_vec()
    }

    /// The names from the item to the entry. Safe to be used as a path.
    pub fn path(&self, entry: u32) -> Vec<String> {
        lock(&self.0.manifest).path(entry)
    }

    /// Where an item appears while it is being saved, for showing the progress there. Known
    /// from soon after the call that saves it.
    pub fn placeholder(&self, item: u32) -> Option<PathBuf> {
        lock(&self.0.placeholders).get(&item).cloned()
    }

    pub fn progress(&self) -> ProgressWatch {
        ProgressWatch::new(self.0.tally.clone(), self.0.state.token().clone())
    }

    pub fn amount(&self) -> Amount {
        self.0.tally.total()
    }

    /// For what is read from now on, in addition to the limit of the sender. Takes longer
    /// to work than that one, because more is on its way.
    pub fn set_limit(&self, limit: RateLimit) {
        *lock(&self.0.limit) = limit;
    }

    /// The user has dropped the files, so contents may be pulled. Before that, the sender
    /// does not give any. The methods that save something do this by themselves.
    pub fn dropped(&self) {
        self.0.dropped.send_replace(true);
    }

    /// Begins to read a file. Several can be read at the same time.
    pub async fn open(&self, entry: u32) -> Result<EntryReader, Error> {
        self.0.open(entry, self.0.state.token().clone()).await
    }

    /// Ends the offer, as nothing more is needed, and waits until the sender knows.
    pub async fn done(&self) -> End {
        let end = self.0.state.end(End::Done);
        let mut closed = self.0.closed.subscribe();
        let _ = closed.wait_for(|closed| *closed).await;
        end
    }

    pub fn refuse(&self) {
        self.0.state.end(End::Refused);
    }

    pub fn cancel(&self) {
        self.0.state.end(End::Cancelled);
    }

    /// Ends the offer, as the files could not be saved here.
    pub fn fail(&self) {
        self.0.state.end(End::Failed);
    }

    pub async fn ended(&self) -> End {
        self.0.state.ended().await
    }

    /// Writes one item to a path that was chosen by this computer.
    ///
    /// An empty file or folder with that name appears at once. The contents are collected
    /// in a hidden folder next to it, and take its place when they are complete. If the name
    /// is taken, or somebody changes the placeholder meanwhile, the item gets another name
    /// (see [`SavedItem::path`]).
    ///
    /// After an error, or if the future is dropped, nothing is left. After a crash, an empty
    /// placeholder and the hidden folder are, until [`clean_up`](crate::clean_up).
    pub async fn save_item(&self, item: u32, path: &Path) -> Result<SavedItem, Error> {
        let path = std::path::absolute(path)?;
        let invalid = || Error::from(io::Error::from(io::ErrorKind::InvalidInput));
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(invalid());
        };
        let name = name.to_str().ok_or_else(invalid)?.to_owned();
        let mut saved = self.save(folder, vec![(item, Some(name))]).await?;
        saved.pop().ok_or(Error::NoSuchFile)?.result
    }

    /// Writes all items into a folder, under their own names, and ends the offer.
    ///
    /// `accept` gets what is known about the offer so far, and the free space in bytes. If
    /// it returns false, the offer is refused. If there is not enough space, nothing is begun,
    /// and the offer stays open. Each item is handled as in
    /// [`Self::save_item`], so if the transfer breaks, the items that were complete stay,
    /// and nothing of the others.
    pub async fn save_into(
        &self,
        folder: &Path,
        accept: impl FnOnce(&Summary, u64) -> bool,
    ) -> Result<Vec<Saved>, Error> {
        let free = blocking({
            let folder = folder.to_owned();
            move || system::free_space(&folder)
        })
        .await?;
        let summary = self.summary();
        if !accept(&summary, free) {
            return Err(self.0.state.end(End::Refused).into());
        }
        let items = (0..summary.items).map(|item| (item, None)).collect();
        let saved = self.save(folder, items).await?;
        let failed = saved.iter().any(|saved| {
            let error = saved.result.as_ref().err();
            error.is_some_and(|e| !e.is_about_source())
        });
        if failed {
            // if it was not over before
            self.0.state.end(End::Failed);
        } else {
            self.done().await;
        }
        Ok(saved)
    }

    /// Items without a name get their own.
    async fn save(
        &self,
        folder: &Path,
        items: Vec<(u32, Option<String>)>,
    ) -> Result<Vec<Saved>, Error> {
        let offer = &self.0;
        let mut wanted = Vec::with_capacity(items.len());
        for (item, name) in items {
            let manifest = lock(&offer.manifest);
            let entry = manifest.get(item).filter(|entry| entry.parent.is_none());
            let entry = entry.ok_or(Error::NoSuchFile)?.clone();
            wanted.push((item, name.unwrap_or_else(|| entry.name.clone()), entry));
        }
        if offer.state.token().is_cancelled() {
            return Err(offer.state.reason().into());
        }
        let needed: u64 = wanted.iter().map(|(item, ..)| offer.needed(*item)).sum();
        // Ends with this future, also if it is dropped. What is then still running notices
        // it, and the last one cleans up.
        let token = offer.state.token().child_token();
        let _cancel = token.clone().drop_guard();

        let (place, claims) = blocking({
            let folder = folder.to_owned();
            let token = token.clone();
            move || {
                check_space(&folder, needed)?;
                let place = Place::open(&folder)?;
                let mut claims = Vec::with_capacity(wanted.len());
                for (item, name, entry) in wanted {
                    if token.is_cancelled() {
                        break;
                    }
                    claims.push((item, place.claim(item, &name, entry.folder), entry));
                }
                Ok::<_, Error>((place, claims))
            }
        })
        .await?;
        for (item, claim, _) in &claims {
            if let Ok(claim) = claim {
                lock(&offer.placeholders).insert(*item, claim.path());
            }
        }
        self.dropped();

        let mut tasks = JoinSet::new();
        let mut saved = Vec::with_capacity(claims.len());
        for (item, claim, entry) in claims {
            match claim {
                Ok(claim) => {
                    let saving = offer.clone().save_claimed(
                        item,
                        Arc::new(claim),
                        entry,
                        token.child_token(),
                        folder.to_owned(),
                    );
                    tasks.spawn(async move {
                        let result = saving.await;
                        Saved { item, result }
                    });
                }
                Err(e) => saved.push(Saved {
                    item,
                    result: Err(e.into()),
                }),
            }
        }
        while let Some(task) = tasks.join_next().await {
            saved.push(task.map_err(io::Error::from)?);
        }
        saved.sort_by_key(|saved| saved.item);
        // removes the temporary folder
        blocking(move || {
            drop(place);
            io::Result::Ok(())
        })
        .await?;
        Ok(saved)
    }
}

impl Drop for IncomingOffer {
    fn drop(&mut self) {
        self.cancel();
    }
}

async fn blocking<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, Error>
where
    T: Send + 'static,
    E: Into<Error> + Send + 'static,
{
    let result = spawn_blocking(work).await.map_err(io::Error::from)?;
    result.map_err(Into::into)
}

fn check_space(folder: &Path, needed: u64) -> Result<(), Error> {
    let free = system::free_space(folder)?;
    if needed > free {
        return Err(Error::NoSpace { needed, free });
    }
    Ok(())
}

impl Incoming {
    /// as far as it is known
    fn needed(&self, item: u32) -> u64 {
        let amount = self.tally.item(item);
        amount.total_bytes.saturating_sub(amount.bytes)
    }

    async fn save_claimed(
        self: Arc<Self>,
        item: u32,
        claim: Arc<Claim>,
        entry: Entry,
        token: CancellationToken,
        folder: PathBuf,
    ) -> Result<SavedItem, Error> {
        let _cancel = token.clone().drop_guard();
        let filled = if entry.folder {
            self.save_folder(item, &claim, &entry, &token, folder).await
        } else {
            let new = new_file(&entry, Vec::new());
            let pulled = self.clone().pull(item, claim.clone(), new, token.clone());
            pulled.await.map(|()| Vec::new())
        };
        blocking(move || {
            let missing = filled?;
            let path = claim.finish()?;
            Ok::<_, Error>(SavedItem { path, missing })
        })
        .await
    }

    /// Returns what is missing. Nothing is running any more when it returns.
    async fn save_folder(
        self: &Arc<Self>,
        item: u32,
        claim: &Arc<Claim>,
        entry: &Entry,
        token: &CancellationToken,
        folder: PathBuf,
    ) -> Result<Vec<Vec<String>>, Error> {
        let mut pulls = JoinSet::new();
        let mut missing = Vec::new();
        let result = self
            .fill_folder(item, claim, entry, token, folder, &mut pulls, &mut missing)
            .await;
        if result.is_err() {
            token.cancel();
            while pulls.join_next().await.is_some() {}
        }
        result.map(|()| missing)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fill_folder(
        self: &Arc<Self>,
        item: u32,
        claim: &Arc<Claim>,
        entry: &Entry,
        token: &CancellationToken,
        target: PathBuf,
        pulls: &mut JoinSet<Pulled>,
        missing: &mut Vec<Vec<String>>,
    ) -> Result<(), Error> {
        let mut folders = vec![(Vec::new(), entry.modified)];
        blocking({
            let claim = claim.clone();
            move || claim.create_folder(&[])
        })
        .await?;
        let mut summary = self.summary.subscribe();
        let mut position = 0;
        loop {
            let complete = summary.borrow_and_update().complete;
            let (new_folders, files) = {
                let manifest = lock(&self.manifest);
                let members = &manifest.members(item)[position..];
                let batch = &members[..members.len().min(256)];
                position += batch.len();
                let (mut new_folders, mut files) = (Vec::new(), Vec::new());
                for index in batch {
                    let Some(entry) = manifest.get(*index) else {
                        continue;
                    };
                    // without the item itself, which may have another name here
                    let path = manifest.path(*index).split_off(1);
                    if entry.folder {
                        new_folders.push((path, entry.modified));
                    } else {
                        files.push((*index, new_file(entry, path)));
                    }
                }
                (new_folders, files)
            };
            if new_folders.is_empty() && files.is_empty() {
                if complete {
                    break;
                }
                let changed = self.run(token, summary.changed()).await?;
                changed.map_err(|_| self.state.reason())?;
                if summary.borrow().complete {
                    let needed = self.needed(item);
                    let target = target.clone();
                    blocking(move || check_space(&target, needed)).await?;
                }
                continue;
            }
            if !new_folders.is_empty() {
                folders.extend(new_folders.iter().cloned());
                let claim = claim.clone();
                blocking(move || {
                    new_folders
                        .iter()
                        .try_for_each(|(path, _)| claim.create_folder(path))
                })
                .await?;
            }
            for (index, new) in files {
                // not more tasks than needed to keep all permits busy
                while pulls.len() >= 2 * PARALLEL {
                    self.pulled(pulls.join_next().await, missing)?;
                }
                let pulling = self.clone().pull(index, claim.clone(), new, token.clone());
                pulls.spawn(async move { (index, pulling.await) });
            }
        }
        while let Some(pulled) = pulls.join_next().await {
            self.pulled(Some(pulled), missing)?;
        }
        let claim = claim.clone();
        blocking(move || {
            // from the innermost ones, as writing into a folder changes its time
            let mut folders = folders.iter().rev();
            folders.try_for_each(|(path, modified)| claim.finish_folder(path, *modified))
        })
        .await
    }

    fn pulled(
        &self,
        pulled: Option<Result<Pulled, JoinError>>,
        missing: &mut Vec<Vec<String>>,
    ) -> Result<(), Error> {
        match pulled.transpose().map_err(io::Error::from)? {
            Some((index, Err(e))) if e.is_about_source() => {
                log::debug!("a file is missing: {e}");
                missing.push(lock(&self.manifest).path(index));
                Ok(())
            }
            Some((_, result)) => result,
            None => Ok(()),
        }
    }

    /// Gets one file and writes it. Writing can block, so this has a thread of its own.
    async fn pull(
        self: Arc<Self>,
        index: u32,
        claim: Arc<Claim>,
        new: NewFile,
        token: CancellationToken,
    ) -> Result<(), Error> {
        let permit = self.permits.clone().acquire_owned();
        let permit = self.run(&token, permit).await?;
        let mut reader = self.open(index, token).await?;
        let handle = Handle::current();
        blocking(move || {
            let _permit = permit;
            let size = usize::try_from(reader.size).unwrap_or(CHUNK);
            let mut buffer = vec![0; size.min(CHUNK)];
            claim.create_file(&new, |file| {
                loop {
                    let count = handle.block_on(reader.fill(&mut buffer))?;
                    file.write_all(&buffer[..count])?;
                    if reader.complete {
                        return Ok::<_, Error>(());
                    }
                }
            })
        })
        .await
    }
}

fn new_file(entry: &Entry, path: Vec<String>) -> NewFile {
    NewFile {
        path,
        modified: entry.modified,
        executable: entry.executable,
    }
}
