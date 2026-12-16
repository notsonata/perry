//! Gives other devices the input settings of this computer.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use eframe::egui::{Align, Label, Layout, RichText, ScrollArea, Ui, vec2};
use lan_mouse_ipc::{ClientConfig, IncomingSettings, SyncResult, SyncTarget};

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
    /// how long to wait for the service
    wait: Duration,
}

/// How long the service has to say what became of a request. It does so within seconds,
/// unless it is of a version that does not know the request.
pub const ANSWER_WAIT: Duration = Duration::from_secs(15);

struct Choice {
    target: Target,
    /// as it was chosen
    config: ClientConfig,
    checked: bool,
    /// the number of the last request for it, and when it was made
    request: Option<(u64, Instant)>,
    result: Option<Outcome>,
}

enum Outcome {
    Result(SyncResult),
    /// The service did not say anything.
    NoAnswer,
}

impl Choice {
    fn new(handle: u64, device: &Device) -> Self {
        Self {
            target: Target::new(handle, device),
            config: device.config.clone(),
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
    pub fn new(model: &Model, wait: Duration) -> Self {
        let mut devices: Vec<_> = devices(model).map(|(h, d)| Choice::new(h, d)).collect();
        let usable = devices_mut(&mut devices, model).filter(|(_, d)| d.state.active);
        if let [(only, _)] = &mut usable.collect::<Vec<_>>()[..] {
            only.checked = true;
        }
        Self { devices, wait }
    }

    /// Follow the model. Returns `false` if the dialog has to end, because all has worked,
    /// there is no device left, or nobody will answer any more. The sidebar says what was
    /// synced.
    pub fn update(&mut self, model: &mut Model) -> bool {
        let mut old = std::mem::take(&mut self.devices);
        for (handle, device) in devices(model) {
            let same = |c: &Choice| c.target.is(handle, device);
            let known = old.iter().position(same).map(|i| old.swap_remove(i));
            let mut choice = known.unwrap_or_else(|| Choice::new(handle, device));
            // from now on it is shown as this device, and chosen as it
            let fingerprint = &mut choice.target.fingerprint;
            *fingerprint = fingerprint.take().or(device.state.fingerprint.clone());
            self.devices.push(choice);
        }
        // nobody will ask for these any more
        for gone in old {
            if let Some((request, _)) = gone.request {
                model.forget_sync(request, gone.target.handle);
            }
        }
        let active: BTreeMap<_, _> = devices(model).map(|(h, d)| (h, d.state.active)).collect();
        for choice in &mut self.devices {
            let Some(&active) = active.get(&choice.target.handle) else {
                continue;
            };
            if let Some((request, at)) = choice.request.filter(|_| choice.is_waiting()) {
                let handle = choice.target.handle;
                let Some(result) = model.take_synced(request, handle) else {
                    return false;
                };
                match result {
                    Some(result) => choice.result = Some(Outcome::Result(result)),
                    None if at.elapsed() >= self.wait => {
                        model.forget_sync(request, handle);
                        choice.result = Some(Outcome::NoAnswer);
                    }
                    None => {}
                }
                // those that failed stay checked, to be tried again
                let applied = matches!(choice.result, Some(Outcome::Result(SyncResult::Applied)));
                choice.checked &= !applied;
            }
            choice.checked &= active || choice.is_waiting();
        }
        let applied = |c: &Choice| matches!(c.result, Some(Outcome::Result(SyncResult::Applied)));
        let mut asked = self
            .devices
            .iter()
            .filter(|c| c.request.is_some())
            .peekable();
        let is_done = asked.peek().is_some() && asked.all(applied);
        !self.devices.is_empty() && !is_done
    }

    pub fn apply(&mut self, model: &mut Model, out: &mut Vec<Effect>) {
        let checked = || self.devices.iter().filter(|c| c.checked);
        let targets: Vec<_> = checked()
            .map(|c| SyncTarget::new(c.target.handle, &c.config, c.target.fingerprint.clone()))
            .collect();
        if targets.is_empty() {
            return;
        }
        let now = Instant::now();
        let Some(request) = model.sync(targets, now, out) else {
            return;
        };
        for choice in self.devices.iter_mut().filter(|c| c.checked) {
            choice.request = Some((request, now));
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
                    let name = model.name(device);
                    ui.push_id(choice.target.handle, |ui| row(ui, choice, device, &name));
                }
            });
        });
        // the service may never answer
        let left = self.devices.iter().filter_map(|c| match c.request {
            Some((_, at)) if c.is_waiting() => Some(self.wait.saturating_sub(at.elapsed())),
            _ => None,
        });
        if let Some(left) = left.min() {
            ui.ctx().request_repaint_after(left);
        }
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

fn row(ui: &mut Ui, choice: &mut Choice, device: &Device, name: &str) {
    let p = palette(ui);
    let (text, colour) = match choice.result {
        _ if choice.is_waiting() => ("Applying…", None),
        _ if !device.state.active => ("Off. Turn it on under Devices first.", None),
        None => status(ui, device),
        Some(Outcome::Result(SyncResult::Applied)) => ("Applied", Some(p.good)),
        Some(Outcome::Result(SyncResult::NotReachable)) => (
            "Could not be reached. Is Perry running there, and have both devices allowed each \
             other?",
            Some(p.bad),
        ),
        Some(Outcome::Result(SyncResult::TooOld)) => ("Update Perry there first.", Some(p.bad)),
        Some(Outcome::Result(SyncResult::Refused)) => (
            "It did not accept the settings. The logs there say why.",
            Some(p.bad),
        ),
        Some(Outcome::NoAnswer) => (
            "Perry on this computer did not answer. Restart it or update it, then try again.",
            Some(p.bad),
        ),
    };
    let usable = device.state.active && !choice.is_waiting();
    let state = (usable, choice.checked);
    if theme::check_row(ui, state, name, text, colour).clicked() {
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
    // this page has no such switches on a Mac
    let windows = |on| match (on, os) {
        (true, Os::Windows) => "On",
        (false, Os::Windows) => "Off",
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
        (
            "Smoother dragging",
            windows(settings.smooth_drag).to_owned(),
        ),
        ("Scroll speed", speed(settings.scroll_speed)),
        ("Reversed scrolling", reversed.to_owned()),
        (
            "Scroll like a touchpad",
            windows(settings.touchpad_scroll).to_owned(),
        ),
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
