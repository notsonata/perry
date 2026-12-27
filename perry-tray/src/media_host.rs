//! Runs the helper for sound and cameras (`perry --media`, ADR 0010 and 0013) while either is
//! shared with other devices, and keeps what it said last, for the window.

use std::{io, process::Command};

use perry_tray::control::{
    Camera, CameraLink, FromMedia, Output, Place, Sound, SoundLink, SoundSettings, ToMedia,
    VirtualCamera, VirtualMicrophone,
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
    settings: SoundSettings,
    links: Vec<SoundLink>,
    problem: Option<String>,
    virtual_microphone: Option<VirtualMicrophone>,
    /// who may use the camera of this computer
    camera: Option<String>,
    cameras: Vec<CameraLink>,
    camera_problem: Option<String>,
    virtual_camera: VirtualCamera,
    /// the virtual camera is being installed or removed
    changing: bool,
}

/// what another device has changed about [`SoundSettings`] or the camera
pub enum Changed {
    Output(Output),
    MicrophoneStopped,
    CameraStopped,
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
            virtual_microphone: None,
            camera: None,
            cameras: Vec::new(),
            camera_problem: None,
            virtual_camera: VirtualCamera::Unavailable,
            changing: false,
        }
    }

    pub fn status(&self) -> Sound {
        let problem = self.host.problem().or(self.problem.as_deref());
        Sound {
            settings: self.settings.clone(),
            links: self.links.clone(),
            problem: problem.map(str::to_owned),
            virtual_microphone: self.virtual_microphone,
        }
    }

    pub fn camera(&self) -> Camera {
        let problem = self.host.problem().or(self.camera_problem.as_deref());
        Camera {
            offered_to: self.camera.clone(),
            links: self.cameras.clone(),
            problem: problem.map(str::to_owned),
            virtual_camera: self.virtual_camera,
            busy: self.changing,
        }
    }

    pub fn set(&mut self, settings: SoundSettings) {
        self.settings = settings;
        self.changed(|pending, this| pending.settings = Some(this.settings.clone()));
    }

    /// who may use the camera of this computer
    pub fn offer_camera(&mut self, to: Option<String>) {
        self.camera = to;
        self.changed(|pending, this| pending.camera = Some(this.camera.clone()));
    }

    /// whether it is there, which may have changed; the helper looks for itself
    pub fn set_virtual_camera(&mut self, state: VirtualCamera) {
        self.virtual_camera = state;
        self.changed(|pending, this| pending.camera = Some(this.camera.clone()));
    }

    pub fn set_changing(&mut self, changing: bool) {
        self.changing = changing;
    }

    pub fn is_changing(&self) -> bool {
        self.changing
    }

    /// It runs while sound or the camera is shared, or that of another device can be used here.
    fn changed(&mut self, tell: impl FnOnce(&mut Pending, &Self)) {
        let enabled = self.settings.shared
            || self.camera.is_some()
            || self.virtual_camera == VirtualCamera::Installed;
        let first = Pending::first(&self.settings, &self.camera);
        if self.host.set_enabled(enabled, || first) {
            self.stopped();
            self.problem = None;
            self.camera_problem = None;
        } else {
            self.host.tell(|pending| tell(pending, self));
        }
    }

    fn stopped(&mut self) {
        self.links.clear();
        self.cameras.clear();
        self.virtual_microphone = None;
    }

    /// ask the device to play its sound there
    pub fn choose(&self, device: String, on: Place) {
        self.host
            .tell(|pending| pending.choice = Some((device, on)));
    }

    /// do not use the microphone of the device any more
    pub fn stop_microphone_of(&self, device: String) {
        self.host.tell(|pending| pending.stop = Some(device));
    }

    /// do not use the camera of the device any more
    pub fn stop_camera_of(&self, device: String) {
        self.host.tell(|pending| pending.stop_camera = Some(device));
    }

    /// the service was started
    pub fn connect(&self) {
        self.host.tell(|pending| pending.connect = true);
    }

    /// Returns what was chosen on another device.
    pub fn event(&mut self, id: u64, event: Event) -> Option<Changed> {
        let first = || Pending::first(&self.settings, &self.camera);
        match self.host.event(id, event, first) {
            Happened::Nothing => {}
            Happened::Said(FromMedia::Sound(links)) => self.links = links,
            Happened::Said(FromMedia::Problem(problem)) => self.problem = problem,
            Happened::Said(FromMedia::Chosen(output)) => return Some(Changed::Output(output)),
            Happened::Said(FromMedia::MicrophoneStopped) => {
                return Some(Changed::MicrophoneStopped);
            }
            Happened::Said(FromMedia::VirtualMicrophone(there)) => self.virtual_microphone = there,
            Happened::Said(FromMedia::Cameras(cameras)) => self.cameras = cameras,
            Happened::Said(FromMedia::CameraProblem(problem)) => self.camera_problem = problem,
            Happened::Said(FromMedia::CameraStopped) => return Some(Changed::CameraStopped),
            Happened::Stopped => self.stopped(),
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
    /// whose microphone is not to be used
    stop: Option<String>,
    camera: Option<Option<String>>,
    /// whose camera is not to be used
    stop_camera: Option<String>,
    connect: bool,
}

impl Pending {
    fn first(settings: &SoundSettings, camera: &Option<String>) -> Self {
        Self {
            settings: Some(settings.clone()),
            choice: None,
            stop: None,
            camera: Some(camera.clone()),
            stop_camera: None,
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
        if let Some(device) = self.stop.take() {
            return Some(ToMedia::StopMicrophoneOf(device));
        }
        if let Some(offered_to) = self.camera.take() {
            return Some(ToMedia::Camera(offered_to));
        }
        if let Some(device) = self.stop_camera.take() {
            return Some(ToMedia::StopCameraOf(device));
        }
        std::mem::take(&mut self.connect).then_some(ToMedia::Connect)
    }
}
