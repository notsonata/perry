//! The devices, how they stand, and all there is about the one that is selected.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

use device_names::Names;

use eframe::egui::{
    Align, Color32, Context, Frame, Id, Key, Label, Layout, Modal, Response, RichText, TextEdit,
    Ui, vec2,
};
use lan_mouse_ipc::{
    ClientHandle, FrontendRequest,
    layout::{Cell, ways},
};
use perry_tray::state::two_lines;

use super::{View, arrange::sentence, offers::capitalized, set_focus, sync::SyncDialog, title};
use crate::window::{
    address::Address,
    model::{Connection, Device, Effect, Identity},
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
        /// where a new one stands
        cell: Cell,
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

/// what is shown below the grid
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selected {
    This,
    Device(ClientHandle),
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

        let intro = match devices.is_empty() {
            true => "Click the side where your other computer stands to add it.",
            false => {
                "Drag them to where they stand on your desk; your other devices take this over. \
                 Push the pointer past an edge of the screen to get to the device beside it."
            }
        };
        theme::note(ui, intro);
        let selected = self.selection(&devices);
        self.arrangement(ui, selected);

        // the one that was just clicked is shown from the next frame on
        ui.add_space(2.);
        match selected {
            Selected::This => {
                theme::group(ui, |ui| self.this_computer(ui, &names, can_rename));
            }
            Selected::Device(handle) => {
                if let Some(device) = devices.get(&handle) {
                    ui.push_id((handle, device.identity().0.text()), |ui| {
                        theme::group(ui, |ui| self.device(ui, handle, device, allowed.as_ref()));
                    });
                }
            }
        }

        // Those that are in the grid say it themselves.
        let known: BTreeSet<_> = (devices.values())
            .filter_map(|device| device.state.fingerprint.as_ref())
            .collect();
        let others = allowed.into_iter().flatten();
        let others: Vec<_> = others.filter(|(_, fp)| !known.contains(fp)).collect();
        if !others.is_empty() {
            let here = self.model.os.computer();
            theme::caption(ui, &format!("Others that can control {here}"));
            theme::group(ui, |ui| self.others(ui, &others));
        }
    }

    /// Without a click, it is the first device that is used, and otherwise this computer.
    fn selection(&self, devices: &BTreeMap<ClientHandle, Device>) -> Selected {
        let first = devices.iter().find(|(_, device)| device.state.active);
        let first = first.map_or(Selected::This, |(handle, _)| Selected::Device(*handle));
        match self.selected {
            Some(Selected::Device(handle)) if !devices.contains_key(&handle) => first,
            Some(selected) => selected,
            None => first,
        }
    }

    /// What it is called, and the code that proves it.
    fn this_computer(&mut self, ui: &mut Ui, names: &Names, can_rename: bool) {
        let here = self.model.os.computer();
        let name = names.this();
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
                    if can_rename && theme::button(ui, "Rename…").clicked() {
                        self.dialog = Some(Dialog::Rename {
                            name: name.clone().unwrap_or_default(),
                            error: None,
                            focus: true,
                        });
                    }
                });
            });
            let here = capitalized(here);
            theme::note(ui, &format!("{here}. Your other devices show this name."));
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
                         the one shown there, in Perry under Devices when you click that \
                         computer. Any device can have this name, but not this code.",
                    )
                    .wrap(),
                );
                code(ui, &two_lines(fingerprint), 12., false);
                ui.add(
                    Label::new(
                        RichText::new(
                            "An allowed device can control this computer. It receives what you type \
                             while you control it, and what you copy here.",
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

    fn device(
        &mut self,
        ui: &mut Ui,
        handle: ClientHandle,
        device: &Device,
        allowed: Option<&BTreeSet<(String, String)>>,
    ) {
        let here = self.model.os.computer();
        let (status, colour) = status(ui, device);
        let name = self.model.name(device);
        let active = device.state.active;
        let way = ways(&self.model.layout()).get(&handle).copied();
        let place = way.map_or(String::new(), |way| sentence(&self.place_of(way)));
        let row = Row::new(&name).coloured_note(status, colour);
        let row = if active { row.note(&place) } else { row };
        row.strong().width(theme::TOGGLE.x).show(ui, |ui| {
            if theme::toggle(ui, active, &format!("Use {name}")).clicked() {
                // it stays in sight, also when it is the last one that was used
                self.selected = Some(Selected::Device(handle));
                self.model.switch(handle, !active, &mut self.out);
            }
        });

        let through = way.and_then(|way| way.from);
        let devices = self.model.ready().and_then(|r| r.devices.as_ref());
        if let Some(other) = through.and_then(|from| devices?.get(&from)) {
            let other = self.model.name(other);
            theme::cell(ui, |ui| {
                let text = format!(
                    "The pointer gets there through {other}. {other} and {name} ask once whether \
                     to allow each other."
                );
                theme::note(ui, &text);
            });
        }

        theme::line(ui);
        let address = device.address().text();
        let (change, remove) = ("Change address…", "Remove…");
        let width = theme::button_width(ui, change) + theme::button_width(ui, remove) + 8.;
        let row = Row::new("Address").note(&address).width(width);
        row.show(ui, |ui| {
            let target = || Target::new(handle, device);
            if theme::button(ui, remove).clicked() {
                self.dialog = Some(Dialog::Remove {
                    target: target(),
                    name: name.clone(),
                });
            }
            if theme::button(ui, change).clicked() {
                self.dialog = Some(Dialog::Device {
                    target: Some(target()),
                    address: address.clone(),
                    cell: device.config.cell(),
                    error: None,
                    focus: true,
                });
            }
        });

        // it is not known who it is before it was connected once
        let Some(fingerprint) = &device.state.fingerprint else {
            return;
        };
        theme::line(ui);
        let is_allowed = allowed.is_some_and(|all| all.iter().any(|(_, fp)| fp == fingerprint));
        if is_allowed {
            let title = format!("Can control {here}");
            self.allowed(ui, &title, &name, fingerprint);
        } else {
            let title = format!("Can’t control {here}");
            let note = "You are asked here when it tries to connect.";
            Row::new(&title).note(note).show(ui, |_| {});
        }
    }

    /// a device that may control this one
    fn allowed(&mut self, ui: &mut Ui, title: &str, name: &str, fingerprint: &str) {
        let code = device_names::short(fingerprint);
        let code = format!("Security code starts with {code}");
        let button = "Don’t allow…";
        let width = theme::button_width(ui, button);
        Row::new(title).note(&code).width(width).show(ui, |ui| {
            let response = theme::button(ui, button);
            theme::name(ui, &response, &format!("Don’t allow {name}…"));
            if response.clicked() {
                self.dialog = Some(Dialog::Disallow {
                    fingerprint: fingerprint.to_owned(),
                    name: name.to_owned(),
                });
            }
        });
    }

    fn others(&mut self, ui: &mut Ui, others: &[(String, String)]) {
        for (i, (name, fingerprint)) in others.iter().enumerate() {
            if i > 0 {
                theme::line(ui);
            }
            ui.push_id(fingerprint, |ui| self.allowed(ui, name, name, fingerprint));
        }
    }

    pub fn add_dialog(&mut self, cell: Cell) {
        self.dialog = Some(Dialog::Device {
            target: None,
            address: String::new(),
            cell,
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
                    cell,
                    error,
                    focus,
                } => {
                    let place = target.is_none().then_some(*cell);
                    self.device_dialog(ui, place, address, error, focus)
                }
                Dialog::Rename { name, error, focus } => self.rename_dialog(ui, name, error, focus),
                Dialog::Remove { name, .. } => confirm(
                    ui,
                    (&format!("Remove {name}?"), "Remove"),
                    "Perry forgets its address and place, and you can no longer control it from \
                     here.",
                ),
                Dialog::Disallow { name, .. } => confirm(
                    ui,
                    (&format!("Don’t allow {name} any more?"), "Don’t allow"),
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
                cell,
                error,
                focus,
            } => match (Address::parse(address), target.as_ref()) {
                (Ok(address), None) => {
                    self.model.add_device(address, *cell, &mut self.out);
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
        let computer = remote.and_then(|r| r.names.own_computer());
        if let Some(computer) = computer.filter(|computer| computer != name) {
            let text = format!("Use “{computer}”");
            if theme::button(ui, &text).clicked() {
                *name = computer;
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
        // of a new one
        place: Option<Cell>,
        address: &mut String,
        error: &mut Option<String>,
        focus: &mut bool,
    ) -> Next {
        let (title, action) = match place {
            Some(cell) => (format!("Add a device {}", self.beside(cell)), "Add"),
            None => ("Change address".to_owned(), "Save"),
        };
        dialog_title(ui, &title);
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
        if place.is_some() {
            let text = "Perry must be running there too. Each device asks once whether to allow \
                        the other.";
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

pub fn dialog_title(ui: &mut Ui, text: &str) {
    let text = RichText::new(text).font(theme::semibold(15.5));
    ui.add(Label::new(text).wrap());
    ui.add_space(4.);
}

fn confirm(ui: &mut Ui, (title, action): (&str, &str), text: &str) -> Next {
    dialog_title(ui, title);
    ui.add(Label::new(text).wrap());
    buttons(ui, |ui| theme::danger_button(ui, action))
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
    use lan_mouse_ipc::Position;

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
