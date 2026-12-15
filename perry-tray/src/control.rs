//! What the settings window and the menu bar app tell each other.
//!
//! The window is a process of its own (`perry --window`), started by the app. One JSON
//! value per line: [`ToApp`] on the window's stdout, [`ToWindow`] on its stdin. Closing
//! either end ends the window. Devices and input settings do not go this way: the window
//! talks to the service about them over `lan-mouse-ipc`, like the app does.

use std::path::PathBuf;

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
