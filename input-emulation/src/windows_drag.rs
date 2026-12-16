//! The Windows side of smoother dragging: what to move and when is decided in `drag.rs`, here a
//! task calls in time for the second half.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use tokio::task::AbortHandle;

use crate::EmulationHandle;
use crate::drag::Drag;
use crate::playout::Distance;
use crate::timer::Timer;
use crate::windows::Motion;

/// shared with the task that moves the second half
type Shared = Drag<Motion>;

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// All movement of the pointer, for the Windows backend.
pub(crate) struct Pointer {
    shared: Arc<Mutex<Shared>>,
    /// runs only while something is left to be moved
    task: Option<AbortHandle>,
    /// made on first use
    timer: Option<Timer>,
}

impl Pointer {
    pub(crate) fn new(motion: Motion) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Drag::new(motion))),
            task: None,
            timer: None,
        }
    }

    /// Whether the drags of `handle` are to be smoothed.
    pub(crate) fn set_smooth(&mut self, handle: EmulationHandle, smooth: bool) {
        lock(&self.shared).set_smooth(handle, smooth, Instant::now());
    }

    /// `handle` moved by `distance` pixels. `dragging` is whether it holds a mouse button.
    pub(crate) fn motion(&mut self, handle: EmulationHandle, distance: Distance, dragging: bool) {
        let wake = {
            let mut shared = lock(&self.shared);
            shared.motion(handle, Instant::now(), distance, dragging);
            shared.next_wake()
        };
        if wake.is_some() {
            self.ensure_task();
        }
    }

    /// Move what is not moved yet, before something that comes after it.
    pub(crate) fn flush(&mut self) {
        lock(&self.shared).flush(Instant::now());
    }

    /// The session of `handle` ends: move the rest.
    pub(crate) fn forget(&mut self, handle: EmulationHandle) {
        let mut shared = lock(&self.shared);
        shared.forget(handle, Instant::now());
        shared.mover.forget(handle);
    }

    /// Move the rest and stop the task.
    pub(crate) fn terminate(&mut self) {
        lock(&self.shared).end(Instant::now());
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    fn ensure_task(&mut self) {
        // a running one looks for the next step after each wait
        if self.task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let timer = self.timer.get_or_insert_with(Timer::new).clone();
        let task = tokio::task::spawn_local(async move {
            loop {
                let wake = lock(&shared).next_wake();
                let Some(at) = wake else { return };
                timer.sleep_until(at).await;
                lock(&shared).advance(Instant::now());
            }
        });
        self.task = Some(task.abort_handle());
    }
}
