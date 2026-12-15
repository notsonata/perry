//! The connections to the service and to the app. Both are written to on threads of
//! their own, so that the window never waits for them.

use std::{
    io::{self, Write},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use lan_mouse_ipc::{FrontendEvent, FrontendRequest, FrontendRequestWriter};
use perry_tray::control::ToApp;

use super::{Event, Wake};
use crate::ipc;

/// Counts what is queued but not written yet.
#[derive(Clone, Default)]
struct Unwritten(Arc<(Mutex<usize>, Condvar)>);

impl Unwritten {
    fn add(&self) {
        *self.0.0.lock().expect("lock") += 1;
    }

    fn done(&self) {
        *self.0.0.lock().expect("lock") -= 1;
        self.0.1.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let count = self.0.0.lock().expect("lock");
        let waited = self.0.1.wait_timeout_while(count, timeout, |n| *n > 0);
        if waited.expect("lock").1.timed_out() {
            log::warn!("the last changes could not be sent");
        }
    }
}

/// the app, on stdout
pub struct AppLink {
    messages: mpsc::Sender<ToApp>,
    unwritten: Unwritten,
}

impl AppLink {
    pub fn start() -> io::Result<Self> {
        Self::to(io::stdout())
    }

    fn to(mut app: impl Write + Send + 'static) -> io::Result<Self> {
        let (messages, queue) = mpsc::channel::<ToApp>();
        let unwritten = Unwritten::default();
        let written = unwritten.clone();
        thread::Builder::new()
            .name("stdout".into())
            .spawn(move || {
                for message in queue {
                    let line = serde_json::to_string(&message).expect("plain data");
                    let result = writeln!(app, "{line}").and_then(|()| app.flush());
                    written.done();
                    // if the app is gone, stdin ends as well, which closes the window
                    if let Err(e) = result {
                        log::warn!("cannot reach the app: {e}");
                    }
                }
            })?;
        Ok(Self {
            messages,
            unwritten,
        })
    }

    pub fn send(&self, message: ToApp) {
        self.unwritten.add();
        if self.messages.send(message).is_err() {
            self.unwritten.done();
        }
    }

    pub fn flush(&self, timeout: Duration) {
        self.unwritten.wait(timeout);
    }
}

/// what a message of the service means for the window
pub enum Change {
    Connected,
    Event(Box<FrontendEvent>),
    Disconnected,
}

/// The service. Each [`ServiceLink::connect`] starts new connection threads and makes
/// the window deaf to the earlier ones, which end once they have something to say: their
/// pauses between attempts are too long for somebody who has just clicked Start.
#[derive(Default)]
pub struct ServiceLink {
    /// counts the calls of `connect`
    current: Arc<AtomicU64>,
    reconnect: Option<ipc::Reconnect>,
    connection: Option<Connection>,
}

struct Connection {
    session: u64,
    writer: ipc::Writer,
    unwritten: Unwritten,
}

impl ServiceLink {
    pub fn connect(&mut self, wake: &Wake) {
        self.connection = None;
        let link = self.current.fetch_add(1, Ordering::Relaxed) + 1;
        let (current, wake) = (self.current.clone(), wake.clone());
        let started = ipc::spawn(move |message| {
            current.load(Ordering::Relaxed) == link && wake.send(Event::Service { link, message })
        });
        match started {
            Ok(reconnect) => self.reconnect = Some(reconnect),
            Err(e) => log::error!("cannot start the IPC thread: {e}"),
        }
    }

    /// `None` for what does not matter any more
    pub fn accept(&mut self, link: u64, message: ipc::Message, wake: &Wake) -> Option<Change> {
        if link != self.current.load(Ordering::Relaxed) {
            return None;
        }
        let session = self.connection.as_ref().map(|c| c.session);
        match message {
            ipc::Message::Connected { session, writer } => self.connected(session, writer, wake),
            ipc::Message::Event { session: s, event } if session == Some(s) => {
                Some(Change::Event(event))
            }
            ipc::Message::Disconnected { session: s } if session == Some(s) => {
                self.connection = None;
                Some(Change::Disconnected)
            }
            ipc::Message::WriteFailed { session: s, error } if session == Some(s) => {
                log::warn!("cannot reach the service: {error}");
                self.give_up();
                Some(Change::Disconnected)
            }
            ipc::Message::Event { .. }
            | ipc::Message::Disconnected { .. }
            | ipc::Message::WriteFailed { .. }
            | ipc::Message::Unreachable => None,
        }
    }

    fn connected(
        &mut self,
        session: u64,
        mut writer: FrontendRequestWriter,
        wake: &Wake,
    ) -> Option<Change> {
        let unwritten = Unwritten::default();
        let written = unwritten.clone();
        let (link, wake) = (self.current.load(Ordering::Relaxed), wake.clone());
        let writer = ipc::Writer::spawn(
            move |request| {
                let result = writer.request(request);
                written.done();
                result
            },
            move |error| {
                let message = ipc::Message::WriteFailed { session, error };
                wake.send(Event::Service { link, message });
            },
        );
        match writer {
            Ok(writer) => {
                self.connection = Some(Connection {
                    session,
                    writer,
                    unwritten,
                });
                Some(Change::Connected)
            }
            Err(e) => {
                log::error!("cannot start the IPC writer: {e}");
                None
            }
        }
    }

    /// have the reader make a new connection
    fn give_up(&mut self) {
        if let (Some(connection), Some(reconnect)) = (self.connection.take(), &self.reconnect) {
            reconnect.session_over(connection.session);
        }
    }

    /// `false` if the connection is gone
    pub fn send(&mut self, request: FrontendRequest) -> bool {
        let Some(connection) = &self.connection else {
            return false;
        };
        connection.unwritten.add();
        let Err(e) = connection.writer.try_send(request) else {
            return true;
        };
        connection.unwritten.done();
        log::warn!("the service is not taking requests: {e}");
        self.give_up();
        false
    }

    pub fn flush(&self, timeout: Duration) {
        if let Some(connection) = &self.connection {
            connection.unwritten.wait(timeout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_to_the_app_are_lines_of_json() {
        /// a pipe whose other end can be looked at
        #[derive(Clone, Default)]
        struct Pipe(Arc<Mutex<Vec<u8>>>);

        impl Write for Pipe {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let pipe = Pipe::default();
        let app = AppLink::to(pipe.clone()).unwrap();
        let sent = [
            ToApp::StartService,
            ToApp::IgnoreDevice("aa:bb".to_owned()),
            ToApp::SetDetailedLogs(true),
        ];
        for message in &sent {
            app.send(message.clone());
        }
        app.flush(Duration::from_secs(10));
        let text = String::from_utf8(pipe.0.lock().unwrap().clone()).unwrap();
        let received: Vec<ToApp> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(received, sent);
    }

    #[test]
    fn waiting_for_what_is_stuck_ends() {
        let unwritten = Unwritten::default();
        unwritten.wait(Duration::from_secs(10));
        unwritten.add();
        unwritten.wait(Duration::from_millis(1));
    }
}
