//! How the devices stand around this computer: a grid with this one in the middle and a place at
//! each side. A device is put into a place by dragging it there, or by choosing it there. Only
//! devices that are used have a place; the others wait below.

use std::sync::Arc;

use eframe::egui::{
    Align2, Color32, CursorIcon, FontId, Galley, Id, LayerId, Order, Painter, Popup,
    PopupCloseBehavior, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, TextStyle, Ui,
    Vec2, WidgetInfo, WidgetType, pos2,
    text::{LayoutJob, TextWrapping},
    vec2,
};
use lan_mouse_ipc::{ClientHandle, Position};

use super::{
    View,
    devices::{Selected, status},
    devices_icon,
};
use crate::window::{
    model::Connection,
    theme::{self, palette},
};

const PLACE: Vec2 = vec2(172., 80.);
const GAP: f32 = 10.;
const MARGIN: f32 = 18.;
const RADIUS: f32 = 9.;
/// the button in the corner of a place that is taken
const CHANGE: f32 = 26.;

pub const POSITIONS: [Position; 4] = [
    Position::Left,
    Position::Right,
    Position::Top,
    Position::Bottom,
];

pub fn side(position: Position) -> &'static str {
    match position {
        Position::Left => "Left of",
        Position::Right => "Right of",
        Position::Top => "Above",
        Position::Bottom => "Below",
    }
}

/// a device as it is drawn
struct Tile {
    handle: ClientHandle,
    name: String,
    position: Position,
    active: bool,
    /// how it is going, in words and as a colour
    status: &'static str,
    colour: Color32,
}

/// what was done
enum Act {
    Select(Selected),
    Place(ClientHandle, Position),
    Add(Position),
}

impl View {
    pub fn arrangement(&mut self, ui: &mut Ui, selected: Selected) {
        let p = palette(ui);
        let devices = self.model.ready().and_then(|r| r.devices.as_ref());
        let tiles = devices.into_iter().flatten().map(|(handle, device)| Tile {
            handle: *handle,
            name: self.model.name(device),
            position: device.config.pos,
            active: device.state.active,
            status: match device.connection() {
                // the whole of it does not fit
                Connection::AddressNotFound => "Not found",
                _ => status(ui, device).0,
            },
            colour: match device.connection() {
                Connection::Connected => p.good,
                Connection::AddressNotFound => p.warn,
                _ => p.off,
            },
        });
        let tiles: Vec<Tile> = tiles.collect();
        let act = theme::group(ui, |ui| {
            let mut act = self.places(ui, &tiles, selected);
            if tiles.iter().any(|tile| !tile.active) {
                theme::line(ui);
                act = self.unused(ui, &tiles, selected).or(act);
            }
            act
        });
        match act {
            Some(Act::Select(new)) => self.selected = Some(new),
            Some(Act::Place(handle, position)) => {
                self.selected = Some(Selected::Device(handle));
                self.model.place(handle, position, &mut self.out);
            }
            Some(Act::Add(position)) => self.add_dialog(position),
            None => {}
        }
    }

    fn places(&self, ui: &mut Ui, tiles: &[Tile], selected: Selected) -> Option<Act> {
        let p = palette(ui);
        let computer = self.model.os.computer();
        let height = 3. * PLACE.y + 2. * GAP + 2. * MARGIN;
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let width = ((area.width() - 2. * MARGIN - 2. * GAP) / 3.).min(PLACE.x);
        let size = vec2(width, PLACE.y);
        let at = |position| {
            let (x, y) = match position {
                Position::Left => (-1., 0.),
                Position::Right => (1., 0.),
                Position::Top => (0., -1.),
                Position::Bottom => (0., 1.),
            };
            let offset = vec2(x * (size.x + GAP), y * (size.y + GAP));
            Rect::from_center_size(area.center() + offset, size)
        };
        // the one that is being dragged, also from below the grid
        let dragged = tiles
            .iter()
            .find(|t| ui.ctx().is_being_dragged(tile_id(t.handle)));
        let pointer = ui.ctx().pointer_latest_pos();
        let target = POSITIONS
            .into_iter()
            .find(|p| pointer.is_some_and(|pointer| at(*p).contains(pointer)));
        let mut act = None;

        let centre = Rect::from_center_size(area.center(), size);
        let response = ui.interact(centre, ui.id().with("this"), Sense::click());
        let is_selected = selected == Selected::This;
        let names = self.model.ready().and_then(|r| r.names.this());
        let label = super::audio::capitalized(computer);
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::RadioButton, true, is_selected, &label)
        });
        let look = Look {
            fill: p.accent,
            line: p.accent,
            text: Color32::WHITE,
            weak: Color32::WHITE,
        };
        let name = names.as_deref().unwrap_or(&label);
        draw(ui.painter(), ui, centre, name, (&label, None), &look);
        outline(ui, &response, centre, is_selected);
        if response.clicked() {
            act = Some(Act::Select(Selected::This));
        }

        for position in POSITIONS {
            let rect = at(position);
            let place = format!("{} {computer}", side(position));
            // within a sentence
            let inline = format!("{} {computer}", side(position).to_lowercase());
            let is_target = dragged.is_some() && target == Some(position);
            let here = tiles.iter().find(|t| t.active && t.position == position);
            let Some(tile) = here else {
                let id = ui.id().with(("empty", position));
                let response = ui.interact(rect, id, Sense::click());
                let label = format!("{place}: empty");
                response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &label));
                let hot = is_target || response.hovered() || response.has_focus();
                empty(ui.painter(), rect, hot.then_some(p.accent_text), p.off);
                let colour = if hot { p.accent_text } else { p.weak };
                let font = TextStyle::Small.resolve(ui.style());
                let text = match (dragged.is_some(), tiles.is_empty()) {
                    (true, _) => "Put it here",
                    (_, true) => "Add a device",
                    _ => "Choose a device",
                };
                let (plus, below) = (rect.center() - vec2(0., 9.), rect.center() + vec2(0., 13.));
                let stroke = Stroke::new(1.6, colour);
                ui.painter()
                    .hline(plus.x - 6.0..=plus.x + 6., plus.y, stroke);
                ui.painter()
                    .vline(plus.x, plus.y - 6.0..=plus.y + 6., stroke);
                ui.painter()
                    .text(below, Align2::CENTER_CENTER, text, font, colour);
                // with nothing to choose from, there is only one thing to do
                if tiles.is_empty() {
                    if response.clicked() {
                        act = Some(Act::Add(position));
                    }
                } else {
                    act = choose(&response, tiles, position, &place).or(act);
                }
                continue;
            };
            let label = format!("{}, {inline}", tile.name);
            let is_selected = selected == Selected::Device(tile.handle);
            let response = tile_sense(ui, rect, tile, is_selected, &label);
            let is_dragged = dragged.is_some_and(|d| d.handle == tile.handle);
            if is_dragged {
                empty(ui.painter(), rect, None, p.off);
            } else {
                let look = Look::plain(ui, response.hovered());
                let note = (tile.status, Some(tile.colour));
                draw(ui.painter(), ui, rect, &tile.name, note, &look);
                outline(ui, &response, rect, is_selected || is_target);
            }
            if response.clicked() {
                act = Some(Act::Select(Selected::Device(tile.handle)));
            }
            if dragged.is_none() {
                let corner = Rect::from_min_size(
                    pos2(rect.right() - CHANGE - 3., rect.top() + 3.),
                    Vec2::splat(CHANGE),
                );
                let button =
                    ui.interact(corner, ui.id().with(("change", position)), Sense::click());
                let label = format!("Change what is {inline}");
                button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &label));
                if button.hovered() || button.has_focus() {
                    ui.painter().rect_filled(corner, 6., p.control_active);
                }
                let c = corner.center();
                let points = [vec2(-4., -2.), vec2(0., 2.), vec2(4., -2.)].map(|v| c + v);
                ui.painter().line(points.to_vec(), Stroke::new(1.5, p.weak));
                act = choose(&button, tiles, position, &place).or(act);
            }
        }

        if let (Some(tile), Some(pointer)) = (dragged, pointer) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            let layer = LayerId::new(Order::Tooltip, Id::new("dragged device"));
            let painter = ui.ctx().layer_painter(layer);
            let rect = Rect::from_center_size(pointer, size);
            let look = Look {
                line: p.accent_text,
                ..Look::plain(ui, false)
            };
            draw(&painter, ui, rect, &tile.name, ("", None), &look);
        }
        // in the frame in which it is let go, nothing is being dragged any more
        let dropped = tiles.iter().find(|tile| {
            let response = ui.ctx().read_response(tile_id(tile.handle));
            response.is_some_and(|r| r.drag_stopped())
        });
        if let (Some(tile), Some(position)) = (dropped, target) {
            act = Some(Act::Place(tile.handle, position));
        }
        act
    }

    /// the devices without a place
    fn unused(&self, ui: &mut Ui, tiles: &[Tile], selected: Selected) -> Option<Act> {
        let mut act = None;
        theme::cell(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Not in use").small().weak());
                for tile in tiles.iter().filter(|tile| !tile.active) {
                    let font = TextStyle::Body.resolve(ui.style());
                    let text = elided(ui, &tile.name, font, 200.);
                    let size = vec2(text.size().x + 24., 28.);
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    let is_selected = selected == Selected::Device(tile.handle);
                    let label = format!("{}, not in use", tile.name);
                    let response = tile_sense(ui, rect, tile, is_selected, &label);
                    let look = Look::plain(ui, response.hovered());
                    let line = Stroke::new(1., look.line);
                    let painter = ui.painter();
                    painter.rect(rect, RADIUS, look.fill, line, StrokeKind::Inside);
                    painter.galley(rect.center() - text.size() / 2., text, look.text);
                    outline(ui, &response, rect, is_selected);
                    if response.clicked() {
                        act = Some(Act::Select(Selected::Device(tile.handle)));
                    }
                }
            });
        });
        act
    }
}

/// The same wherever it is drawn, so that it can be dragged from one place to another.
fn tile_id(handle: ClientHandle) -> Id {
    Id::new(("device tile", handle))
}

fn tile_sense(ui: &Ui, rect: Rect, tile: &Tile, selected: bool, label: &str) -> Response {
    let response = ui.interact(rect, tile_id(tile.handle), Sense::click_and_drag());
    response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, selected, label));
    response.on_hover_cursor(CursorIcon::Grab)
}

/// Which device is at this side. Opens with a click on `button`.
fn choose(button: &Response, tiles: &[Tile], position: Position, place: &str) -> Option<Act> {
    let mut act = None;
    Popup::menu(button)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            ui.set_min_width(170.);
            ui.label(RichText::new(place).small().weak());
            for tile in tiles {
                let is_here = tile.active && tile.position == position;
                if ui.selectable_label(is_here, &tile.name).clicked() {
                    // a click closes the menu by itself, the keyboard does not
                    ui.close();
                    if !is_here {
                        act = Some(Act::Place(tile.handle, position));
                    }
                }
            }
            ui.separator();
            if ui.button("Add a device…").clicked() {
                ui.close();
                act = Some(Act::Add(position));
            }
        });
    act
}

struct Look {
    fill: Color32,
    line: Color32,
    text: Color32,
    weak: Color32,
}

impl Look {
    fn plain(ui: &Ui, hovered: bool) -> Self {
        let p = palette(ui);
        Self {
            fill: if hovered { p.control_hover } else { p.control },
            line: p.control_line,
            text: p.text,
            weak: p.weak,
        }
    }
}

/// a screen, the name, and below it a note with a dot in front if that has a colour
fn draw(
    painter: &Painter,
    ui: &Ui,
    rect: Rect,
    name: &str,
    (note, dot): (&str, Option<Color32>),
    look: &Look,
) {
    let line = Stroke::new(1., look.line);
    painter.rect(rect, RADIUS, look.fill, line, StrokeKind::Inside);
    let x = rect.center().x;
    let icon = Rect::from_center_size(pos2(x, rect.top() + 20.), Vec2::splat(16.));
    devices_icon(painter, icon, Stroke::new(1.5, look.weak));
    let width = rect.width() - 20.;
    let name = elided(ui, name, theme::semibold(13.), width);
    let at = pos2(x - name.size().x / 2., rect.top() + 32.);
    painter.galley(at, name, look.text);
    let font = TextStyle::Small.resolve(ui.style());
    let indent = if dot.is_some() { 12. } else { 0. };
    let note = elided(ui, note, font, width - indent);
    let left = x - (note.size().x + indent) / 2.;
    let at = pos2(left + indent, rect.top() + 52.);
    if let Some(colour) = dot {
        let middle = at.y + note.size().y / 2.;
        painter.circle_filled(pos2(left + 3.5, middle), 3.5, colour);
    }
    painter.galley(at, note, look.weak);
}

/// around the one that is selected or has the focus
fn outline(ui: &Ui, response: &Response, rect: Rect, selected: bool) {
    let p = palette(ui);
    if selected || response.has_focus() {
        let stroke = Stroke::new(2., p.accent_text);
        let rect = rect.expand(2.);
        ui.painter()
            .rect_stroke(rect, RADIUS + 2., stroke, StrokeKind::Outside);
    }
}

/// a place without a device
fn empty(painter: &Painter, rect: Rect, hot: Option<Color32>, off: Color32) {
    let stroke = Stroke::new(1.2, hot.unwrap_or(off));
    let r = rect.shrink(1.);
    let corners = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    if let Some(hot) = hot {
        painter.rect_filled(rect, 4., hot.gamma_multiply(0.08));
    }
    painter.extend(Shape::dashed_line(&corners, stroke, 5., 4.));
}

/// one line, cut off at the end if it is too long
fn elided(ui: &Ui, text: &str, font: FontId, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}
