//! The helper for files, `perry --files`: dragging files from one device to the other (ADR
//! 0008), and copying them and everything else that the service does not share (ADR 0012). A
//! process of its own, started by the app while one of the two is switched on.
//!
//! - [`flow`] decides what happens to a drag, on both sides.
//! - [`engine`] carries it out: it connects the flow with the service, the
//!   other devices ([`link`]), the system ([`system`]) and the app (stdin and stdout).
//! - [`catch`] decides how a drag is taken over, for the system's part, and [`contents`] reads
//!   files for a system that asks for them.
//! - [`clip`] is what is copied, and the clipboard.
//! - [`early`] has the copies for apps that want them before the drop, and the folders for
//!   files that an app here only promises. [`received`] writes those that are only described.
//!
//! The main thread runs the system's event loop, as windows and drags need it, and a tokio
//! runtime the rest.
//!
//! Names and paths of files are never logged.

mod catch;
mod clip;
// only Windows reads the contents by itself
#[cfg_attr(not(windows), allow(dead_code))]
mod contents;
mod early;
mod engine;
mod flow;
mod link;
#[cfg(target_os = "macos")]
mod macos;
#[cfg_attr(not(windows), allow(dead_code))]
mod received;
mod system;
mod transfers;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::input;

#[cfg(test)]
mod tests;

use std::{io, process, sync::Arc, thread, time::Duration};

use file_transfer::RateLimit;
use perry_tray::{control::ToFiles, paths};
use tokio::sync::mpsc::UnboundedSender;

#[cfg(target_os = "macos")]
use self::macos::{Mac as ThisSystem, clip::General as Clipboard};
#[cfg(windows)]
use self::windows::{Windows as ThisSystem, clip::General as Clipboard};

use crate::{
    child,
    helper::{self, service},
};
use clip::Watcher;
use engine::{Engine, Options};

/// After the app has closed the input, how long the helper may take to end in order. The app
/// kills it after a second.
const CLOSE: Duration = Duration::from_millis(800);

enum Event {
    App(ToFiles),
    /// the app has closed its end, so the helper has to end
    AppGone,
    Service(service::Event),
    System(system::Event),
    Link(link::Event),
    Transfer(engine::Event),
}

/// Sends events to the engine, from any thread. `false` once it is gone.
#[derive(Clone)]
struct Events(UnboundedSender<Event>);

impl Events {
    fn service(&self, event: service::Event) -> bool {
        self.0.send(Event::Service(event)).is_ok()
    }

    fn system(&self, event: system::Event) {
        // one that is not answered, as nobody is left, would have the target wait
        if let Err(e) = self.0.send(Event::System(event)) {
            if let Event::System(event) = e.0 {
                event.refuse();
            }
        }
    }

    fn link(&self, event: link::Event) {
        let _ = self.0.send(Event::Link(event));
    }

    fn transfer(&self, event: engine::Event) {
        let _ = self.0.send(Event::Transfer(event));
    }
}

pub fn run() {
    // stdout belongs to the app
    crate::logging::builder("info")
        .target(env_logger::Target::Stderr)
        .init();
    // Whatever is broken, no window must stay, and the app starts a new one. A release build
    // does the same by itself.
    std::panic::set_hook(Box::new(|panic| {
        let at = panic.location().map(ToString::to_string);
        log::error!("files: crashed at {}", at.unwrap_or_default());
        // the message may quote what it is about, such as the name of a file
        log::debug!("{panic}");
        process::abort();
    }));
    if let Err(e) = start() {
        log::error!("cannot start the helper for files: {e}");
        process::exit(1);
    }
    ThisSystem::run()
}

fn start() -> io::Result<()> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let events = Events(sender);
    let app = helper::tell_app()?;
    thread::Builder::new().name("stdin".into()).spawn({
        let events = events.clone();
        move || read_app(&events)
    })?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let dropped_files = paths::dropped_files(cfg!(windows), |key| std::env::var(key).ok());
    let options = Options {
        certificate: Box::new(helper::certificate),
        listen: helper::any_address(),
        // without a rule, the firewall of Windows would ask as soon as others connect
        announce: crate::platform::lets_others_in(),
        // the socket is marked as background traffic, which makes way for input
        limit: RateLimit::default(),
        dropped_files: dropped_files.clone(),
        copied_files: paths::copied_files(cfg!(windows), |key| std::env::var(key).ok()),
        watch: Box::new({
            let events = events.clone();
            move |report| {
                let events = events.clone();
                Watcher::spawn(move || Clipboard::new(events), report)
            }
        }),
        connect: Box::new(|events| service::connect(move |event| events.service(event))),
    };
    let system = Arc::new(ThisSystem::new(events.clone(), dropped_files));
    let engine = Engine::new(options, system, app, events);
    thread::Builder::new().name("files".into()).spawn(move || {
        runtime.block_on(engine.run(receiver));
        leave();
    })?;
    Ok(())
}

/// until the app closes its end, which ends the helper
fn read_app(events: &Events) {
    child::read("the app", io::stdin().lock(), |message| {
        let _ = events.0.send(Event::App(message));
    });
    log::info!("the app closed the connection");
    let _ = events.0.send(Event::AppGone);
    thread::sleep(CLOSE);
    log::warn!("the helper for files did not end by itself");
    leave();
}

/// Ends the process while its main thread is still in the system's event loop.
fn leave() -> ! {
    // SAFETY: Nothing that an orderly `exit` would run is needed, and some of it must not run
    // next to the event loop.
    #[cfg(unix)]
    unsafe {
        libc::_exit(0)
    }
    // It would also wait for what other programs still ask of the windows.
    #[cfg(windows)]
    self::windows::end(0)
}
