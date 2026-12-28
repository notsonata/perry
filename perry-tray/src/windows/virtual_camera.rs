//! The Windows side of the virtual camera: whether it is installed, and running `regsvr32`.

use std::ptr;

use camera_stream::local::{CLASS, VERSION};
use perry_tray::{control::VirtualCamera, uac_helper::Ran, virtual_camera};
use windows_core::GUID;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};

use super::uac;
use crate::platform::wide;

/// Quick, and needs no special rights.
pub fn state() -> VirtualCamera {
    virtual_camera::state(registered(), VERSION)
}

/// the version, which `perry_camera.dll` writes last when it is installed
fn registered() -> Option<u32> {
    let class = GUID::from_u128(CLASS);
    let key = wide(&format!(r"Software\Classes\CLSID\{{{class:?}}}"));
    let name = wide("Version");
    let (mut version, mut size) = (0_u32, size_of::<u32>() as u32);
    // SAFETY: the names end with a zero, and there is room for the value
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut version).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(version)
}

/// Install or remove it, which Windows asks an administrator about. Blocks: call it from a
/// thread of its own.
pub fn change(install: bool) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let library = program.with_file_name(virtual_camera::LIBRARY);
    if !library.is_file() {
        let name = virtual_camera::LIBRARY;
        return Err(format!("{name} is not next to perry.exe"));
    }
    let arguments = virtual_camera::arguments(install, &library.to_string_lossy());
    let ran = match uac::system_folder() {
        Ok(folder) => uac::run_elevated(&folder.join("regsvr32.exe"), &arguments),
        Err(e) => Ran::WindowsError(e.raw_os_error().unwrap_or(0) as u32),
    };
    log::info!("installing the virtual camera ({install}): {ran:?}");
    virtual_camera::outcome(install, ran)
}
