use crate::system::{Access, ReadText, SystemClipboard, WriteError};
use crate::text::normalize;
use std::{
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// how often the change counter is looked at
const POLL: Duration = Duration::from_millis(250);
/// Programs put text and its "private" mark into the clipboard one after the other, so a
/// change is only read after this pause.
const SETTLE: Duration = Duration::from_millis(100);
/// how often to look whether access was granted or taken away
const ACCESS_INTERVAL: Duration = Duration::from_secs(2);
/// a clipboard that another program holds
const BUSY_PAUSE: Duration = Duration::from_millis(50);
const BUSY_ATTEMPTS: u32 = 40;

/// Reported in this order for each change: `Copied`, then one of the others. The second
/// part is missing as long as nobody wants the text or access is denied.
pub enum Event {
    /// something was copied
    Copied { at: SystemTime },
    /// the content, or `None` if it is not for others or no text
    Read {
        text: Option<String>,
        at: SystemTime,
    },
    /// there is nothing in the clipboard: no content at all, or an empty text
    Emptied { at: SystemTime },
    /// it was only a text written by [`Watcher::write`] that showed up as a change
    NotCopied,
    /// whether reading is allowed; first reported when watching begins
    Access(Access),
}

enum Request {
    Write(Arc<str>),
    Clear(Arc<str>),
}

#[derive(Default)]
struct Requests {
    enabled: bool,
    wanted: bool,
    /// only the latest is of interest
    request: Option<Request>,
    closed: bool,
    /// something above is new
    changed: bool,
}

/// Follows the clipboard on its own thread, which ends when this is dropped.
pub struct Watcher {
    requests: Arc<(Mutex<Requests>, Condvar)>,
}

fn lock(requests: &Mutex<Requests>) -> MutexGuard<'_, Requests> {
    requests.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watcher {
    /// Starts switched off. `report` is called on the thread and must not block.
    pub fn spawn(
        system: impl SystemClipboard,
        report: impl Fn(Event) + Send + 'static,
    ) -> io::Result<Self> {
        let requests = Arc::new((Mutex::new(Requests::default()), Condvar::new()));
        let watcher = Self {
            requests: requests.clone(),
        };
        thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || run(&requests, Monitor::new(system), report))?;
        Ok(watcher)
    }

    fn request(&self, change: impl FnOnce(&mut Requests)) {
        let (requests, wake) = &*self.requests;
        let mut requests = lock(requests);
        change(&mut requests);
        requests.changed = true;
        wake.notify_one();
    }

    /// What is in the clipboard when this is switched on is not reported.
    pub fn set_enabled(&self, enabled: bool) {
        self.request(|r| r.enabled = enabled);
    }

    /// Whether to read what was copied. A copy made before is then read as well, if it
    /// is still there.
    pub fn set_wanted(&self, wanted: bool) {
        self.request(|r| r.wanted = wanted);
    }

    /// Put a text into the clipboard, unless something else has been copied meanwhile.
    pub fn write(&self, text: Arc<str>) {
        self.request(|r| r.request = Some(Request::Write(text)));
    }

    /// Empty the clipboard if it still holds `text` as written by [`Self::write`], and
    /// nothing has been copied since.
    pub fn clear(&self, text: Arc<str>) {
        self.request(|r| r.request = Some(Request::Clear(text)));
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.request(|r| r.closed = true);
    }
}

fn run<S: SystemClipboard>(
    (requests, wake): &(Mutex<Requests>, Condvar),
    mut monitor: Monitor<S>,
    report: impl Fn(Event),
) {
    let mut guard = lock(requests);
    while !guard.closed {
        guard.changed = false;
        let (enabled, wanted, request) = (guard.enabled, guard.wanted, guard.request.take());
        // never held while the clipboard is used
        drop(guard);
        let pause = match enabled {
            true => Some(monitor.step(wanted, request, Instant::now(), SystemTime::now(), &report)),
            false => {
                monitor.stop();
                None
            }
        };
        guard = lock(requests);
        if guard.changed {
            continue;
        }
        guard = match pause {
            Some(pause) => {
                wake.wait_timeout(guard, pause)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => wake.wait(guard).unwrap_or_else(PoisonError::into_inner),
        };
    }
}

/// a change that has not been read
struct Unread {
    since: Instant,
    at: SystemTime,
    attempts: u32,
}

struct Writing {
    text: Arc<str>,
    attempts: u32,
}

struct Clearing {
    text: Arc<str>,
    attempts: u32,
}

/// what the thread does, one step at a time
struct Monitor<S> {
    system: S,
    /// the change counter as of the last step
    count: Option<i64>,
    unread: Option<Unread>,
    write: Option<Writing>,
    clear: Option<Clearing>,
    /// The text written last, as long as nothing else was read. Windows may count a
    /// change after the fact, when it adds formats derived from the text.
    written: Option<Arc<str>>,
    /// the change counter as that write left it
    written_count: i64,
    access: Option<(Access, Instant)>,
}

impl<S: SystemClipboard> Monitor<S> {
    fn new(system: S) -> Self {
        Self {
            system,
            count: None,
            unread: None,
            write: None,
            clear: None,
            written: None,
            written_count: 0,
            access: None,
        }
    }

    /// forget everything
    fn stop(&mut self) {
        self.count = None;
        self.unread = None;
        self.write = None;
        self.clear = None;
        self.written = None;
        self.access = None;
    }

    /// Returns the time until the next step.
    fn step(
        &mut self,
        wanted: bool,
        request: Option<Request>,
        now: Instant,
        wall: SystemTime,
        report: &impl Fn(Event),
    ) -> Duration {
        if self
            .access
            .is_none_or(|(_, at)| now >= at + ACCESS_INTERVAL)
        {
            self.check_access(now, report);
        }
        // each replaces what the other would do
        match request {
            Some(Request::Write(text)) => {
                self.clear = None;
                self.write = Some(Writing { text, attempts: 0 });
            }
            Some(Request::Clear(text)) => {
                self.write = None;
                self.clear = Some(Clearing { text, attempts: 0 });
            }
            None => {}
        }

        let count = self.system.change_count();
        let before = self.count.replace(count);
        if before.is_some_and(|before| before != count) {
            let pending = self.write.is_some() || self.clear.is_some();
            let is_echo = pending && self.is_written_text();
            if is_echo {
                self.unread = None;
            } else {
                // the user was faster than the text from the peer
                self.write = None;
                self.clear = None;
                self.changed(now, wall, report);
            }
        }
        if self.write.is_some() {
            return self.write_text();
        }
        if self.clear.is_some() {
            return self.clear_text();
        }
        match &self.unread {
            Some(unread) if wanted && !self.is_denied() => {
                let settled = unread.since + SETTLE;
                if now < settled {
                    return settled - now;
                }
                self.read(now, wall, report)
            }
            _ => POLL,
        }
    }

    fn changed(&mut self, now: Instant, at: SystemTime, report: &impl Fn(Event)) {
        self.unread = Some(Unread {
            since: now,
            at,
            attempts: 0,
        });
        report(Event::Copied { at });
    }

    fn is_denied(&self) -> bool {
        matches!(self.access, Some((Access::Denied, _)))
    }

    fn check_access(&mut self, now: Instant, report: &impl Fn(Event)) {
        let access = self.system.access();
        let before = self.access.replace((access, now));
        if before.is_none_or(|(before, _)| before != access) {
            report(Event::Access(access));
        }
    }

    /// Whether the clipboard still holds the text written last. Reads only if nobody is
    /// bothered by that.
    fn is_written_text(&mut self) -> bool {
        let Some(written) = &self.written else {
            return false;
        };
        matches!(self.access, Some((Access::Allowed, _)))
            && matches!(self.system.read_text(), ReadText::Text(text) if *normalize(&text) == **written)
    }

    fn write_text(&mut self) -> Duration {
        let Some(writing) = &mut self.write else {
            return POLL;
        };
        match self.system.write_text(&writing.text) {
            Ok(count) => {
                log::debug!("wrote {} bytes to the clipboard", writing.text.len());
                self.written = Some(writing.text.clone());
                // known to have been older than the text
                self.unread = None;
                // not read again: a copy made since would be taken for ours
                self.written_count = count;
                self.count = Some(count);
            }
            Err(WriteError::Busy) if writing.attempts < BUSY_ATTEMPTS => {
                writing.attempts += 1;
                return BUSY_PAUSE;
            }
            Err(WriteError::Busy) => {
                log::warn!("cannot write to the clipboard: another program is using it")
            }
            Err(WriteError::Failed) => log::warn!("cannot write to the clipboard"),
        }
        self.write = None;
        POLL
    }

    fn clear_text(&mut self) -> Duration {
        let Some(clearing) = &mut self.clear else {
            return POLL;
        };
        let result = match &self.written {
            Some(written) if *written == clearing.text => {
                self.system.clear_text(written, self.written_count)
            }
            // not written here, or not any more
            _ => Ok(false),
        };
        match result {
            Ok(cleared) => {
                if cleared {
                    log::debug!("emptied the clipboard");
                    self.written = None;
                    self.unread = None;
                    self.count = Some(self.system.change_count());
                } else {
                    log::debug!("not emptying the clipboard: it holds something else");
                }
            }
            Err(WriteError::Busy) if clearing.attempts < BUSY_ATTEMPTS => {
                clearing.attempts += 1;
                return BUSY_PAUSE;
            }
            Err(WriteError::Busy) => {
                log::warn!("cannot empty the clipboard: another program is using it")
            }
            Err(WriteError::Failed) => log::warn!("cannot empty the clipboard"),
        }
        self.clear = None;
        POLL
    }

    fn read(&mut self, now: Instant, wall: SystemTime, report: &impl Fn(Event)) -> Duration {
        self.check_access(now, report);
        if self.is_denied() {
            return POLL;
        }
        let result = self.system.read_text();
        let count = self.system.change_count();
        if self.count.replace(count) != Some(count) {
            // Not known which of the two that was. Reading may have taken a while.
            self.changed(Instant::now().max(now), SystemTime::now().max(wall), report);
            return SETTLE;
        }
        let Some(unread) = &mut self.unread else {
            return POLL;
        };
        let at = unread.at;
        let text = match result {
            ReadText::Busy if unread.attempts < BUSY_ATTEMPTS => {
                unread.attempts += 1;
                return BUSY_PAUSE;
            }
            ReadText::Text(text) => Some(text),
            ReadText::Empty => {
                self.unread = None;
                self.written = None;
                report(Event::Emptied { at });
                return POLL;
            }
            ReadText::Other => None,
            ReadText::Private => {
                log::debug!("not reading the clipboard: its content is marked as private");
                None
            }
            ReadText::TooLong => {
                log::info!("not reading the clipboard: the text is too long");
                None
            }
            ReadText::Refused => {
                log::info!("the system did not allow reading the clipboard");
                None
            }
            ReadText::Busy => {
                log::warn!("cannot read the clipboard: another program is using it");
                None
            }
        };
        self.unread = None;
        let is_written = text
            .as_deref()
            .zip(self.written.as_deref())
            .is_some_and(|(text, written)| normalize(text) == written);
        if is_written {
            report(Event::NotCopied);
        } else {
            self.written = None;
            report(Event::Read { text, at });
        }
        POLL
    }
}

#[cfg(test)]
mod tests;
