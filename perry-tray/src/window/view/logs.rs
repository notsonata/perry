//! The log files.

use std::path::Path;

use eframe::egui::{
    self, Align, ComboBox, FontId, Frame, Label, Layout, RichText, ScrollArea, Stroke, TextEdit,
    TextFormat, Ui, text::LayoutJob, vec2,
};
use perry_tray::control::{Page, Status, ToApp};

use super::{View, title};
use crate::window::{
    logs::{Level, Line, Source},
    model::Effect,
    theme::{self, Palette, Row, TOGGLE, palette},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Which {
    #[default]
    Service,
    App,
}

pub struct State {
    which: Which,
    search: String,
    /// show new lines as they arrive
    follow: bool,
    /// go to the end once, from wherever it is
    jump: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            which: Which::default(),
            search: String::new(),
            follow: true,
            jump: true,
        }
    }
}

impl State {
    pub fn file<'a>(&self, status: &'a Status) -> &'a Path {
        match self.which {
            Which::Service => &status.service_log,
            Which::App => &status.app_log,
        }
    }
}

const LEVELS: [(Level, &str); 4] = [
    (Level::Trace, "Everything"),
    (Level::Info, "Info and worse"),
    (Level::Warn, "Warnings and errors"),
    (Level::Error, "Errors only"),
];

impl View {
    pub fn logs_page(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let back = theme::button(ui, "‹");
            theme::name(ui, &back, "Back to General");
            if back.clicked() {
                self.model.page = Page::General;
            }
            title(ui, "Logs");
        });
        ui.add_space(2.);
        self.log_filter(ui);
        ui.add_space(2.);
        // the buttons and the switch, which is higher if its text wraps
        let below = 26.
            + 2. * 8.
            + if ui.available_width() < 480. {
                76.
            } else {
                60.
            };
        let height = (ui.available_height() - below).max(80.);
        let p = palette(ui);
        Frame::new()
            .fill(p.group)
            .stroke(Stroke::new(1., p.line))
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(height - 16.);
                self.lines(ui);
            });
        self.log_actions(ui);
        self.detailed_logs(ui);
    }

    fn log_filter(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let files = [(Which::Service, "Sharing"), (Which::App, "App")];
            if let Some(which) = theme::segments(ui, self.logs.which, &files) {
                self.logs.which = which;
                self.logs.jump = true;
                self.log.clear();
            }
            let mut level = self.log.level();
            let name = LEVELS.iter().find(|(l, _)| *l == level).map_or("", |l| l.1);
            let response = ComboBox::from_id_salt("level")
                .width(150.)
                .selected_text(name)
                .show_ui(ui, |ui| {
                    for (choice, name) in LEVELS {
                        if ui.selectable_value(&mut level, choice, name).clicked() {
                            ui.close();
                        }
                    }
                })
                .response;
            theme::name(ui, &response, "Show");
            let field = TextEdit::singleline(&mut self.logs.search)
                .hint_text("Search")
                .margin(vec2(8., 5.))
                .desired_width(ui.available_width().max(60.));
            let response = theme::field(ui, field);
            theme::name(ui, &response, "Search");
            self.log.set_filter(level, &self.logs.search);
        });
    }

    fn lines(&mut self, ui: &mut Ui) {
        let empty = match &self.log.source {
            _ if self.model.status.is_none() => "Loading…".to_owned(),
            Source::Loading => "Loading…".to_owned(),
            Source::Missing => "There is no log yet.".to_owned(),
            Source::Failed(e) => format!("The log can’t be read: {e}"),
            Source::Ready if self.log.is_empty() => "The log is empty.".to_owned(),
            Source::Ready if self.log.count() == 0 => "Nothing matches this filter.".to_owned(),
            Source::Ready => String::new(),
        };
        if !empty.is_empty() {
            ui.centered_and_justified(|ui| ui.add(Label::new(RichText::new(empty).weak()).wrap()));
            return;
        }
        let p = palette(ui);
        let font = theme::mono(11.5);
        let (row, glyph) =
            ui.fonts_mut(|f| (f.row_height(&font).ceil() + 2., f.glyph_width(&font, 'm')));
        // time and level in front; wide enough for all rows, also those not drawn
        let width = (self.log.widest() + PREFIX) as f32 * glyph;
        ui.spacing_mut().item_spacing.y = 0.;
        let count = self.log.count();
        let mut area = ScrollArea::both()
            .id_salt("lines")
            .auto_shrink(false)
            .animated(false)
            .stick_to_bottom(self.logs.follow);
        if std::mem::take(&mut self.logs.jump) && self.logs.follow {
            area = area.scroll_offset(vec2(0., count as f32 * row));
        }
        let shown = area.show_rows(ui, row, count, |ui, rows| {
            ui.set_min_width(width.max(ui.available_width()));
            for line in rows.filter_map(|i| self.log.line(i)) {
                let text = Label::new(line_job(line, &font, p)).extend();
                let size = vec2(ui.available_width(), row);
                let layout = Layout::left_to_right(Align::Center);
                let label = ui.allocate_ui_with_layout(size, layout, |ui| ui.add(text));
                label.inner.on_hover_text_at_pointer(&line.raw);
            }
        });
        // scrolling up is wanting to read, not to follow
        let hidden = shown.content_size.y - shown.inner_rect.height() - shown.state.offset.y;
        let up = ui.input(|i| i.smooth_scroll_delta().y > 0. || i.pointer.primary_down());
        if up && hidden > 2. * row {
            self.logs.follow = false;
        }
    }

    fn log_actions(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let follow = "Follow new lines";
            if theme::toggle(ui, self.logs.follow, follow).clicked() {
                self.logs.follow = !self.logs.follow;
                self.logs.jump = self.logs.follow;
            }
            ui.label(follow);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, "Open folder").clicked() {
                    self.out.push(Effect::App(ToApp::OpenLogFolder));
                }
                ui.add_enabled_ui(self.log.count() > 0, |ui| {
                    if self.copy_button(ui, "log") {
                        self.out.push(Effect::Copy(self.log.text()));
                    }
                });
            });
        });
    }

    fn detailed_logs(&mut self, ui: &mut Ui) {
        let Some(on) = self.model.status.as_ref().map(|s| s.detailed_logs) else {
            return;
        };
        theme::group(ui, |ui| {
            let title = "Detailed logs";
            let note = "Helps to find a problem. Typed keys and clipboard text are never logged.";
            let row = Row::new(title).note(note).width(TOGGLE.x);
            row.show(ui, |ui| {
                if theme::toggle(ui, on, title).clicked() {
                    self.out.push(Effect::App(ToApp::SetDetailedLogs(!on)));
                }
            });
        });
    }
}

/// characters of time and level
const PREFIX: usize = 18;

fn line_job(line: &Line, font: &FontId, p: &Palette) -> LayoutJob {
    let colour = match line.level {
        Level::Error => p.bad,
        Level::Warn => p.warn,
        Level::Info => p.accent_text,
        Level::Debug | Level::Trace => p.weak,
    };
    let mut job = LayoutJob::default();
    let mut add = |text: &str, colour| {
        job.append(text, 0., TextFormat::simple(font.clone(), colour));
    };
    if line.time.is_empty() {
        add(&" ".repeat(PREFIX), p.weak);
    } else {
        add(&format!("{:8}  ", line.time), p.weak);
        add(&format!("{:<8}", line.level.name()), colour);
    }
    let text = match line.level {
        Level::Error | Level::Warn => colour,
        Level::Info => p.text,
        Level::Debug | Level::Trace => p.weak,
    };
    add(&line.text, text);
    job
}
