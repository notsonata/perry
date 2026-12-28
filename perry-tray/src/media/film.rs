//! Sends the pictures of the camera to the devices that use it, to each in its own size and rate.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use camera_stream::{Encoded, Pace, Picture, Size};
use peer_link::Connection;
use tokio::runtime::Handle;

/// After this time another encoder is tried for a device for which none could be started. Not
/// sooner, as the others wait for it, on Windows for up to 5 s.
const RETRY: Duration = Duration::from_secs(60);
/// sound and what the helpers tell each other go first
const PRIORITY: i32 = -1;

/// how to encode the next picture
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Take {
    /// so that it can be shown without the ones before
    pub whole: bool,
    pub bits_per_second: u32,
}

/// one device that gets the pictures of the camera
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

/// Who gets the pictures of the camera, which can change meanwhile.
#[derive(Default)]
pub struct Audience(Mutex<Vec<Arc<Film>>>);

impl Audience {
    pub fn set(&self, films: Vec<Arc<Film>>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = films;
    }

    pub fn films(&self) -> Vec<Arc<Film>> {
        let films = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        films.clone()
    }

    /// The largest that is wanted, for the camera. The encoders make it smaller for the others.
    pub fn size(&self) -> Size {
        let sizes = self.films().into_iter().map(|film| film.size());
        sizes.max_by_key(|size| size.height).unwrap_or(Size::ALL[0])
    }
}

/// is given each picture, in order, from any thread
pub type Done = Box<dyn Fn(Encoded) + Send + Sync>;

/// makes H.264 of the pictures of the camera, in this size
pub trait Encode: Sized {
    /// as the camera gives it, in any size
    type Picture: ?Sized;

    fn start(size: Size, bits_per_second: u32, done: Done) -> Result<Self, String>;
    fn set_rate(&mut self, bits_per_second: u32) -> Result<(), String>;
    /// `whole`: so that it can be shown without the ones before
    fn encode(&mut self, picture: &Self::Picture, whole: bool) -> Result<(), String>;
}

/// one encoder for each device that gets the pictures
pub struct Encoders<E> {
    audience: Arc<Audience>,
    all: Vec<One<E>>,
    /// Those for which none could be started, in that size, and since when. It is tried again
    /// after [`RETRY`].
    broken: Vec<(Arc<Film>, Size, Instant)>,
}

struct One<E> {
    film: Arc<Film>,
    size: Size,
    bits_per_second: u32,
    encoder: E,
}

impl<E: Encode> Encoders<E> {
    pub fn new(audience: Arc<Audience>) -> Self {
        Self {
            audience,
            all: Vec::new(),
            broken: Vec::new(),
        }
    }

    /// For each picture of the camera. It is an error if none can be encoded for anybody.
    pub fn encode(&mut self, picture: &E::Picture) -> Result<(), String> {
        let films = self.audience.films();
        self.all.retain(|one| {
            let mut films = films.iter();
            films.any(|film| Arc::ptr_eq(film, &one.film) && film.size() == one.size)
        });
        let is_known = |known: &(Arc<Film>, Size, Instant), film: &Arc<Film>| {
            Arc::ptr_eq(&known.0, film) && known.1 == film.size() && known.2.elapsed() < RETRY
        };
        (self.broken).retain(|known| films.iter().any(|film| is_known(known, film)));
        for film in &films {
            if self.broken.iter().any(|known| is_known(known, film)) {
                continue;
            }
            let Some(take) = film.take() else {
                continue;
            };
            let known = (self.all.iter()).position(|one| Arc::ptr_eq(&one.film, film));
            let at = match known {
                Some(at) => at,
                None => {
                    let size = film.size();
                    match One::start(film.clone(), take.bits_per_second) {
                        Ok(one) => self.all.push(one),
                        Err(e) => {
                            self.broken.push((film.clone(), size, Instant::now()));
                            // the others still get theirs
                            if self.broken.len() == films.len() {
                                return Err(e);
                            }
                            log::warn!("one device does not get the camera: {e}");
                            continue;
                        }
                    }
                    self.all.len() - 1
                }
            };
            if !self.all[at].encode(picture, take) {
                // the next picture gets a new one
                self.all.swap_remove(at);
            }
        }
        // the others are gone meanwhile
        match !films.is_empty() && self.broken.len() == films.len() {
            true => Err("its pictures cannot be encoded".to_owned()),
            false => Ok(()),
        }
    }
}

impl<E: Encode> One<E> {
    fn start(film: Arc<Film>, bits_per_second: u32) -> Result<Self, String> {
        let size = film.size();
        let done: Done = Box::new({
            let film = film.clone();
            move |encoded| film.send(size, encoded)
        });
        Ok(Self {
            encoder: E::start(size, bits_per_second, done)?,
            film,
            size,
            bits_per_second,
        })
    }

    /// Returns whether it works.
    fn encode(&mut self, picture: &E::Picture, take: Take) -> bool {
        let bits_per_second = take.bits_per_second;
        if std::mem::replace(&mut self.bits_per_second, bits_per_second) != bits_per_second {
            log::info!("the camera gets {} kbit/s", bits_per_second / 1000);
            if let Err(e) = self.encoder.set_rate(bits_per_second) {
                log::warn!("{e}");
            }
        }
        let encoded = self.encoder.encode(picture, take.whole);
        encoded.inspect_err(|e| log::warn!("{e}")).is_ok()
    }
}

#[cfg(test)]
pub mod tests;
