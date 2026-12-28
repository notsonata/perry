//! How the devices stand: a grid without an end, in which this computer and all others are tiles
//! that can be dragged anywhere. The empty cells beside them can be clicked to choose or add a
//! device. Only devices that are used have a cell; the others wait below.

use std::{collections::BTreeSet, f32::consts::FRAC_PI_2, sync::Arc};

use eframe::egui::{
    Align2, Color32, CursorIcon, FontId, Galley, Id, LayerId, Order, Painter, Popup,
    PopupCloseBehavior, Pos2, Rect, Response, RichText, ScrollArea, Sense, Shape, Stroke,
    StrokeKind, TextStyle, Ui, Vec2, WidgetInfo, WidgetType, pos2,
    text::{LayoutJob, TextWrapping},
    vec2,
};
use lan_mouse_ipc::{
    ClientHandle, Position,
    layout::{Cell, HERE, POSITIONS, Way, free_beside, links, ways},
};

use super::{
    View,
    devices::{Selected, status},
    devices_icon,
};
use crate::window::{
    model::Connection,
    theme::{self, Palette, palette},
};

const HEIGHT: f32 = 78.;
const WIDEST: f32 = 164.;
/// below that, the grid is scrolled
const NARROWEST: f32 = 98.;
const GAP: f32 = 12.;
const MARGIN: f32 = 14.;
const RADIUS: f32 = 9.;

/// a device as it is drawn
struct Tile {
    handle: ClientHandle,
    name: String,
    /// `None` if it is not used
    cell: Option<Cell>,
    way: Option<Way<ClientHandle>>,
    /// how it is going, in words and as a colour
    status: &'static str,
    colour: Color32,
}

/// what was done
enum Act {
    Select(Selected),
    Place(Selected, Cell),
    Add(Cell),
}

/// where the cells are on the screen
struct Grid {
    /// the middle of this computer's cell
    here: Pos2,
    size: Vec2,
}

impl Grid {
    fn pitch(&self) -> Vec2 {
        self.size + Vec2::splat(GAP)
    }

    fn rect(&self, cell: Cell) -> Rect {
        let offset = vec2(cell.x as f32, cell.y as f32) * self.pitch();
        Rect::from_center_size(self.here + offset, self.size)
    }

    /// the one of `cells` that is nearest
    fn nearest(&self, cells: &BTreeSet<Cell>, at: Pos2) -> Option<Cell> {
        let distance = |cell: &Cell| (self.rect(*cell).center() - at).length_sq();
        let order = |a: &&Cell, b: &&Cell| distance(a).total_cmp(&distance(b));
        cells.iter().min_by(order).copied()
    }
}

fn side(position: Position) -> &'static str {
    match position {
        Position::Left => "left of",
        Position::Right => "right of",
        Position::Top => "above",
        Position::Bottom => "below",
    }
}

/// with a capital letter
pub fn sentence(text: &str) -> String {
    super::offers::capitalized(text)
}

impl View {
    /// "right of office-pc"
    pub fn place_of(&self, way: Way<ClientHandle>) -> String {
        format!("{} {}", side(way.position), self.called(way.from))
    }

    /// "to the right of office-pc", for an empty cell
    pub fn beside(&self, cell: Cell) -> String {
        let to = |way: Way<_>| match way.position {
            Position::Left | Position::Right => "to the ",
            Position::Top | Position::Bottom => "",
        };
        let way = self.next_to(cell);
        way.map_or(String::new(), |way| {
            format!("{}{}", to(way), self.place_of(way))
        })
    }

    /// a device that is used, or this computer
    fn called(&self, device: Option<ClientHandle>) -> String {
        let devices = self.model.ready().and_then(|r| r.devices.as_ref());
        let device = device.and_then(|handle| devices?.get(&handle));
        device.map_or(self.model.os.computer().to_owned(), |d| self.model.name(d))
    }

    /// what is beside an empty cell, this computer first
    fn next_to(&self, cell: Cell) -> Option<Way<ClientHandle>> {
        let layout = self.model.layout();
        let devices = layout.into_iter().map(|(handle, at)| (Some(handle), at));
        let all = [(None, HERE)].into_iter().chain(devices);
        let mut ways = all.flat_map(|(from, at)| {
            POSITIONS.map(|position| (at.beside(position), Way { from, position }))
        });
        ways.find(|(at, _)| *at == cell).map(|(_, way)| way)
    }

    pub fn arrangement(&mut self, ui: &mut Ui, selected: Selected) {
        let p = palette(ui);
        let ways = ways(&self.model.layout());
        let devices = self.model.ready().and_then(|r| r.devices.as_ref());
        let tiles = devices.into_iter().flatten().map(|(handle, device)| Tile {
            handle: *handle,
            name: self.model.name(device),
            cell: device.state.active.then(|| device.config.cell()),
            way: ways.get(handle).copied(),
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
            // the same for the tiles below, which can be dragged into the grid
            let mut act = self.places(ui, &tiles, selected);
            if tiles.iter().any(|tile| tile.cell.is_none()) {
                theme::line(ui);
                act = self.unused(ui, &tiles, selected).or(act);
            }
            act
        });
        match act {
            Some(Act::Select(new)) => self.selected = Some(new),
            Some(Act::Place(what, cell)) => {
                self.selected = Some(what);
                match what {
                    Selected::This => self.model.place_this(cell, &mut self.out),
                    Selected::Device(handle) => self.model.place(handle, cell, &mut self.out),
                }
            }
            Some(Act::Add(cell)) => self.add_dialog(cell),
            None => {}
        }
    }

    fn places(&self, ui: &mut Ui, tiles: &[Tile], selected: Selected) -> Option<Act> {
        let taken: BTreeSet<Cell> = tiles.iter().filter_map(|t| t.cell).chain([HERE]).collect();
        // with a free cell on each side
        let columns = || taken.iter().map(|cell| cell.x);
        let rows = || taken.iter().map(|cell| cell.y);
        let left = columns().min().unwrap_or(0) - 1;
        let top = rows().min().unwrap_or(0) - 1;
        let count = |first: i32, last: Option<i32>| (last.unwrap_or(0) + 2 - first) as f32;
        let (across, down) = (count(left, columns().max()), count(top, rows().max()));

        let visible = ui.available_width();
        let fitting = (visible - 2. * MARGIN + GAP) / across - GAP;
        let size = vec2(fitting.clamp(NARROWEST, WIDEST), HEIGHT);
        let pitch = size + Vec2::splat(GAP);
        let needed = vec2(across, down) * pitch - Vec2::splat(GAP) + Vec2::splat(2. * MARGIN);
        let area = vec2(needed.x.max(visible), needed.y);
        let scroll = ScrollArea::horizontal().auto_shrink([false, true]);
        let show = |ui: &mut Ui| {
            let (area, _) = ui.allocate_exact_size(area, Sense::hover());
            let first = area.center() - (vec2(across, down) - Vec2::splat(1.)) * pitch / 2.;
            let here = first - vec2(left as f32, top as f32) * pitch;
            let grid = Grid { here, size };
            self.grid(ui, area, &grid, &taken, tiles, selected)
        };
        scroll.show(ui, show).inner
    }

    fn grid(
        &self,
        ui: &mut Ui,
        area: Rect,
        grid: &Grid,
        taken: &BTreeSet<Cell>,
        tiles: &[Tile],
        selected: Selected,
    ) -> Option<Act> {
        let p = palette(ui);
        background(ui, area, grid, p);
        let all = tiles.iter().map(|tile| Selected::Device(tile.handle));
        let all: Vec<_> = [Selected::This].into_iter().chain(all).collect();
        // also from below the grid
        let dragged = all
            .iter()
            .copied()
            .find(|what| ui.ctx().is_being_dragged(tile_id(*what)));
        // in the frame in which it is let go, nothing is being dragged any more
        let dropped = all.iter().copied().find(|what| {
            let response = ui.ctx().read_response(tile_id(*what));
            response.is_some_and(|r| r.drag_stopped())
        });
        let cell_of = |what: Selected| match what {
            Selected::This => Some(HERE),
            Selected::Device(handle) => tiles.iter().find(|t| t.handle == handle)?.cell,
        };
        let pointer = ui.ctx().pointer_latest_pos();
        // It snaps to the others, so that there is always a way from one to the next.
        let target = dragged.or(dropped).and_then(|what| {
            // A bit beside it is meant for it as well, but not below, where the unused ones are.
            let mut near = area.intersect(ui.clip_rect()).expand(60.);
            near.max.y = area.max.y;
            let pointer = pointer.filter(|at| near.contains(*at))?;
            let mut others = taken.clone();
            if let Some(own) = cell_of(what) {
                others.remove(&own);
            }
            // without any others, this computer has nowhere to go
            let mut cells = free_beside(&others);
            cells.extend(&others);
            grid.nearest(&cells, pointer)
        });
        let highlighted = target.filter(|_| dragged.is_some());

        let line = Stroke::new(3., p.off);
        let lifted = dragged.and_then(cell_of);
        let links = links(&self.model.layout()).into_iter();
        for (from, to) in links.filter(|(a, b)| ![Some(*a), Some(*b)].contains(&lifted)) {
            ui.painter()
                .line_segment([grid.rect(from).center(), grid.rect(to).center()], line);
        }

        let mut act = None;
        for cell in free_beside(taken) {
            let id = ui.id().with(("empty", cell));
            let rect = grid.rect(cell);
            let response = ui.interact(rect, id, Sense::click());
            let place = self.next_to(cell).map(|way| self.place_of(way));
            let place = sentence(&place.unwrap_or_default());
            let label = format!("{place}: empty");
            response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &label));
            let text = match tiles.is_empty() {
                true => Some("Add a device"),
                false => None,
            };
            let hot = dragged.is_none() && (response.hovered() || response.has_focus());
            let text = text.or(hot.then_some("Choose a device"));
            let text = text.filter(|_| dragged.is_none());
            if text.is_some() || dragged.is_some() {
                free(ui, rect, hot, text, p);
            } else {
                // only a hint, so that the devices stand out
                plus(ui.painter(), rect.center(), p.off);
            }
            // with nothing to choose from, there is only one thing to do
            if tiles.is_empty() {
                if response.clicked() {
                    act = Some(Act::Add(cell));
                }
            } else {
                act = choose(&response, tiles, cell, &place).or(act);
            }
        }

        let name = self.model.ready().and_then(|r| r.names.this());
        let here = sentence(self.model.os.computer());
        let name = name.as_deref().unwrap_or(&here);
        let own = Look {
            fill: p.accent,
            line: p.accent,
            text: Color32::WHITE,
            weak: Color32::WHITE,
        };
        for what in &all {
            let Some(cell) = cell_of(*what) else {
                continue;
            };
            let rect = grid.rect(cell);
            let tile = tiles.iter().find(|t| *what == Selected::Device(t.handle));
            let label = match tile {
                Some(tile) => {
                    let place = tile.way.map(|way| self.place_of(way));
                    format!("{}, {}", tile.name, place.unwrap_or_default())
                }
                None => here.clone(),
            };
            let is_selected = selected == *what;
            let response = tile_sense(ui, rect, *what, is_selected, &label);
            if dragged == Some(*what) {
                // where it was
                free(ui, rect, false, None, p);
            } else {
                let painter = ui.painter();
                match tile {
                    Some(tile) => {
                        let look = Look::plain(ui, response.hovered());
                        let note = (tile.status, Some(tile.colour));
                        draw(painter, ui, rect, &tile.name, note, &look);
                    }
                    None => draw(painter, ui, rect, name, (&here, None), &own),
                }
                outline(ui, &response, rect, is_selected && dragged.is_none());
            }
            if response.clicked() {
                act = Some(Act::Select(*what));
            }
        }

        if let Some(cell) = highlighted {
            let rect = grid.rect(cell);
            let stroke = Stroke::new(2., p.accent_text);
            let fill = p.accent_text.gamma_multiply(0.12);
            ui.painter()
                .rect(rect, RADIUS, fill, stroke, StrokeKind::Outside);
        }
        if let (Some(what), Some(pointer)) = (dragged, pointer) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            let layer = LayerId::new(Order::Tooltip, Id::new("dragged device"));
            let painter = ui.ctx().layer_painter(layer);
            let rect = Rect::from_center_size(pointer, grid.size);
            let tile = tiles.iter().find(|t| what == Selected::Device(t.handle));
            let look = Look {
                line: p.accent_text,
                ..Look::plain(ui, false)
            };
            match tile {
                Some(tile) => draw(&painter, ui, rect, &tile.name, ("", None), &look),
                None => draw(&painter, ui, rect, name, (&here, None), &own),
            }
        }
        match (dropped, target) {
            (Some(what), Some(cell)) => Some(Act::Place(what, cell)),
            _ => act,
        }
    }

    /// the devices without a place
    fn unused(&self, ui: &mut Ui, tiles: &[Tile], selected: Selected) -> Option<Act> {
        let mut act = None;
        theme::cell(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Not in use").small().weak());
                for tile in tiles.iter().filter(|tile| tile.cell.is_none()) {
                    let font = TextStyle::Body.resolve(ui.style());
                    let text = elided(ui, &tile.name, font, 200.);
                    let size = vec2(text.size().x + 24., 28.);
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    let what = Selected::Device(tile.handle);
                    let is_selected = selected == what;
                    let label = format!("{}, not in use", tile.name);
                    let response = tile_sense(ui, rect, what, is_selected, &label);
                    let look = Look::plain(ui, response.hovered());
                    let line = Stroke::new(1., look.line);
                    let painter = ui.painter();
                    painter.rect(rect, RADIUS, look.fill, line, StrokeKind::Inside);
                    painter.galley(rect.center() - text.size() / 2., text, look.text);
                    outline(ui, &response, rect, is_selected);
                    if response.clicked() {
                        act = Some(Act::Select(what));
                    }
                }
            });
        });
        act
    }
}

/// The same wherever it is drawn, so that it can be dragged from one place to another.
fn tile_id(what: Selected) -> Id {
    match what {
        Selected::This => Id::new("tile of this computer"),
        Selected::Device(handle) => Id::new(("device tile", handle)),
    }
}

fn tile_sense(ui: &Ui, rect: Rect, what: Selected, selected: bool, label: &str) -> Response {
    let response = ui.interact(rect, tile_id(what), Sense::click_and_drag());
    response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, selected, label));
    response.on_hover_cursor(CursorIcon::Grab)
}

/// Which device stands here. Opens with a click on the empty cell.
fn choose(button: &Response, tiles: &[Tile], cell: Cell, place: &str) -> Option<Act> {
    let mut act = None;
    Popup::menu(button)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            ui.set_min_width(170.);
            ui.label(RichText::new(place).small().weak());
            for tile in tiles {
                if ui.selectable_label(false, &tile.name).clicked() {
                    // a click closes the menu by itself, the keyboard does not
                    ui.close();
                    act = Some(Act::Place(Selected::Device(tile.handle), cell));
                }
            }
            ui.separator();
            if ui.button("Add a device…").clicked() {
                ui.close();
                act = Some(Act::Add(cell));
            }
        });
    act
}

/// the cells as far as one can see, faintly
fn background(ui: &Ui, area: Rect, grid: &Grid, p: &Palette) {
    let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    let pitch = grid.pitch();
    let first = (area.min - grid.here) / pitch - Vec2::splat(1.);
    let last = (area.max - grid.here) / pitch + Vec2::splat(1.);
    let stroke = Stroke::new(1., p.line.gamma_multiply(0.55));
    for y in first.y.floor() as i32..=last.y.ceil() as i32 {
        for x in first.x.floor() as i32..=last.x.ceil() as i32 {
            let rect = grid.rect(Cell::new(x, y));
            painter.rect_stroke(rect, RADIUS, stroke, StrokeKind::Inside);
        }
    }
}

/// a cell without a device that one can be put into
fn free(ui: &Ui, rect: Rect, hot: bool, text: Option<&str>, p: &Palette) {
    let colour = if hot { p.accent_text } else { p.off };
    let r = rect.shrink(0.5 + RADIUS);
    let corners = [
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
        r.right_top(),
    ];
    let corners = corners.into_iter().enumerate();
    let mut around: Vec<Pos2> = corners
        .flat_map(|(quarter, at)| {
            let angle = move |step| (quarter as f32 + step as f32 / 4.) * FRAC_PI_2;
            (0..=4).map(move |step| at + RADIUS * Vec2::angled(angle(step)))
        })
        .collect();
    around.push(around[0]);
    let painter = ui.painter();
    painter.rect_filled(rect, RADIUS, p.group);
    if hot {
        painter.rect_filled(rect, RADIUS, colour.gamma_multiply(0.08));
    }
    painter.extend(Shape::dashed_line(
        &around,
        Stroke::new(1.2, colour),
        5.,
        4.,
    ));
    let colour = if hot { p.accent_text } else { p.weak };
    let up = if text.is_some() { 9. } else { 0. };
    plus(painter, rect.center() - vec2(0., up), colour);
    let below = rect.center() + vec2(0., 13.);
    if let Some(text) = text {
        let font = TextStyle::Small.resolve(ui.style());
        painter.text(below, Align2::CENTER_CENTER, text, font, colour);
    }
}

fn plus(painter: &Painter, at: Pos2, colour: Color32) {
    let stroke = Stroke::new(1.6, colour);
    painter.hline(at.x - 6.0..=at.x + 6., at.y, stroke);
    painter.vline(at.x, at.y - 6.0..=at.y + 6., stroke);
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
    let width = rect.width() - 12.;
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

/// one line, cut off at the end if it is too long
fn elided(ui: &Ui, text: &str, font: FontId, width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}
