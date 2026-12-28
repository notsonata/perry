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

use std::{collections::BTreeSet, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::permissions::Permissions;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    #[default]
    Devices,
    Input,
    Audio,
    Camera,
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
    /// let other computers connect, see [`Firewall`]
    OpenFirewall,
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
    /// who may use the microphone of this computer
    OfferMicrophone(Access),
    /// programs here get the microphone of the device with this fingerprint, if several offer one
    UseMicrophoneOf(String),
    /// do not use the microphone of the device with this fingerprint any more
    StopMicrophoneOf(String),
    /// also when there is one of another version
    InstallVirtualMicrophone,
    RemoveVirtualMicrophone,
    /// kept by the app and not offered to other programs
    ShareCamera(bool),
    /// Who may use the camera of this computer. Kept by the app and not offered to other
    /// programs or devices.
    OfferCamera(Access),
    /// programs here get the camera of the device with this fingerprint, if several offer one
    UseCameraOf(String),
    /// do not use the camera of the device with this fingerprint any more
    StopCameraOf(String),
    /// also when there is one of another version, or it only has to be allowed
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
    /// `None`: other computers can connect to this one, or nothing is shared
    pub firewall: Option<Firewall>,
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

/// The one of Windows keeps other computers from connecting to this one for sound, files and
/// cameras. This one connects to them, but two PCs like that cannot reach each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    /// the user is asked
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

/// Who may use the microphone or the camera of this computer. Can only be chosen there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Option<String>", into = "Option<String>")]
pub enum Access {
    #[default]
    NoOne,
    /// the device with this fingerprint
    Only(String),
    /// all approved devices
    Everyone,
}

/// how [`Access::Everyone`] is kept, where otherwise a fingerprint is
const EVERYONE: &str = "everyone";

impl From<Option<String>> for Access {
    fn from(kept: Option<String>) -> Self {
        match kept {
            None => Self::NoOne,
            Some(all) if all == EVERYONE => Self::Everyone,
            Some(device) => Self::Only(device),
        }
    }
}

impl From<Access> for Option<String> {
    fn from(access: Access) -> Self {
        match access {
            Access::NoOne => None,
            Access::Only(device) => Some(device),
            Access::Everyone => Some(EVERYONE.to_owned()),
        }
    }
}

impl Access {
    pub fn includes(&self, device: &str) -> bool {
        match self {
            Self::NoOne => false,
            Self::Only(only) => only == device,
            Self::Everyone => true,
        }
    }

    /// What can be chosen, and whether it is there: the device that is chosen may not be
    /// connected.
    fn choices<'a>(&self, there: impl Iterator<Item = &'a String>) -> Vec<(Self, bool)> {
        let mut all = vec![(Self::NoOne, true)];
        all.extend(there.map(|device| (Self::Only(device.clone()), true)));
        let several = all.len() > 2;
        if matches!(self, Self::Only(_)) && all.iter().all(|(access, _)| access != self) {
            all.push((self.clone(), false));
        }
        // with one other device it would only be puzzling
        if several || *self == Self::Everyone {
            all.push((Self::Everyone, true));
        }
        all
    }
}

/// Kept by the app. The switch is not offered to other programs or devices; the output can
/// also be chosen on the other devices that share sound.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    pub shared: bool,
    pub output: Output,
    /// who may use the microphone of this computer
    pub microphone: Access,
    /// The programs here get the microphone of the device with this fingerprint. While that one
    /// offers none, or if this is not chosen, that of another one.
    pub microphone_of: Option<String>,
    /// The microphones of these are not used here, whoever offers them.
    pub microphone_unwanted: BTreeSet<String>,
}

impl SoundSettings {
    pub fn use_microphone_of(&mut self, device: String) {
        choose(
            &mut self.microphone_of,
            &mut self.microphone_unwanted,
            device,
        );
    }

    pub fn stop_microphone_of(&mut self, device: String) {
        refuse(
            &mut self.microphone_of,
            &mut self.microphone_unwanted,
            device,
        );
    }
}

fn choose(chosen: &mut Option<String>, unwanted: &mut BTreeSet<String>, device: String) {
    unwanted.remove(&device);
    *chosen = Some(device);
}

fn refuse(chosen: &mut Option<String>, unwanted: &mut BTreeSet<String>, device: String) {
    chosen.take_if(|chosen| *chosen == device);
    unwanted.insert(device);
}

/// Kept by the app, and only changed here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraSettings {
    /// `None`: it was not chosen yet
    #[serde(rename = "share_camera")]
    pub shared: Option<bool>,
    /// who may use the camera of this computer
    #[serde(rename = "camera")]
    pub offered_to: Access,
    /// like [`SoundSettings::microphone_of`]
    pub camera_of: Option<String>,
    /// like [`SoundSettings::microphone_unwanted`]
    pub camera_unwanted: BTreeSet<String>,
}

impl CameraSettings {
    pub fn is_shared(&self) -> bool {
        self.shared == Some(true)
    }

    /// to anyone
    pub fn is_offered(&self) -> bool {
        self.is_shared() && self.offered_to != Access::NoOne
    }

    /// It was no choice of its own in earlier versions, which shared cameras where one was
    /// offered or theirs was installed.
    pub fn settle(&mut self, virtual_camera: VirtualCamera) {
        let is_perrys = matches!(
            virtual_camera,
            VirtualCamera::Perry | VirtualCamera::Outdated
        );
        let was_shared = self.offered_to != Access::NoOne || is_perrys;
        self.shared.get_or_insert(was_shared);
    }

    pub fn use_camera_of(&mut self, device: String) {
        choose(&mut self.camera_of, &mut self.camera_unwanted, device);
    }

    pub fn stop_camera_of(&mut self, device: String) {
        refuse(&mut self.camera_of, &mut self.camera_unwanted, device);
    }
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
    /// first, and after every change
    Camera(CameraSettings),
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
    /// the connected devices that know of cameras, after every change
    Cameras(Vec<CameraLink>),
    /// why a camera does not work, until it is solved
    CameraProblem(Option<String>),
    /// at first, and after every change
    CamerasHere(CamerasHere),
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
    /// that is the one they get
    pub is_chosen: bool,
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
    /// it has none
    Nothing,
    /// it is off until a program here uses it
    Offered,
    /// a program here uses it
    InUse,
    /// A program here uses it, but that device was locked meanwhile. It stays off until a
    /// program begins anew.
    Locked,
}

/// A device without hardware: what is played into it comes out as from a microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualMicrophone {
    /// on a Mac
    Perry,
    PerryOnWindows,
    // others that are used as long as Perry's own is not installed
    BlackHole,
    Steam,
    Cable,
}

impl VirtualMicrophone {
    /// what the programs call it
    pub fn name(self) -> &'static str {
        match self {
            Self::Perry => MICROPHONE_NAME,
            // it says what it is before the name of the device
            Self::PerryOnWindows => "Microphone (Perry Microphone)",
            Self::BlackHole => "BlackHole 2ch",
            Self::Steam => "Microphone (Steam Streaming Microphone)",
            Self::Cable => "CABLE Output (VB-Audio Virtual Cable)",
        }
    }
}

/// what programs call Perry's own virtual microphone, except on Windows
pub const MICROPHONE_NAME: &str = "Perry Microphone";

/// something of Perry that has to be installed for the whole computer
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Driver {
    /// there is none for this system
    #[default]
    Unavailable,
    /// it can be installed
    Missing,
    /// that of another version, which has to be replaced
    Outdated,
    Installed,
}

/// what programs call the virtual camera; Windows adds that it is one
pub const CAMERA_NAME: &str = "Perry Camera";

/// What programs can choose to use the camera of another device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualCamera {
    /// there is none for this system, or cameras are not shared there
    #[default]
    Unavailable,
    /// it can be installed
    Missing,
    /// that of another version, which has to be replaced
    Outdated,
    /// it is installed, but the user has yet to allow it
    NotAllowed,
    /// Perry's own
    Perry,
    /// the one that OBS installs on a Mac, where one's own needs a paid account at Apple
    Obs,
}

impl VirtualCamera {
    /// what the programs call it, if they can choose it
    pub fn name(self) -> Option<&'static str> {
        match self {
            Self::Perry => Some(CAMERA_NAME),
            Self::Obs => Some("OBS Virtual Camera"),
            _ => None,
        }
    }

    pub fn is_installed(self) -> bool {
        self.name().is_some()
    }
}

/// what this computer has
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CamerasHere {
    /// a camera that others can use
    pub is_there: bool,
    /// what programs here can choose
    pub virtual_camera: VirtualCamera,
}

impl Offer {
    pub fn is_there(self) -> bool {
        !matches!(self, Self::Private | Self::Nothing)
    }
}

/// a connected device, as far as cameras are concerned
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraLink {
    /// its fingerprint
    pub device: String,
    /// its camera, for the programs here
    pub camera: Offer,
    /// that is the one they get
    pub is_chosen: bool,
    /// the camera of this computer is on, as a program there uses it
    pub films: bool,
    /// what programs there can choose to use the camera of this computer
    pub virtual_camera: VirtualCamera,
}

/// Cameras, as the window and the menu show them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Camera {
    pub settings: CameraSettings,
    pub links: Vec<CameraLink>,
    pub problem: Option<String>,
    pub here: CamerasHere,
    /// the virtual camera is being installed or removed
    pub busy: bool,
}

impl Camera {
    /// Who can be given the camera of this computer, and whether it is there.
    pub fn viewers(&self) -> Vec<(Access, bool)> {
        let can = |link: &&CameraLink| link.virtual_camera != VirtualCamera::Unavailable;
        let devices = self.links.iter().filter(can);
        (self.settings.offered_to).choices(devices.map(|link| &link.device))
    }
}

/// Sound between devices, as the window and the menu show it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sound {
    pub settings: SoundSettings,
    pub links: Vec<SoundLink>,
    pub problem: Option<String>,
    /// what programs here can choose to use the microphone of another device
    pub virtual_microphone: Option<VirtualMicrophone>,
    /// Perry's own
    pub driver: Driver,
    /// it is being installed or removed
    pub busy: bool,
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

    /// Who can be given the microphone of this computer, and whether it is there.
    pub fn listeners(&self) -> Vec<(Access, bool)> {
        let devices = self.links.iter().map(|link| &link.device);
        self.settings.microphone.choices(devices)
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

    #[test]
    fn what_is_unwanted_can_be_wanted_again() {
        let [one, two] = ["aa:bb", "cc:dd"].map(str::to_owned);
        let mut sound = SoundSettings::default();
        sound.use_microphone_of(one.clone());
        sound.stop_microphone_of(two.clone());
        assert_eq!(sound.microphone_of.as_ref(), Some(&one));
        sound.stop_microphone_of(one.clone());
        assert_eq!(sound.microphone_of, None);
        assert_eq!(sound.microphone_unwanted.len(), 2);
        sound.use_microphone_of(two.clone());
        assert_eq!(sound.microphone_of, Some(two));
        assert_eq!(sound.microphone_unwanted, BTreeSet::from([one]));
    }

    #[test]
    fn cameras_stay_shared_after_an_update() {
        let settled = |mut camera: CameraSettings, here| {
            camera.settle(here);
            camera.is_shared()
        };
        let new = CameraSettings::default;
        // the one of the earlier version is outdated since
        assert!(settled(new(), VirtualCamera::Outdated));
        assert!(settled(new(), VirtualCamera::Perry));
        assert!(!settled(new(), VirtualCamera::Missing));
        assert!(!settled(new(), VirtualCamera::Obs), "that is not Perry's");
        let offered = CameraSettings {
            offered_to: Access::Everyone,
            ..new()
        };
        assert!(settled(offered.clone(), VirtualCamera::Unavailable));
        let off = CameraSettings {
            shared: Some(false),
            ..offered
        };
        assert!(!settled(off, VirtualCamera::Perry), "that was a choice");
    }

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
    fn who_may_use_it_is_kept_as_before() {
        for (access, kept) in [
            (Access::NoOne, "null"),
            (Access::Only("aa:bb".to_owned()), "\"aa:bb\""),
            (Access::Everyone, "\"everyone\""),
        ] {
            assert_eq!(serde_json::to_string(&access).unwrap(), kept);
            assert_eq!(serde_json::from_str::<Access>(kept).unwrap(), access);
        }
    }

    #[test]
    fn everyone_can_be_chosen_when_there_are_several() {
        let [a, b] = ["a", "b"].map(str::to_owned);
        let only = |device: &String| Access::Only(device.clone());
        let one = Access::NoOne.choices([&a].into_iter());
        assert_eq!(one, [(Access::NoOne, true), (only(&a), true)]);
        let gone = only(&b).choices([&a].into_iter());
        assert_eq!(gone.last(), Some(&(only(&b), false)));
        let two = Access::NoOne.choices([&a, &b].into_iter());
        assert_eq!(two.last(), Some(&(Access::Everyone, true)));
        let none = Access::Everyone.choices([].into_iter());
        assert_eq!(none, [(Access::NoOne, true), (Access::Everyone, true)]);
        assert!(Access::Everyone.includes("a") && only(&a).includes("a"));
        assert!(!only(&a).includes("b") && !Access::NoOne.includes("a"));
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
