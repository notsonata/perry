//! What macOS asks the user about. Without it, a recording is silent, and nothing says why.
//! For "System Audio Recording" there is no public way to ask, so if this one is gone, it is
//! just tried.

use std::{
    ffi::{CStr, c_void},
    ptr::{NonNull, null},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

use block2::RcBlock;
use objc2_core_foundation::{CFDictionary, CFString};

pub struct Permission {
    service: &'static str,
    /// where it is in System Settings
    place: &'static str,
    asked: AtomicBool,
}

pub static SOUND: Permission = Permission {
    service: "kTCCServiceAudioCapture",
    place: "Screen & System Audio Recording",
    asked: AtomicBool::new(false),
};
pub static MICROPHONE: Permission = Permission {
    service: "kTCCServiceMicrophone",
    place: "Microphone",
    asked: AtomicBool::new(false),
};
pub static CAMERA: Permission = Permission {
    service: "kTCCServiceCamera",
    place: "Camera",
    asked: AtomicBool::new(false),
};

const GRANTED: isize = 0;
const NOT_ASKED: isize = 2;

type Preflight = unsafe extern "C" fn(*const CFString, *const CFDictionary) -> isize;
type Request =
    unsafe extern "C" fn(*const CFString, *const CFDictionary, *const block2::Block<dyn Fn(u8)>);

fn find(name: &CStr) -> Option<NonNull<c_void>> {
    let library = c"/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC";
    // SAFETY: plain calls; the library stays loaded
    unsafe {
        let library = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY);
        if library.is_null() {
            return None;
        }
        NonNull::new(libc::dlsym(library, name.as_ptr()))
    }
}

impl Permission {
    /// asks the user, if nobody has yet
    pub fn check(&self) -> Result<(), String> {
        let Some(preflight) = find(c"TCCAccessPreflight") else {
            return Ok(());
        };
        // SAFETY: this is its type since it exists
        let preflight: Preflight = unsafe { std::mem::transmute(preflight) };
        let service = CFString::from_str(self.service);
        // SAFETY: the text is there for the call
        let state = unsafe { preflight(&*service, null()) };
        if state == GRANTED {
            return Ok(());
        }
        if state == NOT_ASKED {
            self.ask(&service);
        }
        Err(format!(
            "macOS does not allow it yet. Turn Perry on in System Settings, under Privacy & \
             Security, {}",
            self.place
        ))
    }

    /// once; the answer is found by `check`
    fn ask(&self, service: &CFString) {
        if self.asked.swap(true, Relaxed) {
            return;
        }
        let Some(request) = find(c"TCCAccessRequest") else {
            return;
        };
        let place = self.place;
        log::info!("asking for permission: {place}");
        let answered = RcBlock::new(move |granted: u8| {
            log::info!("permission for {place}: {}", granted != 0);
        });
        // SAFETY: this is its type since it exists; it keeps a copy of the block
        unsafe {
            let request: Request = std::mem::transmute(request);
            request(service, null(), &*answered);
        }
    }
}
