//! Sends the sound of this computer, or its microphone.

use std::{
    hash::{BuildHasher, Hasher, RandomState},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use peer_link::Connection;
use sound_stream::{Frame, Packer, Source};

/// a little more than the packets of silence at the end
const HEARD: Duration = Duration::from_millis(1500);

/// When something was last sent or received, for the window. Cheap to set.
pub struct Last {
    zero: Instant,
    /// in milliseconds, 0: never
    at: AtomicU64,
}

impl Default for Last {
    fn default() -> Self {
        Self {
            zero: Instant::now(),
            at: AtomicU64::new(0),
        }
    }
}

impl Last {
    fn elapsed(&self) -> u64 {
        u64::try_from(self.zero.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub fn now(&self) {
        self.at.store(self.elapsed().max(1), Ordering::Relaxed);
    }

    pub fn is_recent(&self) -> bool {
        let at = self.at.load(Ordering::Relaxed);
        at != 0 && u128::from(self.elapsed().saturating_sub(at)) < HEARD.as_millis()
    }
}

/// who gets it
#[derive(Clone)]
pub struct Outgoing(Arc<Inner>);

struct Inner {
    targets: Mutex<Vec<Connection>>,
    /// One for all recordings: the others ignore streams with a number from before.
    packer: Mutex<Packer>,
    last: Last,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Outgoing {
    pub fn new(source: Source) -> Self {
        // every `RandomState` is seeded by the system
        let stream = RandomState::new().build_hasher().finish() as u16;
        Self(Arc::new(Inner {
            targets: Mutex::default(),
            packer: Mutex::new(Packer::new(source, stream)),
            last: Last::default(),
        }))
    }

    pub fn set_targets(&self, targets: Vec<Connection>) {
        *lock(&self.0.targets) = targets;
    }

    pub fn is_sounding(&self) -> bool {
        self.0.last.is_recent()
    }

    /// for what is recorded from now on
    pub fn sender(&self) -> impl FnMut(&[Frame]) + Send + 'static {
        let inner = self.0.clone();
        let mut complained = false;
        move |recorded| {
            let targets = lock(&inner.targets);
            lock(&inner.packer).push(recorded, Instant::now(), |packet| {
                inner.last.now();
                let packet = packet.encode();
                for target in targets.iter() {
                    // the oldest make way if too many wait
                    let sent = target.quic().send_datagram(packet.clone().into());
                    if let Err(e) = sent {
                        if !target.is_closed() && !std::mem::replace(&mut complained, true) {
                            log::error!("cannot send sound: {e}");
                        }
                    }
                }
            });
        }
    }
}
