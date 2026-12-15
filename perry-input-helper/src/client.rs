//! The daemon's connection to the agent: connects on demand, never waits long, and leaves the
//! helper alone for a while after a failure.

use std::time::{Duration, Instant};

use crate::protocol::{FRAME_LEN, InputEvent, REPLY_REFUSED, REPLY_SENT};

/// Limit for one round trip. The daemon's event loop is blocked meanwhile.
pub const ROUND_TRIP_LIMIT: Duration = Duration::from_millis(50);
/// Least time between two connection attempts, and the pause after a failure.
const RETRY_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reply {
    Sent,
    Refused,
    /// the helper did not get the event
    Unavailable,
    /// the helper may or may not have injected the event
    Unknown,
}

pub enum ConnectError {
    /// not installed, not running or busy
    Unavailable,
    /// there is a pipe, but it does not belong to SYSTEM
    Untrusted,
}

pub enum RoundTripError {
    /// the frame was certainly not delivered
    NotDelivered,
    Unknown,
}

pub trait Transport {
    /// closes the connection when dropped
    type Connection;

    /// Must return at once and only for a trusted server.
    fn connect(&mut self) -> Result<Self::Connection, ConnectError>;

    /// Send one frame and read the one-byte reply within [`ROUND_TRIP_LIMIT`].
    fn round_trip(
        &mut self,
        connection: &mut Self::Connection,
        frame: &[u8; FRAME_LEN],
    ) -> Result<u8, RoundTripError>;

    fn now(&self) -> Instant {
        Instant::now()
    }
}

pub struct Client<T: Transport> {
    transport: T,
    connection: Option<T::Connection>,
    /// no connection attempt before this
    not_before: Option<Instant>,
    warned_untrusted: bool,
}

impl<T: Transport> Client<T> {
    pub const fn new(transport: T) -> Self {
        Self {
            transport,
            connection: None,
            not_before: None,
            warned_untrusted: false,
        }
    }

    /// One attempt to have the helper inject `event`.
    pub fn request(&mut self, event: &InputEvent) -> Reply {
        let Some(mut connection) = self.connection.take().or_else(|| self.connect()) else {
            return Reply::Unavailable;
        };
        let reply = match self.transport.round_trip(&mut connection, &event.encode()) {
            Ok(REPLY_SENT) => Reply::Sent,
            Ok(REPLY_REFUSED) => Reply::Refused,
            Ok(_) | Err(RoundTripError::Unknown) => Reply::Unknown,
            Err(RoundTripError::NotDelivered) => Reply::Unavailable,
        };
        if matches!(reply, Reply::Sent | Reply::Refused) {
            self.connection = Some(connection);
        } else {
            drop(connection);
            self.not_before = Some(self.transport.now() + RETRY_DELAY);
        }
        reply
    }

    fn connect(&mut self) -> Option<T::Connection> {
        let now = self.transport.now();
        if self.not_before.is_some_and(|t| now < t) {
            return None;
        }
        self.not_before = Some(now + RETRY_DELAY);
        match self.transport.connect() {
            Ok(connection) => Some(connection),
            Err(ConnectError::Unavailable) => None,
            Err(ConnectError::Untrusted) => {
                if !std::mem::replace(&mut self.warned_untrusted, true) {
                    log::warn!(
                        "the input helper's pipe does not belong to SYSTEM; not using it. \
                         Another program may be posing as the helper"
                    );
                }
                None
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::MOVE;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// what the fake helper does; everything defaults to "works"
    pub(crate) struct Fake {
        pub now: Cell<Instant>,
        pub installed: Cell<bool>,
        pub trusted: Cell<bool>,
        pub replies: RefCell<VecDeque<Result<u8, RoundTripError>>>,
        pub connects: Cell<usize>,
        pub frames: Cell<usize>,
        pub open: Cell<usize>,
    }

    pub(crate) struct Connection(Rc<Fake>);

    impl Drop for Connection {
        fn drop(&mut self) {
            self.0.open.set(self.0.open.get() - 1);
        }
    }

    impl Fake {
        pub(crate) fn new() -> Rc<Self> {
            Rc::new(Self {
                now: Cell::new(Instant::now()),
                installed: Cell::new(true),
                trusted: Cell::new(true),
                replies: RefCell::default(),
                connects: Cell::new(0),
                frames: Cell::new(0),
                open: Cell::new(0),
            })
        }

        pub(crate) fn advance(&self, by: Duration) {
            self.now.set(self.now.get() + by);
        }

        pub(crate) fn next(&self, reply: Result<u8, RoundTripError>) {
            self.replies.borrow_mut().push_back(reply);
        }
    }

    impl Transport for Rc<Fake> {
        type Connection = Connection;

        fn connect(&mut self) -> Result<Connection, ConnectError> {
            self.connects.set(self.connects.get() + 1);
            if !self.installed.get() {
                return Err(ConnectError::Unavailable);
            }
            if !self.trusted.get() {
                return Err(ConnectError::Untrusted);
            }
            self.open.set(self.open.get() + 1);
            Ok(Connection(Rc::clone(self)))
        }

        fn round_trip(
            &mut self,
            _: &mut Connection,
            _: &[u8; FRAME_LEN],
        ) -> Result<u8, RoundTripError> {
            self.frames.set(self.frames.get() + 1);
            self.replies.borrow_mut().pop_front().unwrap_or(Ok(1))
        }

        fn now(&self) -> Instant {
            self.now.get()
        }
    }

    pub(crate) const MOTION: InputEvent = InputEvent::Mouse {
        dx: 1,
        dy: 0,
        data: 0,
        flags: MOVE,
    };

    #[test]
    fn one_connection_serves_many_events() {
        let fake = Fake::new();
        let mut client = Client::new(Rc::clone(&fake));
        assert_eq!(fake.connects.get(), 0, "connects only when needed");
        assert_eq!(client.request(&MOTION), Reply::Sent);
        fake.next(Ok(REPLY_REFUSED));
        assert_eq!(client.request(&MOTION), Reply::Refused);
        assert_eq!(client.request(&MOTION), Reply::Sent);
        assert_eq!((fake.connects.get(), fake.frames.get()), (1, 3));
    }

    #[test]
    fn a_missing_helper_costs_one_attempt_per_second() {
        let fake = Fake::new();
        fake.installed.set(false);
        let mut client = Client::new(Rc::clone(&fake));
        for _ in 0..100 {
            assert_eq!(client.request(&MOTION), Reply::Unavailable);
        }
        assert_eq!(fake.connects.get(), 1);
        fake.advance(RETRY_DELAY);
        client.request(&MOTION);
        client.request(&MOTION);
        assert_eq!(fake.connects.get(), 2);
        // installed later: used without a restart
        fake.installed.set(true);
        fake.advance(RETRY_DELAY);
        assert_eq!(client.request(&MOTION), Reply::Sent);
    }

    #[test]
    fn an_untrusted_pipe_never_gets_a_frame() {
        let fake = Fake::new();
        fake.trusted.set(false);
        let mut client = Client::new(Rc::clone(&fake));
        assert_eq!(client.request(&MOTION), Reply::Unavailable);
        assert!(client.warned_untrusted);
        assert_eq!(fake.frames.get(), 0);
    }

    #[test]
    fn failures_close_the_connection_and_pause() {
        for (failure, expected) in [
            (Err(RoundTripError::Unknown), Reply::Unknown),
            (Err(RoundTripError::NotDelivered), Reply::Unavailable),
            (Ok(77), Reply::Unknown),
        ] {
            let fake = Fake::new();
            let mut client = Client::new(Rc::clone(&fake));
            client.request(&MOTION);
            // the pause counts from the failure, not from the connection
            fake.advance(RETRY_DELAY * 10);
            fake.next(failure);
            assert_eq!(client.request(&MOTION), expected);
            assert_eq!(fake.open.get(), 0);
            fake.advance(RETRY_DELAY / 2);
            assert_eq!(client.request(&MOTION), Reply::Unavailable);
            assert_eq!(fake.connects.get(), 1);
            fake.advance(RETRY_DELAY / 2);
            assert_eq!(client.request(&MOTION), Reply::Sent);
            assert_eq!(fake.connects.get(), 2);
        }
    }
}
