//! The keys for media and volume (Perry): F7 to F12 of a Mac's keyboard. They are no key events
//! but "system defined" ones, a type that `core-graphics` does not have. Giving it to its
//! callback would not be a valid `CGEventType`, so there is a tap of our own for them.

use std::{
    collections::HashSet,
    ffi::c_void,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicPtr, Ordering},
    },
};

use core_foundation::{
    base::TCFType,
    mach_port::{CFMachPort, CFMachPortInvalidate, CFMachPortRef},
    runloop::{CFRunLoop, kCFRunLoopCommonModes},
};
use core_graphics::{event::CGEvent, sys::CGEventRef};
use foreign_types::ForeignType;
use input_event::{
    Event, KeyboardEvent,
    media::{self, Press},
};
use tokio::sync::{Mutex, mpsc::Sender};

use super::{CGEventTapEnable, InputCaptureState, is_emulated};
use crate::{CaptureEvent, Position};

const TAPS: [(u32, &str); 2] = [(0, "hid"), (1, "session")];
const HEAD_INSERT: u32 = 0;
/// it can take events out
const ACTIVE: u32 = 0;
const DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;

/// Decides who gets a key: whoever got the press also gets the release.
#[derive(Default)]
struct MediaKeys {
    /// what is down on the peer
    sent: HashSet<u32>,
}

/// what to do with an event
#[derive(Debug, PartialEq)]
struct Decision {
    /// key and state for the peer
    report: Option<(u32, u8)>,
    /// this Mac does not get it
    taken: bool,
}

impl MediaKeys {
    fn decide(&mut self, press: Press, captured: bool) -> Decision {
        let key = press.key as u32;
        let is_sent = self.sent.contains(&key);
        let (report, taken) = match (press.down, captured) {
            // the peer repeats by itself
            (true, _) if press.repeated => (None, is_sent),
            (true, true) => {
                self.sent.insert(key);
                (Some((key, 1)), true)
            }
            (true, false) => {
                self.sent.remove(&key);
                (None, false)
            }
            (false, _) => {
                self.sent.remove(&key);
                // without the capture, the peer has been told to release everything
                let report = is_sent && captured;
                (report.then_some((key, 0)), is_sent)
            }
        };
        Decision { report, taken }
    }
}

struct Shared {
    state: Arc<Mutex<InputCaptureState>>,
    event_tx: Sender<(Position, CaptureEvent)>,
    keys: std::sync::Mutex<MediaKeys>,
    /// to turn it on again
    port: AtomicPtr<c_void>,
}

/// Runs on the run loop of the thread that created it, and has to be dropped there.
pub(super) struct MediaKeyTap {
    port: CFMachPort,
    shared: *mut Shared,
}

impl MediaKeyTap {
    /// None if the system does not allow it. Everything else works without.
    pub(super) fn new(
        state: Arc<Mutex<InputCaptureState>>,
        event_tx: Sender<(Position, CaptureEvent)>,
    ) -> Option<Self> {
        let shared = Box::into_raw(Box::new(Shared {
            state,
            event_tx,
            keys: Default::default(),
            port: AtomicPtr::new(ptr::null_mut()),
        }));
        // Before other programs, if possible: some show the volume themselves and take the keys.
        let port = TAPS.into_iter().find_map(|(location, name)| {
            let mask = 1 << media::SYSTEM_DEFINED;
            // SAFETY: the callback has the right signature, and `shared` lives until the port
            // is invalid.
            let port = unsafe {
                CGEventTapCreate(location, HEAD_INSERT, ACTIVE, mask, callback, shared.cast())
            };
            (!port.is_null()).then(|| {
                log::debug!("media keys are read at the {name} tap");
                // SAFETY: the port was just created, and belongs to us
                unsafe { CFMachPort::wrap_under_create_rule(port) }
            })
        });
        let source = port
            .as_ref()
            .and_then(|port| port.create_runloop_source(0).ok());
        let (Some(port), Some(source)) = (port, source) else {
            log::warn!("the media keys stay with this Mac: no event tap for them");
            // SAFETY: no tap is on a run loop, so nothing uses it
            drop(unsafe { Box::from_raw(shared) });
            return None;
        };
        let raw = port.as_concrete_TypeRef().cast::<c_void>();
        // SAFETY: `shared` is alive, and the port is a tap
        unsafe {
            (*shared).port.store(raw, Ordering::Relaxed);
            CFRunLoop::get_current().add_source(&source, kCFRunLoopCommonModes);
            CGEventTapEnable(raw, true);
        }
        Some(Self { port, shared })
    }
}

impl Drop for MediaKeyTap {
    fn drop(&mut self) {
        // SAFETY: an invalid port calls nothing any more. The callback runs on this thread, so
        // it is not running now.
        unsafe {
            CFMachPortInvalidate(self.port.as_concrete_TypeRef());
            drop(Box::from_raw(self.shared));
        }
    }
}

/// what an event says, if it is about one of these keys
fn press_of(event: &CGEvent) -> Option<Press> {
    let is_key = event.get_integer_value_field(media::SUBTYPE_FIELD) == media::AUX_BUTTONS;
    let data1 = event.get_integer_value_field(media::DATA1_FIELD);
    is_key.then(|| media::from_mac(data1)).flatten()
}

unsafe extern "C" fn callback(
    _proxy: *const c_void,
    event_type: u32,
    event: CGEventRef,
    shared: *mut c_void,
) -> CGEventRef {
    // SAFETY: it is what the tap was created with, and lives longer than the tap
    let shared = unsafe { &*shared.cast::<Shared>() };
    if event_type == DISABLED_BY_TIMEOUT {
        // SAFETY: the port of this tap
        unsafe { CGEventTapEnable(shared.port.load(Ordering::Relaxed), true) };
        return event;
    }
    if event_type != media::SYSTEM_DEFINED || event.is_null() {
        return event;
    }
    // SAFETY: the event belongs to the caller, so it is not released here
    let cg_event = std::mem::ManuallyDrop::new(unsafe { CGEvent::from_ptr(event) });
    let Some(press) = press_of(&cg_event) else {
        return event;
    };
    let position = shared.state.blocking_lock().current_pos;
    // what another device presses is for this Mac, unless the pointer has gone on from here
    if position.is_none() && is_emulated(&cg_event) {
        return event;
    }
    let mut keys = shared.keys.lock().unwrap_or_else(|e| e.into_inner());
    let decision = keys.decide(press, position.is_some());
    if let (Some((key, state)), Some(position)) = (decision.report, position) {
        let event = Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state,
        });
        // an error means that the capture has ended
        let _ = (shared.event_tx).blocking_send((position, CaptureEvent::Input(event)));
    }
    if decision.taken {
        return ptr::null_mut();
    }
    event
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        location: u32,
        placement: u32,
        options: u32,
        events: u64,
        callback: unsafe extern "C" fn(*const c_void, u32, CGEventRef, *mut c_void) -> CGEventRef,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::scancode::Linux;

    const PLAY: u32 = Linux::KeyPlayPause as u32;

    fn press(down: bool, repeated: bool) -> Press {
        Press {
            key: Linux::KeyPlayPause,
            down,
            repeated,
        }
    }

    fn decision(report: Option<u8>, taken: bool) -> Decision {
        let report = report.map(|state| (PLAY, state));
        Decision { report, taken }
    }

    #[test]
    fn the_peer_gets_them_while_the_pointer_is_there() {
        let mut keys = MediaKeys::default();
        let (down, up) = (press(true, false), press(false, false));
        assert_eq!(keys.decide(down, false), decision(None, false));
        assert_eq!(keys.decide(up, false), decision(None, false));
        assert_eq!(keys.decide(down, true), decision(Some(1), true));
        let held = press(true, true);
        assert_eq!(keys.decide(held, true), decision(None, true));
        assert_eq!(keys.decide(up, true), decision(Some(0), true));
    }

    #[test]
    fn the_release_goes_where_the_press_went() {
        let (down, held, up) = (press(true, false), press(true, true), press(false, false));
        // held here while the pointer crosses
        let mut keys = MediaKeys::default();
        assert_eq!(keys.decide(down, false), decision(None, false));
        assert_eq!(keys.decide(held, true), decision(None, false));
        assert_eq!(keys.decide(up, true), decision(None, false));
        // and there, where everything is released when the pointer leaves
        assert_eq!(keys.decide(down, true), decision(Some(1), true));
        assert_eq!(keys.decide(held, false), decision(None, true));
        assert_eq!(keys.decide(up, false), decision(None, true));
        assert_eq!(keys.decide(up, false), decision(None, false));
    }
}
