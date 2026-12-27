//! The sound of this computer, as far as the engine is concerned.

use std::{
    sync::{Arc, Condvar, Mutex, PoisonError, atomic::AtomicBool, mpsc::Receiver},
    thread,
    time::Duration,
};

use camera_stream::{Picture, Size};
use perry_tray::control::{VirtualCamera, VirtualMicrophone};
use sound_stream::Frame;

use super::film::Film;

/// is given what was recorded, from a thread of its own
pub type Heard = Box<dyn FnMut(&[Frame]) + Send>;
/// Fills what is to be played next, from 48 000 frames per second. Called where nothing may
/// wait.
pub type Fill = Box<dyn FnMut(&mut [[f32; 2]]) + Send>;
/// is told why it does not work, and `None` once it does
pub type Trouble = Box<dyn Fn(Option<String>) + Send>;

/// the microphone that programs here can choose
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Watched {
    /// `None`: there is none
    pub microphone: Option<VirtualMicrophone>,
    /// a program listens to it
    pub used: bool,
}

/// is told at first, and after each change
pub type Watch = Box<dyn Fn(Watched) + Send>;

/// for the virtual camera, which there is only on Windows
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub struct Show {
    /// in the right order
    pub pictures: Receiver<Picture>,
    /// is set if one cannot be shown, so that a whole one is needed
    pub broken: Arc<AtomicBool>,
    /// Is told, after each change, which size a program here uses. `None`: there is none.
    pub viewed: Arc<dyn Fn(Option<Size>) + Send + Sync>,
}

/// All go on until what they return is dropped, and are tried again after a problem.
pub trait System: Send + Sync + 'static {
    /// What is to be heard on this computer, except for what [`Self::play`] plays. While
    /// `quiet` is set, it is recorded, but not to be heard here.
    fn record(&self, heard: Heard, quiet: Arc<AtomicBool>, trouble: Trouble) -> Running;
    fn play(&self, fill: Fill, trouble: Trouble) -> Running;
    /// whether `quiet` also silences what [`Self::play`] plays
    fn quiet_is_for_all(&self) -> bool;

    /// The microphone, which is on until this ends. Never the one that [`Self::speak`] uses.
    fn listen(&self, heard: Heard, trouble: Trouble) -> Running;
    /// Asks the user to allow [`Self::listen`], if the system wants that and it was not asked.
    fn ask_to_listen(&self);
    /// like [`Self::play`], for the programs that listen to the virtual microphone
    fn speak(&self, fill: Fill, trouble: Trouble) -> Running;
    fn watch(&self, report: Watch) -> Running;
    /// nobody is at the computer
    fn is_locked(&self) -> bool;

    /// The camera, which is on until this ends.
    fn film(&self, _film: Arc<Film>, trouble: Trouble) -> Running {
        run(
            "filming",
            trouble,
            |_| Err("it cannot be shared".to_owned()),
        )
    }
    /// like [`Self::ask_to_listen`]
    fn ask_to_film(&self) {}
    fn virtual_camera(&self) -> VirtualCamera {
        VirtualCamera::Unavailable
    }
    /// Programs can choose the virtual camera until this ends. Called within a Tokio runtime.
    fn show(&self, _show: Show, trouble: Trouble) -> Running {
        run("the virtual camera", trouble, |_| {
            Err("there is none".to_owned())
        })
    }
}

/// the pause after a problem
const PAUSE: Duration = Duration::from_secs(3);

/// Ends it when it is dropped, without waiting.
pub struct Running(Arc<Stop>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.set(|state| state.stopped = true);
    }
}

impl Running {
    /// End it, and wait until it has, but not longer than `at_most`.
    pub fn end(self, at_most: Duration) {
        if !self.stop().0.wait(at_most, |state| state.ended) {
            log::warn!("the sound does not end in time");
        }
    }

    /// End it, and be able to see whether it has.
    pub fn stop(self) -> Ending {
        Ending(self.0.clone())
    }
}

/// of something that was running
pub struct Ending(Arc<Stop>);

impl Ending {
    pub fn is_over(&self) -> bool {
        self.0.wait(Duration::ZERO, |state| state.ended)
    }
}

#[derive(Default)]
struct Stop {
    state: Mutex<StopState>,
    changed: Condvar,
}

#[derive(Default)]
struct StopState {
    /// it has to end
    stopped: bool,
    ended: bool,
}

impl Stop {
    fn set(&self, change: impl FnOnce(&mut StopState)) {
        change(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
        self.changed.notify_all();
    }

    /// returns whether it is so
    fn wait(&self, at_most: Duration, is_so: impl Fn(&StopState) -> bool) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = (self.changed).wait_timeout_while(state, at_most, |state| !is_so(state));
        is_so(&waited.unwrap_or_else(PoisonError::into_inner).0)
    }
}

/// sets that it has ended, however it does
struct Ends(Arc<Stop>);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.set(|state| state.ended = true);
    }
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
        self.stop.wait(at_most, |state| state.stopped)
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
    let ends = Ends(stop.clone());
    let running = thread::Builder::new().name(name.into()).spawn(move || {
        let _ends = ends;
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
