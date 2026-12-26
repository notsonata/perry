//! Colours, fonts and the few controls that make this look like a settings window.

use std::{ops::RangeInclusive, path::Path, sync::Arc};

use eframe::egui::{
    self, Align, Button, Color32, Context, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, Frame, Galley, Id, Label, Layout, Margin, Painter, Rect, Response,
    RichText, Sense, Shadow, Slider, SliderClamping, Stroke, StrokeKind, TextEdit, TextStyle,
    Theme, Ui, UiBuilder, Vec2, WidgetInfo, WidgetType, pos2, style::HandleShape, vec2,
};
use eframe::epaint::text::VariationCoords;

use super::model::Os;

#[derive(Clone, Copy)]
pub struct Palette {
    pub window: Color32,
    pub sidebar: Color32,
    pub group: Color32,
    /// group borders and the lines between rows
    pub line: Color32,
    /// buttons, fields
    pub control: Color32,
    pub control_hover: Color32,
    pub control_active: Color32,
    pub control_line: Color32,
    pub text: Color32,
    pub weak: Color32,
    /// behind white text
    pub accent: Color32,
    pub accent_hover: Color32,
    /// as text or a line on a group
    pub accent_text: Color32,
    /// behind the selected item of the sidebar
    pub selected: Color32,
    pub off: Color32,
    pub good: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub banner: Color32,
    pub banner_line: Color32,
}

const fn grey(v: u8) -> Color32 {
    Color32::from_rgb(v, v, v)
}

const LIGHT: Palette = Palette {
    window: grey(0xF5),
    sidebar: grey(0xEA),
    group: Color32::WHITE,
    line: grey(0xE0),
    control: Color32::WHITE,
    control_hover: grey(0xF3),
    control_active: grey(0xE6),
    control_line: grey(0xC4),
    text: grey(0x1E),
    weak: grey(0x63),
    accent: Color32::from_rgb(0x0B, 0x66, 0xD8),
    accent_hover: Color32::from_rgb(0x0A, 0x5A, 0xBF),
    accent_text: Color32::from_rgb(0x0B, 0x5F, 0xC9),
    selected: grey(0xD5),
    off: grey(0xB9),
    good: Color32::from_rgb(0x1F, 0x8A, 0x3D),
    warn: Color32::from_rgb(0x96, 0x5A, 0x00),
    bad: Color32::from_rgb(0xC4, 0x24, 0x24),
    banner: Color32::from_rgb(0xFF, 0xF4, 0xDC),
    banner_line: Color32::from_rgb(0xEB, 0xD3, 0x9C),
};

const DARK: Palette = Palette {
    window: grey(0x1E),
    sidebar: grey(0x27),
    group: grey(0x2A),
    line: grey(0x3A),
    control: grey(0x3C),
    control_hover: grey(0x46),
    control_active: grey(0x50),
    control_line: grey(0x55),
    text: grey(0xEB),
    weak: grey(0xA6),
    accent: Color32::from_rgb(0x1F, 0x74, 0xDE),
    accent_hover: Color32::from_rgb(0x2B, 0x80, 0xEA),
    accent_text: Color32::from_rgb(0x6C, 0xB0, 0xFF),
    selected: grey(0x40),
    off: grey(0x5C),
    good: Color32::from_rgb(0x4C, 0xC3, 0x6C),
    warn: Color32::from_rgb(0xF0, 0xB4, 0x4C),
    bad: Color32::from_rgb(0xFF, 0x7A, 0x72),
    banner: Color32::from_rgb(0x3B, 0x31, 0x1C),
    banner_line: Color32::from_rgb(0x5E, 0x4D, 0x28),
};

pub fn palette(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

const SEMIBOLD: &str = "semibold";
/// height of buttons, fields and the like
const CONTROL: f32 = 26.;
const ROW_PADDING: Vec2 = vec2(14., 10.);
const GAP: f32 = 16.;

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// Call once before the first frame.
pub fn install(ctx: &Context, os: Os) {
    ctx.set_fonts(fonts(os, |path| std::fs::read(path).ok()));
    for (theme, p) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        let mut style = egui::Style::clone(&ctx.style_of(theme));
        restyle(&mut style, p);
        ctx.set_style_of(theme, style);
    }
}

/// the system's fonts, in front of egui's
fn fonts(os: Os, read: impl Fn(&Path) -> Option<Vec<u8>>) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    // the semibold text falls back to the regular one
    let builtin = fonts.families[&FontFamily::Proportional].clone();
    let name = FontFamily::Name(SEMIBOLD.into());
    fonts.families.insert(name.clone(), builtin);

    let mut add = |family: &FontFamily, key: &str, data: FontData| {
        fonts.font_data.insert(key.to_owned(), Arc::new(data));
        let family = fonts.families.entry(family.clone()).or_default();
        family.insert(0, key.to_owned());
    };
    let load = |path: &str| read(Path::new(path)).map(FontData::from_owned);
    match os {
        Os::Mac => {
            // one variable font for all weights
            if let Some(bytes) = read(Path::new("/System/Library/Fonts/SFNS.ttf")) {
                let bytes: &'static [u8] = bytes.leak();
                for (family, key, weight) in [
                    (&FontFamily::Proportional, "system", 400.),
                    (&name, "system semibold", 600.),
                ] {
                    let mut data = FontData::from_static(bytes);
                    data.tweak.coords = VariationCoords::new([(b"wght", weight), (b"opsz", 17.)]);
                    add(family, key, data);
                }
            }
            if let Some(data) = load("/System/Library/Fonts/SFNSMono.ttf") {
                add(&FontFamily::Monospace, "system mono", data);
            }
        }
        Os::Windows => {
            let windows = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_owned());
            for (family, key, file) in [
                (&FontFamily::Proportional, "system", "segoeui.ttf"),
                (&name, "system semibold", "seguisb.ttf"),
                (&FontFamily::Monospace, "system mono", "consola.ttf"),
            ] {
                if let Some(data) = load(&format!(r"{windows}\Fonts\{file}")) {
                    add(family, key, data);
                }
            }
        }
    }
    fonts
}

fn restyle(style: &mut egui::Style, p: &Palette) {
    use FontFamily::{Monospace, Proportional};
    style.text_styles = [
        (TextStyle::Heading, semibold(20.)),
        (TextStyle::Body, FontId::new(13.5, Proportional)),
        (TextStyle::Button, FontId::new(13.5, Proportional)),
        (TextStyle::Small, FontId::new(12., Proportional)),
        (TextStyle::Monospace, FontId::new(12., Monospace)),
    ]
    .into();

    let s = &mut style.spacing;
    s.item_spacing = vec2(8., 8.);
    s.button_padding = vec2(12., 4.);
    s.interact_size = vec2(36., CONTROL);
    s.combo_width = 132.;
    s.slider_rail_height = 4.;
    s.menu_margin = Margin::same(5);
    s.window_margin = Margin::same(20);
    s.icon_width = 14.;
    s.tooltip_width = 420.;
    s.scroll = egui::style::ScrollStyle::floating();

    // settings are not for copying, what is can be selected
    style.interaction.selectable_labels = false;
    style.animation_time = 0.1;

    let v = &mut style.visuals;
    v.override_text_color = None;
    v.weak_text_color = Some(p.weak);
    v.hyperlink_color = p.accent_text;
    v.panel_fill = p.window;
    v.window_fill = p.group;
    v.window_stroke = Stroke::new(1., p.line);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(60),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: Color32::from_black_alpha(45),
    };
    v.extreme_bg_color = p.control;
    v.text_edit_bg_color = Some(p.control);
    v.faint_bg_color = p.window;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.bad;
    v.slider_trailing_fill = true;
    v.selection.bg_fill = p
        .accent
        .gamma_multiply(if v.dark_mode { 0.75 } else { 0.35 });
    v.selection.stroke = Stroke::new(1., if v.dark_mode { Color32::WHITE } else { p.text });

    let radius = CornerRadius::same(6);
    let w = &mut v.widgets;
    for (widget, fill, line) in [
        (&mut w.noninteractive, p.group, p.line),
        (&mut w.inactive, p.control, p.control_line),
        (&mut w.hovered, p.control_hover, p.control_line),
        (&mut w.active, p.control_active, p.accent_text),
        (&mut w.open, p.control_active, p.control_line),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1., line);
        widget.fg_stroke = Stroke::new(1., p.text);
        widget.corner_radius = radius;
        widget.expansion = 0.;
    }
}

/// the name of a control that has no text of its own, for screen readers
pub fn name(ui: &Ui, response: &Response, name: &str) {
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_label(name));
}

fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    if response.has_focus() {
        let stroke = Stroke::new(2., palette(ui).accent_text);
        let rect = rect.expand(2.);
        let radius = CornerRadius::same(radius as u8 + 2);
        ui.painter()
            .rect_stroke(rect, radius, stroke, StrokeKind::Outside);
    }
}

pub fn button(ui: &mut Ui, text: &str) -> Response {
    let response = ui.add(Button::new(text));
    focus_ring(ui, &response, response.rect, 6.);
    response
}

/// the button that goes on
pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    let p = palette(ui);
    filled_button(ui, text, p.accent, p.accent_hover)
}

/// the button that takes something away
pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    let red = Color32::from_rgb(0xC4, 0x2B, 0x2B);
    filled_button(ui, text, red, Color32::from_rgb(0xAA, 0x22, 0x22))
}

fn filled_button(ui: &mut Ui, text: &str, fill: Color32, hover: Color32) -> Response {
    let response = ui
        .scope(|ui| {
            let w = &mut ui.visuals_mut().widgets;
            for (widget, fill) in [
                (&mut w.inactive, fill),
                (&mut w.hovered, hover),
                (&mut w.active, hover),
            ] {
                widget.weak_bg_fill = fill;
                widget.bg_stroke = Stroke::new(1., fill);
                widget.fg_stroke = Stroke::new(1., Color32::WHITE);
            }
            ui.add(Button::new(text))
        })
        .inner;
    focus_ring(ui, &response, response.rect, 6.);
    response
}

pub fn button_width(ui: &Ui, text: &str) -> f32 {
    let galley = layout(
        ui,
        text,
        TextStyle::Button.resolve(ui.style()),
        f32::INFINITY,
    );
    (galley.size().x + 2. * ui.spacing().button_padding.x).ceil()
}

/// a text field that shows the focus like everything else
pub fn field(ui: &mut Ui, field: TextEdit) -> Response {
    ui.scope(|ui| {
        ui.visuals_mut().selection.stroke = Stroke::new(2., palette(ui).accent_text);
        ui.add(field)
    })
    .inner
}

/// A line of a group with a check box, a name and a note below it. All of it can be
/// clicked, if it is `enabled`; the note can always be read. Shows `on`; the caller
/// changes it.
pub fn check_row(
    ui: &mut Ui,
    (enabled, on): (bool, bool),
    title: &str,
    note: &str,
    note_colour: Option<Color32>,
) -> Response {
    const BOX: f32 = 16.;
    const INDENT: f32 = BOX + 10.;
    const MARGIN: f32 = 7.;
    let p = palette(ui);
    let width = ui.available_width() - 2. * ROW_PADDING.x - INDENT;
    let title_galley = layout(ui, title, TextStyle::Body.resolve(ui.style()), width);
    let note_galley = layout(ui, note, TextStyle::Small.resolve(ui.style()), width);
    let title_height = title_galley.size().y;
    let height = title_height + 1. + note_galley.size().y + 2. * MARGIN;
    let size = vec2(ui.available_width(), height);

    let show = |ui: &mut Ui| {
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, on, title));
        let left_top = rect.left_top() + vec2(ROW_PADDING.x, MARGIN);
        let centre = left_top + vec2(BOX / 2., title_height / 2.);
        let square = Rect::from_center_size(centre, Vec2::splat(BOX));
        let (fill, line) = match (on, response.hovered()) {
            (true, false) => (p.accent, p.accent),
            (true, true) => (p.accent_hover, p.accent_hover),
            (false, false) => (p.control, p.control_line),
            (false, true) => (p.control_hover, p.control_line),
        };
        let stroke = Stroke::new(1., line);
        let painter = ui.painter();
        painter.rect(square, 4., fill, stroke, StrokeKind::Inside);
        if on {
            let points = [vec2(-3.8, 0.2), vec2(-1.2, 2.9), vec2(3.8, -3.)];
            let points = points.map(|v| centre + v).to_vec();
            painter.line(points, Stroke::new(1.8, Color32::WHITE));
        }
        painter.galley(left_top + vec2(INDENT, 0.), title_galley, p.text);
        focus_ring(ui, &response, square, 4.);
        response
    };
    let response = ui.add_enabled_ui(enabled, show).inner;

    let at = response.rect.left_top() + vec2(ROW_PADDING.x + INDENT, MARGIN + title_height + 1.);
    let below = Rect::from_min_size(at, note_galley.size());
    let mut ui = ui.new_child(UiBuilder::new().id_salt(title).max_rect(below));
    ui.visuals_mut().override_text_color = Some(note_colour.unwrap_or(p.weak));
    ui.add(Label::new(note_galley));
    response
}

/// A line of a group for one of several choices. All of it can be clicked, if it is
/// `enabled`. `label` also says what is chosen, for screen readers.
pub fn radio_row(
    ui: &mut Ui,
    (enabled, selected): (bool, bool),
    text: &str,
    label: &str,
) -> Response {
    const CIRCLE: f32 = 16.;
    let p = palette(ui);
    let left = ROW_PADDING.x + CIRCLE + 10.;
    let width = ui.available_width() - left - ROW_PADDING.x;
    let font = TextStyle::Body.resolve(ui.style());
    let galley = layout(ui, text, font, width);
    let size = vec2(ui.available_width(), galley.size().y.max(CIRCLE) + 16.);
    let show = |ui: &mut Ui| {
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::RadioButton, enabled, selected, label)
        });
        let centre = pos2(rect.left() + ROW_PADDING.x + CIRCLE / 2., rect.center().y);
        let (fill, line) = match (selected, response.hovered()) {
            (true, false) => (p.accent, p.accent),
            (true, true) => (p.accent_hover, p.accent_hover),
            (false, false) => (p.control, p.control_line),
            (false, true) => (p.control_hover, p.control_line),
        };
        let radius = CIRCLE / 2.;
        let painter = ui.painter();
        painter.circle(centre, radius - 0.5, fill, Stroke::new(1., line));
        if selected {
            painter.circle_filled(centre, 3., Color32::WHITE);
        }
        let at = pos2(rect.left() + left, rect.center().y - galley.size().y / 2.);
        painter.galley(at, galley, p.text);
        let circle = Rect::from_center_size(centre, Vec2::splat(CIRCLE));
        focus_ring(ui, &response, circle, radius);
        response
    };
    ui.add_enabled_ui(enabled, show).inner
}

pub const TOGGLE: Vec2 = vec2(38., 22.);

/// Shows `on`; the caller changes it when it is clicked.
pub fn toggle(ui: &mut Ui, on: bool, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(TOGGLE, Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, on, label));
    if ui.is_rect_visible(rect) {
        let p = palette(ui);
        let how_on = ui.ctx().animate_bool_responsive(response.id, on);
        let track = p.off.lerp_to_gamma(p.accent, how_on);
        let radius = rect.height() / 2.;
        ui.painter().rect_filled(rect, radius, track);
        let x = egui::lerp(rect.left() + radius..=rect.right() - radius, how_on);
        let knob = pos2(x, rect.center().y);
        ui.painter()
            .circle_filled(knob, radius - 2., Color32::WHITE);
        focus_ring(ui, &response, rect, radius);
    }
    response
}

/// A few choices next to each other. Returns the one that was clicked.
pub fn segments<T: Copy + PartialEq>(ui: &mut Ui, current: T, choices: &[(T, &str)]) -> Option<T> {
    let p = palette(ui);
    let mut clicked = None;
    let (track, chosen) = if ui.visuals().dark_mode {
        (p.group, p.control_active)
    } else {
        (p.selected, p.control)
    };
    let frame = Frame::new().fill(track).corner_radius(7).inner_margin(2);
    frame.show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.;
        for &(value, text) in choices {
            let selected = value == current;
            let size = vec2(button_width(ui, text), CONTROL - 4.);
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            response.widget_info(|| {
                WidgetInfo::selected(WidgetType::RadioButton, true, selected, text)
            });
            if selected {
                ui.painter().rect_filled(rect, 5., chosen);
            }
            let font = TextStyle::Button.resolve(ui.style());
            let galley = layout(ui, text, font, f32::INFINITY);
            let at = rect.center() - galley.size() / 2.;
            let colour = if selected { p.text } else { p.weak };
            ui.painter().galley(at, galley, colour);
            focus_ring(ui, &response, rect.shrink(1.), 5.);
            if response.clicked() {
                clicked = Some(value);
            }
        }
    });
    clicked.filter(|c| *c != current)
}

/// a small title above a group
pub fn caption(ui: &mut Ui, text: &str) {
    ui.add_space(10.);
    title(ui, text);
}

/// the same with something at the right end
pub fn caption_with(ui: &mut Ui, text: &str, right: impl FnOnce(&mut Ui)) {
    ui.add_space(6.);
    ui.horizontal(|ui| {
        title(ui, text);
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
}

fn title(ui: &mut Ui, text: &str) {
    let font = semibold(13.5);
    let galley = layout(ui, text, font, ui.available_width());
    ui.add(Label::new(galley));
}

/// small explanation below a title or a group
pub fn note(ui: &mut Ui, text: &str) {
    coloured_note(ui, text, None);
}

pub fn coloured_note(ui: &mut Ui, text: &str, colour: Option<Color32>) {
    let text = RichText::new(text).small();
    let text = match colour {
        Some(colour) => text.color(colour),
        None => text.weak(),
    };
    ui.add(Label::new(text).wrap());
}

/// A box around settings that belong together.
pub fn group<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = palette(ui);
    let frame = Frame::new()
        .fill(p.group)
        .stroke(Stroke::new(1., p.line))
        .corner_radius(10);
    let show = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 0.;
        ui.set_width(ui.available_width());
        add(ui)
    };
    frame.show(ui, show).inner
}

/// the line between two rows of a group
pub fn line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.), Sense::hover());
    let x = rect.x_range();
    let inset = egui::Rangef::new(x.min + ROW_PADDING.x, x.max);
    let stroke = Stroke::new(1., palette(ui).line);
    ui.painter().hline(inset, rect.center().y, stroke);
}

/// free content inside a group, with the margins of a row
pub fn cell<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let margin = Margin::symmetric(ROW_PADDING.x as i8, ROW_PADDING.y as i8);
    let frame = Frame::new().inner_margin(margin);
    let show = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 8.;
        ui.set_width(ui.available_width());
        add(ui)
    };
    frame.show(ui, show).inner
}

/// A setting: what it is on the left, its controls on the right and vertically centred.
pub struct Row<'a> {
    title: &'a str,
    /// below the title, with a colour of their own if they have one
    notes: Vec<(&'a str, Option<Color32>)>,
    /// width and least height of what is on the right
    controls: Vec2,
}

impl<'a> Row<'a> {
    pub fn new(title: &'a str) -> Self {
        Self {
            title,
            notes: Vec::new(),
            controls: vec2(0., CONTROL),
        }
    }

    pub fn note(self, note: &'a str) -> Self {
        self.coloured_note(note, None)
    }

    pub fn coloured_note(mut self, note: &'a str, colour: Option<Color32>) -> Self {
        if !note.is_empty() {
            self.notes.push((note, colour));
        }
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.controls.x = width;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.controls.y = height;
        self
    }

    /// The controls are added from right to left.
    pub fn show<R>(self, ui: &mut Ui, controls: impl FnOnce(&mut Ui) -> R) -> R {
        const BETWEEN: f32 = 2.;
        let width = ui.available_width() - 2. * ROW_PADDING.x;
        let gap = if self.controls.x > 0. { GAP } else { 0. };
        let text_width = (width - self.controls.x - gap).max(60.);
        let p = palette(ui);
        let body = TextStyle::Body.resolve(ui.style());
        let small = TextStyle::Small.resolve(ui.style());
        let mut texts = vec![(layout(ui, self.title, body, text_width), p.text)];
        for (note, colour) in self.notes {
            let galley = layout(ui, note, small.clone(), text_width);
            texts.push((galley, colour.unwrap_or(p.weak)));
        }
        let heights = texts.iter().map(|(galley, _)| galley.size().y + BETWEEN);
        let text_height = heights.sum::<f32>() - BETWEEN;
        let height = text_height.max(self.controls.y);

        let size = vec2(ui.available_width(), height + 2. * ROW_PADDING.y);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let inner = rect.shrink2(ROW_PADDING);

        // children do not move the cursor, which is below the row already
        let top = inner.center().y - text_height / 2.;
        let left = Rect::from_min_size(pos2(inner.left(), top), vec2(text_width, text_height));
        let mut texts_ui = ui.new_child(UiBuilder::new().id_salt("texts").max_rect(left));
        texts_ui.spacing_mut().item_spacing.y = BETWEEN;
        for (galley, colour) in texts {
            texts_ui.visuals_mut().override_text_color = Some(colour);
            texts_ui.add(Label::new(galley));
        }

        let right = Rect::from_min_max(pos2(inner.right() - self.controls.x, rect.top()), {
            pos2(inner.right(), rect.bottom())
        });
        let builder = UiBuilder::new()
            .id_salt(self.title)
            .max_rect(right)
            .layout(Layout::right_to_left(Align::Center));
        controls(&mut ui.new_child(builder))
    }
}

/// text in the colour it is painted with
fn layout(ui: &Ui, text: &str, font: FontId, wrap: f32) -> Arc<Galley> {
    ui.painter()
        .layout(text.to_owned(), font, Color32::PLACEHOLDER, wrap)
}

/// A slider for a factor, with 1 in the middle of 1/n to n. A value beyond its ends is
/// shown at the end, and only changed when the slider is moved.
///
/// `value` is only written after the user used the slider: egui's slider clamps and rounds
/// what it is given on every draw and then claims a change, which would rewrite the config
/// file when a page is opened. Dragged or clicked values have two decimals; the arrow
/// keys move by 0.05.
pub fn slider(
    ui: &mut Ui,
    value: &mut f64,
    range: RangeInclusive<f64>,
    width: f32,
    label: &str,
) -> Response {
    const KNOB: f32 = 9.;
    const KEY_STEP: f64 = 0.05;
    let p = palette(ui);
    let (min, max) = (*range.start(), *range.end());
    let shown = value.clamp(min, max);
    let mut slid = shown;
    let show = |ui: &mut Ui| {
        ui.spacing_mut().slider_width = width;
        // gives its own knob a radius just below this one's, which is drawn over it
        ui.spacing_mut().interact_size.y = 2.4 * KNOB;
        let visuals = ui.visuals_mut();
        visuals.selection.bg_fill = p.accent;
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
        ] {
            widget.bg_fill = p.off.gamma_multiply(0.6);
            widget.fg_stroke = Stroke::NONE;
        }
        let slider = Slider::new(&mut slid, range)
            .logarithmic(true)
            .clamping(SliderClamping::Never)
            .max_decimals(2)
            .handle_shape(HandleShape::Circle)
            .show_value(false);
        ui.add(slider)
    };
    let response = ui.scope(show).inner;
    let mut changed = response.changed();
    if response.has_focus() {
        // the slider's own step is one point of the screen
        let steps = ui.input(|i| {
            i.num_presses(egui::Key::ArrowRight) as i32 - i.num_presses(egui::Key::ArrowLeft) as i32
        });
        if steps != 0 {
            slid = shown + f64::from(steps) * KEY_STEP;
            changed = true;
        }
    }
    if changed {
        *value = (slid.clamp(min, max) * 100.).round() / 100.;
        slid = *value;
    }
    name(ui, &response, label);

    let share = (slid / min).ln() / (max / min).ln();
    let radius = response.rect.height() / 2.5;
    let track = response.rect.x_range().shrink(radius);
    let at = pos2(
        egui::lerp(track.min..=track.max, share as f32),
        response.rect.center().y,
    );
    let line = Stroke::new(1., p.control_line);
    ui.painter().circle(at, KNOB, Color32::WHITE, line);
    let knob = Rect::from_center_size(at, Vec2::splat(2. * KNOB));
    focus_ring(ui, &response, knob, KNOB);
    response
}

pub fn dot(ui: &mut Ui, colour: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(9., 16.), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, colour);
}

/// a check mark in the place of a [`dot`]
pub fn check(ui: &mut Ui, colour: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(9., 16.), Sense::hover());
    let points = [vec2(-4.2, 0.2), vec2(-1.3, 3.2), vec2(4.2, -3.4)];
    let points = points.map(|v| rect.center() + v).to_vec();
    ui.painter().line(points, Stroke::new(1.8, colour));
}

/// draws a 16x16 icon in lines of this kind
pub type Icon = fn(&Painter, Rect, Stroke);

/// An entry of the sidebar. The whole width can be clicked.
pub fn sidebar_item(ui: &mut Ui, selected: bool, icon: Icon, text: &str) -> Response {
    let size = vec2(ui.available_width(), 32.);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, selected, text));
    let p = palette(ui);
    if selected || response.hovered() {
        let opacity = if selected { 1. } else { 0.45 };
        let fill = p.selected.gamma_multiply(opacity);
        ui.painter().rect_filled(rect, 7., fill);
    }
    let icon_rect =
        Rect::from_center_size(pos2(rect.left() + 20., rect.center().y), Vec2::splat(16.));
    let colour = if selected { p.accent_text } else { p.weak };
    icon(ui.painter(), icon_rect, Stroke::new(1.5, colour));
    let font = if selected {
        semibold(13.5)
    } else {
        TextStyle::Body.resolve(ui.style())
    };
    let galley = layout(ui, text, font, f32::INFINITY);
    let at = pos2(rect.left() + 38., rect.center().y - galley.size().y / 2.);
    ui.painter().galley(at, galley, p.text);
    focus_ring(ui, &response, rect.shrink(2.), 7.);
    response.on_hover_cursor(CursorIcon::Default)
}

/// A choice of a part of a drawing, such as a side of the screen.
pub fn choice(ui: &mut Ui, id: Id, rect: Rect, selected: bool, label: &str) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    let enabled = ui.is_enabled();
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, enabled, selected, label));
    let p = palette(ui);
    let hover = response.hovered() || response.has_focus();
    let (fill, stroke) = match (selected, hover) {
        (true, _) => (p.accent, p.accent),
        (false, true) => (p.control_active, p.accent_text),
        (false, false) => (p.control, p.control_line),
    };
    let stroke = Stroke::new(1., stroke);
    ui.painter()
        .rect(rect, 3., fill, stroke, StrokeKind::Inside);
    focus_ring(ui, &response, rect, 3.);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG contrast ratio
    fn contrast(a: Color32, b: Color32) -> f32 {
        let luminance = |c: Color32| {
            let [r, g, b, _] = egui::Rgba::from(c).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
        a.max(b) / a.min(b)
    }

    #[test]
    fn texts_are_readable() {
        for p in [LIGHT, DARK] {
            for behind in [p.window, p.group, p.sidebar, p.banner] {
                for text in [p.text, p.weak, p.warn, p.bad] {
                    let ratio = contrast(text, behind);
                    assert!(ratio >= 4.5, "{text:?} on {behind:?}: {ratio}");
                }
            }
            for text in [p.good, p.accent_text] {
                assert!(contrast(text, p.group) >= 4.3, "{text:?}");
            }
            assert!(contrast(Color32::WHITE, p.accent) >= 4.5);
        }
    }

    #[test]
    fn the_fonts_work_without_those_of_the_system() {
        for os in [Os::Mac, Os::Windows] {
            let fonts = fonts(os, |_| None);
            for (family, names) in &fonts.families {
                assert!(!names.is_empty(), "{family:?}");
                assert!(names.iter().all(|n| fonts.font_data.contains_key(n)));
            }
            let semibold = FontFamily::Name(SEMIBOLD.into());
            assert!(fonts.families.contains_key(&semibold));
        }
    }
}
