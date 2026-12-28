//! The Windows side of the driver for the virtual microphone: whether it is there, and running
//! its installer.

use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use perry_tray::{
    control::Driver,
    uac_helper::Ran,
    usb_driver::{self, Found},
};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::{registry, uac, usbip::Usbip};
use crate::media;

/// what [`Found`] borrows
struct Texts {
    installed: Option<String>,
    by_perry: Option<String>,
    installer: PathBuf,
}

impl Texts {
    fn read() -> io::Result<Self> {
        Ok(Self {
            installed: registry::text(usb_driver::APP, "DisplayVersion"),
            by_perry: registry::text(usb_driver::MARK, usb_driver::MARK_NAME),
            installer: std::env::current_exe()?.with_file_name(usb_driver::INSTALLER),
        })
    }

    fn found(&self) -> Found<'_> {
        Found {
            installed: self.installed.as_deref(),
            by_perry: self.by_perry.as_deref(),
            installer: self.installer.is_file(),
        }
    }
}

/// Quick, and needs no special rights.
pub fn state() -> Driver {
    match Texts::read() {
        Ok(texts) => texts.found().state(),
        Err(_) => Driver::Unavailable,
    }
}

/// Install or remove it, which Windows asks an administrator about. Blocks: call it from a
/// thread of its own.
pub fn change(install: bool) -> Result<(), String> {
    let texts = Texts::read().map_err(|e| e.to_string())?;
    let found = texts.found();
    if !install {
        if found.installed.is_none() {
            return Ok(());
        }
        found.stays(others_use_it())?;
        return run(false, &usb_driver::remove()).map(drop);
    }
    match found.state() {
        // meanwhile
        Driver::Installed => return Ok(()),
        Driver::Unavailable => return Err("the installer of the driver is not there".into()),
        Driver::Missing | Driver::Outdated => (),
    }
    let perry = std::env::current_exe().map_err(|e| e.to_string())?;
    let (Some(installer), Some(perry)) = (texts.installer.to_str(), perry.to_str()) else {
        return Err("the path of Perry is not valid Unicode".into());
    };
    // Kept open until it is over, so that nobody changes it meanwhile. That is only for a
    // clear error before the question: what counts is checked again where nobody can.
    let _checked = check(&texts.installer)?;
    let is_done = run(true, &usb_driver::install(installer, perry))?;
    if is_done && Usbip::open().and_then(|driver| driver.devices()).is_err() {
        return Err("the microphone is installed. Restart this PC to use it".into());
    }
    Ok(())
}

/// returns whether the user has allowed it
fn run(install: bool, script: &str) -> Result<bool, String> {
    let ran = match uac::system_folder() {
        Ok(folder) => {
            let powershell = folder.join(r"WindowsPowerShell\v1.0\powershell.exe");
            uac::run_elevated(&powershell, &usb_driver::arguments(script))
        }
        Err(e) => Ran::WindowsError(e.raw_os_error().unwrap_or(0) as u32),
    };
    log::info!("installing the virtual microphone ({install}): {ran:?}");
    usb_driver::outcome(install, ran)
}

/// The installer, if it is the one that is known. While it is open, it cannot be changed,
/// moved or removed.
fn check(installer: &Path) -> Result<File, String> {
    let cannot = |e: io::Error| format!("cannot read the installer of the driver: {e}");
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(installer)
        .map_err(cannot)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(cannot)?;
    match hash.finalize()[..] == usb_driver::SHA_256 {
        true => Ok(file),
        false => Err("the installer of the driver was changed. Run Perry's setup again".into()),
    }
}

/// `None`: it cannot be told
fn others_use_it() -> Option<bool> {
    let folder = registry::text(usb_driver::APP, "InstallLocation")?;
    // Perry does not install its window, so somebody else did
    if Path::new(&folder).join("wusbip.exe").exists() {
        return Some(true);
    }
    let driver = Usbip::open().ok()?;
    let devices = driver.devices().ok()?;
    let is_other = |device| !media::is_own_microphone(device);
    Some(devices.iter().any(is_other) || driver.has_permanent().ok()?)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn an_installer_that_was_changed_is_not_run() {
        let name = format!("perry-test-{}-installer.exe", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::write(&path, b"MZ something else").unwrap();
        let refused = check(&path).unwrap_err();
        assert!(refused.contains("was changed"), "{refused}");
        assert!(refused.len() <= 90);
        fs::remove_file(&path).unwrap();
        assert!(check(&path).unwrap_err().contains("cannot read"));
    }

    /// Set `PERRY_TEST_INSTALLER` to where it was downloaded to.
    #[test]
    #[ignore = "needs the installer"]
    fn the_real_installer_is_known_and_cannot_be_changed_while_it_is_checked() {
        let from = std::env::var("PERRY_TEST_INSTALLER").unwrap();
        let name = format!("perry-test-{}-real.exe", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::copy(from, &path).unwrap();
        let checked = check(&path).unwrap();
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::remove_file(&path).is_err());
        assert!(fs::rename(&path, path.with_extension("old")).is_err());
        // which the elevated step does
        let copy = path.with_extension("copy");
        fs::copy(&path, &copy).unwrap();
        drop(checked);
        fs::remove_file(&path).unwrap();
        fs::remove_file(&copy).unwrap();
    }

    #[test]
    fn the_state_can_be_read_without_rights() {
        println!("{:?}", state());
    }
}
