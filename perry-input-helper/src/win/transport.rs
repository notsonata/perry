//! The daemon's named-pipe connection to the agent.

use std::sync::Mutex;

use windows::Win32::Foundation::{ERROR_MORE_DATA, HANDLE};
use windows::Win32::System::Pipes::TransactNamedPipe;
use windows::core::Owned;

use super::{Io, create_event, current_session, is_code, open_pipe, owner_is_system, run_io};
use crate::client::{ConnectError, ROUND_TRIP_LIMIT, RoundTripError, Transport};
use crate::protocol::{FRAME_LEN, InputEvent};
use crate::routing::{Mode, Router};

struct PipeTransport;

struct Connection {
    pipe: Owned<HANDLE>,
    event: Owned<HANDLE>,
}

// SAFETY: kernel handles may be used and closed from any thread.
unsafe impl Send for Connection {}

impl Transport for PipeTransport {
    type Connection = Connection;

    fn connect(&mut self) -> Result<Connection, ConnectError> {
        let session = current_session().map_err(|_| ConnectError::Unavailable)?;
        let pipe = open_pipe(session).map_err(|_| ConnectError::Unavailable)?;
        match owner_is_system(*pipe) {
            Ok(true) => {}
            Ok(false) | Err(_) => return Err(ConnectError::Untrusted),
        }
        let event = create_event().map_err(|_| ConnectError::Unavailable)?;
        Ok(Connection { pipe, event })
    }

    fn round_trip(
        &mut self,
        connection: &mut Connection,
        frame: &[u8; FRAME_LEN],
    ) -> Result<u8, RoundTripError> {
        let mut reply = 0u8;
        let mut bytes_read = 0;
        let (pipe, event) = (*connection.pipe, *connection.event);
        let timeout = ROUND_TRIP_LIMIT.as_millis() as u32;
        // SAFETY: one operation on `pipe` with the given OVERLAPPED; `frame`, `reply` and
        // `bytes_read` outlive `run_io`.
        let io = unsafe {
            run_io(pipe, event, &[], timeout, |overlapped| {
                TransactNamedPipe(
                    pipe,
                    Some(frame.as_ptr().cast()),
                    FRAME_LEN as u32,
                    Some((&raw mut reply).cast()),
                    1,
                    &mut bytes_read,
                    Some(overlapped),
                )
            })
        };
        match io {
            Io::Done(1) | Io::Interrupted(Some(1)) => Ok(reply),
            // the request was delivered, but the reply is not one byte
            Io::NotStarted(e) if is_code(&e, ERROR_MORE_DATA) => Err(RoundTripError::Unknown),
            Io::NotStarted(_) => Err(RoundTripError::NotDelivered),
            _ => Err(RoundTripError::Unknown),
        }
    }
}

static ROUTER: Mutex<Option<Router<PipeTransport>>> = Mutex::new(None);

/// Send one event by `direct` (a single `SendInput` call that returns the error code if it was
/// refused) or through the helper, as `PERRY_INPUT_HELPER` says. Returns whether the event
/// counts as sent. Blocks for little more than [`ROUND_TRIP_LIMIT`] at worst.
pub fn send(event: &InputEvent, direct: impl FnOnce() -> Result<(), u32>) -> bool {
    ROUTER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| Router::new(Mode::from_env(), PipeTransport))
        .send(event, direct)
}

/// Does input currently not go the direct way: through the helper, or refused (an elevated
/// window or the secure desktop has focus)? `false` before the first [`send`]. This only
/// reports what [`send`] found out last, it does not try anything.
pub fn diverted() -> bool {
    ROUTER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|router| router.diverted())
}
