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
    General,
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
    /// play the sound of this computer on the device with this fingerprint
    PlaySoundOn {
        device: String,
        on: bool,
    },
    /// play the sound of the device with this fingerprint here
    PlaySoundFrom {
        device: String,
        on: bool,
    },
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
    /// First, and whenever the service was started: connect to it without a long wait.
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

/// whether the sound of this system can be played on others
pub const SOUND_LEAVES: bool = cfg!(windows);
/// whether the sound of others can be played on this system
pub const SOUND_ARRIVES: bool = cfg!(target_os = "macos");

/// The devices sound is exchanged with, by fingerprint. Kept by the app, and like the other
/// switches not offered to other programs or devices.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSwitches {
    /// they play the sound of this one
    pub on: BTreeSet<String>,
    /// their sound is played here
    pub from: BTreeSet<String>,
}

impl SoundSwitches {
    /// nothing that is not possible here
    pub fn available(&self) -> Self {
        let mut switches = self.clone();
        if !SOUND_LEAVES {
            switches.on.clear();
        }
        if !SOUND_ARRIVES {
            switches.from.clear();
        }
        switches
    }

    pub fn is_empty(&self) -> bool {
        self.on.is_empty() && self.from.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToMedia {
    /// First, and whenever the service was started: connect to it without a long wait.
    Connect,
    Sound(SoundSwitches),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FromMedia {
    /// the connected devices, after every change
    Sound(Vec<SoundLink>),
    /// why something does not work, until it is solved
    Problem(Option<String>),
}

/// a connected device, as far as sound goes
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoundLink {
    /// its fingerprint
    pub device: String,
    /// it is switched on there that it plays the sound of this one
    pub plays: bool,
    /// it is switched on there that this one plays its sound
    pub sends: bool,
    /// something of this one is to be heard there
    pub heard_there: bool,
    /// something of it is to be heard here
    pub heard_here: bool,
}

/// Sound between devices, as the window shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sound {
    /// this system can do that: [`SOUND_LEAVES`]
    pub leaves: bool,
    /// and [`SOUND_ARRIVES`]
    pub arrives: bool,
    pub switches: SoundSwitches,
    pub links: Vec<SoundLink>,
    pub problem: Option<String>,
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
