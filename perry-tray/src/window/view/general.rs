//! Clipboard, start, permissions and the rest.

use eframe::egui::{ComboBox, Label, RichText, Ui};
use lan_mouse_ipc::{ClipboardStatus, FrontendRequest};
use perry_tray::{
    control::{Files, Output, Place, Sound, SoundLink, Status, ToApp, UacHelper},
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

    fn sound(&mut self, ui: &mut Ui, sound: &Sound) {
        let this = self.model.os.computer();
        let on = sound.settings.shared;
        theme::caption(ui, "Sound");
        theme::group(ui, |ui| {
            let title = "Share sound";
            let note = format!(
                "Play the sound of {this} on your other devices, and theirs here. This has to be on \
                 there, too."
            );
            Row::new(title).note(&note).width(TOGGLE.x).show(ui, |ui| {
                if theme::toggle(ui, on, title).clicked() {
                    self.out.push(Effect::App(ToApp::ShareSound(!on)));
                }
            });
            if !on {
                return;
            }
            theme::line(ui);
            self.own_sound(ui, sound);
            for link in &sound.links {
                theme::line(ui);
                self.sound_of(ui, link);
            }
            if let Some(problem) = &sound.problem {
                theme::line(ui);
                Row::new("Something is wrong with the sound")
                    .note(problem)
                    .show(ui, |_| {});
            }
        });
        if on {
            theme::note(ui, "You can also choose this in Perry’s menu.");
        }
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
        let choices = outputs.into_iter().map(|(output, _)| {
            let name = match &output {
                Output::Here => capitalized(this),
                Output::Only(device) => self.device_name(device),
                Output::Everywhere => "Everywhere".to_owned(),
            };
            (output, name)
        });
        let choices = choices.collect();
        let title = format!("Play {this}’s sound on");
        if let Some(output) = choose_output(ui, (&title, &note), chosen, choices) {
            self.out.push(Effect::App(ToApp::PlaySoundOn(output)));
        }
    }

    /// where the sound of another device is played
    fn sound_of(&mut self, ui: &mut Ui, link: &SoundLink) {
        let name = self.device_name(&link.device);
        let note = if link.heard_here { "Playing here." } else { "" };
        let choices = link.outputs().into_iter().map(|place| {
            let label = match place {
                Place::Itself => name.clone(),
                Place::Here => capitalized(self.model.os.computer()),
                Place::Everywhere => "Everywhere".to_owned(),
                Place::Elsewhere => "Another device".to_owned(),
            };
            (place, label)
        });
        let choices = choices.collect();
        let title = format!("Play the sound of {name} on");
        if let Some(on) = choose_output(ui, (&title, note), &link.output, choices) {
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

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

/// Returns what was chosen, if it is something else.
fn choose_output<T: PartialEq + Clone>(
    ui: &mut Ui,
    (title, note): (&str, &str),
    current: &T,
    choices: Vec<(T, String)>,
) -> Option<T> {
    const WIDTH: f32 = 230.;
    let mut chosen = current.clone();
    let row = Row::new(title).note(note).width(WIDTH);
    row.show(ui, |ui| {
        let shown = choices.iter().find(|(choice, _)| choice == current);
        let response = ComboBox::from_id_salt(title)
            .selected_text(shown.map_or("", |(_, name)| name))
            .width(WIDTH)
            .truncate()
            .show_ui(ui, |ui| {
                for (choice, name) in &choices {
                    if ui
                        .selectable_value(&mut chosen, choice.clone(), name)
                        .clicked()
                    {
                        ui.close();
                    }
                }
            })
            .response;
        theme::name(ui, &response, title);
    });
    (chosen != *current).then_some(chosen)
}
