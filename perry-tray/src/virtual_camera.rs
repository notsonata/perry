//! The virtual camera, which programs on Windows choose to use the camera of another device (ADR
//! 0013). It is a library that Windows loads, so it is installed for the whole computer, by an
//! administrator. Only decisions live here; the Windows calls are in `windows/virtual_camera.rs`.

use crate::{control::VirtualCamera, uac_helper::Ran};

/// shipped next to `perry.exe`
pub const LIBRARY: &str = "perry_camera.dll";

/// what can be done with the version that is registered, if there is one
pub fn state(registered: Option<u32>, needed: u32) -> VirtualCamera {
    match registered {
        None => VirtualCamera::Missing,
        Some(version) if version == needed => VirtualCamera::Installed,
        Some(_) => VirtualCamera::Outdated,
    }
}

/// `ERROR_CANCELLED`: the user answered the Windows prompt with "No"
const ERROR_CANCELLED: u32 = 1223;

/// Why it did not work. `Ok` as well if the user did not allow it, which is a decision.
pub fn outcome(install: bool, ran: Ran) -> Result<(), String> {
    let why = match ran {
        Ran::Exited(0) | Ran::WindowsError(ERROR_CANCELLED) => return Ok(()),
        // those of regsvr32
        Ran::Exited(3) => "it cannot be loaded".to_owned(),
        Ran::Exited(5) => "Windows refused it".to_owned(),
        Ran::Exited(code) => format!("exit code {code}"),
        Ran::WindowsError(code) => format!("Windows error {code}"),
    };
    let what = if install { "installed" } else { "removed" };
    Err(format!("the virtual camera could not be {what}: {why}"))
}

/// for `regsvr32`
pub fn arguments(install: bool, library: &str) -> String {
    let remove = if install { "" } else { "/u " };
    format!("/s {remove}\"{library}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_version_has_to_be_replaced() {
        assert_eq!(state(None, 2), VirtualCamera::Missing);
        assert_eq!(state(Some(1), 2), VirtualCamera::Outdated);
        assert_eq!(state(Some(3), 2), VirtualCamera::Outdated);
        assert_eq!(state(Some(2), 2), VirtualCamera::Installed);
    }

    #[test]
    fn a_no_is_not_an_error() {
        assert_eq!(outcome(true, Ran::Exited(0)), Ok(()));
        assert_eq!(outcome(true, Ran::WindowsError(1223)), Ok(()));
        let failed = outcome(true, Ran::Exited(1223)).unwrap_err();
        assert!(failed.contains("installed: exit code 1223"), "{failed}");
        let failed = outcome(false, Ran::Exited(5)).unwrap_err();
        assert!(failed.contains("removed: Windows refused"), "{failed}");
        assert!(failed.len() <= 90, "the menu cuts longer errors");
    }

    #[test]
    fn the_path_can_have_spaces() {
        let library = r"C:\A b\perry_camera.dll";
        assert_eq!(arguments(true, library), format!("/s \"{library}\""));
        assert_eq!(arguments(false, library), format!("/s /u \"{library}\""));
    }
}
