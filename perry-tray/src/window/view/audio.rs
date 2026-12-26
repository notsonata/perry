//! Audio, on the right of every page: where the sound of each device is played.

use eframe::egui::{ScrollArea, Ui};
use perry_tray::control::{Output, Place, Sound, SoundLink, ToApp};

use super::{View, title};
use crate::window::{
    model::{Effect, Os},
    theme::{self, Row, TOGGLE, palette},
};

/// one of the devices that can play a sound
struct Choice<T> {
    value: T,
    name: String,
    enabled: bool,
}

impl View {
    pub fn audio(&mut self, ui: &mut Ui, sound: &Sound) {
        ScrollArea::vertical()
            .id_salt("audio")
            .auto_shrink(false)
            .show(ui, |ui| {
                title(ui, "Audio");
                self.share_sound(ui, sound);
                if !sound.settings.shared {
                    return;
                }
                if let Some(problem) = &sound.problem {
                    ui.add_space(10.);
                    theme::group(ui, |ui| {
                        Row::new("Something is wrong with the sound")
                            .coloured_note(problem, Some(palette(ui).warn))
                            .show(ui, |_| {});
                    });
                }
                self.own_sound(ui, sound);
                for link in &sound.links {
                    self.sound_of(ui, link);
                }
            });
    }

    fn share_sound(&mut self, ui: &mut Ui, sound: &Sound) {
        let on = sound.settings.shared;
        let title = "Share sound";
        let note = "Play the sound of any device on any other. This has to be on there, too.";
        ui.add_space(6.);
        theme::group(ui, |ui| {
            Row::new(title).note(note).width(TOGGLE.x).show(ui, |ui| {
                if theme::toggle(ui, on, title).clicked() {
                    self.out.push(Effect::App(ToApp::ShareSound(!on)));
                }
            });
        });
    }

    /// where the sound of this computer is played
    fn own_sound(&mut self, ui: &mut Ui, sound: &Sound) {
        let this = self.model.os.computer();
        let chosen = &sound.settings.output;
        let outputs = sound.outputs();
        let is_there = outputs.iter().any(|(o, there)| o == chosen && *there);
        let heard: Vec<_> = (sound.links.iter())
            .filter(|link| link.heard_there)
            .map(|link| self.device_name(&link.device))
            .collect();
        let note = match chosen {
            _ if sound.links.is_empty() && *chosen == Output::Here => {
                "No other device that shares sound is connected.".to_owned()
            }
            Output::Only(_) if !is_there => {
                format!("It is not connected or does not share sound, so {this} plays it.")
            }
            _ if !heard.is_empty() => format!("Playing on {}.", heard.join(", ")),
            Output::Here => String::new(),
            Output::Only(_) if self.model.os == Os::Windows => {
                "This PC is muted, unless it plays the sound of another device.".to_owned()
            }
            Output::Only(_) => format!("{} stays silent.", capitalized(this)),
            Output::Everywhere => format!("On {this} and all connected devices."),
        };
        let choices = outputs.into_iter().map(|(value, enabled)| Choice {
            name: match &value {
                Output::Here => capitalized(this),
                Output::Only(device) => self.device_name(device),
                Output::Everywhere => "Everywhere".to_owned(),
            },
            value,
            enabled,
        });
        let choices = choices.collect();
        let title = format!("Play {this}’s sound on");
        if let Some(output) = outputs_of(ui, (&title, &note), chosen, choices) {
            self.out.push(Effect::App(ToApp::PlaySoundOn(output)));
        }
    }

    /// where the sound of another device is played
    fn sound_of(&mut self, ui: &mut Ui, link: &SoundLink) {
        let name = self.device_name(&link.device);
        let note = if link.heard_here { "Playing here." } else { "" };
        let choices = link.outputs().into_iter().map(|value| Choice {
            name: match value {
                Place::Itself => name.clone(),
                Place::Here => capitalized(self.model.os.computer()),
                Place::Everywhere => "Everywhere".to_owned(),
                Place::Elsewhere => "Another device".to_owned(),
            },
            value,
            // which one can only be chosen there
            enabled: value != Place::Elsewhere,
        });
        let choices = choices.collect();
        let title = format!("Play {name}’s sound on");
        if let Some(on) = outputs_of(ui, (&title, note), &link.output, choices) {
            let device = link.device.clone();
            self.out
                .push(Effect::App(ToApp::PlaySoundOf { device, on }));
        }
    }

    fn device_name(&self, fingerprint: &str) -> String {
        let remote = self.model.ready();
        let name = remote.map(|remote| remote.names.of(fingerprint));
        name.unwrap_or_else(|| device_names::unnamed(fingerprint))
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

/// The devices that can play a sound, each one click away. Returns the one that was clicked.
fn outputs_of<T: PartialEq>(
    ui: &mut Ui,
    (title, note): (&str, &str),
    current: &T,
    choices: Vec<Choice<T>>,
) -> Option<T> {
    theme::caption(ui, title);
    let mut clicked = None;
    theme::group(ui, |ui| {
        for (i, choice) in choices.into_iter().enumerate() {
            if i > 0 {
                theme::line(ui);
            }
            let selected = choice.value == *current;
            let label = format!("{title} {}", choice.name);
            let state = (choice.enabled, selected);
            if theme::radio_row(ui, state, &choice.name, &label).clicked() && !selected {
                clicked = Some(choice.value);
            }
        }
    });
    if !note.is_empty() {
        theme::note(ui, note);
    }
    clicked
}
