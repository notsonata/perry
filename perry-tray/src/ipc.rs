//! The daemon's IPC socket. One thread connects and reconnects, and each
//! connection ("session") gets its own reader and writer thread, so the main
//! thread never blocks on the daemon.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use lan_mouse_ipc::{
    FrontendEvent, FrontendEventReader, FrontendRequest, FrontendRequestWriter, IpcError,
};
use perry_tray::backoff::Backoff;

/// consecutive failed attempts (about 15 s) before the daemon counts as
/// unreachable even though it was never connected
const ATTEMPTS_UNTIL_UNREACHABLE: u32 = 5;

/// requests that may wait while the daemon is not taking them
const QUEUE: usize = 32;

pub enum Message {
    /// a new connection; `session` counts up from 1
    Connected {
        session: u64,
        writer: FrontendRequestWriter,
    },
    Event {
        session: u64,
        event: Box<FrontendEvent>,
    },
    Disconnected {
        session: u64,
    },
    /// no connection could be made for a while
    Unreachable,
    /// sent by the session's [`Writer`]
    WriteFailed {
        session: u64,
        error: io::Error,
    },
}

/// tells the connection thread to give up on a session
#[derive(Clone)]
pub struct Reconnect(mpsc::Sender<u64>);

/// sent instead of a session, which count from 1
const SOON: u64 = 0;

impl Reconnect {
    pub fn session_over(&self, session: u64) {
        let _ = self.0.send(session);
    }

    /// A daemon was just started: if there is no connection, don't wait for long with
    /// the next attempts.
    pub fn soon(&self) {
        let _ = self.0.send(SOON);
    }
}

/// Connect, forward events, reconnect with backoff, forever. `send` returns
/// `false` once nobody is listening anymore, which ends the threads.
pub fn spawn(send: impl Fn(Message) -> bool + Clone + Send + 'static) -> io::Result<Reconnect> {
    let (over_tx, over_rx) = mpsc::channel();
    let reconnect = Reconnect(over_tx);
    let readers = reconnect.clone();
    thread::Builder::new()
        .name("ipc".into())
        .spawn(move || run(send, readers, over_rx))?;
    Ok(reconnect)
}

fn run(
    send: impl Fn(Message) -> bool + Clone + Send + 'static,
    reconnect: Reconnect,
    over: mpsc::Receiver<u64>,
) {
    let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(10));
    let mut failures = 0;
    let mut session = 0;
    loop {
        // never `lan_mouse_ipc::connect`, which blocks until a daemon appears
        match lan_mouse_ipc::try_connect() {
            Ok((reader, writer)) => {
                log::info!("connected to the daemon");
                backoff.reset();
                failures = 0;
                session += 1;
                if !send(Message::Connected { session, writer }) {
                    return;
                }
                let abandoned = Arc::new(AtomicBool::new(false));
                let started = thread::Builder::new().name("ipc-reader".into()).spawn({
                    let (send, reconnect) = (send.clone(), reconnect.clone());
                    let abandoned = abandoned.clone();
                    move || {
                        read(session, reader, send, &abandoned);
                        reconnect.session_over(session);
                    }
                });
                match started {
                    // until the reader ends or the main loop gives up on it
                    Ok(_) => while over.recv().is_ok_and(|ended| ended != session) {},
                    Err(e) => log::error!("cannot start the IPC reader: {e}"),
                }
                // A reader still blocked on a stuck daemon cannot be woken; it
                // ends with its next event or when the daemon goes away.
                abandoned.store(true, Ordering::Relaxed);
                if !send(Message::Disconnected { session }) {
                    return;
                }
            }
            Err(e) => {
                log::debug!("daemon not reachable: {e}");
                failures += 1;
                if failures == ATTEMPTS_UNTIL_UNREACHABLE {
                    log::warn!("daemon still not reachable: {e}");
                    if !send(Message::Unreachable) {
                        return;
                    }
                }
            }
        }
        if wait(&over, backoff.next_delay()) {
            backoff.reset();
            failures = 0;
        }
    }
}

/// Wait for `delay`, or less if there is a call of [`Reconnect::soon`]: then it returns
/// `true`.
fn wait(over: &mpsc::Receiver<u64>, delay: Duration) -> bool {
    let until = Instant::now() + delay;
    loop {
        match over.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(SOON) => return true,
            // about a session that is over anyway
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

/// forward one session's events until it ends
fn read(
    session: u64,
    mut reader: FrontendEventReader,
    send: impl Fn(Message) -> bool,
    abandoned: &AtomicBool,
) {
    loop {
        let next = reader.next_event();
        if abandoned.load(Ordering::Relaxed) {
            return;
        }
        match next {
            Some(Ok(event)) => {
                let event = Box::new(event);
                if !send(Message::Event { session, event }) {
                    return;
                }
            }
            // An unparsable line means the stream may be out of step (e.g. a
            // truncated event): reconnect for a fresh snapshot instead of
            // trusting what follows.
            Some(Err(IpcError::Json(e))) => {
                return log::warn!("invalid event, reconnecting: {e}");
            }
            Some(Err(e)) => return log::warn!("lost the daemon connection: {e}"),
            None => return log::info!("the daemon closed the connection"),
        }
    }
}

/// Writes one session's requests on its own thread. Dropping it ends the thread
/// once it is not stuck in a write; it is never joined.
pub struct Writer {
    requests: mpsc::SyncSender<FrontendRequest>,
    /// set when the session is abandoned: queued requests are then discarded
    cancelled: Arc<AtomicBool>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Writer {
    /// `failed` is called for the first write error, after which nothing more
    /// is written. Requests still queued when the writer is dropped are
    /// discarded, so an abandoned session never delivers late mutations.
    pub fn spawn(
        mut write: impl FnMut(FrontendRequest) -> io::Result<()> + Send + 'static,
        failed: impl FnOnce(io::Error) + Send + 'static,
    ) -> io::Result<Self> {
        let (requests, queue) = mpsc::sync_channel(QUEUE);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        thread::Builder::new()
            .name("ipc-writer".into())
            .spawn(move || {
                for request in queue {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    if let Err(e) = write(request) {
                        return failed(e);
                    }
                }
            })?;
        Ok(Self {
            requests,
            cancelled,
        })
    }

    /// Never blocks. An error means the session is unhealthy: the queue is
    /// full or writing has already failed.
    pub fn try_send(
        &self,
        request: FrontendRequest,
    ) -> Result<(), mpsc::TrySendError<FrontendRequest>> {
        self.requests.try_send(request)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::TrySendError;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(10);

    #[test]
    fn a_stuck_daemon_fills_the_queue_without_blocking() {
        let (entered_tx, entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let writer = Writer::spawn(
            move |_| {
                let _ = entered_tx.send(());
                let _ = released.recv();
                Ok(())
            },
            |_| {},
        )
        .unwrap();

        writer.try_send(FrontendRequest::Sync).unwrap();
        entered.recv_timeout(TIMEOUT).unwrap();
        for _ in 0..QUEUE {
            writer.try_send(FrontendRequest::Sync).unwrap();
        }
        assert!(matches!(
            writer.try_send(FrontendRequest::Sync),
            Err(TrySendError::Full(_))
        ));
        // dropping does not wait for the stuck write either
        drop(writer);
        drop(release);
    }

    #[test]
    fn only_a_started_daemon_shortens_the_wait() {
        let (over, waiting) = mpsc::channel();
        let reconnect = Reconnect(over);
        reconnect.session_over(1);
        assert!(!wait(&waiting, Duration::from_millis(50)));
        reconnect.session_over(2);
        reconnect.soon();
        let started = Instant::now();
        assert!(wait(&waiting, TIMEOUT));
        assert!(started.elapsed() < TIMEOUT);
    }

    #[test]
    fn requests_queued_when_the_session_is_abandoned_are_discarded() {
        let (entered_tx, entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let (written_tx, written) = mpsc::channel();
        let writer = Writer::spawn(
            move |request| {
                let _ = entered_tx.send(());
                let _ = released.recv();
                let _ = written_tx.send(request);
                Ok(())
            },
            |_| {},
        )
        .unwrap();

        // the first request is in flight, two more wait in the queue
        writer.try_send(FrontendRequest::Sync).unwrap();
        entered.recv_timeout(TIMEOUT).unwrap();
        writer.try_send(FrontendRequest::EnableCapture).unwrap();
        writer
            .try_send(FrontendRequest::AuthorizeKey("d".into(), "fp".into()))
            .unwrap();
        // abandon the session, then let the stuck write finish
        drop(writer);
        drop(release);

        assert!(matches!(
            written.recv_timeout(TIMEOUT),
            Ok(FrontendRequest::Sync)
        ));
        // the writer thread ends without writing the queued requests
        assert!(matches!(
            written.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn a_write_error_is_reported_and_ends_the_writer() {
        let (failed_tx, failed) = mpsc::channel();
        let writer = Writer::spawn(
            |_| Err(io::ErrorKind::BrokenPipe.into()),
            move |e| {
                let _ = failed_tx.send(e.kind());
            },
        )
        .unwrap();
        writer.try_send(FrontendRequest::Sync).unwrap();
        assert_eq!(
            failed.recv_timeout(TIMEOUT).unwrap(),
            io::ErrorKind::BrokenPipe
        );
        // the thread drops the queue right after reporting
        let deadline = std::time::Instant::now() + TIMEOUT;
        while !matches!(
            writer.try_send(FrontendRequest::Sync),
            Err(TrySendError::Disconnected(_))
        ) {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
    }
}
