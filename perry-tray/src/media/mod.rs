//! The helper for sound and cameras, `perry --media`: plays the sound of one device on another
//! (ADR 0010), and shows the camera of one on another (ADR 0013). A process of its own, started by
//! the app while either is shared.
//!
//! - [`engine`] knows where the sound of each device is to be played, and has sound
//!   recorded and played accordingly.
//! - [`outgoing`] sends what is recorded, and [`incoming`] plays what arrives. What happens to
//!   the sound itself is in the crate `sound-stream`.
//! - [`film`] sends the pictures of the camera, and [`pictures`] receives them. What is sent is in
//!   the crate `camera-stream`.
//! - [`system`] is the sound and the cameras of this computer.

mod engine;
// only a Mac has a camera that can be shared
#[cfg_attr(windows, allow(dead_code))]
mod film;
mod incoming;
#[cfg(target_os = "macos")]
mod macos;
mod outgoing;
mod pictures;
mod system;
#[cfg(windows)]
mod windows;

#[cfg(test)]
mod tests;

use std::{io, process, sync::Arc, thread, time::Duration};

use perry_tray::control::ToMedia;
use tokio::{runtime::Runtime, sync::mpsc::UnboundedSender};

#[cfg(target_os = "macos")]
use self::macos::Mac as ThisSystem;
#[cfg(windows)]
use self::windows::Windows as ThisSystem;

#[cfg(target_os = "macos")]
pub use self::macos::obs::{change as change_virtual_camera, virtual_camera};
#[cfg(target_os = "macos")]
pub use self::macos::{choose_again, chosen, version_that_runs};
#[cfg(windows)]
pub use self::windows::{is_own_microphone, virtual_camera};
use crate::{
    child,
    helper::{self, service},
};
use engine::{Engine, Options};

/// After the app has closed the input, how long the helper may take to end in order. The app
/// kills it after a second.
const CLOSE: Duration = Duration::from_millis(800);

enum Event {
    App(ToMedia),
    /// the app has closed its end, so the helper has to end
    AppGone,
    Service(service::Event),
    Link(engine::Event),
}

/// Sends events to the engine, from any thread.
#[derive(Clone)]
struct Events(UnboundedSender<Event>);

impl Events {
    /// `false` once the engine is gone
    fn send(&self, event: Event) -> bool {
        self.0.send(event).is_ok()
    }
}

pub fn run() {
    // stdout belongs to the app
    crate::logging::builder("info")
        .target(env_logger::Target::Stderr)
        .init();
    // A release build does the same by itself, and the app starts a new one.
    std::panic::set_hook(Box::new(|panic| {
        log::error!("sound: {panic}");
        process::abort();
    }));
    if let Err(e) = start() {
        log::error!("cannot start the helper for sound: {e}");
        process::exit(1);
    }
}

/// until the app is gone
fn start() -> io::Result<()> {
    #[cfg(windows)]
    windows::restore();
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let events = Events(sender);
    let app = helper::tell_app()?;
    thread::Builder::new().name("stdin".into()).spawn({
        let events = events.clone();
        move || read_app(&events)
    })?;
    let options = Options {
        certificate: Box::new(helper::certificate),
        listen: helper::any_address(),
        // without a rule, the firewall of Windows would ask as soon as others connect
        announce: crate::platform::lets_others_in(),
        connect: Box::new(|events| {
            service::connect(move |event| events.send(Event::Service(event)))
        }),
    };
    let engine = Engine::new(options, Arc::new(ThisSystem), app, events);
    let runtime: Runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(engine.run(receiver));
    // not waiting for the threads that play and record
    process::exit(0)
}

/// until the app closes its end, which ends the helper
fn read_app(events: &Events) {
    child::read("the app", io::stdin().lock(), |message| {
        events.send(Event::App(message));
    });
    log::info!("the app closed the connection");
    events.send(Event::AppGone);
    thread::sleep(CLOSE);
    log::warn!("the helper for sound did not end by itself");
    process::exit(1);
}
