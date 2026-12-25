//! Stands in for the system's part where there is none yet (Windows). The app does not start
//! the helper there, see [`perry_tray::control::FILES_AVAILABLE`].

use std::{path::Path, thread};

use super::{
    Events,
    system::{Command, Event, Shown, System},
};

pub struct Unavailable(Events);

impl Unavailable {
    pub fn new(events: Events) -> Self {
        Self(events)
    }

    /// the system's event loop, on the main thread
    pub fn run() -> ! {
        loop {
            thread::park();
        }
    }
}

impl System for Unavailable {
    fn command(&self, command: Command) {
        let event = match command {
            Command::Catch(drag) => Event::NotCaught { drag },
            Command::Cancel { drag, .. } => Event::Ended {
                drag,
                dropped: false,
            },
            Command::LetGo(_) | Command::Card { .. } | Command::Fill { .. } => return,
        };
        self.0.system(event);
    }

    fn show_progress(&self, _: &Path, _: Box<dyn Fn() + Send + Sync>) -> Option<Box<dyn Shown>> {
        None
    }
}
