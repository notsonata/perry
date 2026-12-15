//! The event loop. It runs on the main thread and owns all UI and state; the
//! IPC threads, the supervisor, dialogs and signals only send [`UserEvent`]s.
//! Nothing here may block on the daemon, or Quit would stop responding.

use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant, SystemTime},
};

use lan_mouse_ipc::{FrontendEvent, FrontendRequest};
#[cfg(windows)]
use perry_tray::uac_helper;
use perry_tray::{
    icon::{IconState, Settle, icon_state},
    menu::{Action, menu_model},
    paths,
    permissions::{Permissions, Reaction, reactions},
    state::{LoginItem, Process, State, UacHelper, approval_description, short_fingerprint},
    uac_helper::{Command, Outcome},
};
use tao::{
    event::{Event, StartCause},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
};
use tray_icon::{
    TrayIconEvent,
    menu::{MenuEvent, MenuId},
};

#[cfg(target_os = "macos")]
use crate::macos::{privacy, process};
#[cfg(windows)]
use crate::windows::{process, uac};
use crate::{
    autostart, instance, ipc, logging,
    platform::{self, Decision},
    supervisor::{self, Supervisor},
    tray::Tray,
};

enum UserEvent {
    Ipc(ipc::Message),
    Daemon(Process),
    /// the macOS grants changed
    #[cfg_attr(windows, allow(dead_code))]
    Permissions(Permissions),
    /// "Launch at login" may have been changed in System Settings
    #[cfg_attr(windows, allow(dead_code))]
    LoginItem(Option<LoginItem>),
    /// the helper service for UAC prompts was found changed
    #[cfg_attr(not(windows), allow(dead_code))]
    UacHelper(Option<UacHelper>),
    /// the helper was installed or removed, or not
    #[cfg_attr(not(windows), allow(dead_code))]
    UacHelperDone(Outcome),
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

/// where launches of the daemon are recorded; only macOS reclaims orphans
fn daemon_record() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return paths::daemon_record(|key| std::env::var(key).ok());
    #[cfg(not(target_os = "macos"))]
    None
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
        settle: Settle::default(),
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
    /// how long the icon has been waiting for the daemon to come up
    settle: Settle,
    /// an approval dialog is open
    asking: bool,
    /// a [`UserEvent::MenuRetry`] is on its way
    retrying_menu: bool,
}

impl App {
    /// create the icon, then start the daemon and the IPC reader
    fn start(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        // before the first menu, so it never claims more than is true
        #[cfg(target_os = "macos")]
        self.check_permissions();
        self.state.set_login_item(autostart::item());
        #[cfg(windows)]
        self.start_uac_helper();
        let icon = self.icon_state();
        self.tray = Some(Tray::new(icon)?);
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
                    record: daemon_record(),
                    is_running: lan_mouse_ipc::is_service_running,
                    server_pid: process::server_pid,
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
        #[cfg(target_os = "macos")]
        {
            self.watch_permissions();
            self.watch_login_item();
        }
        self.refresh();
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn check_permissions(&mut self) {
        let permissions = privacy::current();
        log::info!("{permissions:?}");
        self.state.set_permissions(permissions);
        let exe = std::env::current_exe().ok();
        let bundle = exe.and_then(|exe| paths::app_bundle(&exe));
        self.state.set_relaunchable(bundle.is_some());
    }

    /// follow changes of the grants, and ask for what is missing
    #[cfg(target_os = "macos")]
    fn watch_permissions(&mut self) {
        let Some(permissions) = self.state.permissions() else {
            return;
        };
        let proxy = self.proxy.clone();
        // a revoke must not wait for the event loop to get around to it
        let supervisor = self.supervisor.as_ref().map(|s| s.handle().clone());
        let watched = supervisor.clone();
        let watching = privacy::watch(permissions, move |before, now| {
            supervisor::on_permission_change(watched.as_ref(), before, now, |now| {
                proxy.send_event(UserEvent::Permissions(now)).is_ok()
            })
        });
        if let Err(error) = supervisor::require_watcher(supervisor.as_ref(), watching) {
            self.report_error(error);
        }
        // after the watcher, so a grant given to a prompt is seen
        privacy::initial_prompts();
    }

    /// follow changes made in System Settings, where there is a login item
    #[cfg(target_os = "macos")]
    fn watch_login_item(&mut self) {
        if self.state.login_item().is_none() {
            return;
        }
        let proxy = self.proxy.clone();
        let watching = autostart::watch(move |login_item| {
            proxy.send_event(UserEvent::LoginItem(login_item)).is_ok()
        });
        if let Err(e) = watching {
            self.report_error(format!("cannot watch launch at login: {e}"));
        }
    }

    fn permissions_changed(&mut self, now: Permissions) {
        let Some(before) = self.state.set_permissions(now) else {
            return;
        };
        let adopted = *self.state.process() == Process::Adopted;
        // `Hold` and `Reload` were applied to the supervisor by the watcher
        // thread (`supervisor::on_permission_change`); what is left is UI and IPC
        for reaction in reactions(before, now, adopted) {
            match reaction {
                Reaction::Hold if adopted => self.report_error(
                    "Accessibility revoked: stop the daemon Perry did not start".to_owned(),
                ),
                Reaction::Hold | Reaction::Reload => {}
                Reaction::Reenable => {
                    log::info!("permissions: {reaction:?}");
                    self.request(FrontendRequest::EnableCapture);
                    self.request(FrontendRequest::EnableEmulation);
                }
            }
        }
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

    /// the icon to show; a daemon that is only starting does not count against it
    fn icon_state(&mut self) -> IconState {
        let now = Instant::now();
        if self.settle.update(self.state.attention(), now) {
            // look again when the wait is over
            let proxy = self.proxy.clone();
            thread::spawn(move || {
                thread::sleep(Settle::GRACE + Duration::from_millis(50));
                let _ = proxy.send_event(UserEvent::Refresh);
            });
        }
        icon_state(&self.state, self.settle.settled(now))
    }

    /// bring the icon and the menu up to date
    fn refresh(&mut self) {
        let icon = self.icon_state();
        let Some(tray) = &mut self.tray else { return };
        tray.set_icon_state(icon);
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
            UserEvent::Permissions(permissions) => self.permissions_changed(permissions),
            UserEvent::LoginItem(login_item) => self.state.set_login_item(login_item),
            UserEvent::UacHelper(helper) => self.state.set_uac_helper(helper),
            UserEvent::UacHelperDone(outcome) => {
                self.state.set_uac_helper_busy(false);
                // declining is a decision, not an error
                if let Outcome::Failed(error) = outcome {
                    self.report_error(error);
                }
            }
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
            supervisor.handle().connection_lost();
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
            Action::Relaunch => match platform::relaunch() {
                Ok(()) => return true,
                Err(e) => self.report_error(format!("cannot relaunch: {e}")),
            },
            Action::GrantAccessibility => platform::open_accessibility_settings(),
            Action::GrantInputMonitoring => platform::open_input_monitoring_settings(),
            Action::SetLaunchAtLogin(enabled) => {
                if let Err(e) = autostart::set(enabled) {
                    self.report_error(format!("launch at login: {e}"));
                }
                self.state.set_login_item(autostart::item());
            }
            Action::OpenLoginItems => autostart::open_approval_settings(),
            Action::ShareClipboard(enabled) => {
                self.request(FrontendRequest::ShareClipboard(enabled));
            }
            Action::GrantClipboard => platform::open_clipboard_settings(),
            Action::InstallUacHelper => self.change_uac_helper(Command::Install),
            Action::RemoveUacHelper => self.change_uac_helper(Command::Uninstall),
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
                    supervisor.handle().restart();
                }
            }
        }
        // the menu is only replaced once this click has been dispatched
        let _ = self.proxy.send_event(UserEvent::Refresh);
        false
    }

    /// show the helper's state, and follow it
    #[cfg(windows)]
    fn start_uac_helper(&mut self) {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let beside = uac_helper::beside(&exe);
        match uac::read(&beside) {
            Ok(helper) => self.state.set_uac_helper(helper),
            Err(e) => log::warn!("cannot read the state of the UAC helper: {e}"),
        }
        let proxy = self.proxy.clone();
        let watching = uac::watch(beside, move |helper| {
            proxy.send_event(UserEvent::UacHelper(helper)).is_ok()
        });
        if let Err(e) = watching {
            log::error!("cannot watch the UAC helper: {e}");
        }
    }

    /// Ask, then run the helper elevated. Neither blocks: the answer, the Windows
    /// prompt and the helper itself are waited for on another thread, and the
    /// menu item stays disabled until [`UserEvent::UacHelperDone`].
    #[cfg(windows)]
    fn change_uac_helper(&mut self, command: Command) {
        if self.state.uac_helper_busy() {
            return;
        }
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(e) => return self.report_error(format!("cannot locate the UAC helper: {e}")),
        };
        let beside = uac_helper::beside(&exe);
        let installed = uac::installed_program();
        let Some(program) =
            uac_helper::choose_program(&beside, installed.as_deref(), |p| p.is_file())
        else {
            return self.report_error(format!(
                "{} is not next to perry.exe",
                uac_helper::HELPER_EXE
            ));
        };
        self.state.set_uac_helper_busy(true);
        let confirmation = uac_helper::confirmation(command);
        let proxy = self.proxy.clone();
        platform::ask_confirmation(confirmation.title, &confirmation.text, move |decision| {
            let outcome = match decision {
                Decision::Allow => {
                    log::info!("running {} {}", program.display(), command.arg());
                    let ran = uac::run(command, &program);
                    log::info!("{} {}: {ran:?}", program.display(), command.arg());
                    let outcome = uac_helper::outcome(command, ran);
                    if let Outcome::Failed(_) = outcome {
                        log::error!("{}", uac_helper::failure_hint(command, &program));
                    }
                    outcome
                }
                Decision::Ignore => Outcome::Declined,
            };
            // if it cannot be read, the watch catches up
            uac::publish(&beside, |helper| {
                proxy.send_event(UserEvent::UacHelper(helper)).is_ok()
            });
            let _ = proxy.send_event(UserEvent::UacHelperDone(outcome));
        });
    }

    /// only reachable on Windows, where the menu offers it
    #[cfg(not(windows))]
    fn change_uac_helper(&mut self, _command: Command) {}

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
        FrontendEvent::ClipboardStatus(status) => log::info!("clipboard: {status:?}"),
        FrontendEvent::Controlling(controlling) => log::info!("controlling: {controlling}"),
        FrontendEvent::PublicKeyFingerprint(_) => log::info!("received this device's fingerprint"),
        FrontendEvent::ConnectionAttempt { fingerprint } => {
            log::debug!("connection attempt from {}", short_fingerprint(fingerprint))
        }
        FrontendEvent::Error(e) => log::warn!("daemon error: {e}"),
        other => log::debug!("event: {other:?}"),
    }
}
