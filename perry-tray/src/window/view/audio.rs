//! Whose sound is played where, and whose microphone is used where. Each kind of thing has one group
//! and each device one row in it.

use eframe::egui::Ui;
use perry_tray::control::{Access, Output, Place, Sound, SoundLink, ToApp};

use super::{
    View,
    offers::{Clicked, Needed, Offered, Thing, User, capitalized, trouble},
    title,
};
use crate::window::{
    model::{Effect, Os},
    theme::{self, Choice, Row, TOGGLE},
};

const MICROPHONE: Thing = Thing {
    what: "microphone",
    doing: "listening",
};

impl View {
    pub fn audio_page(&mut self, ui: &mut Ui) {
        title(ui, "Audio");
        let status = self.model.status.as_ref();
        let sound = status.and_then(|status| status.sound.clone());
        if let Some(sound) = sound {
            self.share_sound(ui, &sound);
            let is_first = sound.settings.output == Output::Here;
            if sound.settings.shared && !(sound.links.is_empty() && is_first) {
                self.sounds(ui, &sound);
            }
            let is_first = sound.settings.microphone == Access::NoOne;
            if sound.settings.shared && !(sound.links.is_empty() && is_first) {
                self.microphones(ui, &sound);
            }
        }
    }

    fn share_sound(&mut self, ui: &mut Ui, sound: &Sound) {
        let on = sound.settings.shared;
        let title = "Share audio";
        let note = match on {
            true if sound.links.is_empty() => {
                "No other device that shares audio is connected. Turn this on there, too."
            }
            true => "",
            false => {
                "Hear one computer on another, and use its microphone there. Turn this on on both."
            }
        };
        ui.add_space(6.);
        theme::group(ui, |ui| {
            Row::new(title).note(note).width(TOGGLE.x).show(ui, |ui| {
                if theme::toggle(ui, on, title).clicked() {
                    self.out.push(Effect::App(ToApp::ShareSound(!on)));
                }
            });
            if let Some(problem) = sound.problem.as_ref().filter(|_| on) {
                theme::line(ui);
                trouble(ui, "Something is wrong with the audio", problem);
            }
        });
    }

    /// the speakers of which device each one uses
    fn sounds(&mut self, ui: &mut Ui, sound: &Sound) {
        theme::caption(ui, "Sound");
        theme::group(ui, |ui| {
            self.own_sound(ui, sound);
            for link in &sound.links {
                theme::line(ui);
                self.sound_of(ui, link, sound.links.len() > 1);
            }
        });
    }

    fn own_sound(&mut self, ui: &mut Ui, sound: &Sound) {
        let here = capitalized(self.model.os.computer());
        let chosen = &sound.settings.output;
        let outputs = sound.outputs();
        let is_there = outputs.iter().any(|(o, there)| o == chosen && *there);
        let note = match chosen {
            Output::Only(_) if !is_there => {
                format!("Not connected, so {} plays it.", self.model.os.computer())
            }
            _ if sound.links.iter().any(|link| link.heard_there) => "Playing".to_owned(),
            _ => String::new(),
        };
        let several = sound.links.len() > 1;
        let choices = outputs.into_iter().map(|(value, enabled)| Choice {
            name: match &value {
                Output::Here => here.clone(),
                Output::Only(device) => self.device_name(device),
                Output::Everywhere => everywhere(several),
            },
            value,
            enabled,
        });
        let choices = choices.collect();
        let new = choice_row(ui, (&here, &note), "plays on", chosen, choices);
        if let Some(output) = new {
            self.out.push(Effect::App(ToApp::PlaySoundOn(output)));
        }
    }

    fn sound_of(&mut self, ui: &mut Ui, link: &SoundLink, several: bool) {
        let name = self.device_name(&link.device);
        let note = if link.heard_here { "Playing" } else { "" };
        let choices = link.outputs().into_iter().map(|value| Choice {
            name: match value {
                Place::Itself => name.clone(),
                Place::Here => capitalized(self.model.os.computer()),
                Place::Everywhere => everywhere(several),
                Place::Elsewhere => "Another device".to_owned(),
            },
            value,
            // which one can only be chosen there
            enabled: value != Place::Elsewhere,
        });
        let choices = choices.collect();
        let new = choice_row(ui, (&name, note), "plays on", &link.output, choices);
        if let Some(on) = new {
            let device = link.device.clone();
            let request = ToApp::PlaySoundOf { device, on };
            self.out.push(Effect::App(request));
        }
    }

    fn microphones(&mut self, ui: &mut Ui, sound: &Sound) {
        theme::caption(ui, "Microphones");
        theme::group(ui, |ui| {
            let missing = match self.model.os {
                Os::Mac => {
                    "Programs on this Mac need it to use another microphone. You are asked for \
                     your password, and sound stops for a moment."
                }
                Os::Windows => {
                    "Programs on this PC need it to use another microphone. Windows asks for your \
                     permission. All USB devices stop for a moment, also mouse and keyboard, so \
                     finish calls and copying first. Restart the PC afterwards. Paired devices \
                     in your network can then also connect to this PC for sound and files."
                }
            };
            let request = ToApp::InstallVirtualMicrophone;
            let needed = Needed::driver(sound.driver, missing, request);
            // before that, there is nothing to use it for
            let is_offered = sound.links.iter().any(|l| l.microphone.is_there());
            if let Some(needed) = needed.filter(|_| is_offered) {
                self.needed(ui, &MICROPHONE, needed, sound.busy);
                theme::line(ui);
            }
            self.own_microphone(ui, sound);
            for link in &sound.links {
                theme::line(ui);
                self.microphone_of(ui, sound, link);
            }
        });
    }

    fn own_microphone(&mut self, ui: &mut Ui, sound: &Sound) {
        let users = sound.links.iter().map(|link| User {
            device: &link.device,
            uses: link.listens,
            name: link.virtual_microphone.map(|there| there.name()),
        });
        let users: Vec<_> = users.collect();
        let chosen = &sound.settings.microphone;
        let new = self.own_offer(ui, &MICROPHONE, chosen, &users, sound.listeners());
        if let Some(access) = new {
            self.out.push(Effect::App(ToApp::OfferMicrophone(access)));
        }
    }

    fn microphone_of(&mut self, ui: &mut Ui, sound: &Sound, link: &SoundLink) {
        let offered = Offered {
            device: &link.device,
            offer: link.microphone,
            is_chosen: link.is_chosen,
            name: sound.virtual_microphone.map(|here| here.name()),
        };
        let device = link.device.clone();
        let request = match self.other_offer(ui, &MICROPHONE, &offered) {
            Some(Clicked::Use) => ToApp::UseMicrophoneOf(device),
            Some(Clicked::Stop) => ToApp::StopMicrophoneOf(device),
            None => return,
        };
        self.out.push(Effect::App(request));
    }
}

fn everywhere(several: bool) -> String {
    if several { "All devices" } else { "Both" }.to_owned()
}

/// a device, and one choice for it: "Studio … plays on [This Mac]"
fn choice_row<T: PartialEq>(
    ui: &mut Ui,
    (name, note): (&str, &str),
    before: &str,
    current: &T,
    choices: Vec<Choice<T>>,
) -> Option<T> {
    let label = format!("{name} {before}");
    let width = theme::dropdown_width(ui, before);
    Row::new(name).note(note).width(width).show(ui, |ui| {
        theme::dropdown(ui, (before, &label), current, choices)
    })
}
