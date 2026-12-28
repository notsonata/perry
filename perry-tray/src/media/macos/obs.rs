//! The virtual camera that OBS installs. macOS allows virtual cameras only as extensions of
//! programs whose maker has a paid account at Apple, so this one is used until Perry has its own.
//! OBS does not have to run for it, and must not: both would write into the same camera.

use std::{
    ffi::c_void,
    process::Command,
    time::{Duration, Instant},
};

use perry_tray::control::VirtualCamera;

use super::cmio;

/// from the `Info.plist` of the extension; the same for every version of OBS
pub const CAMERA: &str = "7626645E-4425-469E-9D8B-97E0FA59AC75";
const EXTENSION: &str = "com.obsproject.obs-studio.mac-camera-extension";
const PROGRAM: &str = "/OBS.app/Contents/MacOS/OBS";

const DOWNLOAD: &str = "https://obsproject.com/download";
/// Login Items & Extensions, and there the camera extensions. It is not documented; both parts
/// are in the settings of macOS 27. An unknown extension point opens the page itself.
const SETTINGS: &str = "x-apple.systempreferences:com.apple.ExtensionsPreferences?\
                        extensionPointIdentifier=com.apple.system_extension.cmio.extension-point";

/// how long what the list of extensions says is believed
const BELIEVED: Duration = Duration::from_secs(15);

pub fn is_its_camera(id: &str) -> bool {
    id.eq_ignore_ascii_case(CAMERA)
}

/// what programs here can choose now
pub fn virtual_camera() -> VirtualCamera {
    Looking::default().look()
}

/// for looking again and again: asks the system for the list of extensions only now and then
#[derive(Default)]
pub struct Looking {
    listed: Option<(Instant, VirtualCamera)>,
}

impl Looking {
    pub fn look(&mut self) -> VirtualCamera {
        self.look_at(Instant::now(), cmio::find(CAMERA).is_ok(), list)
    }

    fn look_at(
        &mut self,
        now: Instant,
        is_there: bool,
        list: impl FnOnce() -> String,
    ) -> VirtualCamera {
        if is_there {
            self.listed = None;
            return VirtualCamera::Obs;
        }
        let known = self.listed.filter(|(at, _)| now - *at < BELIEVED);
        let (_, state) = *self
            .listed
            .insert(known.unwrap_or_else(|| (now, state(&list()))));
        state
    }
}

/// needs no permission, and takes about 10 ms
fn list() -> String {
    let listed = Command::new("/usr/bin/systemextensionsctl")
        .arg("list")
        .output();
    match listed {
        Ok(listed) => String::from_utf8_lossy(&listed.stdout).into_owned(),
        Err(e) => {
            log::warn!("cannot list the extensions of the system: {e}");
            String::new()
        }
    }
}

/// If the camera is not there. Each extension has a line that ends with its state.
fn state(listed: &str) -> VirtualCamera {
    let is_installed = |line: &str| {
        // `[terminated waiting to uninstall on reboot]`: it was removed
        line.split_whitespace().any(|word| word == EXTENSION) && line.contains("[activated ")
    };
    match listed.lines().any(is_installed) {
        // or it is allowed and does not run; where it is allowed is the place to look then, too
        true => VirtualCamera::NotAllowed,
        false => VirtualCamera::Missing,
    }
}

/// what to open so that programs can choose it
fn page(state: VirtualCamera) -> Option<&'static str> {
    match state {
        VirtualCamera::Missing => Some(DOWNLOAD),
        VirtualCamera::NotAllowed => Some(SETTINGS),
        _ => None,
    }
}

/// Opens the page where the user gets it, or allows it.
pub fn change(install: bool) -> Result<(), String> {
    if !install {
        return Err("the virtual camera belongs to OBS and is removed with it".to_owned());
    }
    let Some(page) = page(virtual_camera()) else {
        return Ok(());
    };
    let opened = Command::new("/usr/bin/open").arg(page).status();
    match opened {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("cannot open {page}: {status}")),
        Err(e) => Err(format!("cannot open {page}: {e}")),
    }
}

/// Whether OBS runs, which may write into the camera, too.
pub fn is_running() -> bool {
    // SAFETY: without a buffer it only counts
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // some may start meanwhile
    let mut processes = vec![0i32; usize::try_from(count).unwrap_or(0) + 64];
    let bytes = size_of_val(&processes[..]) as i32;
    // SAFETY: there is room for as many bytes
    let count = unsafe { libc::proc_listallpids(processes.as_mut_ptr().cast(), bytes) };
    processes.truncate(usize::try_from(count).unwrap_or(0));
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    processes.into_iter().any(|process| {
        let room = path.len() as u32;
        let to = path.as_mut_ptr().cast::<c_void>();
        // SAFETY: there is room for as many bytes
        let length = unsafe { libc::proc_pidpath(process, to, room) };
        path[..usize::try_from(length).unwrap_or(0)].ends_with(PROGRAM.as_bytes())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(state: &str) -> String {
        format!(
            "2 extension(s)\n--- com.apple.system_extension.network_extension (Go to …)\n\
             enabled\tactive\tteamID\tbundleID (version)\tname\t[state]\n\
             *\t*\tABCDE12345\tcom.example.network (1.0/1)\tExample\t[activated enabled]\n\
             --- com.apple.system_extension.cmio (Go to …)\n\
             \t*\t2MMRE5MTB8\t{EXTENSION} (32.1.1/1)\tOBS Virtual Camera\t[{state}]\n"
        )
    }

    #[test]
    fn the_list_tells_whether_it_waits_for_the_user() {
        use VirtualCamera::{Missing, NotAllowed};
        assert_eq!(state(&listed("activated waiting for user")), NotAllowed);
        assert_eq!(state(&listed("activated disabled")), NotAllowed);
        let removed = listed("terminated waiting to uninstall on reboot");
        assert_eq!(state(&removed), Missing);
        // an update leaves the old one there until the next start
        let updated = removed + &listed("activated waiting for user");
        assert_eq!(state(&updated), NotAllowed);
        assert_eq!(state(""), Missing);
        assert_eq!(state("0 extension(s)\n"), Missing);
        let other = listed("activated enabled").replace(EXTENSION, "com.example.camera");
        assert_eq!(state(&other), Missing);
    }

    #[test]
    fn the_list_is_only_asked_for_now_and_then() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut looking = Looking::default();
        let waiting = || listed("activated waiting for user");
        let never = || -> String { panic!("this is not needed") };
        assert_eq!(looking.look_at(at(0), true, never), VirtualCamera::Obs);
        let not_allowed = VirtualCamera::NotAllowed;
        assert_eq!(looking.look_at(at(2), false, waiting), not_allowed);
        assert_eq!(looking.look_at(at(16), false, never), not_allowed);
        assert_eq!(
            looking.look_at(at(17), false, String::new),
            VirtualCamera::Missing
        );
        assert_eq!(
            looking.look_at(at(18), false, never),
            VirtualCamera::Missing
        );
        // the camera itself is looked for each time
        assert_eq!(looking.look_at(at(19), true, never), VirtualCamera::Obs);
        assert_eq!(looking.look_at(at(20), false, waiting), not_allowed);
    }

    #[test]
    fn each_state_has_its_page() {
        assert_eq!(page(VirtualCamera::Missing), Some(DOWNLOAD));
        assert!(page(VirtualCamera::NotAllowed).unwrap().contains(".cmio."));
        assert_eq!(page(VirtualCamera::Obs), None);
        change(false).unwrap_err();
    }

    #[test]
    fn its_camera_is_known_by_its_id() {
        assert!(is_its_camera("7626645e-4425-469e-9d8b-97e0fa59ac75"));
        assert!(!is_its_camera("another one"));
    }

    #[test]
    #[ignore = "prints what is on this Mac"]
    fn what_is_here() {
        let start = Instant::now();
        println!("{:?} after {:?}", virtual_camera(), start.elapsed());
        let start = Instant::now();
        for _ in 0..10 {
            let _ = cmio::find(CAMERA);
        }
        println!("looking for the camera takes {:?}", start.elapsed() / 10);
        let start = Instant::now();
        println!("OBS runs: {} after {:?}", is_running(), start.elapsed());
    }
}
