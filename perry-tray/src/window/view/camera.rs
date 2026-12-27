//! Camera: who may use the one of this computer, and what programs here can choose to use the one
//! of another device.

use eframe::egui::Ui;
use perry_tray::control::{CAMERA_NAME, Camera, CameraLink, Offer, ToApp, VirtualCamera};

use super::{
    View,
    audio::{Choice, capitalized, choice},
    title,
};
use crate::window::{
    model::{Effect, Os},
    theme::{self, Row, palette},
};

impl View {
    pub fn camera_page(&mut self, ui: &mut Ui) {
        title(ui, "Camera");
        let status = self.model.status.as_ref();
        let Some(camera) = status.and_then(|status| status.camera.clone()) else {
            return;
        };
        ui.add_space(6.);
        if let Some(problem) = &camera.problem {
            theme::group(ui, |ui| {
                Row::new("Something is wrong with the camera")
                    .coloured_note(problem, Some(palette(ui).warn))
                    .show(ui, |_| {});
            });
        }
        match self.model.os {
            Os::Mac => self.own_camera(ui, &camera),
            Os::Windows => {
                self.virtual_camera(ui, &camera);
                for link in &camera.links {
                    self.camera_of(ui, &camera, link);
                }
            }
        }
    }

    /// who may use the camera of this computer
    fn own_camera(&mut self, ui: &mut Ui, camera: &Camera) {
        let this = self.model.os.computer();
        let chosen = &camera.offered_to;
        let viewers = camera.viewers();
        let link = (camera.links.iter()).find(|link| Some(&link.device) == chosen.as_ref());
        let name = chosen.as_ref().map(|device| self.device_name(device));
        let name = name.unwrap_or_default();
        let note = match link {
            _ if chosen.is_none() && viewers.len() == 1 => {
                "No PC with this version of Perry is connected.".to_owned()
            }
            _ if chosen.is_none() => String::new(),
            None => format!("{name} is not connected."),
            Some(link) if link.films => format!("On: a program on {name} is using it."),
            Some(link) if link.virtual_camera == VirtualCamera::Installed => format!(
                "In a program on {name}, choose “{CAMERA_NAME}” as the camera. {}’s camera is only \
                 on while a program uses it.",
                capitalized(this),
            ),
            Some(_) => format!(
                "{name} needs the virtual camera first. Open Perry there and install it under \
                 Camera."
            ),
        };
        let films = link.is_some_and(|link| link.films);
        let choices = viewers.into_iter().map(|(value, enabled)| Choice {
            name: match &value {
                None => "No other device".to_owned(),
                Some(device) => self.device_name(device),
            },
            value,
            enabled,
        });
        let choices = choices.collect();
        let title = format!("Use {this}’s camera on");
        let note = (&*note, films.then(|| palette(ui).warn));
        if let Some(device) = choice(ui, &title, note, chosen, choices) {
            self.out.push(Effect::App(ToApp::OfferCamera(device)));
        }
    }

    /// what programs here can choose
    fn virtual_camera(&mut self, ui: &mut Ui, camera: &Camera) {
        let (note, button, request) = match camera.virtual_camera {
            VirtualCamera::Unavailable => return,
            VirtualCamera::Missing => (
                "Programs on this PC need it to use the camera of another device. Windows asks for \
                 your permission.",
                "Install…",
                ToApp::InstallVirtualCamera,
            ),
            VirtualCamera::Outdated => (
                "It is from another version of Perry and has to be updated. Close programs that \
                 use a camera first. Windows asks for your permission.",
                "Update…",
                ToApp::InstallVirtualCamera,
            ),
            VirtualCamera::Installed => (
                "It is installed. Programs can choose it while another device shares its camera.",
                "Remove…",
                ToApp::RemoveVirtualCamera,
            ),
        };
        let width = theme::button_width(ui, button);
        theme::group(ui, |ui| {
            let row = Row::new("Virtual camera").note(note).width(width);
            row.show(ui, |ui| {
                ui.add_enabled_ui(!camera.busy, |ui| {
                    if theme::button(ui, button).clicked() {
                        self.out.push(Effect::App(request));
                    }
                });
            });
        });
    }

    /// Whether the camera of another device can be used here. Only there it can be chosen.
    fn camera_of(&mut self, ui: &mut Ui, camera: &Camera, link: &CameraLink) {
        let this = self.model.os.computer();
        let name = self.device_name(&link.device);
        let is_installed = camera.virtual_camera == VirtualCamera::Installed;
        let (title, note) = match link.camera {
            Offer::Private => (
                "Not shared with this computer",
                format!("To use it here, open Perry on {name} and choose {this} under Camera."),
            ),
            _ if !is_installed => (
                "It cannot be used yet",
                format!("{} needs the virtual camera first.", capitalized(this)),
            ),
            Offer::Offered => (
                "Ready",
                format!(
                    "In a program, choose “{CAMERA_NAME}” as the camera. It is only on while a \
                     program uses it."
                ),
            ),
            Offer::InUse => ("On", format!("A program on {this} is using it.")),
            Offer::Locked => (
                "Off, because that device was locked",
                "It comes on again when a program here starts to use it anew.".to_owned(),
            ),
        };
        theme::caption(ui, &format!("{name}’s camera"));
        let is_offered = link.camera != Offer::Private;
        let button = "Don’t use";
        let width = match is_offered {
            true => theme::button_width(ui, button),
            false => 0.,
        };
        theme::group(ui, |ui| {
            Row::new(title).note(&note).width(width).show(ui, |ui| {
                if is_offered && theme::button(ui, button).clicked() {
                    let device = link.device.clone();
                    self.out.push(Effect::App(ToApp::StopCameraOf(device)));
                }
            });
        });
    }
}
