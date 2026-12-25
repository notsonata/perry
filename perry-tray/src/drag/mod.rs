//! The helper for files, `perry --files`: dragging files from one device to the other (ADR
//! 0008). A process of its own, started by the app while that is switched on.
//!
//! - [`flow`] decides what happens to a drag, on both sides.
//! - [`engine`] carries it out: it connects the flow with the service ([`service`]), the
//!   other devices ([`link`]), the system ([`system`]) and the app (stdin and stdout).
//! - [`catch`] decides how a drag is taken over, for the system's part, and [`contents`] reads
//!   files for a system that asks for them.
//! - [`early`] has the copies for apps that want them before the drop, and the folders for
//!   files that an app here only promises. [`received`] writes those that are only described.
//!
//! The main thread runs the system's event loop, as windows and drags need it, and a tokio
//! runtime the rest.
//!
//! Names and paths of files are never logged.

mod catch;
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
mod service;
mod system;
mod transfers;
#[cfg(windows)]
mod windows;

#[cfg(test)]
mod tests;

use std::{
    io::{self, Write},
    process,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use file_transfer::RateLimit;
use perry_tray::{
    control::{FromFiles, ToFiles},
    paths,
};
use tokio::sync::mpsc::UnboundedSender;

#[cfg(target_os = "macos")]
use self::macos::Mac as ThisSystem;
#[cfg(windows)]
use self::windows::Windows as ThisSystem;

use crate::child;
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
    let app = write_app()?;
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
        certificate: Box::new(engine::certificate),
        listen: link::any_address(),
        // the firewall of Windows asks before it lets others connect
        announce: !cfg!(windows),
        // the socket is marked as background traffic, which makes way for input
        limit: RateLimit::default(),
        dropped_files: dropped_files.clone(),
        connect: Box::new(service::connect),
    };
    let system = Arc::new(ThisSystem::new(events.clone(), dropped_files));
    let engine = Engine::new(options, system, app, events);
    thread::Builder::new().name("files".into()).spawn(move || {
        runtime.block_on(engine.run(receiver));
        leave();
    })?;
    Ok(())
}

/// what the app is told, on a thread of its own, so that nothing waits for the app
fn write_app() -> io::Result<Box<dyn Fn(FromFiles) + Send>> {
    let (messages, queue) = mpsc::channel::<FromFiles>();
    thread::Builder::new()
        .name("stdout".into())
        .spawn(move || {
            for message in queue {
                let written = serde_json::to_string(&message).map_err(io::Error::from);
                let mut stdout = io::stdout();
                let written = written
                    .and_then(|line| writeln!(stdout, "{line}"))
                    .and_then(|()| stdout.flush());
                // if the app is gone, stdin ends as well
                if let Err(e) = written {
                    log::warn!("cannot reach the app: {e}");
                }
            }
        })?;
    Ok(Box::new(move |message| {
        let _ = messages.send(message);
    }))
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
