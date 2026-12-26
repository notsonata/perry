//! Runs the helper for sound (`perry --media`, ADR 0010) while sound is exchanged with a
//! device, and keeps what it said last, for the window.

use std::{io, process::Command};

use perry_tray::control::{
    FromMedia, SOUND_ARRIVES, SOUND_LEAVES, Sound, SoundLink, SoundSwitches, ToMedia,
};

use crate::{
    child,
    helper_host::{self, Happened, HelperHost},
};

/// the argument that makes `perry` the helper
pub const MEDIA_ARG: &str = "--media";

pub type Event = helper_host::Event<FromMedia>;

pub struct MediaHost {
    host: HelperHost<Pending, FromMedia>,
    switches: SoundSwitches,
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
            switches: SoundSwitches::default(),
            links: Vec::new(),
            problem: None,
        }
    }

    pub fn status(&self) -> Sound {
        let problem = self.host.problem().or(self.problem.as_deref());
        Sound {
            leaves: SOUND_LEAVES,
            arrives: SOUND_ARRIVES,
            switches: self.switches.clone(),
            links: self.links.clone(),
            problem: problem.map(str::to_owned),
        }
    }

    /// It runs while anything is switched on.
    pub fn set_switches(&mut self, switches: SoundSwitches) {
        self.switches = switches;
        let enabled = !self.switches.is_empty();
        let first = || Pending::first(&self.switches);
        if self.host.set_enabled(enabled, first) {
            self.links.clear();
            self.problem = None;
        } else {
            self.host
                .tell(|pending| pending.switches = Some(self.switches.clone()));
        }
    }

    /// the service was started
    pub fn connect(&self) {
        self.host.tell(|pending| pending.connect = true);
    }

    pub fn event(&mut self, id: u64, event: Event) {
        let first = || Pending::first(&self.switches);
        match self.host.event(id, event, first) {
            Happened::Nothing => {}
            Happened::Said(FromMedia::Sound(links)) => self.links = links,
            Happened::Said(FromMedia::Problem(problem)) => self.problem = problem,
            Happened::Stopped => self.links.clear(),
        }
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
    switches: Option<SoundSwitches>,
    connect: bool,
}

impl Pending {
    fn first(switches: &SoundSwitches) -> Self {
        Self {
            switches: Some(switches.clone()),
            connect: true,
        }
    }
}

impl child::Pending for Pending {
    type Message = ToMedia;

    fn next(&mut self) -> Option<ToMedia> {
        if let Some(switches) = self.switches.take() {
            return Some(ToMedia::Sound(switches));
        }
        std::mem::take(&mut self.connect).then_some(ToMedia::Connect)
    }
}
