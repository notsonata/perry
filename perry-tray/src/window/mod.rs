//! The settings window, `perry --window`: a process of its own, started by the app (see
//! ADR 0005 and [`perry_tray::control`]).
//!
//! [`model`] holds what is known and decides, [`view`] draws it, and this file connects
//! both to the app (stdin and stdout), the service (IPC) and the log files. Threads do the
//! waiting and wake the window, which otherwise only draws when the user does something.

mod address;
mod link;
mod logs;
mod model;
mod settings;
#[cfg(test)]
mod testing;
mod theme;
mod view;

#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod view_tests;

use std::{
    io::{self, BufRead},
    path::PathBuf,
    process,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use eframe::{
    Frame, NativeOptions, Renderer,
    egui::{self, Context, IconData, UserAttentionType, ViewportBuilder, ViewportCommand, Visuals},
    egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew},
};
use lan_mouse_ipc::FrontendRequest;
use perry_tray::{control::ToWindow, icon, paths};

use crate::ipc;
use link::{AppLink, ServiceLink};
use model::{Effect, Model, Os};
use view::View;

/// what the threads tell the window
enum Event {
    App(ToWindow),
    /// the app has closed its end
    AppGone,
    Service {
        link: u64,
        message: ipc::Message,
    },
    Log(PathBuf, logs::Update),
}

/// how long the last messages may take to be written when the window closes
const FLUSH: Duration = Duration::from_millis(500);

/// How long a message that ends the service waits for the requests before it.
const HOLD: Duration = Duration::from_millis(250);

/// After the app is gone, how long the window may take to close by itself. The app kills
/// it after a second.
const CLOSE: Duration = Duration::from_millis(800);

pub fn run() {
    // stdout belongs to the app
    // the same filter as the app's, which holds back the whole requests of the IPC crate
    crate::logging::builder("info,wgpu=warn,naga=warn")
        .target(env_logger::Target::Stderr)
        .init();
    std::panic::set_hook(Box::new(|panic| log::error!("window: {panic}")));

    // Nothing is shown before the app has said something: started by hand, there is no app.
    let (events_tx, events) = mpsc::channel();
    let first = {
        let mut lines = io::stdin().lock().lines().map_while(Result::ok);
        lines.find_map(|line| parse(&line))
    };
    let Some(first) = first else {
        return log::info!("started without the app, closing");
    };
    let _ = events_tx.send(Event::App(first));

    let result = eframe::run_native(
        "Perry",
        options(),
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx, Os::THIS);
            let wake = Wake {
                events: events_tx,
                ctx: cc.egui_ctx.clone(),
            };
            Ok(Box::new(Window::start(wake, events)?))
        }),
    );
    if let Err(e) = result {
        log::error!("cannot show the window: {e}");
        process::exit(1);
    }
}

/// a message of the app; `None` if the line is not one
fn parse(line: &str) -> Option<ToWindow> {
    let message = serde_json::from_str(line);
    message
        .inspect_err(|e| log::warn!("invalid message from the app: {e}"))
        .ok()
}

fn options() -> NativeOptions {
    let env = |key: &str| std::env::var(key).ok();
    let exe = std::env::current_exe().ok();
    let bundled = exe.and_then(|exe| paths::app_bundle(&exe)).is_some();
    let icon = if bundled {
        // an empty one keeps the icon of the app bundle
        IconData::default()
    } else {
        IconData {
            rgba: icon::app_rgba(icon::APP_SIZE),
            width: icon::APP_SIZE,
            height: icon::APP_SIZE,
        }
    };
    // Size and position, next to the app's other files. The number leaves behind the small
    // size that was kept before the window got a larger one.
    let place = paths::log_dir(cfg!(windows), env).and_then(|logs| {
        let dir = if cfg!(windows) {
            logs.parent()?.to_owned()
        } else {
            paths::lock_file(env)?.parent()?.to_owned()
        };
        Some(dir.join("window-2.ron"))
    });
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    // settings are no reason to start the fast graphics card
    setup.power_preference = eframe::wgpu::PowerPreference::LowPower;
    NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Perry")
            .with_inner_size([1200., 760.])
            .with_min_inner_size([1000., 600.])
            .with_icon(Arc::new(icon)),
        renderer: Renderer::Wgpu,
        wgpu_options: WgpuConfiguration {
            wgpu_setup: WgpuSetup::CreateNew(setup),
            ..Default::default()
        },
        #[cfg(target_os = "macos")]
        event_loop_builder: Some(Box::new(|builder| {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            // the app bundle says it has no Dock icon, which is meant for the menu bar app
            builder.with_activation_policy(ActivationPolicy::Regular);
        })),
        // would also move it there when it has a place already
        centered: !place.as_ref().is_some_and(|file| file.exists()),
        persistence_path: place,
        ..Default::default()
    }
}

/// sends an event to the window and wakes it
#[derive(Clone)]
struct Wake {
    events: mpsc::Sender<Event>,
    ctx: Context,
}

impl Wake {
    /// `false` once the window is gone
    fn send(&self, event: Event) -> bool {
        let sent = self.events.send(event).is_ok();
        self.ctx.request_repaint();
        sent
    }
}

struct Window {
    view: View,
    wake: Wake,
    events: mpsc::Receiver<Event>,
    app: AppLink,
    service: ServiceLink,
    logs: logs::Reader,
    /// the file the log reader follows
    log_file: Option<PathBuf>,
    /// bring the window to the front in this many frames: a minimized one has to be
    /// restored first
    raise: Option<u8>,
}

impl Window {
    fn start(wake: Wake, events: mpsc::Receiver<Event>) -> io::Result<Self> {
        let (stdin, log) = (wake.clone(), wake.clone());
        thread::Builder::new()
            .name("stdin".into())
            .spawn(move || read_app(&stdin))?;
        Ok(Self {
            view: View::new(Model::new(Os::THIS), local_offset),
            app: AppLink::start()?,
            service: ServiceLink::default(),
            logs: logs::Reader::spawn(move |path, update| log.send(Event::Log(path, update)))?,
            log_file: None,
            raise: Some(1),
            wake,
            events,
        })
    }

    fn handle(&mut self, event: Event, ctx: &Context) {
        match event {
            Event::App(message) => {
                let model = &mut self.view.model;
                let before = model.service().cloned();
                if model.app(message) {
                    self.raise = Some(1);
                }
                // connect at once instead of when the old attempts get around to it
                let changed = model.service() != before.as_ref();
                if changed && model.service_may_run() && !model.is_connected() {
                    self.service.connect(&self.wake);
                }
            }
            Event::AppGone => ctx.send_viewport_cmd(ViewportCommand::Close),
            Event::Service { link, message } => {
                let Some(message) = self.service.accept(link, message, &self.wake) else {
                    return;
                };
                match message {
                    link::Change::Connected => {
                        self.view.model.connected();
                        let sync = Effect::Service(FrontendRequest::Sync);
                        self.view.out.push(sync);
                    }
                    link::Change::Event(event) => {
                        let View { model, out, .. } = &mut self.view;
                        model.event(*event, Instant::now(), out);
                    }
                    link::Change::Disconnected => self.view.model.disconnected(),
                }
            }
            // of a file that is not shown any more otherwise
            Event::Log(path, update) if self.log_file.as_ref() == Some(&path) => {
                self.view.log.update(update);
            }
            Event::Log(..) => {}
        }
    }

    fn carry_out(&mut self, ctx: &Context) {
        let effects = std::mem::take(&mut self.view.out);
        for effect in self.view.model.in_order(Instant::now(), effects) {
            match effect {
                Effect::Flush => self.service.flush(HOLD),
                Effect::App(message) => self.app.send(message),
                Effect::Service(request) => {
                    if !self.service.send(request) {
                        self.view.model.disconnected();
                    }
                }
                Effect::Copy(text) => ctx.copy_text(text),
            }
        }
    }

    /// what was edited, or come back when it is time to
    fn send_settings(&mut self, ctx: &Context) {
        let View { model, out, .. } = &mut self.view;
        if let Some(wait) = model.send_settings(Instant::now(), out) {
            ctx.request_repaint_after(wait);
        }
    }

    fn follow_log(&mut self) {
        let file = self.view.log_file().map(ToOwned::to_owned);
        if file != self.log_file {
            self.logs.watch(file.as_deref());
            self.log_file = file;
        }
    }

    fn raise(&mut self, ctx: &Context) {
        match self.raise {
            None => {}
            Some(0) => {
                self.raise = None;
                ctx.send_viewport_cmd(ViewportCommand::Focus);
                // if the system refuses to
                let attention = UserAttentionType::Informational;
                if ctx.input(|i| i.viewport().focused == Some(false)) {
                    ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(attention));
                }
            }
            Some(n) => {
                self.raise = Some(n - 1);
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.request_repaint();
            }
        }
    }
}

impl eframe::App for Window {
    /// also called while the window is hidden
    fn logic(&mut self, ctx: &Context, _: &mut Frame) {
        while let Ok(event) = self.events.try_recv() {
            self.handle(event, ctx);
        }
        self.send_settings(ctx);
        self.raise(ctx);
        self.carry_out(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut Frame) {
        let ctx = ui.ctx().clone();
        self.view.show(ui);
        self.follow_log();
        self.send_settings(&ctx);
        self.carry_out(&ctx);
    }

    /// also when the app is quit from the Dock or with Cmd+Q
    fn on_exit(&mut self) {
        let View { model, out, .. } = &mut self.view;
        model.closing(Instant::now(), out);
        for effect in std::mem::take(out) {
            match effect {
                Effect::App(message) => self.app.send(message),
                Effect::Service(request) => {
                    self.service.send(request);
                }
                Effect::Copy(_) | Effect::Flush => {}
            }
        }
        self.service.flush(FLUSH);
        self.app.flush(FLUSH);
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn clear_color(&self, visuals: &Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }
}

/// until the app closes its end, which ends the window
fn read_app(wake: &Wake) {
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        if let Some(message) = parse(&line) {
            if !wake.send(Event::App(message)) {
                return;
            }
        }
    }
    log::info!("the app closed the connection");
    wake.send(Event::AppGone);
    thread::sleep(CLOSE);
    log::warn!("the window did not close by itself");
    process::exit(0);
}

/// seconds between UTC and local time at this time
fn local_offset(time: i64) -> i64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: plain data, for which all zeroes is valid
        let mut local: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are valid for the call
        let ok = unsafe { !libc::localtime_r(&time, &mut local).is_null() };
        if ok { local.tm_gmtoff } else { 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{FILETIME, SYSTEMTIME},
            System::Time::{
                FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
            },
        };
        /// 1601-01-01 to 1970-01-01 in seconds, and the units of a `FILETIME`
        const EPOCH: i64 = 11_644_473_600;
        const UNITS: i64 = 10_000_000;

        let Ok(units) = u64::try_from((time + EPOCH) * UNITS) else {
            return 0;
        };
        let file = FILETIME {
            dwLowDateTime: units as u32,
            dwHighDateTime: (units >> 32) as u32,
        };
        // SAFETY: plain data, for which all zeroes is valid
        let (mut utc, mut local, mut result): (SYSTEMTIME, SYSTEMTIME, FILETIME) =
            unsafe { std::mem::zeroed() };
        // SAFETY: all pointers are valid for the calls; null is the current time zone
        let ok = unsafe {
            FileTimeToSystemTime(&file, &mut utc) != 0
                && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
                && SystemTimeToFileTime(&local, &mut result) != 0
        };
        if !ok {
            return 0;
        }
        let units = u64::from(result.dwHighDateTime) << 32 | u64::from(result.dwLowDateTime);
        (units as i64) / UNITS - EPOCH - time
    }
}
