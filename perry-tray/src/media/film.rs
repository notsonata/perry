//! Sends the pictures of the camera to the device that uses it.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::Instant,
};

use camera_stream::{Encoded, Pace, Picture, Size};
use peer_link::Connection;
use tokio::runtime::Handle;

/// sound and what the helpers tell each other go first
const PRIORITY: i32 = -1;

/// how to encode the next picture
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Take {
    /// so that it can be shown without the ones before
    pub whole: bool,
    pub bits_per_second: u32,
}

/// what the camera gives its pictures to
pub struct Film {
    connection: Connection,
    runtime: Handle,
    /// of the next picture, also for later films on this connection
    number: Arc<AtomicU32>,
    state: Mutex<State>,
}

struct State {
    size: Size,
    pace: Pace,
    /// a whole one is needed
    whole: bool,
}

impl Film {
    /// Has to be called within a Tokio runtime.
    pub fn new(connection: Connection, number: Arc<AtomicU32>, size: Size) -> Self {
        Self {
            connection,
            runtime: Handle::current(),
            number,
            state: Mutex::new(State {
                size,
                pace: Pace::new(size, Instant::now()),
                whole: true,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// where it goes
    pub fn connection(&self) -> usize {
        self.connection.id()
    }

    /// which can change meanwhile
    pub fn size(&self) -> Size {
        self.state().size
    }

    pub fn set_size(&self, size: Size) {
        let mut state = self.state();
        if state.size != size {
            state.size = size;
            state.pace.set_size(size);
            state.whole = true;
        }
    }

    /// at first
    pub fn bits_per_second(&self) -> u32 {
        self.state().pace.bits()
    }

    pub fn needs_whole(&self) {
        self.state().whole = true;
    }

    /// For each picture of the camera: `None` if it is to be left out.
    pub fn take(&self) -> Option<Take> {
        let mut state = self.state();
        state.pace.takes(Instant::now()).then(|| Take {
            whole: state.whole,
            bits_per_second: state.pace.bits(),
        })
    }

    /// Send it, without waiting. One after the other, in the order of the pictures.
    pub fn send(self: &Arc<Self>, size: Size, encoded: Encoded) {
        {
            let mut state = self.state();
            if encoded.whole {
                state.whole = false;
            }
            state.pace.sent();
        }
        let picture = Picture {
            number: self.number.fetch_add(1, Relaxed),
            size,
            encoded,
        };
        let film = self.clone();
        self.runtime.spawn(async move {
            if film.deliver(&picture).await.is_none() && !film.connection.is_closed() {
                log::warn!("a picture could not be sent");
                film.needs_whole();
            }
            film.state().pace.done();
        });
    }

    /// until it is there
    async fn deliver(&self, picture: &Picture) -> Option<()> {
        let mut stream = self.connection.quic().open_uni().await.ok()?;
        let _ = stream.set_priority(PRIORITY);
        stream.write_all(&picture.header()).await.ok()?;
        stream.write_all(&picture.encoded.bytes).await.ok()?;
        stream.finish().ok()?;
        match stream.stopped().await {
            Ok(None) => Some(()),
            _ => None,
        }
    }
}
