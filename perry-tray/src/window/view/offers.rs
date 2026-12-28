//! What the pages for audio and cameras have in common. Each device has one row in a group: what it
//! is, how it is going, and one choice. What cannot be chosen on this computer has no control.

use eframe::egui::Ui;
use perry_tray::control::{Access, Driver, Offer, ToApp};

use super::View;
use crate::window::{
    model::Effect,
    theme::{self, Choice, Row, palette},
};

const NO_ONE: &str = "No one";
const EVERYONE: &str = "All devices";
const STOP: &str = "Stop using";
const USE: &str = "Use";
const LOCKED: &str = "Off, because it was locked. Start it again in the program.";

/// the microphone or the camera of this computer, or that of another device
pub struct Thing<'a> {
    /// "microphone"
    pub what: &'a str,
    /// what a program does with it: "listening"
    pub doing: &'a str,
}

/// a device that may use something of this computer
pub struct User<'a> {
    pub device: &'a str,
    /// a program there uses it now
    pub uses: bool,
    /// what it is called there, if programs there can choose it
    pub name: Option<&'static str>,
}

/// something of another device
pub struct Offered<'a> {
    pub device: &'a str,
    pub offer: Offer,
    /// it is the one the programs here get
    pub is_chosen: bool,
    /// what it is called here, if programs can choose it
    pub name: Option<&'static str>,
}

/// what was clicked in the row of another device
pub enum Clicked {
    Use,
    Stop,
}

/// what has to be installed so that programs here can choose it
pub struct Needed {
    pub note: &'static str,
    pub button: &'static str,
    pub request: ToApp,
}

impl Needed {
    /// `None` if nothing can or has to be done
    pub fn driver(driver: Driver, missing: &'static str, request: ToApp) -> Option<Self> {
        let (note, button) = match driver {
            Driver::Unavailable | Driver::Installed => return None,
            Driver::Missing => (missing, "Install…"),
            Driver::Outdated => (
                "It is from another version of Perry. Close programs that use it first. You are \
                 asked for permission.",
                "Update…",
            ),
        };
        Some(Self {
            note,
            button,
            request,
        })
    }
}

impl View {
    /// who may use something of this computer; returns the new choice
    pub fn own_offer(
        &self,
        ui: &mut Ui,
        thing: &Thing,
        chosen: &Access,
        users: &[User],
        devices: Vec<(Access, bool)>,
    ) -> Option<Access> {
        let (note, is_on) = self.own_note(thing, chosen, users);
        let choices = devices.into_iter().map(|(value, enabled)| Choice {
            name: match &value {
                Access::NoOne => NO_ONE.to_owned(),
                Access::Only(device) => self.device_name(device),
                Access::Everyone => EVERYONE.to_owned(),
            },
            value,
            enabled,
        });
        let choices = choices.collect();
        let here = self.model.os.computer();
        let before = "shared with";
        let label = format!("{} of {here} {before}", capitalized(thing.what));
        let here = capitalized(here);
        let colour = is_on.then(|| palette(ui).warn);
        let row = Row::new(&here).coloured_note(&note, colour);
        row.width(theme::dropdown_width(ui, before)).show(ui, |ui| {
            theme::dropdown(ui, (before, &label), chosen, choices)
        })
    }

    /// and whether it is on
    fn own_note(&self, thing: &Thing, chosen: &Access, users: &[User]) -> (String, bool) {
        let using = users.iter().filter(|user| user.uses);
        let using: Vec<_> = using.map(|user| self.device_name(user.device)).collect();
        let doing = thing.doing;
        let note = match (&using[..], chosen) {
            ([one], _) => format!("On: {one} is {doing}"),
            ([first @ .., last], _) => format!("On: {} and {last} are {doing}", first.join(", ")),
            ([], Access::NoOne) => String::new(),
            ([], Access::Everyone) => format!("It is on while a program there is {doing}."),
            ([], Access::Only(device)) => {
                let name = self.device_name(device);
                match users.iter().find(|user| user.device == device) {
                    None => "Not connected".to_owned(),
                    Some(User {
                        name: Some(called), ..
                    }) => format!("On {name}, choose “{called}”."),
                    Some(_) => {
                        format!("Programs on {name} cannot use it yet. Look in Perry there.")
                    }
                }
            }
        };
        (note, !using.is_empty())
    }

    /// Something of another device, which can only be shared there.
    pub fn other_offer(&self, ui: &mut Ui, thing: &Thing, other: &Offered) -> Option<Clicked> {
        let name = self.device_name(other.device);
        let note = match other.offer {
            Offer::Private => format!("Not shared. Turn it on in Perry on {name}."),
            Offer::Nothing => format!("It has no {}.", thing.what),
            _ if !other.is_chosen => format!("Not used on {}.", self.model.os.computer()),
            Offer::InUse => format!("On: a program here is {}", thing.doing),
            Offer::Locked => LOCKED.to_owned(),
            Offer::Offered => match other.name {
                None => format!("Needs the virtual {}", thing.what),
                Some(called) => format!("Ready. In a program, choose “{called}”."),
            },
        };
        let button = match other.offer {
            Offer::Private | Offer::Nothing => None,
            _ if other.is_chosen => Some((STOP, Clicked::Stop)),
            _ => Some((USE, Clicked::Use)),
        };
        let width = button.as_ref().map_or(0., |b| theme::button_width(ui, b.0));
        let colour = (other.offer == Offer::InUse).then(|| palette(ui).warn);
        let row = Row::new(&name).coloured_note(&note, colour).width(width);
        row.show(ui, |ui| {
            let (text, clicked) = button?;
            let response = theme::button(ui, text);
            let label = format!("{text} the {} of {name}", thing.what);
            theme::name(ui, &response, &label);
            response.clicked().then_some(clicked)
        })
    }

    /// what programs here need, if it is missing
    pub fn needed(&mut self, ui: &mut Ui, thing: &Thing, needed: Needed, busy: bool) {
        let title = format!("Virtual {}", thing.what);
        let width = theme::button_width(ui, needed.button);
        let row = Row::new(&title).note(needed.note).width(width);
        row.show(ui, |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                let response = theme::button(ui, needed.button);
                let label = format!("{title}: {}", needed.button);
                theme::name(ui, &response, &label);
                if response.clicked() {
                    self.out.push(Effect::App(needed.request));
                }
            });
        });
    }

    /// Why no other device is there. `what`: "audio"
    pub fn nobody(&self, what: &str) -> String {
        let status = self.model.status.as_ref();
        let more = match status.is_some_and(|status| status.firewall.is_some()) {
            true => " With another PC, see “Connect to other PCs” under General as well.",
            false => "",
        };
        format!("No other device that shares {what} is connected. Turn this on there, too.{more}")
    }

    pub fn device_name(&self, fingerprint: &str) -> String {
        let remote = self.model.ready();
        let name = remote.map(|remote| remote.names.of(fingerprint));
        name.unwrap_or_else(|| device_names::unnamed(fingerprint))
    }
}

pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

pub fn trouble(ui: &mut Ui, title: &str, problem: &str) {
    let colour = Some(palette(ui).warn);
    let row = Row::new(title).coloured_note(problem, colour);
    row.show(ui, |_| {});
}
