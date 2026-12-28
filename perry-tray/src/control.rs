//! What the settings window and the menu bar app tell each other.
//!
//! The window is a process of its own (`perry --window`), started by the app. One JSON
//! value per line: [`ToApp`] on the window's stdout, [`ToWindow`] on its stdin. Closing
//! either end ends the window. Devices and input settings do not go this way: the window
//! talks to the service about them over `lan-mouse-ipc`, like the app does.
//!
//! The helper for files (`perry --files`, ADR 0008) is run in the same way, with [`ToFiles`]
//! and [`FromFiles`]. What it does is shown in the window, by way of [`Status::files`]. So is the
//! one for sound (`perry --media`, ADR 0010), with [`ToMedia`] and [`FromMedia`].

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::permissions::Permissions;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    #[default]
    Devices,
    Input,
    /// and cameras
    Audio,
    General,
    /// part of General
    Logs,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToWindow {
    /// first, and after every change
    Status(Box<Status>),
    /// come to the front and show this page, if one is given
    Show(Option<Page>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToApp {
    StartService,
    /// stays stopped until it is started again, also when Perry is started again
    StopService,
    RestartService,
    /// restarts the service if that is needed
    SetDetailedLogs(bool),
    SetLaunchAtLogin(bool),
    OpenLoginItems,
    InstallUacHelper,
    RemoveUacHelper,
    GrantAccessibility,
    GrantInputMonitoring,
    GrantClipboard,
    /// kept by the app and not offered to other programs or devices
    SetDragFiles(bool),
    /// the [`Transfer::id`]
    CancelTransfer(u64),
    /// kept by the app and not offered to other programs
    ShareSound(bool),
    /// where the sound of this computer is played
    PlaySoundOn(Output),
    /// ask the device with this fingerprint to play its sound there
    PlaySoundOf {
        device: String,
        on: Place,
    },
    /// let the device with this fingerprint use the microphone of this computer, or none
    OfferMicrophone(Option<String>),
    /// do not use the microphone of the device with this fingerprint any more
    StopMicrophoneOf(String),
    /// Let the device with this fingerprint use the camera of this computer, or none. Kept by
    /// the app and not offered to other programs or devices.
    OfferCamera(Option<String>),
    /// do not use the camera of the device with this fingerprint any more
    StopCameraOf(String),
    /// also when there is one of another version
    InstallVirtualCamera,
    RemoveVirtualCamera,
    /// do not ask about the device with this fingerprint again until Perry is started anew
    IgnoreDevice(String),
    Relaunch,
    OpenConfig,
    OpenLogFolder,
}

impl ToApp {
    /// whether the service may end because of it, so that what it was not yet told is lost
    pub fn ends_service(&self) -> bool {
        matches!(
            self,
            Self::StopService | Self::RestartService | Self::SetDetailedLogs(_) | Self::Relaunch
        )
    }
}

/// everything the window shows that the service does not know
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub service: Service,
    /// What the menu says is wrong with a service that answers. The pages stay usable then,
    /// which [`Service::Failed`] would not allow.
    pub trouble: Option<Trouble>,
    pub detailed_logs: bool,
    /// `None`: not available here
    pub launch_at_login: Option<LaunchAtLogin>,
    /// `None`: not available here
    pub uac_helper: Option<UacHelper>,
    /// `None`: this system needs none
    pub permissions: Option<Permissions>,
    /// fingerprints of devices that wait for approval, oldest first; the window answers with
    /// `AuthorizeKey` to the service or with [`ToApp::IgnoreDevice`]
    pub pending: Vec<String>,
    /// the last problem, until it is solved
    pub error: Option<String>,
    /// `None`: not available here
    pub files: Option<Files>,
    /// `None`: not available here
    pub sound: Option<Sound>,
    /// `None`: not available here
    pub camera: Option<Camera>,
    pub service_log: PathBuf,
    pub app_log: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Service {
    Running,
    Starting,
    /// by the user
    Stopped,
    /// until the missing permission is given
    NeedsPermission,
    /// Running, but not started by this app, which cannot stop or restart it.
    Foreign,
    /// it ended, cannot be started or does not answer; the app tries again by itself where
    /// it can, and Restart is always there
    Failed(String),
}

/// Only for [`Service::Running`] and [`Service::Foreign`], and only once it has lasted, as for
/// the menu and the icon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trouble {
    /// it does not yet say whether it can do its work
    Starting,
    /// for example "it cannot read the mouse and keyboard"
    Failing(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchAtLogin {
    pub enabled: bool,
    pub needs_approval: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UacHelper {
    pub installed: bool,
    pub running: bool,
    /// being installed or removed
    pub busy: bool,
}

/// whether files can be dragged to and from this system
pub const FILES_AVAILABLE: bool = cfg!(any(target_os = "macos", windows));

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToFiles {
    /// First, and after every change: whether files may be dragged. The clipboard has a switch
    /// of its own, which the helper knows from the service.
    Drag(bool),
    /// At the start, and whenever the service was started: connect to it without a long wait.
    Connect,
    /// the [`Transfer::id`]
    Cancel(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromFiles {
    /// all there is to show, after every change
    Transfers(Vec<Transfer>),
    /// why no files can be dragged, until it is solved
    Problem(Option<String>),
}

/// Dragging files between devices, as the window shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Files {
    pub enabled: bool,
    pub problem: Option<String>,
    /// the oldest first
    pub transfers: Vec<Transfer>,
}

/// Files that are or were copied after they were dropped. Their names are not told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    pub id: u64,
    /// the name of the other device
    pub device: String,
    /// from it, otherwise to it
    pub receiving: bool,
    /// what was dragged
    pub files: u32,
    pub folders: u32,
    pub state: TransferState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferState {
    Copying {
        percent: u8,
    },
    /// `at` is in seconds since 1970, UTC
    Copied {
        at: u64,
        /// files that could not be read on the other device
        missing: u32,
    },
    Failed {
        at: u64,
        reason: String,
    },
    Cancelled {
        at: u64,
    },
}

impl Transfer {
    /// "3 files"
    pub fn what(&self) -> String {
        let count = |n: u32, one: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {one}s"),
        };
        match (self.files, self.folders) {
            (files, 0) => count(files, "file"),
            (0, folders) => count(folders, "folder"),
            (files, folders) => count(files.saturating_add(folders), "item"),
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, TransferState::Copying { .. })
    }

    /// For how many seconds it is still worth showing; `None` if it is not any more.
    pub fn shown_for(&self, now: u64) -> Option<u64> {
        let (at, shown) = match self.state {
            TransferState::Copying { .. } => return Some(u64::MAX),
            TransferState::Copied { at, missing: 0 } => (at, 2 * 60),
            TransferState::Cancelled { at } => (at, 60),
            // the window may only be opened when they are missed
            TransferState::Copied { at, .. } | TransferState::Failed { at, .. } => (at, 3600),
        };
        // the clock was set back
        if at > now.saturating_add(5) {
            return None;
        }
        let left = u64::checked_sub(shown, now.saturating_sub(at));
        left.filter(|left| *left > 0)
    }
}

/// whether sound can be shared on this system
pub const SOUND_AVAILABLE: bool = cfg!(any(windows, target_os = "macos"));

/// where the sound of this computer is played
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Output {
    #[default]
    Here,
    /// Only on the device with this fingerprint. While that is not connected, here.
    Only(String),
    /// here and on all connected devices
    Everywhere,
}

/// where the sound of another device is played, as seen from here
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Place {
    #[default]
    Itself,
    /// only here
    Here,
    Everywhere,
    /// only on a third device
    Elsewhere,
}

/// One choice for the sound of all devices, for the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listen {
    /// each device plays its own
    Apart,
    /// this computer plays everything
    Here,
    /// the only other device, with this fingerprint, plays everything
    On(String),
    /// each device plays everything
    Everywhere,
}

/// Kept by the app. The switch is not offered to other programs or devices; the output can
/// also be chosen on the other devices that share sound.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    pub shared: bool,
    pub output: Output,
    /// The device with this fingerprint may use the microphone of this computer. Can only be
    /// chosen here.
    pub microphone: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToMedia {
    /// First, and whenever the service was started: connect to it without a long wait.
    Connect,
    Sound(SoundSettings),
    /// ask the device with this fingerprint to play its sound there
    Choose {
        device: String,
        on: Place,
    },
    /// tell the device with this fingerprint that its microphone is not to be used here
    StopMicrophoneOf(String),
    /// First, after every change, and when the virtual camera was installed or removed: the
    /// device with this fingerprint may use the camera of this computer.
    Camera(Option<String>),
    /// tell the device with this fingerprint that its camera is not to be used here
    StopCameraOf(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromMedia {
    /// the connected devices, after every change
    Sound(Vec<SoundLink>),
    /// why something does not work, until it is solved
    Problem(Option<String>),
    /// where the sound of this computer is played was chosen on another device
    Chosen(Output),
    /// what programs on this computer can choose to use the microphone of another device
    VirtualMicrophone(Option<VirtualMicrophone>),
    /// the other device does not want the microphone of this computer any more
    MicrophoneStopped,
    /// the connected devices that know of cameras, after every change
    Cameras(Vec<CameraLink>),
    /// why a camera does not work, until it is solved
    CameraProblem(Option<String>),
    /// the other device does not want the camera of this computer any more
    CameraStopped,
}

/// a connected device that shares sound
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoundLink {
    /// its fingerprint
    pub device: String,
    /// where its sound is played
    pub output: Place,
    /// something of this one is to be heard there
    pub heard_there: bool,
    /// something of it is to be heard here
    pub heard_here: bool,
    /// its microphone, for the programs here
    pub microphone: Offer,
    /// the microphone of this computer is on, as a program there listens to it
    pub listens: bool,
    /// what programs there can choose to use the microphone of this computer
    pub virtual_microphone: Option<VirtualMicrophone>,
}

/// the microphone or the camera of another device
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Offer {
    /// it may not be used here
    #[default]
    Private,
    /// it is off until a program here uses it
    Offered,
    /// a program here uses it
    InUse,
    /// A program here uses it, but that device was locked meanwhile. It stays off until a
    /// program begins anew.
    Locked,
}

/// A device without hardware: what is played into it comes out as from a microphone. Not
/// Perry's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualMicrophone {
    BlackHole,
    Steam,
    Cable,
}

impl VirtualMicrophone {
    /// what the programs call it
    pub fn name(self) -> &'static str {
        match self {
            Self::BlackHole => "BlackHole 2ch",
            Self::Steam => "Microphone (Steam Streaming Microphone)",
            Self::Cable => "CABLE Output (VB-Audio Virtual Cable)",
        }
    }
}

/// whether this computer has a camera that others can use
pub const CAMERA_AVAILABLE: bool = cfg!(target_os = "macos");

/// what programs call the virtual camera; Windows adds that it is one
pub const CAMERA_NAME: &str = "Perry Camera";

/// What programs can choose to use the camera of another device. Perry's own, and only on
/// Windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualCamera {
    /// there is none for this system
    #[default]
    Unavailable,
    /// it can be installed
    Missing,
    /// that of another version, which has to be replaced
    Outdated,
    Installed,
}

/// a connected device, as far as cameras are concerned
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraLink {
    /// its fingerprint
    pub device: String,
    /// its camera, for the programs here
    pub camera: Offer,
    /// the camera of this computer is on, as a program there uses it
    pub films: bool,
    /// what programs there can choose to use the camera of this computer
    pub virtual_camera: VirtualCamera,
}

/// Cameras, as the window and the menu show them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Camera {
    /// who may use the camera of this computer
    pub offered_to: Option<String>,
    pub links: Vec<CameraLink>,
    pub problem: Option<String>,
    /// that of this computer
    pub virtual_camera: VirtualCamera,
    /// it is being installed or removed
    pub busy: bool,
}

impl Camera {
    /// Who can be given the camera of this computer, where `None` is nobody, and whether it is
    /// there.
    pub fn viewers(&self) -> Vec<(Option<String>, bool)> {
        let can = |link: &&CameraLink| link.virtual_camera != VirtualCamera::Unavailable;
        let devices = self.links.iter().filter(can);
        with_chosen(devices.map(|link| &link.device), &self.offered_to)
    }
}

/// nobody, the devices that are there, and the one that is chosen
fn with_chosen<'a>(
    there: impl Iterator<Item = &'a String>,
    chosen: &Option<String>,
) -> Vec<(Option<String>, bool)> {
    let mut all = vec![(None, true)];
    all.extend(there.map(|device| (Some(device.clone()), true)));
    if all.iter().all(|(device, _)| device != chosen) {
        all.push((chosen.clone(), false));
    }
    all
}

/// Sound between devices, as the window and the menu show it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sound {
    pub settings: SoundSettings,
    pub links: Vec<SoundLink>,
    pub problem: Option<String>,
    /// what programs here can choose to use the microphone of another device
    pub virtual_microphone: Option<VirtualMicrophone>,
}

impl Sound {
    /// What can be chosen for the sound of this computer, and whether it is there: the
    /// device that is chosen may not be connected.
    pub fn outputs(&self) -> Vec<(Output, bool)> {
        let devices = self.links.iter().map(|link| link.device.clone());
        let mut outputs = vec![(Output::Here, true)];
        outputs.extend(devices.map(|device| (Output::Only(device), true)));
        let chosen = &self.settings.output;
        if outputs.iter().all(|(output, _)| output != chosen) && *chosen != Output::Everywhere {
            outputs.push((chosen.clone(), false));
        }
        outputs.push((Output::Everywhere, true));
        outputs
    }

    /// What can be chosen for all devices at once. Nothing while there is no other one, or none
    /// may share.
    pub fn listens(&self) -> Vec<Listen> {
        if !self.settings.shared || self.links.is_empty() {
            return vec![];
        }
        let mut all = vec![Listen::Apart, Listen::Here];
        // a device cannot be told to play its sound on a third one
        if let [only] = &self.links[..] {
            all.push(Listen::On(only.device.clone()));
        }
        all.push(Listen::Everywhere);
        all
    }

    /// what that means for this computer and for each of the others
    pub fn outputs_for(&self, listen: &Listen) -> (Output, Place) {
        match listen {
            Listen::Apart => (Output::Here, Place::Itself),
            Listen::Here => (Output::Here, Place::Here),
            Listen::On(device) => (Output::Only(device.clone()), Place::Itself),
            Listen::Everywhere => (Output::Everywhere, Place::Everywhere),
        }
    }

    /// whether it is like this now
    pub fn is(&self, listen: &Listen) -> bool {
        let (own, others) = self.outputs_for(listen);
        self.settings.output == own && self.links.iter().all(|link| link.output == others)
    }

    /// Who can be given the microphone of this computer, where `None` is nobody, and whether
    /// it is there.
    pub fn listeners(&self) -> Vec<(Option<String>, bool)> {
        let devices = self.links.iter().map(|link| &link.device);
        with_chosen(devices, &self.settings.microphone)
    }
}

impl SoundLink {
    /// what can be chosen for the sound of that device
    pub fn outputs(&self) -> Vec<Place> {
        let mut outputs = vec![Place::Itself, Place::Here, Place::Everywhere];
        // can only be chosen there
        if self.output == Place::Elsewhere {
            outputs.push(Place::Elsewhere);
        }
        outputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transfer(files: u32, folders: u32, state: TransferState) -> Transfer {
        Transfer {
            id: 1,
            device: "Studio".to_owned(),
            receiving: false,
            files,
            folders,
            state,
        }
    }

    #[test]
    fn what_is_copied() {
        let what =
            |files, folders| transfer(files, folders, TransferState::Copying { percent: 0 }).what();
        assert_eq!(what(1, 0), "1 file");
        assert_eq!(what(3, 0), "3 files");
        assert_eq!(what(0, 1), "1 folder");
        assert_eq!(what(2, 1), "3 items");
    }

    #[test]
    fn success_is_shown_for_a_while_and_failure_longer() {
        let copied = transfer(
            1,
            0,
            TransferState::Copied {
                at: 1000,
                missing: 0,
            },
        );
        assert_eq!(copied.shown_for(1000), Some(120));
        assert_eq!(copied.shown_for(1119), Some(1));
        assert_eq!(copied.shown_for(1120), None);
        assert_eq!(
            copied.shown_for(998),
            Some(120),
            "clocks are not that exact"
        );
        assert_eq!(copied.shown_for(10), None, "the clock was set back");
        let reason = "no space".to_owned();
        let failed = transfer(1, 0, TransferState::Failed { at: 1000, reason });
        assert_eq!(failed.shown_for(1120), Some(3480));
    }
}
