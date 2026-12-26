//! Follows the clipboard, and puts into it what was copied on other devices.

use std::{
    io,
    path::PathBuf,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

use super::Content;
use crate::drag::{contents::Listing, system::Item};

/// how often the change counter is looked at
const POLL: Duration = Duration::from_millis(250);
/// Programs put things into the clipboard one after the other. Also gives the service time to
/// send the plain text first, which can be pasted until the rest is there.
const SETTLE: Duration = Duration::from_millis(200);
/// when another program holds the clipboard
const BUSY: Duration = Duration::from_millis(50);
const ATTEMPTS: u32 = 40;

/// who has put in what is there
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Empty,
    /// this helper
    Own,
    /// the service, from another device
    Received,
    /// it is not for others
    Private,
    /// somebody has copied it here
    Copied,
}

pub enum Found {
    Empty,
    Content(Content),
    Files(Vec<PathBuf>),
    /// nothing that would be sent from here
    Nothing,
}

/// files that are only copied once they are pasted
#[derive(Clone, Debug)]
pub struct Later {
    pub id: u64,
    /// for a system that wants to have them on the disk
    #[cfg_attr(windows, allow(dead_code))]
    pub items: Vec<Item>,
    /// for one that reads them itself
    #[cfg_attr(not(windows), allow(dead_code))]
    pub listing: Listing,
}

/// all of it with a mark, and only for this device
pub enum Put {
    /// Files are on their way. What was there before is not what the user wants to paste.
    Nothing,
    Content(Content),
    Files(Vec<PathBuf>),
    Later(Later),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    /// another program uses the clipboard; try again
    #[cfg_attr(not(windows), allow(dead_code))]
    Busy,
    Failed,
}

/// The clipboard of this computer. Everything happens on the thread that made it, and may take
/// a while.
pub trait Board {
    /// Differs after every change. Does not touch the content.
    fn count(&mut self) -> i64;
    /// Does not touch the content, either.
    fn kind(&mut self) -> Result<Kind, Failed>;
    /// whether reading is allowed
    fn may_read(&mut self) -> bool;
    fn read(&mut self) -> Result<Found, Failed>;
    fn put(&mut self, put: &Put) -> Result<(), Failed>;

    /// Wakes the thread from [`Self::rest`]; asked for once, on that thread.
    fn waker(&mut self) -> Box<dyn Fn() + Send + Sync> {
        Box::new(|| {})
    }

    /// The next request, unless that takes longer than this.
    fn rest(
        &mut self,
        pause: Option<Duration>,
        requests: &Receiver<Request>,
    ) -> Result<Request, RecvTimeoutError> {
        match pause {
            Some(pause) => requests.recv_timeout(pause),
            None => requests.recv().map_err(Into::into),
        }
    }
}

pub enum Event {
    /// something was copied here, or the clipboard was emptied
    Read {
        /// the same if it is read [again](Watcher::again)
        count: i64,
        at: SystemTime,
        found: Found,
    },
    /// whether [`Watcher::put`] has worked
    Put { id: u64, done: bool },
}

pub enum Request {
    Watch {
        enabled: bool,
        wanted: bool,
    },
    Again,
    Put {
        id: u64,
        copied: Option<SystemTime>,
        put: Put,
    },
    Clear(u64),
}

/// The thread ends when this is dropped.
pub struct Watcher {
    requests: Option<Sender<Request>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Watcher {
    /// Starts switched off. `report` is called on the thread.
    pub fn spawn<B: Board>(
        board: impl FnOnce() -> Result<B, String> + Send + 'static,
        report: impl Fn(Event) + Send + 'static,
    ) -> io::Result<Self> {
        let (sender, requests) = mpsc::channel();
        let (tell, told) = mpsc::channel();
        thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || match board() {
                Ok(mut board) => {
                    let _ = tell.send(Ok(board.waker()));
                    run(Monitor::new(board), &requests, report);
                }
                Err(e) => drop(tell.send(Err(e))),
            })?;
        let wake = told.recv().map_err(io::Error::other)?;
        Ok(Self {
            requests: Some(sender),
            wake: wake.map_err(io::Error::other)?,
        })
    }

    fn request(&self, request: Request) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(request);
        }
        (self.wake)();
    }

    /// `wanted`: whether what is copied is read. If not, it is read as soon as it is wanted.
    /// What is there when this is switched on is never read.
    pub fn watch(&self, enabled: bool, wanted: bool) {
        self.request(Request::Watch { enabled, wanted });
    }

    /// Read what was read last once more, if it is still there.
    pub fn again(&self) {
        self.request(Request::Again);
    }

    /// Put this in, which was copied elsewhere at `copied`, unless something was copied here
    /// after that. Without a time: only if what is there was put in with the same `id`.
    pub fn put(&self, id: u64, copied: Option<SystemTime>, put: Put) {
        self.request(Request::Put { id, copied, put });
    }

    /// Empty the clipboard if this is still in there.
    pub fn clear(&self, id: u64) {
        self.request(Request::Clear(id));
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.requests = None;
        (self.wake)();
    }
}

fn run<B: Board>(mut monitor: Monitor<B>, requests: &Receiver<Request>, report: impl Fn(Event)) {
    loop {
        let pause = monitor.step(Instant::now(), SystemTime::now(), &report);
        match monitor.board.rest(pause, requests) {
            Ok(request) => monitor.request(request, SystemTime::now(), &report),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// a change whose origin is not known yet
struct Change {
    since: Instant,
    at: SystemTime,
    attempts: u32,
}

/// something that was copied here
#[derive(Clone, Copy)]
struct Copy {
    at: SystemTime,
    attempts: u32,
    is_read: bool,
}

struct Putting {
    id: u64,
    copied: Option<SystemTime>,
    put: Put,
    /// says nothing about how it went
    is_clearing: bool,
    attempts: u32,
}

/// what the thread does, one step at a time
pub(super) struct Monitor<B> {
    pub(super) board: B,
    enabled: bool,
    wanted: bool,
    /// the change counter as of the last step
    count: Option<i64>,
    change: Option<Change>,
    /// what is there, if it was copied here
    copy: Option<Copy>,
    /// When something was copied here last. At first when the watching began: what was there
    /// may be newer than anything from elsewhere.
    copied: Option<SystemTime>,
    /// what is there, if it was put in here
    holds: Option<u64>,
    putting: Option<Putting>,
}

impl<B: Board> Monitor<B> {
    pub(super) fn new(board: B) -> Self {
        Self {
            board,
            enabled: false,
            wanted: false,
            count: None,
            change: None,
            copy: None,
            copied: None,
            holds: None,
            putting: None,
        }
    }

    pub(super) fn request(&mut self, request: Request, wall: SystemTime, report: &impl Fn(Event)) {
        match request {
            Request::Watch { enabled, wanted } => {
                self.wanted = wanted;
                if std::mem::replace(&mut self.enabled, enabled) != enabled {
                    self.count = None;
                    self.change = None;
                    self.copy = None;
                    self.copied = Some(wall);
                    self.holds = None;
                    self.refuse(report);
                }
            }
            Request::Again => {
                if let Some(copy) = &mut self.copy {
                    copy.is_read = false;
                    copy.attempts = 0;
                }
            }
            Request::Put { id, copied, put } => {
                self.refuse(report);
                self.putting = Some(Putting {
                    id,
                    copied,
                    put,
                    is_clearing: false,
                    attempts: 0,
                });
            }
            Request::Clear(id) => {
                self.refuse(report);
                self.putting = Some(Putting {
                    id,
                    copied: None,
                    put: Put::Nothing,
                    is_clearing: true,
                    attempts: 0,
                });
            }
        }
    }

    /// give up what has not been put in yet
    fn refuse(&mut self, report: &impl Fn(Event)) {
        self.end_putting(false, report);
    }

    fn end_putting(&mut self, done: bool, report: &impl Fn(Event)) {
        if let Some(putting) = self.putting.take() {
            if !putting.is_clearing {
                let id = putting.id;
                report(Event::Put { id, done });
            }
        }
    }

    /// Returns the time until the next step, or `None` if there is nothing to be done.
    pub(super) fn step(
        &mut self,
        now: Instant,
        wall: SystemTime,
        report: &impl Fn(Event),
    ) -> Option<Duration> {
        if !self.enabled {
            self.refuse(report);
            return None;
        }
        self.look(now, wall);
        if let Some(change) = &self.change {
            let settled = change.since + SETTLE;
            // what is to be put in cannot wait, and it has to be known now
            if self.putting.is_none() && now < settled {
                return Some(settled - now);
            }
            if let Some(pause) = self.find_out() {
                return Some(pause);
            }
        }
        if self.putting.is_some() {
            return Some(self.put(report));
        }
        if self.copy.is_some_and(|copy| !copy.is_read) && self.wanted {
            return Some(self.read(now, wall, report));
        }
        Some(POLL)
    }

    /// Returns whether something has changed.
    fn look(&mut self, now: Instant, wall: SystemTime) -> bool {
        let count = self.board.count();
        let before = self.count.replace(count);
        let has_changed = before.is_some_and(|before| before != count);
        if has_changed {
            self.change = Some(Change {
                since: now,
                at: wall,
                attempts: 0,
            });
        }
        has_changed
    }

    /// who the change comes from; returns a pause if that has to be tried again
    fn find_out(&mut self) -> Option<Duration> {
        let change = self.change.as_mut()?;
        let kind = match self.board.kind() {
            Ok(kind) => kind,
            Err(_) if change.attempts < ATTEMPTS => {
                change.attempts += 1;
                return Some(BUSY);
            }
            // somebody else is at it, so it was not put in here
            Err(_) => Kind::Private,
        };
        let at = change.at;
        self.change = None;
        match kind {
            // Windows may count a change after the fact
            Kind::Own => {}
            Kind::Received => {
                self.holds = None;
                self.copy = None;
            }
            Kind::Empty | Kind::Private | Kind::Copied => {
                self.holds = None;
                self.copied = Some(at);
                self.copy = Some(Copy {
                    at,
                    attempts: 0,
                    is_read: false,
                });
            }
        }
        None
    }

    fn put(&mut self, report: &impl Fn(Event)) -> Duration {
        let Some(putting) = &mut self.putting else {
            return POLL;
        };
        let may_put = match putting.copied {
            Some(copied) => self.copied.is_none_or(|here| here <= copied),
            None => self.holds == Some(putting.id),
        };
        if !may_put {
            self.refuse(report);
            return Duration::ZERO;
        }
        match self.board.put(&putting.put) {
            Ok(()) => {
                self.holds = (!putting.is_clearing).then_some(putting.id);
                self.copy = None;
                // Something that is copied at this very moment is not noticed; that is known
                // from its mark, or rather that it has none.
                self.count = Some(self.board.count());
                self.change = None;
                if self.board.kind().is_ok_and(|kind| kind != Kind::Own) {
                    self.count = None;
                    self.holds = None;
                }
                self.end_putting(true, report);
            }
            Err(Failed::Busy) if putting.attempts < ATTEMPTS => {
                putting.attempts += 1;
                return BUSY;
            }
            Err(e) => {
                log::warn!("cannot put anything into the clipboard: {e:?}");
                self.refuse(report);
            }
        }
        Duration::ZERO
    }

    fn read(&mut self, now: Instant, wall: SystemTime, report: &impl Fn(Event)) -> Duration {
        let found = match self.board.kind() {
            Err(e) => Err(e),
            Ok(Kind::Empty) => Ok(Found::Empty),
            Ok(Kind::Private) => Ok(Found::Nothing),
            // tried again when it is allowed
            Ok(_) if !self.board.may_read() => return POLL,
            Ok(_) => self.board.read(),
        };
        // then it is not known which of the two that was
        if self.look(now, wall) {
            return SETTLE;
        }
        let (Some(copy), Some(count)) = (&mut self.copy, self.count) else {
            return POLL;
        };
        let found = match found {
            Ok(found) => found,
            Err(Failed::Busy) if copy.attempts < ATTEMPTS => {
                copy.attempts += 1;
                return BUSY;
            }
            Err(e) => {
                log::warn!("cannot read the clipboard: {e:?}");
                Found::Nothing
            }
        };
        copy.is_read = true;
        let at = copy.at;
        report(Event::Read { count, at, found });
        POLL
    }
}
