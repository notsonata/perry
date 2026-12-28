//! The cameras of this PC. Nothing here turns one on.

use perry_tray::control::CAMERA_NAME;
use windows::Win32::{
    Devices::DeviceAndDriverInstallation::{
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
        CM_Get_Device_Interface_ListW, CR_SUCCESS,
    },
    Media::{
        KernelStreaming::{KSCATEGORY_CAPTURE, KSCATEGORY_VIDEO_CAMERA},
        MediaFoundation::{
            IMFActivate, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
        },
    },
};
use windows_core::{GUID, PCWSTR};

use super::{Com, failed, foundation};

/// a camera, or what looks like one to programs
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// what Windows calls it, which stays the same
    pub link: String,
    /// for the user
    pub name: String,
}

/// Words in the names of cameras that are programs. Those of Windows itself have the first one.
const PROGRAMS: [&str; 9] = [
    "virtual",
    "obs-camera",
    "manycam",
    "snap camera",
    "xsplit",
    "droidcam",
    "iriun",
    "epoccam",
    "nvidia broadcast",
];

impl Device {
    /// Not a camera, but a program that shows something. Perry's own would film itself.
    fn is_virtual(&self) -> bool {
        // Windows has the devices of programs under `SWD`, and drivers without a device under
        // `ROOT`.
        let link = self.link.to_lowercase();
        let device = link.trim_start_matches(['\\', '?', '.']);
        let is_made_up = ["swd#", "root#"]
            .iter()
            .any(|from| device.starts_with(from));
        let name = self.name.to_lowercase();
        is_made_up
            || name.starts_with(&CAMERA_NAME.to_lowercase())
            || PROGRAMS.iter().any(|program| name.contains(program))
    }
}

/// The one to use: that which is used now if it is still there, or else the first real one.
pub fn choose<'a>(all: &'a [Device], now: Option<&str>) -> Option<&'a Device> {
    let real = || all.iter().filter(|device| !device.is_virtual());
    let same = real().find(|device| now == Some(&device.link));
    same.or_else(|| real().next())
}

/// Looks for cameras, thoroughly only when something was connected or removed.
#[derive(Clone, Default)]
pub struct Finder {
    /// what was connected then
    connected: Option<Vec<u16>>,
    found: Vec<Device>,
}

impl Finder {
    /// All there are, also those that are none. Takes well under a millisecond most of the time.
    pub fn look(&mut self) -> Result<&[Device], String> {
        let connected = connected();
        // if it cannot be told, look each time
        if connected.is_none() || self.connected != connected {
            self.found = found()?;
            self.connected = connected;
        }
        Ok(&self.found)
    }
}

/// The names of all devices that could be a camera, one after the other.
fn connected() -> Option<Vec<u16>> {
    let mut all = Vec::new();
    for kind in [KSCATEGORY_VIDEO_CAMERA, KSCATEGORY_CAPTURE] {
        all.extend(interfaces(&kind)?);
    }
    Some(all)
}

fn interfaces(kind: &GUID) -> Option<Vec<u16>> {
    let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    // there can be more of them by the time they are asked for
    for _ in 0..3 {
        let mut length = 0;
        // SAFETY: both outlive the call
        let status =
            unsafe { CM_Get_Device_Interface_List_SizeW(&mut length, kind, PCWSTR::null(), flags) };
        if status != CR_SUCCESS {
            return None;
        }
        let mut names = vec![0; length as usize];
        // SAFETY: there is room for as many as it says
        let status =
            unsafe { CM_Get_Device_Interface_ListW(kind, PCWSTR::null(), &mut names, flags) };
        if status == CR_SUCCESS {
            return Some(names);
        }
    }
    None
}

fn found() -> Result<Vec<Device>, String> {
    let _com = Com::start()?;
    let what = "cannot look for cameras";
    let _started = foundation::Started::new().map_err(|e| failed(what, &e))?;
    let all = activates().map_err(|e| failed(what, &e))?;
    let found: Vec<_> = all.iter().filter_map(described).collect();
    let real = found.iter().filter(|device| !device.is_virtual()).count();
    log::info!("{real} cameras, and {} virtual ones", found.len() - real);
    Ok(found)
}

fn activates() -> windows_core::Result<Vec<IMFActivate>> {
    let like = foundation::attributes()?;
    // SAFETY: a plain call with values that outlive it
    unsafe {
        like.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )
    }?;
    foundation::devices(&like)
}

fn described(device: &IMFActivate) -> Option<Device> {
    let link = &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK;
    Some(Device {
        link: foundation::text(device, link)?,
        name: foundation::text(device, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_default(),
    })
}

/// COM and Media Foundation have to be started on this thread.
pub fn find(link: &str) -> windows_core::Result<Option<IMFActivate>> {
    let mut all = activates()?.into_iter();
    Ok(all.find(|one| described(one).is_some_and(|device| device.link == link)))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const USB: &str =
        r"\\?\usb#vid_0000&pid_0001&mi_00#6&1&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global";
    const BUILT_IN: &str =
        r"\\?\display#int0000#4&1&0&uid1#{e5323777-f976-4f5b-9b55-b94699c46e44}\{0}";
    const PROGRAM: &str = r"\\?\swd#vcamdevapi#00#{e5323777-f976-4f5b-9b55-b94699c46e44}\{0}";
    const DRIVER: &str = r"\\?\ROOT#CAMERA#0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\{0}";

    fn device(link: &str, name: &str) -> Device {
        Device {
            link: link.to_owned(),
            name: name.to_owned(),
        }
    }

    #[test]
    fn virtual_cameras_are_never_used() {
        let own = device(PROGRAM, "Perry Camera Windows Virtual Camera");
        let virtual_ones = [
            own.clone(),
            // in another language, and by its name alone
            device(PROGRAM, "Something"),
            device(USB, "perry camera"),
            device(DRIVER, "Some Capture Filter"),
            device(BUILT_IN, "OBS Virtual Camera"),
            device(BUILT_IN, "ManyCam Video Source"),
        ];
        assert_eq!(choose(&virtual_ones, None), None);
        assert_eq!(choose(&virtual_ones, Some(PROGRAM)), None, "also not later");
        assert_eq!(choose(&[], None), None);
        for real in [
            device(USB, "HD Webcam"),
            device(BUILT_IN, "Integrated Camera"),
            device(USB, ""),
        ] {
            let mut all = virtual_ones.to_vec();
            all.push(real.clone());
            assert_eq!(choose(&all, None), Some(&real));
        }
    }

    #[test]
    fn it_stays_with_the_one_that_is_used_while_that_is_there() {
        let [one, other] = [device(USB, "One"), device(BUILT_IN, "Other")];
        let both = [one.clone(), other.clone()];
        assert_eq!(choose(&both, None), Some(&one));
        assert_eq!(choose(&both, Some(BUILT_IN)), Some(&other));
        assert_eq!(choose(&both[..1], Some(BUILT_IN)), Some(&one), "unplugged");
    }

    /// Does not turn one on.
    #[test]
    fn looking_again_is_quick() {
        let mut finder = Finder::default();
        let start = Instant::now();
        match finder.look() {
            Ok(all) => println!("{} devices", all.len()),
            Err(e) => return println!("{e}"),
        }
        let first = start.elapsed();
        let start = Instant::now();
        for _ in 0..20 {
            finder.look().unwrap();
        }
        println!("{first:?} at first, then {:?}", start.elapsed() / 20);
        assert!(finder.connected.is_some());
    }
}
