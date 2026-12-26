//! Clipboard, start, permissions and the rest.

use eframe::egui::{Label, RichText, Ui};
use lan_mouse_ipc::{ClipboardStatus, FrontendRequest};
use perry_tray::{
    control::{Files, Status, ToApp, UacHelper},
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
        self.clipboard(ui);
        let Some(status) = self.model.status.clone() else {
            return;
        };
        if let Some(files) = &status.files {
            self.files(ui, files);
        }
        self.start(ui, &status);
        if let Some(helper) = status.uac_helper {
            self.uac(ui, helper);
        }
        if let Some(permissions) = status.permissions {
            self.permissions(ui, permissions);
        }
        theme::caption(ui, "About");
        theme::group(ui, |ui| {
            let open = theme::button_width(ui, "Open config file");
            Row::new("Config file")
                .note("For settings that are not in this window")
                .width(open)
                .show(ui, |ui| {
                    if theme::button(ui, "Open config file").clicked() {
                        self.out.push(Effect::App(ToApp::OpenConfig));
                    }
                });
            theme::line(ui);
            theme::cell(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.;
                ui.label(concat!("Perry ", env!("CARGO_PKG_VERSION")));
                let project = RichText::new(PROJECT).small().weak();
                ui.add(Label::new(project).selectable(true));
            });
        });
    }

    fn clipboard(&mut self, ui: &mut Ui) {
        let status = self.model.ready().and_then(|r| r.clipboard);
        if status == Some(ClipboardStatus::Unsupported) {
            return;
        }
        theme::caption(ui, "Clipboard");
        theme::group(ui, |ui| {
            let on = status.is_some_and(|s| s != ClipboardStatus::Disabled);
            let mut note = "What you copy on one device can be pasted on the other: text, images \
                            and files. It is sent encrypted, and only to devices you allowed. Files \
                            that arrive are deleted after a day unless you paste them."
                .to_owned();
            if status.is_none() {
                note.push_str("\nThis can be changed while Perry is running.");
            }
            let title = "Share clipboard";
            let row = Row::new(title).note(&note).width(TOGGLE.x);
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
        });
    }

    fn files(&mut self, ui: &mut Ui, files: &Files) {
        theme::caption(ui, "Files");
        theme::group(ui, |ui| {
            let title = "Drag files between devices";
            let note = "Hold files at the edge where the other device is, and go on there. This \
                        has to be on there, too.";
            Row::new(title).note(note).width(TOGGLE.x).show(ui, |ui| {
                if theme::toggle(ui, files.enabled, title).clicked() {
                    self.out
                        .push(Effect::App(ToApp::SetDragFiles(!files.enabled)));
                }
            });
            if let Some(problem) = files.problem.as_ref().filter(|_| files.enabled) {
                theme::line(ui);
                Row::new("No files can be dragged right now")
                    .note(problem)
                    .show(ui, |_| {});
            }
        });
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
        theme::caption(ui, "Administrator prompts");
        theme::group(ui, |ui| {
            let title = "Allow input on UAC prompts";
            let note = "Lets the device that controls this PC also answer UAC prompts and use \
                        administrator windows.\nThat device, and any program running under your \
                        account, can then get administrator rights by clicking Yes. Leave this \
                        off if you share this PC with people you don’t trust.";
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
        });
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
