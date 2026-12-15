//! Gives other devices the input settings of this computer.

use std::time::Instant;

use eframe::egui::{Align, Label, Layout, RichText, ScrollArea, Ui, vec2};
use lan_mouse_ipc::{IncomingSettings, SyncResult};

use super::{
    devices::{Next, Target, dialog_title, status},
    input::{key_name, modifiers},
};
use crate::window::{
    model::{Device, Effect, Model, Os},
    settings,
    theme::{self, palette},
};

/// The devices as they were when the dialog last looked. One whose handle belongs to
/// another device now starts anew.
pub struct SyncDialog {
    devices: Vec<Choice>,
}

struct Choice {
    target: Target,
    checked: bool,
    /// the number of the last request for it
    request: Option<u64>,
    result: Option<SyncResult>,
}

impl Choice {
    fn new(handle: u64, device: &Device) -> Self {
        Self {
            target: Target::new(handle, device),
            checked: false,
            request: None,
            result: None,
        }
    }

    fn is_waiting(&self) -> bool {
        self.request.is_some() && self.result.is_none()
    }
}

impl SyncDialog {
    pub fn new(model: &Model) -> Self {
        let mut devices: Vec<_> = devices(model).map(|(h, d)| Choice::new(h, d)).collect();
        let usable = devices_mut(&mut devices, model).filter(|(_, d)| d.state.active);
        if let [(only, _)] = &mut usable.collect::<Vec<_>>()[..] {
            only.checked = true;
        }
        Self { devices }
    }

    /// Follow the model. Returns `false` if the dialog has to end, because there is no
    /// device left or nobody will answer any more.
    pub fn update(&mut self, model: &Model) -> bool {
        let mut old = std::mem::take(&mut self.devices);
        for (handle, device) in devices(model) {
            let identity = device.identity();
            let same = |c: &Choice| c.target.handle == handle && c.target.identity == identity;
            let known = old.iter().position(same).map(|i| old.swap_remove(i));
            self.devices
                .push(known.unwrap_or_else(|| Choice::new(handle, device)));
        }
        for (choice, device) in devices_mut(&mut self.devices, model) {
            if choice.is_waiting() {
                let request = choice.request.unwrap_or_default();
                let Some(result) = model.synced(request, choice.target.handle) else {
                    return false;
                };
                choice.result = result;
                // those that failed stay checked, to be tried again
                choice.checked &= result != Some(SyncResult::Applied);
            }
            choice.checked &= device.state.active || choice.is_waiting();
        }
        !self.devices.is_empty()
    }

    pub fn apply(&mut self, model: &mut Model, out: &mut Vec<Effect>) {
        let checked = || self.devices.iter().filter(|c| c.checked);
        let clients: Vec<_> = checked().map(|c| c.target.handle).collect();
        if clients.is_empty() {
            return;
        }
        let request = model.sync(clients, Instant::now(), out);
        for choice in self.devices.iter_mut().filter(|c| c.checked) {
            choice.request = Some(request);
            choice.result = None;
        }
    }

    pub fn show(&mut self, ui: &mut Ui, model: &Model) -> Next {
        let os = model.os;
        dialog_title(ui, "Sync settings");
        let text = format!(
            "The mouse and keyboard settings of {} replace those on the devices you check. \
             Nothing else changes.",
            os.computer()
        );
        ui.add(Label::new(text).wrap());
        ui.add_space(4.);
        // the rest of the dialog always fits the window
        let height = ui.ctx().content_rect().height() - 170.;
        ScrollArea::vertical().max_height(height).show(ui, |ui| {
            if let Some(settings) = model.ready().and_then(|r| r.input.get()) {
                theme::group(ui, |ui| theme::cell(ui, |ui| summary(ui, os, settings)));
                ui.add_space(4.);
            }
            theme::group(ui, |ui| {
                for (i, (choice, device)) in devices_mut(&mut self.devices, model).enumerate() {
                    if i > 0 {
                        theme::line(ui);
                    }
                    ui.push_id(choice.target.handle, |ui| row(ui, choice, device));
                }
            });
        });
        self.buttons(ui)
    }

    fn buttons(&self, ui: &mut Ui) -> Next {
        let any = |f: fn(&Choice) -> bool| self.devices.iter().any(f);
        let waiting = any(Choice::is_waiting);
        let checked = any(|c| c.checked);
        let asked = any(|c| c.request.is_some());
        // all that is checked has failed before
        let again = checked
            && self
                .devices
                .iter()
                .all(|c| !c.checked || c.result.is_some());
        let action = if again { "Try again" } else { "Apply" };
        ui.add_space(10.);
        let size = vec2(ui.available_width(), 26.);
        let layout = Layout::right_to_left(Align::Center);
        let show = |ui: &mut Ui| {
            let mut next = Next::Stay;
            // once everything is done, there is only one thing left to do
            if waiting || checked || !asked {
                ui.add_enabled_ui(checked && !waiting, |ui| {
                    if theme::primary_button(ui, action).clicked() {
                        next = Next::Confirm;
                    }
                });
            }
            let leave = if asked { "Close" } else { "Cancel" };
            if theme::button(ui, leave).clicked() {
                next = Next::Close;
            }
            next
        };
        ui.allocate_ui_with_layout(size, layout, show).inner
    }
}

fn devices(model: &Model) -> impl Iterator<Item = (u64, &Device)> {
    let devices = model.ready().and_then(|r| r.devices.as_ref());
    devices.into_iter().flatten().map(|(h, d)| (*h, d))
}

/// each choice with its device
fn devices_mut<'a>(
    choices: &'a mut [Choice],
    model: &'a Model,
) -> impl Iterator<Item = (&'a mut Choice, &'a Device)> {
    let devices = model.ready().and_then(|r| r.devices.as_ref());
    let choices = choices.iter_mut();
    choices.filter_map(move |c| Some((devices?.get(&c.target.handle)?, c)).map(|(d, c)| (c, d)))
}

fn row(ui: &mut Ui, choice: &mut Choice, device: &Device) {
    let p = palette(ui);
    let (text, colour) = match choice.result {
        _ if choice.is_waiting() => ("Applying…", None),
        _ if !device.state.active => ("Off. Turn it on under Devices first.", None),
        None => status(ui, device),
        Some(SyncResult::Applied) => ("Applied", Some(p.good)),
        Some(SyncResult::NotReachable) => {
            ("Could not be reached. Is Perry running there?", Some(p.bad))
        }
        Some(SyncResult::TooOld) => ("Update Perry there first.", Some(p.bad)),
        Some(SyncResult::Refused) => (
            "It did not accept the settings. The logs there say why.",
            Some(p.bad),
        ),
    };
    let usable = device.state.active && !choice.is_waiting();
    let state = (usable, choice.checked);
    if theme::check_row(ui, state, &device.name(), text, colour).clicked() {
        choice.checked = !choice.checked;
    }
}

/// what is going to be applied, so that nobody replaces a setting without knowing
fn summary(ui: &mut Ui, os: Os, settings: &IncomingSettings) {
    let speed = |value: f64| format!("{}×", (value * 100.).round() / 100.);
    let reversed = match (
        settings.invert_scroll_vertical,
        settings.invert_scroll_horizontal,
    ) {
        (false, false) => "No",
        (true, false) => "Vertical",
        (false, true) => "Horizontal",
        (true, true) => "Vertical and horizontal",
    };
    let touchpad = match (settings.touchpad_scroll, os) {
        (true, Os::Windows) => "On",
        (false, Os::Windows) => "Off",
        // this page has no such switch there
        (true, Os::Mac) => "On (only used by Windows)",
        (false, Os::Mac) => "Off (only used by Windows)",
    };
    let changed = modifiers(os).iter().filter_map(|&(key, name, _)| {
        let target = settings::acts_as(settings, key);
        (target != key).then(|| format!("{name} acts as {}", key_name(os, target)))
    });
    let changed = changed.collect::<Vec<_>>();
    let keys = match changed.is_empty() {
        true => "All act as themselves".to_owned(),
        false => changed.join("\n"),
    };
    let rows = [
        ("Pointer speed", speed(settings.pointer_speed)),
        ("Scroll speed", speed(settings.scroll_speed)),
        ("Reversed scrolling", reversed.to_owned()),
        ("Scroll like a touchpad", touchpad.to_owned()),
        ("Modifier keys", keys),
    ];
    ui.spacing_mut().item_spacing.y = 3.;
    for (name, value) in rows {
        ui.horizontal_top(|ui| {
            let start = ui.cursor().left();
            ui.add(Label::new(RichText::new(name).weak()).extend());
            // all values below each other
            ui.add_space(start + 160. - ui.cursor().left());
            ui.add(Label::new(value).wrap());
        });
    }
}
