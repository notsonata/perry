//! The devices this computer can control and those that can control it.

use std::{collections::BTreeSet, time::Instant};

use device_names::Names;

use eframe::egui::{
    Align, Color32, Context, Frame, Id, Key, Label, Layout, Modal, Rect, Response, RichText, Sense,
    Stroke, StrokeKind, TextEdit, Ui, pos2, vec2,
};
use lan_mouse_ipc::{ClientHandle, FrontendRequest, Position};
use perry_tray::state::two_lines;

use super::{View, set_focus, sync::SyncDialog, title};
use crate::window::{
    address::Address,
    model::{Connection, Device, Effect, Identity, Os},
    theme::{self, Row, palette},
};

/// A device as it was when a question about it was asked. Handles are reused, so a question
/// is only about the device while it still looks like this.
#[derive(Clone)]
pub struct Target {
    pub handle: ClientHandle,
    identity: Identity,
    /// which device it was, if that was known
    pub fingerprint: Option<String>,
}

impl Target {
    pub fn new(handle: ClientHandle, device: &Device) -> Self {
        Self {
            handle,
            identity: device.identity(),
            fingerprint: device.state.fingerprint.clone(),
        }
    }

    /// Whether this is still it, and not another one with its handle or at its address.
    pub fn is(&self, handle: ClientHandle, device: &Device) -> bool {
        let fingerprint = &self.fingerprint;
        self.handle == handle
            && self.identity == device.identity()
            && (fingerprint.is_none() || *fingerprint == device.state.fingerprint)
    }
}

pub enum Dialog {
    /// `target`: the device to change, none to add one
    Device {
        target: Option<Target>,
        address: String,
        position: Position,
        error: Option<String>,
        /// put the cursor into the field
        focus: bool,
    },
    Remove {
        target: Target,
        name: String,
    },
    /// this computer
    Rename {
        name: String,
        error: Option<&'static str>,
        focus: bool,
    },
    Disallow {
        fingerprint: String,
        name: String,
    },
    Sync(SyncDialog),
}

/// what to do with a dialog after it was drawn
pub enum Next {
    Stay,
    Close,
    Confirm,
}

const POSITIONS: [Position; 4] = [
    Position::Left,
    Position::Right,
    Position::Top,
    Position::Bottom,
];

fn side(position: Position) -> &'static str {
    match position {
        Position::Left => "Left of",
        Position::Right => "Right of",
        Position::Top => "Above",
        Position::Bottom => "Below",
    }
}

impl View {
    pub fn devices_page(&mut self, ui: &mut Ui) {
        title(ui, "Devices");
        if !self.available(ui, "your devices") {
            return;
        }
        let Some(remote) = self.model.ready() else {
            return;
        };
        let devices = remote.devices.clone().unwrap_or_default();
        let allowed = remote.allowed();
        let names = remote.names.clone();
        let can_rename = remote.can_rename;
        let os = self.model.os;
        let here = os.computer();

        let pending = self.model.pending();
        // measured from here, which does not move when the page is scrolled
        let top = ui.cursor().min.y;
        for fingerprint in &pending {
            let offset = ui.cursor().min.y - top;
            let name = names.of(fingerprint);
            ui.push_id(fingerprint, |ui| {
                self.pending(ui, fingerprint, &name, offset)
            });
        }
        self.cards
            .retain(|fingerprint, _| pending.contains(fingerprint));

        theme::caption_with(ui, "Devices you can control from here", |ui| {
            if !devices.is_empty() && theme::button(ui, "Add device…").clicked() {
                self.add_dialog();
            }
        });
        theme::group(ui, |ui| {
            if devices.is_empty() {
                self.no_devices(ui);
            }
            for (i, (handle, device)) in devices.iter().enumerate() {
                if i > 0 {
                    theme::line(ui);
                }
                ui.push_id(handle, |ui| self.device(ui, *handle, device));
            }
        });
        if !devices.is_empty() {
            theme::note(
                ui,
                "Move the pointer over that edge of the screen to use the other device.",
            );
        }

        theme::caption(
            ui,
            match os {
                Os::Mac => "This Mac",
                Os::Windows => "This PC",
            },
        );
        theme::group(ui, |ui| self.this_computer(ui, &names, can_rename));

        theme::caption(ui, &format!("Devices that can control {here}"));
        theme::group(ui, |ui| self.allowed(ui, allowed.as_ref()));
    }

    /// What it is called, and the code that proves it.
    fn this_computer(&mut self, ui: &mut Ui, names: &Names, can_rename: bool) {
        let here = self.model.os.computer();
        let name = names.this();
        // a service that has no names yet
        let generated = names.own_generated().filter(|_| can_rename);
        theme::cell(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.;
            let button = theme::button_width(ui, "Rename…");
            ui.horizontal(|ui| {
                let width = ui.available_width() - button - 16.;
                ui.vertical(|ui| {
                    ui.set_width(width);
                    let text = RichText::new(name.as_deref().unwrap_or("…"));
                    ui.add(Label::new(text.font(theme::semibold(20.))).wrap());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if generated.is_some() && theme::button(ui, "Rename…").clicked() {
                        self.dialog = Some(Dialog::Rename {
                            name: name.clone().unwrap_or_default(),
                            error: None,
                            focus: true,
                        });
                    }
                });
            });
            let note = match &generated {
                Some(generated) if name.as_ref() != Some(generated) => format!(
                    "Your other devices show this name. One that has not allowed {here} yet shows \
                     “{generated}”."
                ),
                _ => "Your other devices show this name.".to_owned(),
            };
            theme::note(ui, &note);
        });
        theme::line(ui);
        theme::cell(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.;
            let copy = theme::button_width(ui, "Copied");
            ui.horizontal(|ui| {
                let width = ui.available_width() - copy - 16.;
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.label(RichText::new("Security code").small());
                    let lines = names.own_fingerprint.as_deref().map(two_lines);
                    code(ui, lines.as_deref().unwrap_or("…"), 11., true);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(fingerprint) = &names.own_fingerprint {
                        if self.copy_button(ui, "fingerprint") {
                            self.out.push(Effect::Copy(fingerprint.clone()));
                        }
                    }
                });
            });
            let text = format!(
                "Another device shows this code when it asks whether to allow {here}. Compare \
                 the two, because any device can have the same name."
            );
            theme::note(ui, &text);
        });
    }

    /// `offset`: how far down the page the card is
    fn pending(&mut self, ui: &mut Ui, fingerprint: &str, name: &str, offset: f32) {
        let now = Instant::now();
        let (at, since) = self
            .cards
            .entry(fingerprint.to_owned())
            .or_insert((offset, now));
        if (*at - offset).abs() > 0.5 {
            (*at, *since) = (offset, now);
        }
        let wait = self.settle.saturating_sub(since.elapsed());
        if !wait.is_zero() {
            ui.ctx().request_repaint_after(wait);
        }
        ui.add_space(8.);
        theme::group(ui, |ui| {
            theme::cell(ui, |ui| {
                let title = format!("“{name}” wants to connect");
                let title = RichText::new(title).font(theme::semibold(15.));
                ui.add(Label::new(title).wrap());
                ui.add(
                    Label::new(
                        "Allow it only if this is your device: compare this security code with \
                         the one shown there, in Perry under Devices. Any device can have this \
                         name, but not this code.",
                    )
                    .wrap(),
                );
                code(ui, &two_lines(fingerprint), 12., false);
                ui.add(
                    Label::new(
                        RichText::new(
                            "An allowed device can control this computer. It receives what you type \
                             while you control it, and the text you copy here.",
                        )
                        .small()
                        .weak(),
                    )
                    .wrap(),
                );
                let mut answer = None;
                let layout = Layout::right_to_left(Align::Center);
                let size = vec2(ui.available_width(), 26.);
                ui.allocate_ui_with_layout(size, layout, |ui| {
                    ui.add_enabled_ui(wait.is_zero(), |ui| {
                        if theme::primary_button(ui, "Allow").clicked() {
                            answer = Some(true);
                        }
                        if theme::button(ui, "Ignore").clicked() {
                            answer = Some(false);
                        }
                    });
                });
                match answer {
                    Some(true) => self.model.allow(fingerprint, &mut self.out),
                    Some(false) => self.model.ignore(fingerprint, &mut self.out),
                    None => {}
                }
            });
        });
    }

    fn no_devices(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(22.);
            ui.label("No devices yet");
            ui.add_space(4.);
            ui.weak("Add the computer you want to control with this mouse and keyboard.");
            ui.add_space(12.);
            if theme::primary_button(ui, "Add device…").clicked() {
                self.add_dialog();
            }
            ui.add_space(22.);
        });
    }

    fn device(&mut self, ui: &mut Ui, handle: ClientHandle, device: &Device) {
        let (status, colour) = status(ui, device);
        let name = self.model.name(device);
        let position = device.config.pos;
        let mut place = format!("{} {}", side(position), self.model.os.computer());
        // how it is reached, unless that is its name for want of a better one
        if device.state.fingerprint.is_some() {
            place = format!("{place} · {}", device.address().text());
        }
        let picker = picker_size(1.);
        let more = 30.;
        let row = Row::new(&name)
            .coloured_note(status, colour)
            .note(&place)
            .width(picker.x + theme::TOGGLE.x + more + 28.)
            .height(picker.y);
        row.show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 14.;
            // a menu that is open belongs to this device, not to the next one with this handle
            ui.push_id(device.identity().0.text(), |ui| {
                self.device_menu(ui, handle, device, &name, more)
            });
            let label = format!("Use {name}");
            if theme::toggle(ui, device.state.active, &label).clicked() {
                let request = FrontendRequest::Activate(handle, !device.state.active);
                self.out.push(Effect::Service(request));
            }
            if let Some(position) = self.picker(ui, position, 1., Some(handle)) {
                let request = FrontendRequest::UpdatePosition(handle, position);
                self.out.push(Effect::Service(request));
            }
        });
    }

    fn device_menu(
        &mut self,
        ui: &mut Ui,
        handle: ClientHandle,
        device: &Device,
        name: &str,
        width: f32,
    ) {
        let (rect, response) = ui.allocate_exact_size(vec2(width, 26.), Sense::click());
        let visuals = *ui.style().interact(&response);
        if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(rect, 6., visuals.weak_bg_fill);
        }
        for x in [-5., 0., 5.] {
            let at = rect.center() + vec2(x, 0.);
            ui.painter().circle_filled(at, 1.6, palette(ui).weak);
        }
        theme::name(ui, &response, &format!("More for {name}"));
        eframe::egui::Popup::menu(&response).show(|ui| {
            // a click closes the menu by itself, the keyboard does not
            if ui.button("Change address…").clicked() {
                ui.close();
                self.dialog = Some(Dialog::Device {
                    target: Some(Target::new(handle, device)),
                    address: device.address().text(),
                    position: device.config.pos,
                    error: None,
                    focus: true,
                });
            }
            if ui.button("Remove…").clicked() {
                ui.close();
                let name = name.to_owned();
                let target = Target::new(handle, device);
                self.dialog = Some(Dialog::Remove { target, name });
            }
        });
    }

    /// The sides around this computer. Returns the one that was clicked.
    fn picker(
        &self,
        ui: &mut Ui,
        current: Position,
        scale: f32,
        device: Option<ClientHandle>,
    ) -> Option<Position> {
        let (rect, _) = ui.allocate_exact_size(picker_size(scale), Sense::hover());
        let p = palette(ui);
        let centre = Rect::from_center_size(rect.center(), vec2(26., 17.) * scale);
        let stroke = Stroke::new(1., p.off);
        ui.painter()
            .rect(centre, 3., p.selected, stroke, StrokeKind::Inside);
        let computer = self.model.os.computer();
        let mut clicked = None;
        for position in POSITIONS {
            let gap = 3. * scale;
            let side_size = vec2(20., 17.) * scale;
            let end_size = vec2(26., 12.) * scale;
            let part = match position {
                Position::Left => Rect::from_min_size(
                    pos2(centre.left() - gap - side_size.x, centre.top()),
                    side_size,
                ),
                Position::Right => {
                    Rect::from_min_size(pos2(centre.right() + gap, centre.top()), side_size)
                }
                Position::Top => Rect::from_min_size(
                    pos2(centre.left(), centre.top() - gap - end_size.y),
                    end_size,
                ),
                Position::Bottom => {
                    Rect::from_min_size(pos2(centre.left(), centre.bottom() + gap), end_size)
                }
            };
            let label = format!("{} {computer}", side(position));
            let id = ui.id().with(("side", position));
            let selected = current == position;
            let response = theme::choice(ui, id, part, selected, &label);
            let tip = match self.model.device_at(position, device) {
                Some(other) if !selected => {
                    format!(
                        "{label}\nTurns off {}, which is there now",
                        self.model.name(other)
                    )
                }
                _ => label,
            };
            if response.on_hover_text(tip).clicked() && !selected {
                clicked = Some(position);
            }
        }
        clicked
    }

    fn allowed(&mut self, ui: &mut Ui, allowed: Option<&BTreeSet<(String, String)>>) {
        let none = match allowed {
            None => "Loading…",
            Some(allowed) if allowed.is_empty() => {
                "None yet. When a device connects for the first time, you are asked here."
            }
            Some(_) => "",
        };
        if !none.is_empty() {
            theme::cell(ui, |ui| {
                ui.add(Label::new(RichText::new(none).weak()).wrap());
            });
        }
        let allowed = allowed.into_iter().flatten().enumerate();
        for (i, (name, fingerprint)) in allowed {
            if i > 0 {
                theme::line(ui);
            }
            let code = device_names::short(fingerprint);
            let code = format!("Security code starts with {code}");
            ui.push_id(fingerprint, |ui| {
                let width = theme::button_width(ui, "Remove…");
                Row::new(name).note(&code).width(width).show(ui, |ui| {
                    let response = theme::button(ui, "Remove…");
                    theme::name(ui, &response, &format!("Remove {name}…"));
                    if response.clicked() {
                        self.dialog = Some(Dialog::Disallow {
                            fingerprint: fingerprint.clone(),
                            name: name.to_owned(),
                        });
                    }
                });
            });
        }
    }

    fn add_dialog(&mut self) {
        self.dialog = Some(Dialog::Device {
            target: None,
            address: String::new(),
            position: self.model.free_position(),
            error: None,
            focus: true,
        });
    }

    pub fn dialogs(&mut self, ctx: &Context) {
        self.show_dialog(ctx);
        // nobody asks for the results of syncs without its dialog
        if !matches!(self.dialog, Some(Dialog::Sync(_))) {
            self.model.forget_syncs();
        }
    }

    fn show_dialog(&mut self, ctx: &Context) {
        // what they are about is gone, or has become another device
        let devices = self.model.ready().and_then(|r| r.devices.as_ref());
        let same = |target: &Target| {
            let device = devices.and_then(|d| d.get(&target.handle));
            device.is_some_and(|device| target.is(target.handle, device))
        };
        let about = match &self.dialog {
            Some(Dialog::Device { target, .. }) => target.as_ref(),
            Some(Dialog::Remove { target, .. }) => Some(target),
            _ => None,
        };
        if self.model.ready().is_none() || about.is_some_and(|t| !same(t)) {
            self.dialog = None;
        }
        if let Some(Dialog::Sync(dialog)) = &mut self.dialog {
            if !dialog.update(&mut self.model) {
                self.dialog = None;
            }
        }
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let frame = Frame::window(&ctx.global_style());
        let modal = Modal::new(Id::new("dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(380.);
            match &mut dialog {
                Dialog::Device {
                    target,
                    address,
                    position,
                    error,
                    focus,
                } => self.device_dialog(ui, target.is_some(), address, position, error, focus),
                Dialog::Rename { name, error, focus } => self.rename_dialog(ui, name, error, focus),
                Dialog::Remove { name, .. } => confirm(
                    ui,
                    &format!("Remove {name}?"),
                    "Perry forgets its address and position, and you can no longer control it \
                     from here.",
                ),
                Dialog::Disallow { name, .. } => confirm(
                    ui,
                    &format!("Remove {name}?"),
                    "It can no longer control this computer, and nothing is sent to it any \
                     more. If it tries to connect, you are asked again.",
                ),
                Dialog::Sync(dialog) => dialog.show(ui, &self.model),
            }
        });
        // it is centred by the size it had in the last frame
        let size = modal.response.rect.size();
        if std::mem::replace(&mut self.dialog_size, size) != size {
            ctx.request_repaint();
        }
        match modal.inner {
            Next::Confirm => {
                if !self.confirmed(&mut dialog) {
                    self.dialog = Some(dialog);
                }
            }
            Next::Stay if !modal.should_close() => self.dialog = Some(dialog),
            Next::Stay | Next::Close => {}
        }
        if self.dialog.is_none() {
            // its field is gone, but would keep the focus for another frame
            ctx.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
        }
    }

    /// Returns whether the dialog is done.
    fn confirmed(&mut self, dialog: &mut Dialog) -> bool {
        match dialog {
            Dialog::Device {
                target,
                address,
                position,
                error,
                focus,
            } => match (Address::parse(address), target.as_ref()) {
                (Ok(address), None) => {
                    self.model.add_device(address, *position, &mut self.out);
                }
                (Ok(address), Some(target)) => {
                    self.model
                        .change_address(target.handle, &address, &mut self.out);
                }
                (Err(e), _) => {
                    *error = Some(e);
                    *focus = true;
                    return false;
                }
            },
            Dialog::Rename { name, error, focus } => {
                let Some(name) = device_names::clean(name) else {
                    *error = Some("Enter a name.");
                    *focus = true;
                    return false;
                };
                self.model.rename(&name, &mut self.out);
            }
            Dialog::Remove { target, .. } => {
                let request = FrontendRequest::Delete(target.handle);
                self.out.push(Effect::Service(request));
            }
            Dialog::Disallow { fingerprint, .. } => {
                let request = FrontendRequest::RemoveAuthorizedKey(fingerprint.clone());
                self.out.push(Effect::Service(request));
            }
            Dialog::Sync(dialog) => {
                dialog.apply(&mut self.model, &mut self.out);
                return false;
            }
        }
        true
    }

    fn rename_dialog(
        &self,
        ui: &mut Ui,
        name: &mut String,
        error: &mut Option<&'static str>,
        focus: &mut bool,
    ) -> Next {
        let here = self.model.os.computer();
        dialog_title(ui, &format!("Rename {here}"));
        let label = ui.label("Name");
        let field = TextEdit::singleline(name)
            .char_limit(device_names::MAX_CHARS)
            .margin(vec2(8., 5.))
            .desired_width(f32::INFINITY);
        let field = theme::field(ui, field).labelled_by(label.id);
        set_focus(ui, &field, focus);
        if field.changed() {
            *error = None;
        }
        if let Some(error) = error {
            let text = RichText::new(*error).small().color(palette(ui).bad);
            ui.add(Label::new(text).wrap());
        }
        let text = "Your other devices show this name too, as soon as they are connected.";
        ui.add(Label::new(RichText::new(text).small().weak()).wrap());
        let remote = self.model.ready();
        let generated = remote.and_then(|r| r.names.own_generated());
        if let Some(generated) = generated.filter(|g| g != name) {
            let text = format!("Use “{generated}”");
            if theme::button(ui, &text).clicked() {
                *name = generated;
                *error = None;
            }
        }
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        match buttons(ui, |ui| theme::primary_button(ui, "Save")) {
            Next::Stay if enter => Next::Confirm,
            next => next,
        }
    }

    fn device_dialog(
        &self,
        ui: &mut Ui,
        existing: bool,
        address: &mut String,
        position: &mut Position,
        error: &mut Option<String>,
        focus: &mut bool,
    ) -> Next {
        let (title, action) = match existing {
            false => ("Add device", "Add"),
            true => ("Change address", "Save"),
        };
        dialog_title(ui, title);
        let label = ui.label("Network name or IP address of the other device");
        let field = TextEdit::singleline(address)
            .hint_text("office-pc or 192.168.1.20")
            .margin(vec2(8., 5.))
            .desired_width(f32::INFINITY);
        let field = theme::field(ui, field).labelled_by(label.id);
        set_focus(ui, &field, focus);
        if field.changed() {
            *error = None;
        }
        if let Some(error) = error {
            let text = RichText::new(error.as_str()).small().color(palette(ui).bad);
            ui.add(Label::new(text).wrap());
        }
        if !existing {
            ui.add_space(6.);
            ui.label("Where is it?");
            ui.horizontal(|ui| {
                if let Some(new) = self.picker(ui, *position, 1.5, None) {
                    *position = new;
                }
                ui.add_space(8.);
                ui.vertical(|ui| {
                    ui.add_space(14.);
                    ui.label(format!("{} {}", side(*position), self.model.os.computer()));
                    if let Some(other) = self.model.device_at(*position, None) {
                        let text = format!(
                            "{} is there now and will be turned off.",
                            self.model.name(other)
                        );
                        ui.add(Label::new(RichText::new(text).small().weak()).wrap());
                    }
                });
            });
            let text = "Perry must be running on the other device too. Each device asks once \
                        whether to allow the other.";
            ui.add(Label::new(RichText::new(text).small().weak()).wrap());
        }
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        match buttons(ui, |ui| theme::primary_button(ui, action)) {
            Next::Stay if enter => Next::Confirm,
            next => next,
        }
    }
}

/// whether it is connected, and the colour if that matters
pub fn status(ui: &Ui, device: &Device) -> (&'static str, Option<Color32>) {
    let p = palette(ui);
    match device.connection() {
        Connection::Off => ("Off", None),
        Connection::LookingUp => ("Looking for it…", None),
        Connection::AddressNotFound => ("Not found on the network", Some(p.warn)),
        Connection::NotConnected => ("Not connected", None),
        Connection::Connecting => ("Connecting…", None),
        Connection::Connected => ("Connected", Some(p.good)),
    }
}

/// a fingerprint
fn code(ui: &mut Ui, text: &str, size: f32, weak: bool) {
    let mut text = RichText::new(text).font(theme::mono(size));
    if weak {
        text = text.weak();
    }
    ui.add(Label::new(text).selectable(true).extend());
}

fn picker_size(scale: f32) -> eframe::egui::Vec2 {
    vec2(26. + 2. * 23., 17. + 2. * 15.) * scale
}

pub fn dialog_title(ui: &mut Ui, text: &str) {
    let text = RichText::new(text).font(theme::semibold(15.5));
    ui.add(Label::new(text).wrap());
    ui.add_space(4.);
}

fn confirm(ui: &mut Ui, title: &str, text: &str) -> Next {
    dialog_title(ui, title);
    ui.add(Label::new(text).wrap());
    buttons(ui, |ui| theme::danger_button(ui, "Remove"))
}

/// Cancel and the button that confirms
fn buttons(ui: &mut Ui, confirm: impl FnOnce(&mut Ui) -> Response) -> Next {
    ui.add_space(10.);
    let show = |ui: &mut Ui| {
        let confirmed = confirm(ui).clicked();
        let cancelled = theme::button(ui, "Cancel").clicked();
        match (confirmed, cancelled) {
            (true, _) => Next::Confirm,
            (_, true) => Next::Close,
            _ => Next::Stay,
        }
    };
    let layout = Layout::right_to_left(Align::Center);
    let size = vec2(ui.available_width(), 26.);
    ui.allocate_ui_with_layout(size, layout, show).inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::testing::device;

    #[test]
    fn a_device_that_got_the_address_of_another_is_not_it() {
        let mut pc = device("office-pc", Position::Right, true);
        let unknown = Target::new(1, &pc);
        pc.state.fingerprint = Some("aa:bb".to_owned());
        let known = Target::new(1, &pc);
        // finding out who it is changes nothing
        assert!(unknown.is(1, &pc) && known.is(1, &pc) && !known.is(2, &pc));
        pc.state.fingerprint = Some("cc:dd".to_owned());
        assert!(unknown.is(1, &pc) && !known.is(1, &pc));
    }
}
