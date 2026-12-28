//! Audio and cameras. Each kind of thing has one group and each device one row in it: what it
//! is, how it is going, and one choice. What cannot be chosen on this computer has no control.

use eframe::egui::Ui;
use perry_tray::control::{
    CAMERA_NAME, Camera, CameraLink, Offer, Output, Place, Sound, SoundLink, ToApp, VirtualCamera,
};

use super::{View, title};
use crate::window::{
    model::{Effect, Os},
    theme::{self, Choice, Row, TOGGLE, palette},
};

const NO_ONE: &str = "No one";
const STOP: &str = "Stop using";

impl View {
    pub fn audio_page(&mut self, ui: &mut Ui) {
        title(ui, "Audio & camera");
        let status = self.model.status.as_ref();
        let sound = status.and_then(|status| status.sound.clone());
        let camera = status.and_then(|status| status.camera.clone());
        if let Some(sound) = sound {
            self.share_sound(ui, &sound);
            let is_first = sound.settings.output == Output::Here;
            if sound.settings.shared && !(sound.links.is_empty() && is_first) {
                self.sounds(ui, &sound);
            }
            let is_first = sound.settings.microphone.is_none();
            if sound.settings.shared && !(sound.links.is_empty() && is_first) {
                self.microphones(ui, &sound);
            }
        }
        if let Some(camera) = camera {
            self.cameras(ui, &camera);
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
            self.own_microphone(ui, sound);
            for link in &sound.links {
                theme::line(ui);
                self.microphone_of(ui, sound, link);
            }
        });
    }

    /// who may use the microphone of this computer
    fn own_microphone(&mut self, ui: &mut Ui, sound: &Sound) {
        let chosen = &sound.settings.microphone;
        let of = |link: &&SoundLink| Some(&link.device) == chosen.as_ref();
        let link = sound.links.iter().find(of);
        let name = chosen.as_ref().map(|device| self.device_name(device));
        let name = name.unwrap_or_default();
        let note = match link {
            _ if chosen.is_none() => String::new(),
            None => "Not connected".to_owned(),
            Some(link) if link.listens => format!("On: {name} is listening"),
            Some(link) => match link.virtual_microphone {
                Some(microphone) => {
                    format!("On {name}, choose “{}”.", microphone.name())
                }
                None => format!("{name} needs a virtual microphone first. Perry there says how."),
            },
        };
        let is_on = link.is_some_and(|link| link.listens);
        let new = self.offer(ui, "Microphone", (&note, is_on), chosen, sound.listeners());
        if let Some(device) = new {
            self.out.push(Effect::App(ToApp::OfferMicrophone(device)));
        }
    }

    /// Whether the microphone of another device can be used here. Only there it can be chosen.
    fn microphone_of(&mut self, ui: &mut Ui, sound: &Sound, link: &SoundLink) {
        let name = self.device_name(&link.device);
        let needs = match self.model.os {
            Os::Mac => {
                "This Mac needs a virtual microphone first: install BlackHole 2ch from \
                 existential.audio/blackhole."
            }
            Os::Windows => {
                "This PC needs a virtual microphone first: install VB-CABLE from \
                 vb-audio.com/Cable."
            }
        };
        let note = match (link.microphone, sound.virtual_microphone) {
            (Offer::Private, _) => not_shared(&name),
            (_, None) => needs.to_owned(),
            (Offer::Offered, Some(microphone)) => {
                format!("Ready. In a program, choose “{}”.", microphone.name())
            }
            (Offer::InUse, _) => "On: a program here is listening".to_owned(),
            (Offer::Locked, _) => LOCKED.to_owned(),
        };
        if offered_row(ui, &name, &note, link.microphone) {
            let device = link.device.clone();
            self.out.push(Effect::App(ToApp::StopMicrophoneOf(device)));
        }
    }

    /// Nothing before there is another device that can use one or has one.
    fn cameras(&mut self, ui: &mut Ui, camera: &Camera) {
        let has_own = self.model.os == Os::Mac;
        let viewers = camera.viewers();
        let is_shown = match has_own {
            true => viewers.len() > 1,
            false => !camera.links.is_empty(),
        };
        if !is_shown && camera.problem.is_none() {
            return;
        }
        theme::caption(ui, "Camera");
        theme::group(ui, |ui| {
            if let Some(problem) = &camera.problem {
                trouble(ui, "Something is wrong with the camera", problem);
            }
            if !is_shown {
                return;
            }
            if camera.problem.is_some() {
                theme::line(ui);
            }
            if has_own {
                return self.own_camera(ui, camera, viewers);
            }
            let is_offered = |link: &CameraLink| link.camera != Offer::Private;
            // before that, there is nothing to use it for
            if camera.links.iter().any(is_offered) && self.virtual_camera(ui, camera) {
                theme::line(ui);
            }
            for (i, link) in camera.links.iter().enumerate() {
                if i > 0 {
                    theme::line(ui);
                }
                self.camera_of(ui, camera, link);
            }
        });
    }

    /// who may use the camera of this computer
    fn own_camera(&mut self, ui: &mut Ui, camera: &Camera, viewers: Vec<(Option<String>, bool)>) {
        let chosen = &camera.offered_to;
        let link = (camera.links.iter()).find(|link| Some(&link.device) == chosen.as_ref());
        let name = chosen.as_ref().map(|device| self.device_name(device));
        let name = name.unwrap_or_default();
        let note = match link {
            _ if chosen.is_none() => String::new(),
            None => "Not connected".to_owned(),
            Some(link) if link.films => format!("On: {name} is using it"),
            Some(link) if link.virtual_camera == VirtualCamera::Installed => {
                format!("On {name}, choose “{CAMERA_NAME}”.")
            }
            Some(_) => format!("{name} needs a virtual camera first. Perry there installs it."),
        };
        let is_on = link.is_some_and(|link| link.films);
        if let Some(device) = self.offer(ui, "Camera", (&note, is_on), chosen, viewers) {
            self.out.push(Effect::App(ToApp::OfferCamera(device)));
        }
    }

    /// What programs here need, if it is missing. Returns whether it is.
    fn virtual_camera(&mut self, ui: &mut Ui, camera: &Camera) -> bool {
        let (note, button) = match camera.virtual_camera {
            VirtualCamera::Unavailable | VirtualCamera::Installed => return false,
            VirtualCamera::Missing => (
                "Programs on this PC need it to use another camera. Windows asks for your \
                 permission.",
                "Install…",
            ),
            VirtualCamera::Outdated => (
                "It is from another version of Perry. Close programs that use a camera first. \
                 Windows asks for your permission.",
                "Update…",
            ),
        };
        let width = theme::button_width(ui, button);
        let row = Row::new("Virtual camera").note(note).width(width);
        row.show(ui, |ui| {
            ui.add_enabled_ui(!camera.busy, |ui| {
                if theme::button(ui, button).clicked() {
                    self.out.push(Effect::App(ToApp::InstallVirtualCamera));
                }
            });
        });
        true
    }

    /// Whether the camera of another device can be used here. Only there it can be chosen.
    fn camera_of(&mut self, ui: &mut Ui, camera: &Camera, link: &CameraLink) {
        let name = self.device_name(&link.device);
        let is_installed = camera.virtual_camera == VirtualCamera::Installed;
        let note = match link.camera {
            Offer::Private => not_shared(&name),
            _ if !is_installed => "Needs the virtual camera".to_owned(),
            Offer::Offered => format!("Ready. In a program, choose “{CAMERA_NAME}”."),
            Offer::InUse => "On: a program here is using it".to_owned(),
            Offer::Locked => LOCKED.to_owned(),
        };
        if offered_row(ui, &name, &note, link.camera) {
            let device = link.device.clone();
            self.out.push(Effect::App(ToApp::StopCameraOf(device)));
        }
    }

    /// Who may use something of this computer. Returns the new choice.
    fn offer(
        &self,
        ui: &mut Ui,
        what: &str,
        (note, is_on): (&str, bool),
        chosen: &Option<String>,
        devices: Vec<(Option<String>, bool)>,
    ) -> Option<Option<String>> {
        let choices = devices.into_iter().map(|(value, enabled)| Choice {
            name: match &value {
                None => NO_ONE.to_owned(),
                Some(device) => self.device_name(device),
            },
            value,
            enabled,
        });
        let choices = choices.collect();
        let here = self.model.os.computer();
        let before = "shared with";
        let label = format!("{what} of {here} {before}");
        let here = capitalized(here);
        let colour = is_on.then(|| palette(ui).warn);
        let row = Row::new(&here).coloured_note(note, colour);
        row.width(theme::dropdown_width(ui, before)).show(ui, |ui| {
            theme::dropdown(ui, (before, &label), chosen, choices)
        })
    }

    pub fn device_name(&self, fingerprint: &str) -> String {
        let remote = self.model.ready();
        let name = remote.map(|remote| remote.names.of(fingerprint));
        name.unwrap_or_else(|| device_names::unnamed(fingerprint))
    }
}

const LOCKED: &str = "Off, because it was locked. Start it again in the program.";

fn not_shared(name: &str) -> String {
    format!("Not shared. Turn it on in Perry on {name}.")
}

fn everywhere(several: bool) -> String {
    if several { "All devices" } else { "Both" }.to_owned()
}

pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

fn trouble(ui: &mut Ui, title: &str, problem: &str) {
    let colour = Some(palette(ui).warn);
    let row = Row::new(title).coloured_note(problem, colour);
    row.show(ui, |_| {});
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

/// Something of another device. Returns whether it is not to be used here any more.
fn offered_row(ui: &mut Ui, name: &str, note: &str, offer: Offer) -> bool {
    let is_offered = offer != Offer::Private;
    let width = match is_offered {
        true => theme::button_width(ui, STOP),
        false => 0.,
    };
    let colour = (offer == Offer::InUse).then(|| palette(ui).warn);
    let row = Row::new(name).coloured_note(note, colour).width(width);
    row.show(ui, |ui| is_offered && theme::button(ui, STOP).clicked())
}
