//! Clipboard, start, permissions and the rest.

use eframe::egui::{Label, RichText, Ui};
use lan_mouse_ipc::{ClipboardStatus, FrontendRequest};
use perry_tray::{
    control::{Files, Sound, SoundLink, Status, ToApp, UacHelper},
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
        if let Some(sound) = &status.sound {
            self.sound(ui, sound);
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
            let mut note = "Text you copy on one device can be pasted on the other. It is sent \
                            encrypted, only to devices you allowed, and is never saved."
                .to_owned();
            if status.is_none() {
                note.push_str("\nThis can be changed while Perry is running.");
            }
            let title = "Share clipboard text";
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
                let note = "Text from other devices still arrives. To share what you copy here, \
                            choose “Always Allow” for Perry in System Settings.";
                self.action(
                    ui,
                    ("macOS doesn’t let Perry read the clipboard", note),
                    "Open Settings…",
                    ToApp::GrantClipboard,
                );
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

    /// two switches for each allowed device, as far as this system can do both
    fn sound(&mut self, ui: &mut Ui, sound: &Sound) {
        let devices = self.model.ready().and_then(|remote| remote.allowed());
        let devices = devices.unwrap_or_default();
        if devices.is_empty() {
            return;
        }
        let this = match self.model.os {
            Os::Mac => "this Mac",
            Os::Windows => "this PC",
        };
        theme::caption(ui, "Sound");
        theme::group(ui, |ui| {
            let mut first = true;
            for (name, device) in &devices {
                let link = sound.links.iter().find(|link| link.device == *device);
                if sound.leaves {
                    let on = sound.switches.on.contains(device);
                    let title = format!("Play {this}’s sound on {name}");
                    let about = format!(
                        "What you hear on {this} is played there as well, if this is on there, too. To \
                         hear it only there, mute {this}."
                    );
                    let state = |link: &SoundLink| (link.plays, link.heard_there);
                    let note = sound_note(&about, on, name, link.map(state));
                    if sound_row(ui, &mut first, (&title, &note), on) {
                        let device = device.clone();
                        self.out
                            .push(Effect::App(ToApp::PlaySoundOn { device, on: !on }));
                    }
                }
                if sound.arrives {
                    let on = sound.switches.from.contains(device);
                    let title = format!("Play the sound of {name} here");
                    let about = format!(
                        "What you hear there is played on {this} as well, if this is on there, too."
                    );
                    let state = |link: &SoundLink| (link.sends, link.heard_here);
                    let note = sound_note(&about, on, name, link.map(state));
                    if sound_row(ui, &mut first, (&title, &note), on) {
                        let device = device.clone();
                        self.out
                            .push(Effect::App(ToApp::PlaySoundFrom { device, on: !on }));
                    }
                }
            }
            if let Some(problem) = sound
                .problem
                .as_ref()
                .filter(|_| !sound.switches.is_empty())
            {
                theme::line(ui);
                Row::new("Something is wrong with the sound")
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

/// `link`: whether it is switched on at the other end as well, and whether something is to be
/// heard; `None` if it is not connected
fn sound_note(about: &str, on: bool, name: &str, link: Option<(bool, bool)>) -> String {
    let state = match link {
        _ if !on => return about.to_owned(),
        None => format!("{name} is not connected, or this is off there."),
        Some((false, _)) => format!("Turn it on on {name} as well, in Perry under General."),
        Some((true, false)) => "Ready. Nothing is playing at the moment.".to_owned(),
        Some((true, true)) => "Playing.".to_owned(),
    };
    format!("{about}\n{state}")
}

/// returns whether it was clicked
fn sound_row(ui: &mut Ui, first: &mut bool, (title, note): (&str, &str), on: bool) -> bool {
    if !std::mem::take(first) {
        theme::line(ui);
    }
    let row = Row::new(title).note(note).width(TOGGLE.x);
    row.show(ui, |ui| theme::toggle(ui, on, title).clicked())
}
