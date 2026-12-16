//! How input from other devices is treated here.

use std::time::Instant;

use eframe::egui::{Align, ComboBox, Label, Layout, RichText, Ui, vec2};
use lan_mouse_ipc::{IncomingSettings, ModifierKey};

use super::{View, devices::Dialog, sync::SyncDialog};
use crate::window::{
    model::Os,
    settings::{self, SPEED},
    theme::{self, Row, TOGGLE},
};

/// (key, its name, what it is called on the other system), in the order of this system
pub fn modifiers(os: Os) -> &'static [(ModifierKey, &'static str, &'static str)] {
    use ModifierKey::*;
    match os {
        Os::Mac => &[
            (Ctrl, "Control", "Ctrl on a PC"),
            (Alt, "Option", "Alt on a PC"),
            (Meta, "Command", "Windows key on a PC"),
            (Shift, "Shift", ""),
        ],
        Os::Windows => &[
            (Ctrl, "Ctrl", "Control on a Mac"),
            (Meta, "Windows key", "Command on a Mac"),
            (Alt, "Alt", "Option on a Mac"),
            (Shift, "Shift", ""),
        ],
    }
}

pub fn key_name(os: Os, key: ModifierKey) -> &'static str {
    let mut names = modifiers(os).iter();
    names
        .find(|(k, ..)| *k == key)
        .map_or("", |(_, name, _)| name)
}

impl View {
    pub fn input_page(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.heading("Mouse & keyboard");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.sync_button(ui)
            });
        });
        if !self.available(ui, "these settings") {
            return;
        }
        let os = self.model.os;
        let here = os.computer();
        let text = format!(
            "These settings apply when another device controls {here}. To change how {here}’s own \
             mouse and keyboard work on the other device, open Perry there, or use Sync settings \
             to give it the same settings."
        );
        ui.add(Label::new(RichText::new(text).weak()).wrap());
        let remote = self.model.ready();
        let Some(current) = remote.and_then(|r| r.input.get()).cloned() else {
            theme::caption(ui, "Loading…");
            return;
        };
        let mut new = current.clone();

        theme::caption(ui, "Pointer");
        theme::group(ui, |ui| {
            speed(ui, "Pointer speed", &mut new.pointer_speed);
            if os == Os::Windows {
                theme::line(ui);
                switch(
                    ui,
                    "Smoother dragging",
                    "Fills in movement while you drag something. Try it if dragged windows move \
                     unevenly.",
                    &mut new.smooth_drag,
                );
            }
        });

        theme::caption(ui, "Scrolling");
        theme::group(ui, |ui| {
            speed(ui, "Scroll speed", &mut new.scroll_speed);
            theme::line(ui);
            switch(
                ui,
                "Reverse vertical scrolling",
                "",
                &mut new.invert_scroll_vertical,
            );
            theme::line(ui);
            switch(
                ui,
                "Reverse horizontal scrolling",
                "",
                &mut new.invert_scroll_horizontal,
            );
            if os == Os::Windows {
                theme::line(ui);
                switch(
                    ui,
                    "Scroll like a touchpad",
                    "Smooth scrolling from a trackpad. Turn it off if an app scrolls badly with \
                     it.",
                    &mut new.touchpad_scroll,
                );
            }
        });

        theme::caption(ui, "Modifier keys");
        theme::group(ui, |ui| keys(ui, os, &mut new));
        theme::note(
            ui,
            "A device with its own section in the config file keeps the settings written there.",
        );

        if new != current {
            self.model.edit_input(new, Instant::now());
        }
    }

    fn sync_button(&mut self, ui: &mut Ui) {
        let remote = self.model.ready();
        let Some(remote) = remote.filter(|r| r.input.get().is_some()) else {
            return;
        };
        let any = remote.devices.as_ref().is_some_and(|d| !d.is_empty());
        let button = ui.add_enabled_ui(any, |ui| theme::button(ui, "Sync settings…"));
        let button = button
            .inner
            .on_disabled_hover_text("Add a device under Devices first.");
        if button.clicked() {
            self.dialog = Some(Dialog::Sync(SyncDialog::new(&self.model, self.sync_wait)));
        }
    }
}

fn switch(ui: &mut Ui, title: &str, note: &str, on: &mut bool) {
    Row::new(title).note(note).width(TOGGLE.x).show(ui, |ui| {
        if theme::toggle(ui, *on, title).clicked() {
            *on = !*on;
        }
    });
}

fn speed(ui: &mut Ui, title: &str, value: &mut f64) {
    let reset = theme::button_width(ui, "Reset");
    let number = 44.;
    // as wide as there is room for, next to the title
    let slider = (ui.available_width() - 130. - reset - number - 60.).clamp(90., 220.);
    let width = slider + number + reset + 16.;
    Row::new(title).width(width).show(ui, |ui| {
        ui.add_enabled_ui(*value != 1., |ui| {
            let response = theme::button(ui, "Reset");
            theme::name(ui, &response, &format!("Reset {}", title.to_lowercase()));
            if response.clicked() {
                *value = 1.;
            }
        });
        // also values outside of the slider's range, which the config file may have
        let text = format!("{}×", (*value * 100.).round() / 100.);
        let size = vec2(number, 26.);
        ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
            ui.set_width(number);
            ui.label(text);
        });
        theme::slider(ui, value, SPEED, slider, title);
    });
}

fn keys(ui: &mut Ui, os: Os, settings: &mut IncomingSettings) {
    for &(key, title, elsewhere) in modifiers(os) {
        // only there if the config file changes it
        if key == ModifierKey::Shift && settings::acts_as(settings, key) == key {
            continue;
        }
        let width = 22. + 132. + 40.;
        Row::new(title).note(elsewhere).width(width).show(ui, |ui| {
            let mut target = settings::acts_as(settings, key);
            let response = ComboBox::from_id_salt(title)
                .selected_text(key_name(os, target))
                .show_ui(ui, |ui| {
                    for &(choice, name, _) in modifiers(os) {
                        if ui.selectable_value(&mut target, choice, name).clicked() {
                            ui.close();
                        }
                    }
                })
                .response;
            theme::name(ui, &response, &format!("{title} acts as"));
            settings::set_acts_as(settings, key, target);
            ui.weak("acts as");
        });
        theme::line(ui);
    }
    theme::cell(ui, |ui| {
        ui.horizontal(|ui| {
            let swap = format!(
                "Swap {} and {}",
                key_name(os, ModifierKey::Ctrl),
                key_name(os, ModifierKey::Meta)
            );
            ui.add_enabled_ui(!settings::swapped(settings), |ui| {
                if theme::button(ui, &swap).clicked() {
                    settings::swap(settings);
                }
            });
            ui.add_enabled_ui(!settings.remap.is_empty(), |ui| {
                let response = theme::button(ui, "Reset");
                theme::name(ui, &response, "Reset modifier keys");
                if response.clicked() {
                    settings.remap.clear();
                }
            });
        });
    });
}
