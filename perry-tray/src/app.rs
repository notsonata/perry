//! The event loop. It runs on the main thread and owns all UI and state; the
//! IPC threads, the supervisor, dialogs and signals only send [`UserEvent`]s.
//! Nothing here may block on the daemon, or Quit would stop responding.

use std::{
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};

use lan_mouse_ipc::{FrontendEvent, FrontendRequest};
#[cfg(windows)]
use perry_tray::uac_helper;
use perry_tray::{
    control::{
        Access, CameraSettings, FILES_AVAILABLE, Firewall, Listen, Page, SOUND_AVAILABLE,
        SoundSettings, ToApp,
    },
    icon::{IconState, Settle, icon_state},
    menu::{Action, menu_model},
    paths,
    permissions::{Permissions, Reaction, reactions},
    settings::Settings,
    state::{LoginItem, Process, Shared, State, UacHelper, approval_description},
    uac_helper::{Command, Outcome},
};
use tao::{
    event::{Event, StartCause},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
};
use tray_icon::menu::{MenuEvent, MenuId};

#[cfg(target_os = "macos")]
use crate::macos::{privacy, process};
#[cfg(windows)]
use crate::windows::{process, uac};
use crate::{
    autostart, child,
    cover::{self, Cover},
    files,
    files_host::{self, FilesHost},
    instance, ipc, logging, look,
    media_host::{self, Installs, MediaHost},
    platform::{self, Decision},
    supervisor::{self, Supervisor},
    tray::Tray,
    window_host::{self, WindowHost},
};

enum UserEvent {
    Ipc(ipc::Message),
    Daemon(Process),
    /// the macOS grants changed
    #[cfg_attr(windows, allow(dead_code))]
    Permissions(Permissions),
    /// "Launch at login" may have been changed outside of Perry
    LoginItem(Option<LoginItem>),
    /// the helper service for UAC prompts was found changed
    #[cfg_attr(not(windows), allow(dead_code))]
    UacHelper(Option<UacHelper>),
    /// the helper was installed or removed, or not
    #[cfg_attr(not(windows), allow(dead_code))]
    UacHelperDone(Outcome),
    Menu(MenuId),
    /// from the settings window with this number
    Window(u64, window_host::Event),
    /// from the helper for files with this number
    Files(u64, files_host::Event),
    Media(u64, media_host::Event),
    /// it was installed or removed, or that failed
    Installed(Installs, Result<(), String>),
    /// others can connect now, or that failed
    FirewallOpened(Result<(), String>),
    /// ask the daemon about its connections
    Poll,
    /// the answer to a dialog opened during `session`
    Approval {
        session: u64,
        fingerprint: String,
        decision: Decision,
    },
    /// update the menu after a click was dispatched
    Refresh,
    /// see [`Cover::again`]
    Cover,
    /// the menu opens
    MenuOpened,
    /// draw the texts that move in the open menu
    MenuFrame,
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

/// How often the daemon is asked for the list of peers: it does not tell by itself when
/// a connection to one of them begins or ends.
const POLL: Duration = Duration::from_secs(5);

/// how soon to try again to replace an open menu
const MENU_RETRY: Duration = Duration::from_millis(200);

/// after this time a menu that was announced is open
const MENU_OPENS: Duration = Duration::from_millis(500);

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

    let logs = [logging::TRAY_LOG, logging::DAEMON_LOG].map(|name| log_dir.join(name));
    if let Err(e) = logging::limit_sizes(logs.to_vec()) {
        log::error!("cannot watch the size of the logs: {e}");
    }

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
    #[cfg(target_os = "macos")]
    tray_icon::TrayIconEvent::set_event_handler(Some(|_| {}));
    let menu_proxy = proxy.clone();
    platform::on_menu(move || {
        let _ = menu_proxy.send_event(UserEvent::MenuOpened);
    });
    #[cfg(target_os = "macos")]
    {
        let quit_proxy = proxy.clone();
        if let Err(e) = platform::on_termination_signal(move || {
            let _ = quit_proxy.send_event(UserEvent::Quit);
        }) {
            log::error!("cannot handle termination signals: {e}");
        }
    }

    let settings_file = paths::settings_file(cfg!(windows), env);
    let (window_proxy, files_proxy, media_proxy) = (proxy.clone(), proxy.clone(), proxy.clone());
    let app_log = log_dir.join(logging::TRAY_LOG);
    let media_log = app_log.clone();
    let mut app = App {
        settings: load_settings(settings_file.as_deref()),
        settings_file,
        window: WindowHost::new(move |id, event| {
            let _ = window_proxy.send_event(UserEvent::Window(id, event));
        }),
        files: FilesHost::new(
            move || child::command(files_host::FILES_ARG, &app_log),
            move |id, event| {
                let _ = files_proxy.send_event(UserEvent::Files(id, event));
            },
        ),
        media: MediaHost::new(
            move || child::command(media_host::MEDIA_ARG, &media_log),
            move |id, event| {
                let _ = media_proxy.send_event(UserEvent::Media(id, event));
            },
        ),
        lets_others_in: platform::lets_others_in(),
        opening_firewall: false,
        proxy,
        log_dir,
        state: State::default(),
        tray: None,
        cover: Cover::default(),
        writer: None,
        reconnect: None,
        supervisor: None,
        settle: Settle::default(),
        asking: false,
        retrying_menu: false,
        menu_opened: None,
        frame_due: false,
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
            Event::UserEvent(UserEvent::Window(id, event)) => {
                if app.window_event(id, event) {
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

/// a missing or broken file means the defaults
/// put the device into the set, or take it out
fn load_settings(file: Option<&Path>) -> Settings {
    let Some(file) = file else {
        return Settings::default();
    };
    match files::read(file) {
        Ok(contents) => Settings::decode(&contents).unwrap_or_else(|| {
            log::warn!("ignoring {}: it is damaged", file.display());
            Settings::default()
        }),
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                log::warn!("cannot read {}: {e}", file.display());
            }
            Settings::default()
        }
    }
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    settings: Settings,
    /// where they are kept
    settings_file: Option<PathBuf>,
    window: WindowHost,
    files: FilesHost,
    media: MediaHost,
    /// see [`platform::lets_others_in`]
    lets_others_in: bool,
    /// the user is asked about it
    opening_firewall: bool,
    log_dir: PathBuf,
    state: State,
    tray: Option<Tray>,
    cover: Cover,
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
    /// when, if it still is
    menu_opened: Option<Instant>,
    /// a [`UserEvent::MenuFrame`] is on its way
    frame_due: bool,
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
                    settings: self.settings.clone(),
                    record: daemon_record(),
                    is_running: lan_mouse_ipc::is_service_running,
                    server_pid: process::server_pid,
                };
                let proxy = self.proxy.clone();
                match Supervisor::start(options, move |process| {
                    let _ = proxy.send_event(UserEvent::Daemon(process));
                }) {
                    Ok(supervisor) => self.supervisor = Some(supervisor),
                    Err(e) => self.report_error(format!("cannot watch over the service: {e}")),
                }
            }
            Err(e) => self.report_error(format!("cannot locate the service: {e}")),
        }
        self.files
            .set_drag(FILES_AVAILABLE && self.settings.drag_files);
        self.media.set(self.settings.sound.clone());
        self.media.set_driver(platform::virtual_microphone());
        let virtual_camera = platform::virtual_camera();
        self.media.set_virtual_camera(virtual_camera);
        self.set_camera(|camera| camera.settle(virtual_camera));
        #[cfg(target_os = "macos")]
        self.watch_permissions();
        self.watch_login_item();
        let proxy = self.proxy.clone();
        let polling = thread::Builder::new().name("poll".into()).spawn(move || {
            while proxy.send_event(UserEvent::Poll).is_ok() {
                thread::sleep(POLL);
            }
        });
        if let Err(e) = polling {
            self.report_error(format!("cannot follow connections: {e}"));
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

    /// follow changes made outside of Perry, where there is a login item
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
                    "Accessibility revoked: quit the Lan Mouse that Perry did not start".to_owned(),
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

    /// end the window, the helpers and the daemon we spawned, and remove the icon; safe to call twice
    fn shutdown(&mut self) {
        // all end while the daemon is being stopped
        self.cover.update(false);
        self.window.begin_close();
        self.files.begin_close();
        self.media.begin_close();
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
        self.window.finish();
        self.files.finish();
        self.media.finish();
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

    /// bring the icon, the menu and the window up to date
    fn refresh(&mut self) {
        self.update_cover();
        let icon = self.icon_state();
        if self.window.is_open() {
            let status = self.window_status();
            self.window.set_status(status);
        }
        let settled = self.settled();
        self.state.set_sound(self.media.status());
        self.state.set_camera(self.media.camera());
        let Some(tray) = &mut self.tray else { return };
        tray.set_icon_state(icon);
        match tray.update(menu_model(&self.state, settled)) {
            Ok(true) => {}
            Ok(false) => self.retry_menu_later(),
            Err(e) => log::error!("cannot update the menu: {e}"),
        }
        self.draw_menu();
    }

    /// programs here must not take the pointer that was left behind for one that rests on them
    fn update_cover(&mut self) {
        let more = self.cover.update(self.state.controlling());
        self.cover_again(more);
    }

    fn cover_again(&self, more: bool) {
        if more {
            let proxy = self.proxy.clone();
            thread::spawn(move || {
                thread::sleep(cover::AGAIN);
                let _ = proxy.send_event(UserEvent::Cover);
            });
        }
    }

    /// see [`Settle`]; only [`App::icon_state`] updates it
    fn settled(&self) -> bool {
        self.settle.settled(Instant::now())
    }

    fn window_status(&self) -> perry_tray::control::Status {
        let is_needed = self.media.is_needed() || self.files.is_needed();
        self.state.window_status(
            self.settled(),
            &self.settings,
            Shared {
                firewall: (!self.lets_others_in && is_needed).then_some(Firewall {
                    busy: self.opening_firewall,
                }),
                files: FILES_AVAILABLE.then(|| self.files.status()),
                sound: SOUND_AVAILABLE.then(|| self.media.status()),
                camera: SOUND_AVAILABLE.then(|| self.media.camera()),
            },
            &self.log_dir.join(logging::DAEMON_LOG),
            &self.log_dir.join(logging::TRAY_LOG),
        )
    }

    fn open_window(&mut self, page: Page) {
        let status = self.window_status();
        let app_log = self.log_dir.join(logging::TRAY_LOG);
        let command = || child::command(window_host::WINDOW_ARG, &app_log);
        if let Err(e) = self.window.show(page, status, command) {
            self.report_error(format!("cannot open the window: {e}"));
        }
    }

    /// Returns `true` to quit. What a window said before it was closed still counts, but
    /// nothing from one that was replaced.
    fn window_event(&mut self, id: u64, event: window_host::Event) -> bool {
        if !self.window.is_current(id) {
            return false;
        }
        let quit = match event {
            window_host::Event::Message(message) => self.window_request(message),
            window_host::Event::Closed => {
                self.window.closed();
                false
            }
        };
        if !quit {
            self.refresh();
        }
        quit
    }

    /// returns `true` to quit
    fn window_request(&mut self, message: ToApp) -> bool {
        match &message {
            ToApp::IgnoreDevice(fp) => log::info!("window: ignore {}", device_names::short(fp)),
            // without the fingerprint
            ToApp::PlaySoundOn(_) => log::info!("window: play sound somewhere else"),
            ToApp::PlaySoundOf { device, on } => {
                let device = device_names::short(device);
                log::info!("window: play the sound of {device}: {on:?}");
            }
            ToApp::OfferMicrophone(access) => {
                log::info!("window: the microphone may be used by {}", short(access));
            }
            ToApp::UseMicrophoneOf(_) => log::info!("window: use another microphone"),
            ToApp::StopMicrophoneOf(_) => log::info!("window: stop using a microphone"),
            ToApp::OfferCamera(access) => {
                log::info!("window: the camera may be used by {}", short(access));
            }
            ToApp::UseCameraOf(_) => log::info!("window: use another camera"),
            ToApp::StopCameraOf(_) => log::info!("window: stop using a camera"),
            other => {
                log::info!("window: {other:?}");
                self.state.clear_error();
            }
        }
        match message {
            ToApp::StartService => self.start_service(),
            ToApp::StopService => self.stop_service(),
            ToApp::RestartService => self.restart_service(),
            ToApp::SetDetailedLogs(enabled) => self.set_detailed_logs(enabled),
            ToApp::SetDragFiles(enabled) => self.set_drag_files(enabled && FILES_AVAILABLE),
            ToApp::CancelTransfer(id) => self.files.cancel(id),
            ToApp::ShareSound(shared) => {
                self.set_sound(|sound| sound.shared = shared && SOUND_AVAILABLE);
            }
            ToApp::PlaySoundOn(output) => self.set_sound(|sound| sound.output = output),
            ToApp::PlaySoundOf { device, on } => self.media.choose(device, on),
            ToApp::OfferMicrophone(access) => self.set_sound(|sound| sound.microphone = access),
            ToApp::UseMicrophoneOf(device) => {
                self.set_sound(|sound| sound.use_microphone_of(device));
            }
            ToApp::StopMicrophoneOf(device) => {
                self.set_sound(|sound| sound.stop_microphone_of(device));
            }
            ToApp::InstallVirtualMicrophone => self.install(Installs::Microphone, true),
            ToApp::RemoveVirtualMicrophone => self.install(Installs::Microphone, false),
            ToApp::ShareCamera(shared) => {
                self.set_camera(|camera| camera.shared = Some(shared && SOUND_AVAILABLE));
            }
            ToApp::OfferCamera(access) => self.set_camera(|camera| camera.offered_to = access),
            ToApp::UseCameraOf(device) => {
                self.set_camera(|camera| camera.use_camera_of(device));
            }
            ToApp::StopCameraOf(device) => {
                self.set_camera(|camera| camera.stop_camera_of(device));
            }
            ToApp::InstallVirtualCamera => self.install(Installs::Camera, true),
            ToApp::RemoveVirtualCamera => self.install(Installs::Camera, false),
            ToApp::SetLaunchAtLogin(enabled) => self.set_launch_at_login(enabled),
            ToApp::OpenLoginItems => autostart::open_approval_settings(),
            ToApp::InstallUacHelper => self.change_uac_helper(Command::Install),
            ToApp::RemoveUacHelper => self.change_uac_helper(Command::Uninstall),
            ToApp::OpenFirewall => self.open_firewall(),
            ToApp::GrantAccessibility => platform::open_accessibility_settings(),
            ToApp::GrantInputMonitoring => platform::open_input_monitoring_settings(),
            ToApp::GrantClipboard => platform::open_clipboard_settings(),
            ToApp::IgnoreDevice(fingerprint) => self.state.ignore(&fingerprint),
            ToApp::Relaunch => return self.relaunch(),
            ToApp::OpenConfig => {
                match paths::config_file(cfg!(windows), |key| std::env::var(key).ok()) {
                    Some(path) => platform::open_text_file(&path, self.error_sender()),
                    None => self.report_error("cannot locate the config file".to_owned()),
                }
            }
            ToApp::OpenLogFolder => platform::open_folder(&self.log_dir, self.error_sender()),
        }
        false
    }

    /// returns `true` to quit, which the new instance waits for
    fn relaunch(&mut self) -> bool {
        match platform::relaunch() {
            Ok(()) => true,
            Err(e) => {
                self.report_error(format!("cannot relaunch: {e}"));
                false
            }
        }
    }

    fn start_service(&mut self) {
        self.change_settings(|settings| settings.stopped = false);
        if let Some(supervisor) = &self.supervisor {
            supervisor.handle().start();
        }
    }

    fn stop_service(&mut self) {
        if self.refuse_foreign() {
            return;
        }
        self.change_settings(|settings| settings.stopped = true);
        if let Some(supervisor) = &self.supervisor {
            supervisor.handle().stop();
        }
    }

    fn restart_service(&mut self) {
        if self.refuse_foreign() {
            return;
        }
        self.change_settings(|settings| settings.stopped = false);
        if let Some(supervisor) = &self.supervisor {
            supervisor.handle().restart();
        }
    }

    /// Neither the menu nor the window offers it, but a click may be late.
    fn refuse_foreign(&mut self) -> bool {
        let foreign = *self.state.process() == Process::Adopted;
        if foreign {
            self.report_error("Perry did not start this service and cannot stop it".to_owned());
        }
        foreign
    }

    fn set_detailed_logs(&mut self, enabled: bool) {
        self.change_settings(|settings| settings.detailed_logs = enabled);
        if let Some(supervisor) = &self.supervisor {
            supervisor.handle().set_detailed_logs(enabled);
        }
    }

    fn set_drag_files(&mut self, enabled: bool) {
        self.change_settings(|settings| settings.drag_files = enabled);
        self.files.set_drag(enabled);
    }

    fn set_sound(&mut self, change: impl FnOnce(&mut SoundSettings)) {
        self.change_settings(|settings| change(&mut settings.sound));
        self.media.set(self.settings.sound.clone());
    }

    /// where the sound of all devices is played
    fn listen(&mut self, listen: &Listen) {
        let sound = self.state.sound();
        let (own, others) = sound.outputs_for(listen);
        let devices: Vec<_> = sound.links.iter().map(|l| l.device.clone()).collect();
        self.set_sound(|sound| sound.output = own);
        for device in devices {
            self.media.choose(device, others);
        }
    }

    fn set_camera(&mut self, change: impl FnOnce(&mut CameraSettings)) {
        self.change_settings(|settings| change(&mut settings.camera));
        self.media.set_camera(self.settings.camera.clone());
    }

    /// Let other computers connect. Windows asks for permission, which is waited for on another
    /// thread.
    fn open_firewall(&mut self) {
        if std::mem::replace(&mut self.opening_firewall, true) {
            return;
        }
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let _ = proxy.send_event(UserEvent::FirewallOpened(platform::open_firewall()));
        });
    }

    /// The helpers only look at it when they start.
    fn look_at_firewall(&mut self) {
        let lets_others_in = platform::lets_others_in();
        if std::mem::replace(&mut self.lets_others_in, lets_others_in) != lets_others_in {
            self.files.restart();
            self.media.restart();
        }
    }

    /// Install or remove it. The system asks for permission, which is waited for on another
    /// thread.
    fn install(&mut self, what: Installs, install: bool) {
        if std::mem::replace(self.media.changing(what), true) {
            return;
        }
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let done = match what {
                Installs::Microphone => platform::change_virtual_microphone(install),
                Installs::Camera => platform::change_virtual_camera(install),
            };
            let _ = proxy.send_event(UserEvent::Installed(what, done));
        });
    }

    fn change_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        let before = self.settings.clone();
        change(&mut self.settings);
        let Some(file) = self
            .settings_file
            .as_ref()
            .filter(|_| self.settings != before)
        else {
            return;
        };
        if let Err(e) = files::write(file, &self.settings.encode()) {
            self.report_error(format!("this will not be remembered: {e}"));
        }
    }

    fn set_launch_at_login(&mut self, enabled: bool) {
        if let Err(e) = autostart::set(enabled) {
            self.report_error(format!("launch at login: {e}"));
        }
        self.state.set_login_item(autostart::item());
    }

    /// Move the long texts of the menu for as long as it is open.
    fn draw_menu(&mut self) {
        let Some(tray) = &mut self.tray else { return };
        let Some(opened) = self.menu_opened else {
            return;
        };
        let open = opened.elapsed();
        // on Windows it is announced a moment before
        if open > MENU_OPENS && !platform::menu_shown() {
            self.menu_opened = None;
            // the next time, they start at the beginning
            tray.set_open(Duration::ZERO);
            return;
        }
        tray.set_open(open);
        if tray.moves() && !self.frame_due {
            self.frame_due = true;
            let proxy = self.proxy.clone();
            thread::spawn(move || {
                thread::sleep(look::FRAME);
                let _ = proxy.send_event(UserEvent::MenuFrame);
            });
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
            UserEvent::Daemon(process) => {
                if process == Process::Spawned {
                    if let Some(reconnect) = &self.reconnect {
                        reconnect.soon();
                    }
                    self.files.connect();
                    self.media.connect();
                }
                self.state.set_process(process);
            }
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
            UserEvent::Files(id, event) => self.files.event(id, event),
            UserEvent::Media(id, event) => {
                if let Some(output) = self.media.event(id, event) {
                    log::info!("another device chose where the sound is played");
                    self.set_sound(|sound| sound.output = output);
                }
            }
            UserEvent::Installed(what, done) => {
                *self.media.changing(what) = false;
                match what {
                    Installs::Microphone => self.media.set_driver(platform::virtual_microphone()),
                    Installs::Camera => self.media.set_virtual_camera(platform::virtual_camera()),
                }
                // the driver for the microphone comes with a rule for it
                self.look_at_firewall();
                if let Err(e) = done {
                    self.report_error(e);
                }
            }
            UserEvent::FirewallOpened(done) => {
                self.opening_firewall = false;
                self.look_at_firewall();
                if let Err(e) = done {
                    self.report_error(e);
                }
            }
            UserEvent::MenuRetry => self.retrying_menu = false,
            UserEvent::MenuOpened => self.menu_opened = Some(Instant::now()),
            UserEvent::MenuFrame => {
                self.frame_due = false;
                return self.draw_menu();
            }
            UserEvent::Poll => {
                if self.writer.is_some() {
                    self.request(FrontendRequest::Enumerate());
                }
            }
            UserEvent::Refresh => {}
            UserEvent::Cover => {
                let more = self.cover.again(self.state.controlling());
                self.cover_again(more);
            }
            // handled by the event loop, which has to exit
            UserEvent::Menu(_) | UserEvent::Window(..) | UserEvent::Quit => {}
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
                if let Some(supervisor) = &self.supervisor {
                    supervisor.handle().connected();
                }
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
                // while there is no service, it stays as it was
                if let Some(status) = self.state.clipboard().filter(|_| FILES_AVAILABLE) {
                    use lan_mouse_ipc::ClipboardStatus::{AccessDenied, Enabled};
                    let shared = matches!(status, Enabled | AccessDenied);
                    self.files.set_clipboard(shared);
                }
            }
            ipc::Message::Disconnected { session } if self.state.is_current(session) => {
                self.disconnected();
            }
            ipc::Message::WriteFailed { session, error } if self.state.is_current(session) => {
                self.drop_session(format!("cannot reach the service: {error}"));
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
        let short = device_names::short(&fingerprint);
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
            self.report_error("not connected to the service".to_owned());
            return false;
        };
        if let Err(e) = writer.try_send(request) {
            self.drop_session(format!("the service does not respond: {e}"));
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
        if retired && matches!(action, Action::SetActive(..)) {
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
            Action::Relaunch => {
                if self.relaunch() {
                    return true;
                }
            }
            Action::Start => self.start_service(),
            Action::Stop => self.stop_service(),
            Action::Restart => self.restart_service(),
            Action::TryAgain => {
                self.request(FrontendRequest::EnableCapture);
                self.request(FrontendRequest::EnableEmulation);
            }
            Action::OpenWindow(page) => self.open_window(page),
            Action::GrantAccessibility => platform::open_accessibility_settings(),
            Action::GrantInputMonitoring => platform::open_input_monitoring_settings(),
            Action::GrantClipboard => platform::open_clipboard_settings(),
            Action::Listen(listen) => self.listen(&listen),
            Action::StopMicrophone => self.set_sound(|sound| sound.microphone = Access::NoOne),
            Action::StopCamera => self.set_camera(|camera| camera.offered_to = Access::NoOne),
            Action::SetActive(handle, active) => {
                self.request(FrontendRequest::Activate(handle, active));
            }
            Action::Approve(fingerprint) => {
                if !self.asking {
                    self.asking = true;
                    let proxy = self.proxy.clone();
                    let session = self.state.session();
                    let fp = fingerprint.clone();
                    let name = self.state.name_of(&fingerprint);
                    platform::ask_approval(&name, &fingerprint, move |decision| {
                        let _ = proxy.send_event(UserEvent::Approval {
                            session,
                            fingerprint: fp,
                            decision,
                        });
                    });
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
}

/// Only what is needed to follow what happens: names, addresses and keys stay out.
fn log_event(event: &FrontendEvent) {
    match event {
        // the answer to every poll
        FrontendEvent::Enumerate(clients) => log::debug!("daemon has {} client(s)", clients.len()),
        FrontendEvent::CaptureStatus(status) => log::info!("capture: {status:?}"),
        FrontendEvent::EmulationStatus(status) => log::info!("emulation: {status:?}"),
        FrontendEvent::ClipboardStatus(status) => log::info!("clipboard: {status:?}"),
        FrontendEvent::Controlling(controlling) => log::info!("controlling: {controlling}"),
        FrontendEvent::PublicKeyFingerprint(_) => log::info!("received this device's fingerprint"),
        FrontendEvent::ConnectionAttempt { fingerprint } => {
            log::debug!(
                "connection attempt from {}",
                device_names::short(fingerprint)
            )
        }
        FrontendEvent::Error(e) => log::warn!("daemon error: {e}"),
        _ => {}
    }
}

/// for the log
fn short(access: &Access) -> String {
    match access {
        Access::NoOne => "no one".to_owned(),
        Access::Only(device) => device_names::short(device).to_string(),
        Access::Everyone => "all devices".to_owned(),
    }
}
