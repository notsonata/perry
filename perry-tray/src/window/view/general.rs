//! What is set once: sharing, start, what is installed, and help when something is wrong.

use eframe::egui::{Label, RichText, Ui};
use lan_mouse_ipc::{ClipboardStatus, FrontendRequest};
use perry_tray::{
    control::{Driver, Files, Firewall, Page, Service, Status, ToApp, UacHelper, VirtualCamera},
    permissions::Permissions,
};

use super::{View, title};
use crate::window::{
    model::{Effect, Os},
    theme::{self, Row, TOGGLE, palette},
};

const PROJECT: &str = "https://github.com/notsonata/perry";

impl View {
    pub fn general_page(&mut self, ui: &mut Ui) {
        title(ui, "General");
        let status = self.model.status.clone();
        // the one thing here that stops everything
        let missing = status.as_ref().and_then(|s| s.permissions);
        if let Some(permissions) = missing.filter(|p| p.missing().is_some()) {
            self.permissions(ui, permissions);
        }
        self.sharing(ui, status.as_ref());
        let Some(status) = status else {
            return;
        };
        self.start(ui, &status);
        self.windows(ui, &status);
        self.trouble_shooting(ui, &status);
        ui.add_space(8.);
        let version = concat!("Perry ", env!("CARGO_PKG_VERSION"), " · ");
        let about = RichText::new(format!("{version}{PROJECT}")).small().weak();
        ui.add(Label::new(about).selectable(true));
    }

    fn trouble_shooting(&mut self, ui: &mut Ui, status: &Status) {
        theme::caption(ui, "If something is wrong");
        theme::group(ui, |ui| {
            let restart = "Restart";
            let running = matches!(
                status.service,
                Service::Running | Service::Starting | Service::Failed(_)
            );
            if running {
                let note = "The devices are connected again within seconds.";
                self.action(ui, ("Restart Perry", note), restart, ToApp::RestartService);
                theme::line(ui);
            }
            let show = "Show logs";
            let width = theme::button_width(ui, show);
            Row::new("Logs")
                .note("What Perry did, to find a problem")
                .width(width)
                .show(ui, |ui| {
                    if theme::button(ui, show).clicked() {
                        self.model.page = Page::Logs;
                    }
                });
            theme::line(ui);
            let note = "For settings that are not in this window";
            self.action(
                ui,
                ("Config file", note),
                "Open config file",
                ToApp::OpenConfig,
            );
        });
    }

    /// what is installed in the system
    fn windows(&mut self, ui: &mut Ui, status: &Status) {
        let camera = status.camera.as_ref();
        // that of OBS is not Perry's to remove
        let camera = camera.filter(|c| c.here.virtual_camera == VirtualCamera::Perry);
        let sound = status.sound.as_ref();
        let microphone = sound.filter(|sound| sound.driver == Driver::Installed);
        if status.uac_helper.is_none() && camera.is_none() && microphone.is_none() {
            return;
        }
        theme::caption(ui, "Installed for this computer");
        theme::group(ui, |ui| {
            if let Some(helper) = status.uac_helper {
                self.uac(ui, helper);
            }
            let mut is_first = status.uac_helper.is_none();
            let microphone = microphone.map(|sound| {
                let note = match self.model.os {
                    Os::Mac => "Programs use the microphone of another device through it.",
                    Os::Windows => {
                        "Programs use the microphone of another device through it. USB devices \
                         may stop for a moment when it is removed. Restart the PC afterwards."
                    }
                };
                let request = ToApp::RemoveVirtualMicrophone;
                ("microphone", note, sound.busy, request)
            });
            let camera = camera.map(|camera| {
                let note = "Programs use the camera of another device through it.";
                ("camera", note, camera.busy, ToApp::RemoveVirtualCamera)
            });
            for (what, note, busy, request) in microphone.into_iter().chain(camera) {
                if !std::mem::take(&mut is_first) {
                    theme::line(ui);
                }
                let button = "Remove…";
                let width = theme::button_width(ui, button);
                let title = format!("Virtual {what}");
                let row = Row::new(&title).note(note).width(width);
                row.show(ui, |ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        let response = theme::button(ui, button);
                        theme::name(ui, &response, &format!("Remove the virtual {what}…"));
                        if response.clicked() {
                            self.out.push(Effect::App(request));
                        }
                    });
                });
            }
        });
    }

    /// what goes from one device to the other, apart from sound
    fn sharing(&mut self, ui: &mut Ui, app: Option<&Status>) {
        let files = app.and_then(|app| app.files.as_ref());
        let firewall = app.and_then(|app| app.firewall);
        let status = self.model.ready().and_then(|r| r.clipboard);
        let clipboard = status != Some(ClipboardStatus::Unsupported);
        if !clipboard && files.is_none() {
            return;
        }
        theme::caption(ui, "Sharing");
        theme::group(ui, |ui| {
            if clipboard {
                self.clipboard(ui);
            }
            if let Some(files) = files {
                if clipboard {
                    theme::line(ui);
                }
                self.files(ui, files);
            }
            if let Some(firewall) = firewall {
                theme::line(ui);
                self.firewall(ui, firewall);
            }
        });
    }

    fn firewall(&mut self, ui: &mut Ui, firewall: Firewall) {
        let (title, button) = ("Connect to other PCs", "Allow…");
        let note = "Only needed to share sound, files or cameras with another PC, not with a Mac. \
                    One of the two PCs is enough. Windows asks for your permission, and files that are being \
                    copied stop.";
        let width = theme::button_width(ui, button);
        Row::new(title).note(note).width(width).show(ui, |ui| {
            ui.add_enabled_ui(!firewall.busy, |ui| {
                let response = theme::button(ui, button);
                theme::name(ui, &response, &format!("{title}: {button}"));
                if response.clicked() {
                    self.out.push(Effect::App(ToApp::OpenFirewall));
                }
            });
        });
    }

    fn clipboard(&mut self, ui: &mut Ui) {
        let status = self.model.ready().and_then(|r| r.clipboard);
        let on = status.is_some_and(|s| s != ClipboardStatus::Disabled);
        let note = match status {
            None => "This can be changed while Perry is running.",
            Some(_) => {
                "Copy on one device and paste on the other: text, images and files. Only devices \
                 you allowed get it."
            }
        };
        let title = "Share clipboard";
        let row = Row::new(title).note(note).width(TOGGLE.x);
        row.show(ui, |ui| {
            ui.add_enabled_ui(status.is_some(), |ui| {
                if theme::toggle(ui, on, title).clicked() {
                    let request = FrontendRequest::ShareClipboard(!on);
                    self.out.push(Effect::Service(request));
                }
            });
        });
        if status == Some(ClipboardStatus::AccessDenied) {
            theme::line(ui);
            let note = "What comes from other devices still arrives. To share what you copy here, \
                        choose “Always Allow” for Perry in System Settings.";
            self.action(
                ui,
                ("macOS doesn’t let Perry read the clipboard", note),
                "Open Settings…",
                ToApp::GrantClipboard,
            );
        }
        let files = self.model.status.as_ref().and_then(|s| s.files.as_ref());
        let problem = files.and_then(|files| files.problem.as_ref());
        if let Some(problem) = problem.filter(|_| on) {
            theme::line(ui);
            Row::new("Only short texts can be pasted right now")
                .note(problem)
                .show(ui, |_| {});
        }
    }

    fn files(&mut self, ui: &mut Ui, files: &Files) {
        let title = "Drag files between devices";
        let note = "Drag them over the edge of the screen. Turn this on on both.";
        Row::new(title).note(note).width(TOGGLE.x).show(ui, |ui| {
            if theme::toggle(ui, files.enabled, title).clicked() {
                let request = ToApp::SetDragFiles(!files.enabled);
                self.out.push(Effect::App(request));
            }
        });
        if let Some(problem) = files.problem.as_ref().filter(|_| files.enabled) {
            theme::line(ui);
            Row::new("No files can be dragged right now")
                .note(problem)
                .show(ui, |_| {});
        }
    }

    /// something that needs attention, with the button that helps
    fn action(&mut self, ui: &mut Ui, (title, note): (&str, &str), button: &str, message: ToApp) {
        let width = theme::button_width(ui, button);
        Row::new(title).note(note).width(width).show(ui, |ui| {
            if theme::button(ui, button).clicked() {
                self.out.push(Effect::App(message));
            }
        });
    }

    fn start(&mut self, ui: &mut Ui, status: &Status) {
        let Some(login) = status.launch_at_login else {
            return;
        };
        theme::caption(ui, "Startup");
        theme::group(ui, |ui| {
            let title = match self.model.os {
                Os::Mac => "Open Perry at login",
                Os::Windows => "Start Perry when you sign in",
            };
            // waiting for approval can be taken back as well
            let on = login.enabled || login.needs_approval;
            Row::new(title).width(TOGGLE.x).show(ui, |ui| {
                if theme::toggle(ui, on, title).clicked() {
                    self.out.push(Effect::App(ToApp::SetLaunchAtLogin(!on)));
                }
            });
            if login.needs_approval {
                theme::line(ui);
                let note = "Turn Perry on under Login Items in System Settings.";
                self.action(
                    ui,
                    ("macOS needs your approval for this", note),
                    "Open Login Items…",
                    ToApp::OpenLoginItems,
                );
            }
        });
    }

    fn uac(&mut self, ui: &mut Ui, helper: UacHelper) {
        let title = "Allow input on UAC prompts";
        let note = "The device that controls this PC can also answer administrator prompts. Any \
                    program under your account could then do so, too: leave it off if you share \
                    this PC with people you don’t trust.";
        Row::new(title).note(note).width(TOGGLE.x).show(ui, |ui| {
            ui.add_enabled_ui(!helper.busy, |ui| {
                if theme::toggle(ui, helper.installed, title).clicked() {
                    let message = if helper.installed {
                        ToApp::RemoveUacHelper
                    } else {
                        ToApp::InstallUacHelper
                    };
                    self.out.push(Effect::App(message));
                }
            });
        });
        if helper.busy {
            theme::line(ui);
            theme::cell(ui, |ui| ui.weak("Waiting for Windows…"));
        } else if helper.installed && !helper.running {
            theme::line(ui);
            self.action(
                ui,
                (
                    "The helper is installed but not running",
                    "Until it is repaired, UAC prompts only accept this PC’s own mouse and \
                     keyboard.",
                ),
                "Repair…",
                ToApp::InstallUacHelper,
            );
        }
    }

    fn permissions(&mut self, ui: &mut Ui, permissions: Permissions) {
        theme::caption(ui, "Permissions");
        theme::group(ui, |ui| {
            let rows = [
                (
                    "Accessibility",
                    "To control this Mac from another device, and others from here",
                    // sending input is granted along with it
                    permissions.accessibility && permissions.post_event,
                    ToApp::GrantAccessibility,
                ),
                (
                    "Input Monitoring",
                    "To read this Mac’s mouse and keyboard",
                    permissions.input_monitoring,
                    ToApp::GrantInputMonitoring,
                ),
            ];
            for (title, note, granted, message) in rows {
                let width = theme::button_width(ui, "Grant…").max(60.);
                Row::new(title).note(note).width(width).show(ui, |ui| {
                    if granted {
                        ui.colored_label(palette(ui).good, "Granted");
                    } else {
                        let response = theme::button(ui, "Grant…");
                        theme::name(ui, &response, &format!("Grant {title}…"));
                        if response.clicked() {
                            self.out.push(Effect::App(message));
                        }
                    }
                });
                theme::line(ui);
            }
            self.action(
                ui,
                (
                    "Granted a permission, but nothing changed?",
                    "Some permissions only take effect after Perry is opened again.",
                ),
                "Relaunch Perry",
                ToApp::Relaunch,
            );
        });
    }
}
