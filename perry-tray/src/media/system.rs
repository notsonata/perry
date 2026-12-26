//! The sound of this computer, as far as the engine is concerned.

use std::{
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread,
    time::Duration,
};

use sound_stream::Frame;

/// is given what was recorded, from a thread of its own
pub type Heard = Box<dyn FnMut(&[Frame]) + Send>;
/// Fills what is to be played next, from 48 000 frames per second. Called where nothing may
/// wait.
pub type Fill = Box<dyn FnMut(&mut [[f32; 2]]) + Send>;
/// is told why it does not work, and `None` once it does
pub type Trouble = Box<dyn Fn(Option<String>) + Send>;

/// Both go on until what they return is dropped, and are tried again after a problem.
pub trait System: Send + Sync + 'static {
    /// what is to be heard on this computer, except for what [`Self::play`] plays
    fn record(&self, heard: Heard, trouble: Trouble) -> Running;
    fn play(&self, fill: Fill, trouble: Trouble) -> Running;
}

/// the pause after a problem
const PAUSE: Duration = Duration::from_secs(3);

/// Ends it when it is dropped, without waiting.
pub struct Running(Arc<Stop>);

impl Drop for Running {
    fn drop(&mut self) {
        *self
            .0
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        self.0.changed.notify_all();
    }
}

#[derive(Default)]
struct Stop {
    stopped: Mutex<bool>,
    changed: Condvar,
}

/// for the work of [`run`]
pub struct Control {
    stop: Arc<Stop>,
    trouble: Trouble,
}

impl Control {
    /// it has started
    pub fn works(&self) {
        (self.trouble)(None);
    }

    /// Wait until it has to end, but not longer than `at_most`. Returns whether it has to.
    pub fn stopped_within(&self, at_most: Duration) -> bool {
        let stopped = self.stop.stopped.lock();
        let stopped = stopped.unwrap_or_else(PoisonError::into_inner);
        let waited = (self.stop.changed).wait_timeout_while(stopped, at_most, |stopped| !*stopped);
        *waited.unwrap_or_else(PoisonError::into_inner).0
    }
}

/// Do this on a thread of its own, again after a problem. It ends without one when
/// [`Control::stopped_within`] says so.
pub fn run(
    name: &'static str,
    trouble: Trouble,
    mut work: impl FnMut(&Control) -> Result<(), String> + Send + 'static,
) -> Running {
    let stop = Arc::<Stop>::default();
    let control = Control {
        stop: stop.clone(),
        trouble,
    };
    let running = thread::Builder::new().name(name.into()).spawn(move || {
        // not again and again
        let mut last = None;
        while let Err(e) = work(&control) {
            if last.as_ref() != Some(&e) {
                log::error!("{name}: {e}");
            }
            (control.trouble)(Some(e.clone()));
            last = Some(e);
            if control.stopped_within(PAUSE) {
                return;
            }
        }
    });
    if let Err(e) = running {
        log::error!("{name}: cannot start a thread: {e}");
    }
    Running(stop)
}
