//! Draws the [`Model`] and turns clicks into [`Effect`]s.

mod arrange;
mod audio;
mod camera;
mod devices;
mod general;
mod input;
mod logs;
mod offers;
mod sync;

use std::{
    collections::HashMap,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use eframe::egui::{
    self, Align, CentralPanel, Context, Frame, Key, Label, Layout, Margin, Modifiers, Painter,
    Panel, Popup, Rect, RichText, ScrollArea, Shape, Stroke, StrokeKind, Ui, UiBuilder, Vec2,
    ViewportCommand, pos2, vec2,
};
use lan_mouse_ipc::LastSync;
use perry_tray::control::{Page, Service, ToApp, Transfer, TransferState, Trouble};

use super::{
    logs::{Log, UtcOffset},
    model::{Availability, Effect, Fix, Model},
    theme::{self, palette},
};
use devices::{Dialog, Selected};

const SIDEBAR: f32 = 196.;
/// wider than this, the settings are too far from their names
const CONTENT: f32 = 640.;

/// what helps when something is wrong
const FAILED: &[(&str, ToApp)] = &[
    ("Stop", ToApp::StopService),
    ("Restart", ToApp::RestartService),
];

/// for how long the last sync is shown, in seconds: its time has no date
const SYNC_SHOWN: u64 = 12 * 3600;

/// what is shown, and what was entered but not sent
pub struct View {
    pub model: Model,
    pub log: Log,
    offset: UtcOffset,
    /// height of what is at the bottom of the sidebar
    bottom: f32,
    logs: logs::State,
    /// what is shown below the grid of devices, once something was clicked there
    selected: Option<Selected>,
    dialog: Option<Dialog>,
    dialog_size: Vec2,
    /// where a device waiting for approval is on the page, and since when
    cards: HashMap<String, (f32, Instant)>,
    /// how long its buttons stay off after it appeared or moved, so that a click meant for
    /// another card does not answer this one
    pub settle: Duration,
    /// how long "Sync settings" waits for the service
    pub sync_wait: Duration,
    /// which text was copied when
    copied: Option<(&'static str, Instant)>,
    /// a text field had the focus in the last frame
    typing: bool,
    pub out: Vec<Effect>,
}

impl View {
    pub fn new(model: Model, offset: UtcOffset) -> Self {
        Self {
            model,
            log: Log::new(offset),
            offset,
            bottom: 0.,
            logs: logs::State::default(),
            selected: None,
            dialog: None,
            dialog_size: Vec2::ZERO,
            cards: HashMap::new(),
            settle: Duration::from_secs(1),
            sync_wait: sync::ANSWER_WAIT,
            copied: None,
            typing: false,
            out: Vec::new(),
        }
    }

    /// the log file to follow, if one is shown
    pub fn log_file(&self) -> Option<&std::path::Path> {
        let status = self.model.status.as_ref()?;
        (self.model.page == Page::Logs).then(|| self.logs.file(status))
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.shortcuts(&ctx);
        let p = palette(ui);
        Panel::left("sidebar")
            .exact_size(SIDEBAR)
            .resizable(false)
            .show_separator_line(true)
            .frame(Frame::new().fill(p.sidebar).inner_margin(10))
            .show(ui, |ui| self.sidebar(ui));
        CentralPanel::no_frame()
            .frame(Frame::new().fill(p.window))
            .show(ui, |ui| self.page(ui));
        self.dialogs(&ctx);
        self.typing = ctx.text_edit_focused();
    }

    fn shortcuts(&mut self, ctx: &Context) {
        // Escape first ends what is in front
        let busy = self.dialog.is_some() || self.typing || Popup::is_any_open(ctx);
        let close = ctx.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND, Key::W)
                || (!busy && i.consume_key(Modifiers::NONE, Key::Escape))
        });
        if close {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        // first, so that the pages get what is left
        Panel::bottom("service")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::NONE)
            .show(ui, |ui| {
                // not both: the window may be small
                if !self.transfers(ui) {
                    self.last_sync(ui);
                }
                self.service(ui);
                let height = ui.min_rect().height();
                // it is placed by the height it had in the last frame
                if std::mem::replace(&mut self.bottom, height) != height {
                    ui.ctx().request_repaint();
                }
            });
        ui.spacing_mut().item_spacing.y = 2.;
        let pages: [(Page, theme::Icon, &str); 5] = [
            (Page::Devices, devices_icon, "Devices"),
            (Page::Audio, audio_icon, "Audio"),
            (Page::Camera, camera_icon, "Camera"),
            (Page::Input, input_icon, "Mouse & keyboard"),
            (Page::General, general_icon, "General"),
        ];
        ui.add_space(4.);
        let status = self.model.status.as_ref();
        let is_there = |page| match page {
            Page::Audio => status.is_some_and(|status| status.sound.is_some()),
            Page::Camera => status.is_some_and(|status| status.camera.is_some()),
            _ => true,
        };
        let pages: Vec<_> = pages
            .into_iter()
            .filter(|(page, ..)| is_there(*page))
            .collect();
        let shown = match self.model.page {
            // it is opened from there
            Page::Logs => Page::General,
            page => page,
        };
        for (page, icon, text) in pages {
            if theme::sidebar_item(ui, shown == page, icon, text).clicked() {
                self.model.page = page;
            }
        }
    }

    /// Files that are being copied, on both sides, or else how the last ones ended. Returns
    /// whether there are any.
    fn transfers(&mut self, ui: &mut Ui) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        let files = self.model.status.as_ref().and_then(|s| s.files.as_ref());
        let transfers = files.map_or(&[][..], |files| &files.transfers);
        let running: Vec<_> = transfers.iter().filter(|t| t.is_running()).collect();
        let Some(transfer) = running.first().copied().or(transfers.last()) else {
            return false;
        };
        let Some(left) = transfer.shown_for(now) else {
            return false;
        };
        if !transfer.is_running() {
            ui.ctx().request_repaint_after(Duration::from_secs(left));
        }
        let p = palette(ui);
        let (title, note) = transfer_text(transfer);
        ui.spacing_mut().item_spacing.y = 2.;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.;
            ui.add_space(2.);
            match transfer.state {
                TransferState::Copying { .. } => theme::dot(ui, p.accent),
                TransferState::Copied { missing: 0, .. } => theme::check(ui, p.good),
                TransferState::Copied { .. } => theme::dot(ui, p.warn),
                TransferState::Failed { .. } => theme::dot(ui, p.bad),
                TransferState::Cancelled { .. } => theme::dot(ui, p.off),
            }
            ui.label(title);
        });
        let small = |text: String| RichText::new(text).small().weak();
        ui.add(Label::new(small(shorten(&note, 160))).wrap());
        if transfer.is_running() {
            ui.add_space(4.);
            ui.horizontal(|ui| {
                if theme::button(ui, "Cancel").clicked() {
                    let cancel = ToApp::CancelTransfer(transfer.id);
                    self.out.push(Effect::App(cancel));
                }
                if running.len() > 1 {
                    ui.label(small(format!("and {} more", running.len() - 1)));
                }
            });
        }
        ui.add_space(8.);
        ui.separator();
        ui.add_space(4.);
        true
    }

    /// that settings were synced, on both sides, for those who did not see it happen
    fn last_sync(&self, ui: &mut Ui) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        let remote = self.model.ready();
        let Some(sync) = remote.and_then(|r| r.last_sync.as_ref()) else {
            return;
        };
        if now.saturating_sub(sync.at) > SYNC_SHOWN {
            return;
        }
        let p = palette(ui);
        ui.spacing_mut().item_spacing.y = 2.;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.;
            ui.add_space(2.);
            match sync.synced.is_empty() {
                true => theme::dot(ui, p.bad),
                false => theme::check(ui, p.good),
            }
            let text = match sync.synced.is_empty() {
                true => "Settings not synced",
                false => "Settings synced",
            };
            ui.label(text);
        });
        for text in sync_notes(sync, self.offset) {
            // many devices must not push the buttons out of the window
            let text = shorten(&text, 90);
            ui.add(Label::new(RichText::new(text).small().weak()).wrap());
        }
        ui.add_space(8.);
        ui.separator();
        ui.add_space(4.);
    }

    fn service(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let (colour, text, note) = match self.model.service() {
            None => (p.off, "Loading…", ""),
            Some(Service::Running) => (p.good, "Perry is running", ""),
            Some(Service::Starting) => (p.warn, "Starting…", ""),
            Some(Service::Stopped) => (p.off, "Perry is stopped", "Nothing is shared."),
            Some(Service::NeedsPermission) => (p.warn, "Waiting for permission", ""),
            Some(Service::Foreign) => (
                p.good,
                "Perry is running",
                "It was started by another program, so it can’t be stopped or restarted here.",
            ),
            Some(Service::Failed(_)) => (p.bad, "Perry isn’t working", ""),
        };
        // the pages are usable while it answers, but it must not look as if all was well
        let reason;
        let (colour, text, note) = match self.model.trouble() {
            Some(Trouble::Starting) => (p.warn, "Starting…", ""),
            Some(Trouble::Failing(why)) => {
                reason = sentence(why);
                (p.bad, "Perry isn’t working", reason.as_str())
            }
            None => (colour, text, note),
        };
        let fails = matches!(self.model.trouble(), Some(Trouble::Failing(_)));
        let buttons: &[(&str, ToApp)] = match self.model.service() {
            Some(Service::Failed(_)) => FAILED,
            Some(Service::Running) if fails => FAILED,
            // General has the other one, for when it is not known that something is wrong
            Some(Service::Running | Service::Starting | Service::NeedsPermission) => &FAILED[..1],
            Some(Service::Stopped) => &[("Start", ToApp::StartService)],
            Some(Service::Foreign) | None => &[],
        };
        ui.spacing_mut().item_spacing.y = 4.;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.;
            ui.add_space(2.);
            theme::dot(ui, colour);
            ui.label(text);
        });
        if !note.is_empty() {
            ui.add(Label::new(RichText::new(note).small().weak()).wrap());
        }
        if buttons.is_empty() {
            return;
        }
        ui.add_space(4.);
        ui.columns(buttons.len(), |columns| {
            for (ui, (text, message)) in columns.iter_mut().zip(buttons) {
                ui.with_layout(Layout::top_down_justified(Align::Center), |ui| {
                    if theme::button(ui, text).clicked() {
                        self.out.push(Effect::App(message.clone()));
                    }
                });
            }
        });
    }

    fn page(&mut self, ui: &mut Ui) {
        self.banner(ui);
        if self.model.page == Page::Logs {
            let margin = Margin::symmetric(20, 16);
            Frame::new()
                .inner_margin(margin)
                .show(ui, |ui| self.logs_page(ui));
            return;
        }
        let page = self.model.page;
        ScrollArea::vertical()
            // each page keeps its place
            .id_salt(page as u8)
            .auto_shrink(false)
            .show(ui, |ui| {
                let width = ui.available_width();
                let side = ((width - CONTENT) / 2.).max(20.);
                let rect = ui.available_rect_before_wrap();
                let rect = rect.shrink2(vec2(side, 16.));
                let builder = UiBuilder::new().max_rect(rect);
                ui.scope_builder(builder, |ui| match page {
                    Page::Devices => self.devices_page(ui),
                    Page::Input => self.input_page(ui),
                    Page::Audio => self.audio_page(ui),
                    Page::Camera => self.camera_page(ui),
                    Page::General | Page::Logs => self.general_page(ui),
                });
                ui.add_space(16.);
            });
    }

    fn banner(&mut self, ui: &mut Ui) {
        let Some(problem) = self.model.problem() else {
            return;
        };
        let p = palette(ui);
        let action = match &problem.fix {
            Fix::App(text, _) => text,
            // nothing new there
            Fix::ShowLogs if self.model.page == Page::Logs => "",
            Fix::ShowLogs => "Show logs",
            Fix::Dismiss => "Dismiss",
        };
        let width = match action {
            "" => 0.,
            text => theme::button_width(ui, text),
        };
        let frame = Frame::new()
            .fill(p.banner)
            .stroke(Stroke::new(1., p.banner_line))
            .corner_radius(10)
            .outer_margin(Margin {
                left: 20,
                right: 20,
                top: 16,
                bottom: 0,
            });
        let text = shorten(&problem.text, 300);
        let show = |ui: &mut Ui| {
            theme::Row::new(&text).width(width).show(ui, |ui| {
                !action.is_empty() && theme::button(ui, action).clicked()
            })
        };
        if frame.show(ui, show).inner {
            match problem.fix {
                Fix::App(_, message) => self.out.push(Effect::App(message)),
                Fix::ShowLogs => self.model.page = Page::Logs,
                Fix::Dismiss => self.model.dismiss(),
            }
        }
    }

    /// Instead of settings that cannot be changed now. Returns whether they can.
    fn available(&mut self, ui: &mut Ui, what: &str) -> bool {
        let (title, text, action) = match self.model.availability() {
            Availability::Ready => return true,
            Availability::Wait(text) => ("", text.to_owned(), None),
            Availability::Stopped => (
                "Perry is stopped",
                format!("Start it to see and change {what}."),
                Some(("Start Perry", ToApp::StartService)),
            ),
            Availability::NeedsPermission => (
                "Perry is waiting for a permission",
                format!("Once you have granted it, {what} can be changed here."),
                None,
            ),
            Availability::Failed => (
                "Perry isn’t working",
                "It may recover by itself. If it does not, restart it.".to_owned(),
                Some(("Restart now", ToApp::RestartService)),
            ),
        };
        ui.add_space(8.);
        theme::group(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(34.);
                if !title.is_empty() {
                    ui.label(RichText::new(title).font(theme::semibold(14.5)));
                    ui.add_space(4.);
                }
                ui.weak(text);
                if let Some((label, message)) = action {
                    ui.add_space(14.);
                    if theme::primary_button(ui, label).clicked() {
                        self.out.push(Effect::App(message));
                    }
                }
                ui.add_space(34.);
            });
        });
        false
    }

    /// A button that says for a moment that it has done it. Returns whether to copy.
    fn copy_button(&mut self, ui: &mut Ui, what: &'static str) -> bool {
        const SHOWN: Duration = Duration::from_secs(2);
        let since = self.copied.filter(|(copied, _)| *copied == what);
        let left = since.and_then(|(_, at)| SHOWN.checked_sub(at.elapsed()));
        if let Some(left) = left {
            ui.ctx().request_repaint_after(left);
        }
        let label = if left.is_some() { "Copied" } else { "Copy" };
        let clicked = theme::button(ui, label).clicked();
        if clicked {
            self.copied = Some((what, Instant::now()));
        }
        clicked
    }
}

/// a headline that fits into the sidebar, and the rest of it
fn transfer_text(transfer: &Transfer) -> (String, String) {
    let what = transfer.what();
    let direction = if transfer.receiving { "from" } else { "to" };
    let device = &transfer.device;
    match &transfer.state {
        TransferState::Copying { percent } => (
            format!("Copying {what}"),
            format!("{direction} {device}, {percent}%"),
        ),
        TransferState::Copied { missing: 0, .. } => {
            (format!("Copied {what}"), format!("{direction} {device}"))
        }
        TransferState::Copied { missing, .. } => (
            format!("Copied {what}"),
            format!(
                "{direction} {device}. {} could not be read and {} missing.",
                if *missing == 1 {
                    "1 file".to_owned()
                } else {
                    format!("{missing} files")
                },
                if *missing == 1 { "is" } else { "are" },
            ),
        ),
        TransferState::Failed { reason, .. } => (
            "Files not copied".to_owned(),
            format!("{direction} {device}: {reason}."),
        ),
        TransferState::Cancelled { .. } => (
            "Copying cancelled".to_owned(),
            format!("{what} {direction} {device}"),
        ),
    }
}

fn title(ui: &mut Ui, text: &str) {
    ui.heading(text);
}

/// with whom and when, and with whom it did not work
fn sync_notes(sync: &LastSync, offset: UtcOffset) -> Vec<String> {
    let at = i64::try_from(sync.at).unwrap_or_default();
    let minutes = (at + offset(at)).rem_euclid(86_400) / 60;
    let time = format!("{:02}:{:02}", minutes / 60, minutes % 60);
    let direction = if sync.received { "from" } else { "to" };
    let names = |names: &[String]| names.join(", ");
    match (&sync.synced[..], &sync.failed[..]) {
        (synced, []) => vec![format!("At {time}, {direction} {}", names(synced))],
        ([], failed) => vec![format!("At {time}, to {}", names(failed))],
        (synced, failed) => vec![
            format!("At {time}, {direction} {}", names(synced)),
            format!("Not to {}", names(failed)),
        ],
    }
}

/// "it cannot do this" as a sentence
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).chain(['.']).collect()
}

fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let start: String = text.chars().take(limit).collect();
    format!("{start}…")
}

fn devices_icon(painter: &Painter, rect: Rect, stroke: Stroke) {
    let screen = Rect::from_min_size(rect.min + vec2(0.75, 1.75), vec2(14.5, 10.));
    painter.rect_stroke(screen, 2., stroke, StrokeKind::Middle);
    let x = rect.center().x;
    painter.vline(x, screen.bottom()..=rect.bottom() - 1., stroke);
    painter.hline(x - 3.5..=x + 3.5, rect.bottom() - 1., stroke);
}

fn input_icon(painter: &Painter, rect: Rect, stroke: Stroke) {
    let mouse = Rect::from_center_size(rect.center(), vec2(10., 14.5));
    painter.rect_stroke(mouse, 5., stroke, StrokeKind::Middle);
    let x = rect.center().x;
    painter.vline(x, mouse.top() + 3.5..=mouse.top() + 6.5, stroke);
}

/// a loudspeaker with two waves
fn audio_icon(painter: &Painter, rect: Rect, stroke: Stroke) {
    let points = [
        (1., 5.75),
        (3.75, 5.75),
        (7.75, 2.25),
        (7.75, 13.75),
        (3.75, 10.25),
        (1., 10.25),
    ];
    let points = points.map(|(x, y)| rect.min + vec2(x, y)).to_vec();
    painter.add(Shape::closed_line(points, stroke));
    let middle = rect.min + vec2(7.75, 8.);
    for radius in [3.25, 6.5] {
        let wave = (-4..=4).map(|i| middle + radius * Vec2::angled(i as f32 * 0.2));
        painter.line(wave.collect(), stroke);
    }
}

/// one for video, seen from the side
fn camera_icon(painter: &Painter, rect: Rect, stroke: Stroke) {
    let body = Rect::from_min_size(rect.min + vec2(0.75, 3.5), vec2(9.75, 9.));
    painter.rect_stroke(body, 2., stroke, StrokeKind::Middle);
    let lens = [(10.5, 7.), (15.25, 4.25), (15.25, 11.75), (10.5, 9.)];
    let lens = lens.map(|(x, y)| rect.min + vec2(x, y)).to_vec();
    painter.add(Shape::line(lens, stroke));
}

fn general_icon(painter: &Painter, rect: Rect, stroke: Stroke) {
    for (y, knob) in [(4., 10.5), (12., 5.5)] {
        let (y, knob) = (rect.top() + y, rect.left() + knob);
        painter.hline(rect.left() + 0.5..=knob - 2.5, y, stroke);
        painter.hline(knob + 2.5..=rect.right() - 0.5, y, stroke);
        painter.circle_stroke(pos2(knob, y), 2.5, stroke);
    }
}

/// `Os` words in one place
impl super::model::Os {
    pub fn computer(self) -> &'static str {
        match self {
            Self::Mac => "this Mac",
            Self::Windows => "this PC",
        }
    }
}

pub fn set_focus(ui: &Ui, response: &egui::Response, wanted: &mut bool) {
    if std::mem::take(wanted) {
        ui.memory_mut(|m| m.request_focus(response.id));
    }
}
