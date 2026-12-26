//! Runs the helper for sound (`perry --media`, ADR 0010) while sound is shared with
//! other devices, and keeps what it said last, for the window.

use std::{io, process::Command};

use perry_tray::control::{FromMedia, Output, Place, Sound, SoundLink, SoundSettings, ToMedia};

use crate::{
    child,
    helper_host::{self, Happened, HelperHost},
};

/// the argument that makes `perry` the helper
pub const MEDIA_ARG: &str = "--media";

pub type Event = helper_host::Event<FromMedia>;

pub struct MediaHost {
    host: HelperHost<Pending, FromMedia>,
    settings: SoundSettings,
    links: Vec<SoundLink>,
    problem: Option<String>,
}

impl MediaHost {
    pub fn new(
        command: impl Fn() -> io::Result<Command> + 'static,
        report: impl Fn(u64, Event) + Send + Sync + 'static,
    ) -> Self {
        Self {
            host: HelperHost::new("the helper for sound", command, report),
            settings: SoundSettings::default(),
            links: Vec::new(),
            problem: None,
        }
    }

    pub fn status(&self) -> Sound {
        let problem = self.host.problem().or(self.problem.as_deref());
        Sound {
            settings: self.settings.clone(),
            links: self.links.clone(),
            problem: problem.map(str::to_owned),
        }
    }

    /// It runs while sound is shared.
    pub fn set(&mut self, settings: SoundSettings) {
        self.settings = settings;
        let first = || Pending::first(&self.settings);
        if self.host.set_enabled(self.settings.shared, first) {
            self.links.clear();
            self.problem = None;
        } else {
            self.host
                .tell(|pending| pending.settings = Some(self.settings.clone()));
        }
    }

    /// ask the device to play its sound there
    pub fn choose(&self, device: String, on: Place) {
        self.host
            .tell(|pending| pending.choice = Some((device, on)));
    }

    /// the service was started
    pub fn connect(&self) {
        self.host.tell(|pending| pending.connect = true);
    }

    /// Returns where the sound of this computer is played from now on, if that was chosen
    /// on another device.
    pub fn event(&mut self, id: u64, event: Event) -> Option<Output> {
        let first = || Pending::first(&self.settings);
        match self.host.event(id, event, first) {
            Happened::Nothing => {}
            Happened::Said(FromMedia::Sound(links)) => self.links = links,
            Happened::Said(FromMedia::Problem(problem)) => self.problem = problem,
            Happened::Said(FromMedia::Chosen(output)) => return Some(output),
            Happened::Stopped => self.links.clear(),
        }
        None
    }

    /// Ask it to end, by closing its input, and see to it that it does. Does not wait.
    pub fn begin_close(&mut self) {
        self.host.begin_close();
    }

    /// wait until no helper is left, which takes [`child::GRACE`] at most
    pub fn finish(&mut self) {
        self.host.finish();
    }
}

/// what the helper has yet to be told
#[derive(Default)]
struct Pending {
    /// the last ones count
    settings: Option<SoundSettings>,
    choice: Option<(String, Place)>,
    connect: bool,
}

impl Pending {
    fn first(settings: &SoundSettings) -> Self {
        Self {
            settings: Some(settings.clone()),
            choice: None,
            connect: true,
        }
    }
}

impl child::Pending for Pending {
    type Message = ToMedia;

    fn next(&mut self) -> Option<ToMedia> {
        if let Some(settings) = self.settings.take() {
            return Some(ToMedia::Sound(settings));
        }
        if let Some((device, on)) = self.choice.take() {
            return Some(ToMedia::Choose { device, on });
        }
        std::mem::take(&mut self.connect).then_some(ToMedia::Connect)
    }
}
