//! The event loop. It runs on the main thread and owns all UI and state; the
//! IPC threads, the supervisor, dialogs and signals only send [`UserEvent`]s.
//! Nothing here may block on the daemon, or Quit would stop responding.

use std::{
    path::PathBuf,
    thread,
    time::{Duration, SystemTime},
};

use lan_mouse_ipc::{FrontendEvent, FrontendRequest};
use perry_tray::{
    menu::{Action, menu_model},
    paths,
    state::{Process, State, approval_description, short_fingerprint},
};
use tao::{
    event::{Event, StartCause},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
};
use tray_icon::{
    TrayIconEvent,
    menu::{MenuEvent, MenuId},
};

use crate::{
    instance, ipc, logging,
    platform::{self, Decision},
    supervisor::{self, Supervisor},
    tray::Tray,
};

enum UserEvent {
    Ipc(ipc::Message),
    Daemon(Process),
    Menu(MenuId),
    /// the answer to a dialog opened during `session`
    Approval {
        session: u64,
        fingerprint: String,
        decision: Decision,
    },
    /// update the menu after a click was dispatched
    Refresh,
    /// try again to replace a menu that was open
    MenuRetry,
    Error(String),
    /// termination signal; Windows has none for a windowless app
    #[cfg_attr(windows, allow(dead_code))]
    Quit,
}

/// how soon to try again to replace an open menu
const MENU_RETRY: Duration = Duration::from_millis(200);

pub fn run() {
    let env = |key: &str| std::env::var(key).ok();
    let log_dir = paths::log_dir(cfg!(windows), env)
        .unwrap_or_else(|| std::env::temp_dir().join("Perry").join("logs"));
    logging::init(&log_dir);
    log::info!("perry {} starting", env!("CARGO_PKG_VERSION"));
    // before anything touches the daemon; held until the process ends
    let _instance = match instance::acquire() {
        Ok(Some(guard)) => Some(guard),
        Ok(None) => {
            log::info!("perry is already running, exiting");
            std::process::exit(0);
        }
        // Fail closed: without the claim, two trays could both spawn a daemon.
        Err(e) => {
            log::error!("cannot check for another instance, exiting: {e}");
            std::process::exit(1);
        }
    };

    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // menu bar only: no Dock icon, and don't steal focus on launch
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
        event_loop.set_activate_ignoring_other_apps(false);
    }
    // TODO(A2): macOS permission checks and prompts hook in here.

    let proxy = event_loop.create_proxy();
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event.id));
    })));
    // the menu opens by itself; without a handler these events pile up
    TrayIconEvent::set_event_handler(Some(|_| {}));
    #[cfg(target_os = "macos")]
    {
        let quit_proxy = proxy.clone();
        if let Err(e) = platform::on_termination_signal(move || {
            let _ = quit_proxy.send_event(UserEvent::Quit);
        }) {
            log::error!("cannot handle termination signals: {e}");
        }
    }

    let mut app = App {
        proxy,
        log_dir,
        state: State::default(),
        tray: None,
        writer: None,
        reconnect: None,
        supervisor: None,
        asking: false,
        retrying_menu: false,
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
                if let Err(e) = app.start() {
                    log::error!("cannot create the tray icon: {e}");
                    app.shutdown();
                    *control_flow = ControlFlow::ExitWithCode(1);
                }
            }
            Event::UserEvent(UserEvent::Quit) => {
                app.shutdown();
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Menu(id)) => {
                if app.click(&id) {
                    app.shutdown();
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(event) => app.handle(event),
            // also reached when the system ends the app (logout, shutdown)
            Event::LoopDestroyed => app.shutdown(),
            _ => {}
        }
    })
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    log_dir: PathBuf,
    state: State,
    tray: Option<Tray>,
    /// replaced on every (re)connect
    writer: Option<ipc::Writer>,
    reconnect: Option<ipc::Reconnect>,
    supervisor: Option<Supervisor>,
    /// an approval dialog is open
    asking: bool,
    /// a [`UserEvent::MenuRetry`] is on its way
    retrying_menu: bool,
}

impl App {
    /// create the icon, then start the daemon and the IPC reader
    fn start(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.tray = Some(Tray::new()?);
        self.refresh();
        platform::wake_run_loop();
        log::info!("tray icon created");

        let proxy = self.proxy.clone();
        let started = ipc::spawn(move |message| proxy.send_event(UserEvent::Ipc(message)).is_ok());
        match started {
            Ok(reconnect) => self.reconnect = Some(reconnect),
            Err(e) => self.report_error(format!("cannot start the IPC thread: {e}")),
        }

        match std::env::current_exe() {
            Ok(exe) => {
                let options = supervisor::Options {
                    binary: paths::daemon_binary(&exe, |key| std::env::var(key).ok()),
                    log_file: Some(self.log_dir.join(logging::DAEMON_LOG)),
                    is_running: lan_mouse_ipc::is_service_running,
                };
                let proxy = self.proxy.clone();
                match Supervisor::start(options, move |process| {
                    let _ = proxy.send_event(UserEvent::Daemon(process));
                }) {
                    Ok(supervisor) => self.supervisor = Some(supervisor),
                    Err(e) => self.report_error(format!("cannot supervise the daemon: {e}")),
                }
            }
            Err(e) => self.report_error(format!("cannot locate the daemon: {e}")),
        }
        self.refresh();
        Ok(())
    }

    /// stop the daemon we spawned and remove the icon; safe to call twice
    fn shutdown(&mut self) {
        // drop the session first: queued requests are discarded, not sent
        // while the daemon is being stopped
        if self.writer.take().is_some() {
            if let Some(reconnect) = &self.reconnect {
                reconnect.session_over(self.state.session());
            }
        }
        if let Some(mut supervisor) = self.supervisor.take() {
            log::info!("shutting down");
            supervisor.stop();
            log::info!("bye");
        }
        self.tray = None;
    }

    /// bring the menu up to date
    fn refresh(&mut self) {
        let Some(tray) = &mut self.tray else { return };
        match tray.update(menu_model(&self.state)) {
            Ok(true) => {}
            Ok(false) => self.retry_menu_later(),
            Err(e) => log::error!("cannot update the menu: {e}"),
        }
    }

    fn retry_menu_later(&mut self) {
        if self.retrying_menu {
            return;
        }
        self.retrying_menu = true;
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            thread::sleep(MENU_RETRY);
            let _ = proxy.send_event(UserEvent::MenuRetry);
        });
    }

    fn report_error(&mut self, error: String) {
        log::error!("{error}");
        self.state.set_error(error);
    }

    fn handle(&mut self, event: UserEvent) {
        match event {
            UserEvent::Ipc(message) => self.ipc(message),
            UserEvent::Daemon(process) => self.state.set_process(process),
            UserEvent::Approval {
                session,
                fingerprint,
                decision,
            } => self.decide(session, fingerprint, decision),
            UserEvent::Error(error) => self.report_error(error),
            UserEvent::MenuRetry => self.retrying_menu = false,
            UserEvent::Refresh => {}
            // handled by the event loop, which has to exit
            UserEvent::Menu(_) | UserEvent::Quit => {}
        }
        self.refresh();
    }

    /// messages of a connection that was given up are dropped
    fn ipc(&mut self, message: ipc::Message) {
        match message {
            ipc::Message::Connected {
                session,
                mut writer,
            } => {
                self.state.connected(session);
                let proxy = self.proxy.clone();
                let writer = ipc::Writer::spawn(
                    move |request| writer.request(request),
                    move |error| {
                        let failed = ipc::Message::WriteFailed { session, error };
                        let _ = proxy.send_event(UserEvent::Ipc(failed));
                    },
                );
                match writer {
                    Ok(writer) => {
                        self.writer = Some(writer);
                        // the daemon syncs new frontends on its own; asking as
                        // well does not depend on that
                        self.request(FrontendRequest::Sync);
                    }
                    Err(e) => self.drop_session(format!("cannot start the IPC writer: {e}")),
                }
            }
            ipc::Message::Event { session, event } if self.state.is_current(session) => {
                log_event(&event);
                self.state.apply(*event);
            }
            ipc::Message::Disconnected { session } if self.state.is_current(session) => {
                self.disconnected();
            }
            ipc::Message::WriteFailed { session, error } if self.state.is_current(session) => {
                self.drop_session(format!("cannot reach the daemon: {error}"));
            }
            ipc::Message::Unreachable => self.disconnected(),
            ipc::Message::Event { session, .. }
            | ipc::Message::Disconnected { session }
            | ipc::Message::WriteFailed { session, .. } => {
                log::debug!("dropping a message of the old connection {session}");
            }
        }
    }

    fn disconnected(&mut self) {
        self.writer = None;
        self.state.disconnected();
        if let Some(supervisor) = &self.supervisor {
            supervisor.connection_lost();
        }
    }

    /// give up on an unhealthy connection and have the reader make a new one
    fn drop_session(&mut self, error: String) {
        if let Some(reconnect) = &self.reconnect {
            reconnect.session_over(self.state.session());
        }
        self.disconnected();
        self.report_error(error);
    }

    fn decide(&mut self, session: u64, fingerprint: String, decision: Decision) {
        self.asking = false;
        let short = short_fingerprint(&fingerprint);
        log::info!("approval of {short}: {decision:?}");
        match decision {
            Decision::Allow if !self.state.can_approve(session, &fingerprint) => {
                log::warn!(
                    "not allowing {short}: the daemon connection changed or the request \
                     is gone; the device will ask again"
                );
            }
            Decision::Allow => {
                let description = approval_description(SystemTime::now());
                let request = FrontendRequest::AuthorizeKey(description, fingerprint.clone());
                if self.request(request) {
                    self.state.approve(&fingerprint);
                }
            }
            Decision::Ignore => self.state.ignore(&fingerprint),
        }
    }

    /// queue a request; failures show up in the menu
    fn request(&mut self, request: FrontendRequest) -> bool {
        let Some(writer) = &self.writer else {
            self.report_error("not connected to the daemon".to_owned());
            return false;
        };
        if let Err(e) = writer.try_send(request) {
            self.drop_session(format!("the daemon is not taking requests: {e}"));
            return false;
        }
        true
    }

    /// returns `true` to quit
    fn click(&mut self, id: &MenuId) -> bool {
        let Some((action, retired)) = self.tray.as_ref().and_then(|t| t.action(id)) else {
            log::debug!("ignoring a click on an outdated menu");
            return false;
        };
        // A late click on the menu that was just replaced is honored, except
        // for actions on a peer: its handle may no longer mean the same peer.
        if retired && matches!(action, Action::SetActive(..) | Action::SetPosition(..)) {
            log::info!("ignoring {action:?} from a replaced menu");
            let _ = self.proxy.send_event(UserEvent::Refresh);
            return false;
        }
        log::info!("menu: {action:?}");
        // a native check item toggles itself on click: restore it
        if let Some(tray) = &mut self.tray {
            tray.reapply();
        }
        self.state.clear_error();
        match action {
            Action::Quit => return true,
            Action::SetActive(handle, active) => {
                self.request(FrontendRequest::Activate(handle, active));
            }
            Action::SetPosition(handle, pos) => {
                // every request rewrites config.toml, so skip no-ops
                if self.state.peer(handle).is_some_and(|p| p.config.pos != pos) {
                    self.request(FrontendRequest::UpdatePosition(handle, pos));
                }
            }
            Action::CopyFingerprint => self.copy_fingerprint(),
            Action::Approve(fingerprint) => {
                if !self.asking {
                    self.asking = true;
                    let proxy = self.proxy.clone();
                    let session = self.state.session();
                    let fp = fingerprint.clone();
                    platform::ask_approval(&fingerprint, move |decision| {
                        let _ = proxy.send_event(UserEvent::Approval {
                            session,
                            fingerprint: fp,
                            decision,
                        });
                    });
                }
            }
            Action::EnableCapture => {
                self.request(FrontendRequest::EnableCapture);
            }
            Action::EnableEmulation => {
                self.request(FrontendRequest::EnableEmulation);
            }
            Action::OpenConfig => {
                match paths::config_file(cfg!(windows), |key| std::env::var(key).ok()) {
                    Some(path) => platform::open_text_file(&path, self.error_sender()),
                    None => self.report_error("cannot locate the config file".to_owned()),
                }
            }
            Action::OpenLogs => platform::open_folder(&self.log_dir, self.error_sender()),
            Action::RestartDaemon => {
                if let Some(supervisor) = &self.supervisor {
                    supervisor.restart();
                }
            }
        }
        // the menu is only replaced once this click has been dispatched
        let _ = self.proxy.send_event(UserEvent::Refresh);
        false
    }

    fn error_sender(&self) -> impl FnOnce(String) + Send + 'static {
        let proxy = self.proxy.clone();
        move |error| {
            let _ = proxy.send_event(UserEvent::Error(error));
        }
    }

    fn copy_fingerprint(&mut self) {
        let Some(fingerprint) = self.state.fingerprint() else {
            return;
        };
        let copied = arboard::Clipboard::new().and_then(|mut c| c.set_text(fingerprint));
        if let Err(e) = copied {
            self.report_error(format!("cannot copy to the clipboard: {e}"));
        }
    }
}

fn log_event(event: &FrontendEvent) {
    match event {
        FrontendEvent::Enumerate(clients) => log::info!("daemon has {} client(s)", clients.len()),
        FrontendEvent::CaptureStatus(status) => log::info!("capture: {status:?}"),
        FrontendEvent::EmulationStatus(status) => log::info!("emulation: {status:?}"),
        FrontendEvent::PublicKeyFingerprint(_) => log::info!("received this device's fingerprint"),
        FrontendEvent::ConnectionAttempt { fingerprint } => {
            log::debug!("connection attempt from {}", short_fingerprint(fingerprint))
        }
        FrontendEvent::Error(e) => log::warn!("daemon error: {e}"),
        other => log::debug!("event: {other:?}"),
    }
}
