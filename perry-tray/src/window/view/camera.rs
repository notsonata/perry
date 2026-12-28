//! Whose camera is used where.

use eframe::egui::Ui;
use perry_tray::control::{Access, Camera, ToApp, VirtualCamera};

use super::{
    View,
    offers::{Clicked, Needed, Offered, Thing, User, trouble},
    title,
};
use crate::window::{
    model::{Effect, Os},
    theme::{self, Row, TOGGLE},
};

const CAMERA: Thing = Thing {
    what: "camera",
    doing: "using it",
};

impl View {
    pub fn camera_page(&mut self, ui: &mut Ui) {
        title(ui, "Camera");
        let status = self.model.status.as_ref();
        let Some(camera) = status.and_then(|status| status.camera.clone()) else {
            return;
        };
        self.share_cameras(ui, &camera);
        let is_offered = camera.settings.offered_to != Access::NoOne;
        if camera.settings.is_shared() && !(camera.links.is_empty() && !is_offered) {
            self.cameras(ui, &camera);
        }
    }

    fn share_cameras(&mut self, ui: &mut Ui, camera: &Camera) {
        let on = camera.settings.is_shared();
        let title = "Share cameras";
        let note = match on {
            true if camera.links.is_empty() => {
                "No other device that shares cameras is connected. Turn this on there, too."
            }
            true => "",
            false => "Use the camera of one computer on another. Turn this on on both.",
        };
        ui.add_space(6.);
        theme::group(ui, |ui| {
            Row::new(title).note(note).width(TOGGLE.x).show(ui, |ui| {
                if theme::toggle(ui, on, title).clicked() {
                    self.out.push(Effect::App(ToApp::ShareCamera(!on)));
                }
            });
            if let Some(problem) = camera.problem.as_ref().filter(|_| on) {
                theme::line(ui);
                trouble(ui, "Something is wrong with the camera", problem);
            }
        });
    }

    fn cameras(&mut self, ui: &mut Ui, camera: &Camera) {
        theme::caption(ui, "Cameras");
        theme::group(ui, |ui| {
            let mut is_first = true;
            let mut line = |ui: &mut Ui| {
                if !std::mem::take(&mut is_first) {
                    theme::line(ui);
                }
            };
            // before that, there is nothing to use it for
            let is_offered = camera.links.iter().any(|l| l.camera.is_there());
            if let Some(needed) = self.needed_for_cameras(camera).filter(|_| is_offered) {
                line(ui);
                self.needed(ui, &CAMERA, needed, camera.busy);
            }
            // it can be taken back while it is unplugged
            if camera.here.is_there || camera.settings.offered_to != Access::NoOne {
                line(ui);
                self.own_camera(ui, camera);
            }
            for link in &camera.links {
                line(ui);
                let offered = Offered {
                    device: &link.device,
                    offer: link.camera,
                    is_chosen: link.is_chosen,
                    name: camera.here.virtual_camera.name(),
                };
                let device = link.device.clone();
                let request = match self.other_offer(ui, &CAMERA, &offered) {
                    Some(Clicked::Use) => ToApp::UseCameraOf(device),
                    Some(Clicked::Stop) => ToApp::StopCameraOf(device),
                    None => continue,
                };
                self.out.push(Effect::App(request));
            }
        });
    }

    fn own_camera(&mut self, ui: &mut Ui, camera: &Camera) {
        let users = camera.links.iter().map(|link| User {
            device: &link.device,
            uses: link.films,
            name: link.virtual_camera.name(),
        });
        let users: Vec<_> = users.collect();
        let chosen = &camera.settings.offered_to;
        if let Some(access) = self.own_offer(ui, &CAMERA, chosen, &users, camera.viewers()) {
            self.out.push(Effect::App(ToApp::OfferCamera(access)));
        }
    }

    fn needed_for_cameras(&self, camera: &Camera) -> Option<Needed> {
        let (note, button) = match (camera.here.virtual_camera, self.model.os) {
            (VirtualCamera::Missing, Os::Windows) => (
                "Programs on this PC need it to use another camera. Windows asks for your \
                 permission.",
                "Install…",
            ),
            (VirtualCamera::Missing, Os::Mac) => (
                "Programs on this Mac use another camera through the one of OBS. Install OBS, and \
                 click Start Virtual Camera in it once.",
                "Get OBS…",
            ),
            (VirtualCamera::Outdated, _) => (
                "It is from another version of Perry. Close programs that use a camera first. \
                 Windows asks for your permission.",
                "Update…",
            ),
            (VirtualCamera::NotAllowed, _) => (
                "The one of OBS is installed, but not allowed yet. Turn it on in System Settings, \
                 under Camera Extensions.",
                "Open Settings…",
            ),
            (VirtualCamera::Unavailable | VirtualCamera::Perry | VirtualCamera::Obs, _) => {
                return None;
            }
        };
        Some(Needed {
            note,
            button,
            request: ToApp::InstallVirtualCamera,
        })
    }
}
