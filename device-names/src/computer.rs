//! What the user, or the system, has called this computer.

/// The name in the settings of the system, such as "Kim's MacBook Air" or "DESKTOP-4F7K2".
pub fn computer() -> Option<String> {
    system().as_deref().and_then(crate::clean)
}

#[cfg(target_os = "macos")]
fn system() -> Option<String> {
    let name = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()?;
    String::from_utf8(name.stdout).ok()
}

/// As it was typed, which `COMPUTERNAME` is not: that is in capitals, and cut off.
#[cfg(windows)]
fn system() -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW,
    };

    let mut name = [0u16; 256];
    let mut length = name.len() as u32;
    // SAFETY: the buffer has the length that is given
    let ok = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            name.as_mut_ptr(),
            &mut length,
        )
    };
    let name = name.get(..length as usize).filter(|_| ok != 0)?;
    Some(String::from_utf16_lossy(name))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system() -> Option<String> {
    let files = ["/proc/sys/kernel/hostname", "/etc/hostname"];
    files.iter().find_map(|f| std::fs::read_to_string(f).ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_computer_has_a_name() {
        let name = super::computer().unwrap();
        assert_eq!(crate::clean(&name), Some(name));
    }
}
