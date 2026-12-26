//! Audio: where the sound of each device is played, and who may use the microphones.

use eframe::egui::{Color32, Ui};
use perry_tray::control::{OtherMicrophone, Output, Place, Sound, SoundLink, ToApp};

use super::{View, title};
use crate::window::{
    model::{Effect, Os},
    theme::{self, Row, TOGGLE, palette},
};

/// one of the devices that can be chosen
struct Choice<T> {
    value: T,
    name: String,
    enabled: bool,
}

impl View {
    pub fn audio_page(&mut self, ui: &mut Ui) {
        title(ui, "Audio");
        let status = self.model.status.as_ref();
        let Some(sound) = status.and_then(|status| status.sound.clone()) else {
            return;
        };
        self.share_sound(ui, &sound);
        if !sound.settings.shared {
            return;
        }
        if let Some(problem) = &sound.problem {
            ui.add_space(10.);
            theme::group(ui, |ui| {
                Row::new("Something is wrong with the audio")
                    .coloured_note(problem, Some(palette(ui).warn))
                    .show(ui, |_| {});
            });
        }
        self.own_sound(ui, &sound);
        for link in &sound.links {
            self.sound_of(ui, link);
        }
        self.own_microphone(ui, &sound);
        for link in &sound.links {
            self.microphone_of(ui, &sound, link);
        }
        theme::note(ui, "You can also choose this in Perry’s menu.");
    }

    fn share_sound(&mut self, ui: &mut Ui, sound: &Sound) {
        let on = sound.settings.shared;
        let title = "Share audio";
        let note = "Play the sound of any device on any other, and use its microphone there. \
                    This has to be on there, too.";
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
        if let Some(output) = choice(ui, &title, (&note, None), chosen, choices) {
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
        if let Some(on) = choice(ui, &title, (note, None), &link.output, choices) {
            let device = link.device.clone();
            self.out
                .push(Effect::App(ToApp::PlaySoundOf { device, on }));
        }
    }

    /// who may use the microphone of this computer
    fn own_microphone(&mut self, ui: &mut Ui, sound: &Sound) {
        let this = self.model.os.computer();
        let chosen = &sound.settings.microphone;
        let link = sound
            .links
            .iter()
            .find(|l| Some(&l.device) == chosen.as_ref());
        let name = chosen.as_ref().map(|device| self.device_name(device));
        let name = name.unwrap_or_default();
        let note = match link {
            _ if chosen.is_none() => String::new(),
            None => format!("{name} is not connected or does not share audio."),
            Some(link) if link.listens => format!("On: a program on {name} is listening."),
            Some(link) => match link.virtual_microphone {
                Some(microphone) => format!(
                    "In a program on {name}, choose “{}” as the microphone. {} is only on while \
                     a program listens.",
                    microphone.name(),
                    capitalized(this) + "’s microphone",
                ),
                None => format!("{name} needs a virtual microphone first. Perry there says how."),
            },
        };
        let listens = link.is_some_and(|link| link.listens);
        let choices = sound
            .listeners()
            .into_iter()
            .map(|(value, enabled)| Choice {
                name: match &value {
                    None => "No other device".to_owned(),
                    Some(device) => self.device_name(device),
                },
                value,
                enabled,
            });
        let choices = choices.collect();
        let title = format!("Use {this}’s microphone on");
        let note = (&*note, listens.then(|| palette(ui).warn));
        if let Some(device) = choice(ui, &title, note, chosen, choices) {
            self.out.push(Effect::App(ToApp::OfferMicrophone(device)));
        }
    }

    /// Whether the microphone of another device can be used here. Only there it can be chosen.
    fn microphone_of(&mut self, ui: &mut Ui, sound: &Sound, link: &SoundLink) {
        let this = self.model.os.computer();
        let name = self.device_name(&link.device);
        let needs = match self.model.os {
            Os::Mac => {
                "This Mac needs a virtual microphone for it: install BlackHole 2ch from \
                 existential.audio/blackhole."
            }
            Os::Windows => {
                "This PC needs a virtual microphone for it: install VB-CABLE from \
                 vb-audio.com/Cable."
            }
        };
        let (title, note) = match (link.microphone, sound.virtual_microphone) {
            (OtherMicrophone::Private, _) => (
                "Not shared with this computer",
                format!("To use it here, open Perry on {name} and choose {this} under Audio."),
            ),
            (_, None) => ("It cannot be used yet", needs.to_owned()),
            (OtherMicrophone::Offered, Some(microphone)) => (
                "Ready",
                format!(
                    "In a program, choose “{}” as the microphone. It is only on while the program \
                     listens.",
                    microphone.name()
                ),
            ),
            (OtherMicrophone::InUse, _) => ("On", format!("A program on {this} is listening.")),
            (OtherMicrophone::Locked, _) => (
                "Off, because that device was locked",
                "It comes on again when a program here starts to listen anew.".to_owned(),
            ),
        };
        theme::caption(ui, &format!("{name}’s microphone"));
        let is_offered = link.microphone != OtherMicrophone::Private;
        let button = "Don’t use";
        let width = if is_offered {
            theme::button_width(ui, button)
        } else {
            0.
        };
        theme::group(ui, |ui| {
            Row::new(title).note(&note).width(width).show(ui, |ui| {
                if is_offered && theme::button(ui, button).clicked() {
                    let device = link.device.clone();
                    self.out.push(Effect::App(ToApp::StopMicrophoneOf(device)));
                }
            });
        });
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

/// Devices, each one click away. Returns the one that was clicked. The note below can have a
/// colour.
fn choice<T: PartialEq>(
    ui: &mut Ui,
    title: &str,
    (note, colour): (&str, Option<Color32>),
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
        theme::coloured_note(ui, note, colour);
    }
    clicked
}
