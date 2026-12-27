//! Caps Lock, also where an app such as Hyperkey has turned it into another key.
//!
//! Such apps have the system report another key, for example the left Command key, and act on
//! that one. The peer would get a key that was never pressed. So the keyboard itself is asked
//! whether its Caps Lock is down. What was chosen in the system settings (modifier keys) is
//! left as it is: that is a choice about the keyboard, not about this Mac.

use super::XMods;
use core_foundation::{
    array::{CFArray, CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef},
    base::{CFIndex, CFType, CFTypeRef, TCFType, kCFAllocatorDefault},
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    runloop::{CFRunLoop, CFRunLoopRef, kCFRunLoopCommonModes},
    set::{CFSetGetCount, CFSetGetValues, CFSetRef},
    string::{CFString, CFStringRef},
};
use libc::c_void;
use std::ptr;

/// the key code of macOS
pub const CAPS_LOCK: i64 = 57;

const KEYBOARD_PAGE: i32 = 7;
const CAPS_LOCK_USAGE: i32 = 0x39;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    /// the key that it says
    Itself,
    /// Caps Lock was pressed
    CapsLock,
    /// belongs to a press of Caps Lock that was already reported
    Nothing,
}

#[derive(Default)]
pub struct CapsLock {
    keyboards: Option<Keyboards>,
    was_down: bool,
    /// the key that stands for Caps Lock, until it is released
    held: Option<i64>,
    /// the modifiers that came with it
    pub extra: XMods,
}

impl CapsLock {
    /// Has to be called on the thread of the event tap.
    pub fn new() -> Self {
        Self {
            keyboards: Keyboards::open(),
            ..Default::default()
        }
    }

    /// `pressed`: whether the event says that `key` went down
    pub fn meaning(&mut self, key: i64, pressed: bool) -> Meaning {
        let is_down = self.keyboards.as_mut().is_some_and(Keyboards::is_down);
        self.decide(key, pressed, is_down, is_remapped)
    }

    fn decide(
        &mut self,
        key: i64,
        pressed: bool,
        is_down: bool,
        is_remapped: impl FnOnce() -> bool,
    ) -> Meaning {
        let is_new = is_down && !self.was_down;
        self.was_down = is_down;
        if key == CAPS_LOCK {
            self.let_go();
            return Meaning::CapsLock;
        }
        if self.held == Some(key) {
            if is_down && !is_new {
                return Meaning::Nothing;
            }
            self.let_go();
            if !pressed {
                return Meaning::Nothing;
            }
        }
        if is_new && pressed && is_remapped() {
            self.held = Some(key);
            return Meaning::CapsLock;
        }
        Meaning::Itself
    }

    fn let_go(&mut self) {
        self.held = None;
        self.extra = XMods::empty();
    }

    /// whether another key stands for Caps Lock at the moment
    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }
}

/// The keyboards of this Mac, for reading only.
struct Keyboards {
    manager: IOHIDManagerRef,
    /// the ones that `keys` is from
    connected: Option<CFType>,
    /// The Caps Lock of each. Finding them takes too long to do it for every key.
    keys: Vec<(IOHIDDeviceRef, CFArray)>,
}

// SAFETY: It is made, used and dropped with the event tap, on the thread of that.
unsafe impl Send for Keyboards {}

impl Keyboards {
    fn open() -> Option<Self> {
        let matching = CFDictionary::from_CFType_pairs(&[
            (
                CFString::from_static_string("DeviceUsagePage"),
                CFNumber::from(1),
            ),
            (
                CFString::from_static_string("DeviceUsage"),
                CFNumber::from(6),
            ),
        ]);
        // SAFETY: The manager is released once, by `drop`. `matching` is retained by it.
        unsafe {
            // otherwise the system would ask the user
            if IOHIDCheckAccess(LISTEN) != GRANTED {
                return None;
            }
            let manager = IOHIDManagerCreate(kCFAllocatorDefault, 0);
            if manager.is_null() {
                return None;
            }
            let this = Self {
                manager,
                connected: None,
                keys: Vec::new(),
            };
            IOHIDManagerSetDeviceMatching(manager, matching.as_concrete_TypeRef());
            // for keyboards that are connected later
            IOHIDManagerScheduleWithRunLoop(
                manager,
                CFRunLoop::get_current().as_concrete_TypeRef(),
                kCFRunLoopCommonModes,
            );
            let result = IOHIDManagerOpen(manager, 0);
            if result != 0 {
                log::warn!("cannot ask the keyboards for Caps Lock: {result:#x}");
                return None;
            }
            Some(this)
        }
    }

    /// whether Caps Lock is down on any of them
    fn is_down(&mut self) -> bool {
        self.find();
        self.keys.iter().any(|(device, elements)| {
            elements.iter().any(|element| {
                let mut value = ptr::null();
                // SAFETY: `connected` keeps the device alive, and the array the element. The
                // value belongs to the element, and is only read where the call succeeded.
                unsafe {
                    IOHIDDeviceGetValue(*device, *element, &mut value) == 0
                        && !value.is_null()
                        && IOHIDValueGetIntegerValue(value) != 0
                }
            })
        })
    }

    /// look for Caps Lock again if other keyboards are connected than before
    fn find(&mut self) {
        // SAFETY: What `Copy` returns is owned and released by the wrappers.
        unsafe {
            let devices = IOHIDManagerCopyDevices(self.manager);
            if devices.is_null() {
                self.keys.clear();
                self.connected = None;
                return;
            }
            let connected = CFType::wrap_under_create_rule(devices as CFTypeRef);
            if self.connected.as_ref() == Some(&connected) {
                return;
            }
            let matching = CFDictionary::from_CFType_pairs(&[
                (
                    CFString::from_static_string("UsagePage"),
                    CFNumber::from(KEYBOARD_PAGE),
                ),
                (
                    CFString::from_static_string("Usage"),
                    CFNumber::from(CAPS_LOCK_USAGE),
                ),
            ]);
            let mut list = vec![ptr::null(); CFSetGetCount(devices) as usize];
            CFSetGetValues(devices, list.as_mut_ptr());
            self.keys = list
                .into_iter()
                .filter_map(|device| {
                    let elements =
                        IOHIDDeviceCopyMatchingElements(device, matching.as_concrete_TypeRef(), 0);
                    (!elements.is_null())
                        .then(|| (device, CFArray::wrap_under_create_rule(elements)))
                })
                .collect();
            self.connected = Some(connected);
        }
    }
}

impl Drop for Keyboards {
    fn drop(&mut self) {
        // SAFETY: see `open`; releasing it closes the keyboards and leaves the run loop.
        unsafe { core_foundation::base::CFRelease(self.manager) };
    }
}

/// Whether an app has turned Caps Lock into another key. Takes about a millisecond.
fn is_remapped() -> bool {
    // SAFETY: What `Copy` and `Create` return is owned and released by the wrappers.
    unsafe {
        let client = IOHIDEventSystemClientCreateSimpleClient(kCFAllocatorDefault);
        if client.is_null() {
            return false;
        }
        let _owned = CFType::wrap_under_create_rule(client);
        let services = IOHIDEventSystemClientCopyServices(client);
        if services.is_null() {
            return false;
        }
        let _owned = CFType::wrap_under_create_rule(services as CFTypeRef);
        let key = CFString::from_static_string("UserKeyMapping");
        (0..CFArrayGetCount(services)).any(|i| {
            let service = CFArrayGetValueAtIndex(services, i);
            if IOHIDServiceClientConformsTo(service, 1, 6) == 0 {
                return false;
            }
            let mapping = IOHIDServiceClientCopyProperty(service, key.as_concrete_TypeRef());
            if mapping.is_null() {
                return false;
            }
            CFType::wrap_under_create_rule(mapping)
                .downcast::<CFArray>()
                .is_some_and(|mapping| remaps_caps_lock(&mapping))
        })
    }
}

/// `mapping`: as `hidutil property --set` takes it
fn remaps_caps_lock(mapping: &CFArray) -> bool {
    let usage = |pair: &CFDictionary<CFString, CFType>, key: &'static str| {
        pair.find(CFString::from_static_string(key))
            .and_then(|usage| usage.downcast::<CFNumber>())
            .and_then(|usage| usage.to_i64())
    };
    const CAPS_LOCK: i64 = (KEYBOARD_PAGE as i64) << 32 | CAPS_LOCK_USAGE as i64;
    mapping.iter().any(|pair| {
        // SAFETY: The array holds objects, and their type is checked.
        let pair = unsafe { CFType::wrap_under_get_rule(*pair) };
        let Some(pair) = pair.downcast::<CFDictionary>() else {
            return false;
        };
        // SAFETY: the keys of properties are strings, and their values are objects
        let pair = unsafe { CFDictionary::wrap_under_get_rule(pair.as_concrete_TypeRef()) };
        usage(&pair, "HIDKeyboardModifierMappingSrc") == Some(CAPS_LOCK)
            && usage(&pair, "HIDKeyboardModifierMappingDst").is_some_and(|to| to != CAPS_LOCK)
    })
}

type IOHIDManagerRef = CFTypeRef;
type IOHIDDeviceRef = *const c_void;
type IOHIDElementRef = *const c_void;
type IOHIDValueRef = *const c_void;

const LISTEN: u32 = 1;
const GRANTED: u32 = 0;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDCheckAccess(request: u32) -> u32;
    fn IOHIDManagerCreate(allocator: *const c_void, options: u32) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
    fn IOHIDManagerScheduleWithRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        mode: CFStringRef,
    );
    fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: u32) -> i32;
    fn IOHIDManagerCopyDevices(manager: IOHIDManagerRef) -> CFSetRef;
    fn IOHIDDeviceCopyMatchingElements(
        device: IOHIDDeviceRef,
        matching: CFDictionaryRef,
        options: u32,
    ) -> CFArrayRef;
    fn IOHIDDeviceGetValue(
        device: IOHIDDeviceRef,
        element: IOHIDElementRef,
        value: *mut IOHIDValueRef,
    ) -> i32;
    fn IOHIDValueGetIntegerValue(value: IOHIDValueRef) -> CFIndex;
    fn IOHIDEventSystemClientCreateSimpleClient(allocator: *const c_void) -> CFTypeRef;
    fn IOHIDEventSystemClientCopyServices(client: CFTypeRef) -> CFArrayRef;
    fn IOHIDServiceClientConformsTo(service: *const c_void, page: u32, usage: u32) -> u8;
    fn IOHIDServiceClientCopyProperty(service: *const c_void, key: CFStringRef) -> CFTypeRef;
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: i64 = 55;
    const A: i64 = 0;

    fn yes() -> bool {
        true
    }

    fn no() -> bool {
        false
    }

    fn not_asked() -> bool {
        panic!("takes too long to ask for every key")
    }

    #[test]
    fn a_key_that_stands_for_caps_lock_is_caps_lock() {
        let mut caps = CapsLock::default();
        for _ in 0..2 {
            assert_eq!(caps.decide(COMMAND, true, true, yes), Meaning::CapsLock);
            assert!(caps.is_held());
            // letters that are typed meanwhile, and a repetition
            assert_eq!(caps.decide(A, true, true, not_asked), Meaning::Itself);
            assert_eq!(
                caps.decide(COMMAND, true, true, not_asked),
                Meaning::Nothing
            );
            assert_eq!(
                caps.decide(COMMAND, false, false, not_asked),
                Meaning::Nothing
            );
            assert!(!caps.is_held());
        }
    }

    #[test]
    fn the_same_key_itself_is_left_alone() {
        let mut caps = CapsLock::default();
        assert_eq!(
            caps.decide(COMMAND, true, false, not_asked),
            Meaning::Itself
        );
        assert_eq!(
            caps.decide(COMMAND, false, false, not_asked),
            Meaning::Itself
        );
    }

    #[test]
    fn the_choice_in_the_system_settings_is_left_alone() {
        let mut caps = CapsLock::default();
        assert_eq!(caps.decide(COMMAND, true, true, no), Meaning::Itself);
        assert_eq!(
            caps.decide(COMMAND, false, false, not_asked),
            Meaning::Itself
        );
    }

    #[test]
    fn a_release_that_was_missed_does_not_swallow_the_next_press() {
        let mut caps = CapsLock::default();
        assert_eq!(caps.decide(COMMAND, true, true, yes), Meaning::CapsLock);
        // let go on this Mac, after the pointer came back
        assert_eq!(
            caps.decide(COMMAND, true, false, not_asked),
            Meaning::Itself
        );
        assert_eq!(
            caps.decide(COMMAND, false, false, not_asked),
            Meaning::Itself
        );
    }

    /// `cargo test -p input-capture caps_lock_of_this_mac -- --ignored --nocapture`
    #[test]
    #[ignore = "asks the keyboards of this Mac"]
    fn caps_lock_of_this_mac() {
        let mut caps = CapsLock::new();
        let keyboards = caps.keyboards.as_mut().expect("no access");
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let is_down = keyboards.is_down();
            println!("down: {is_down}, took {:?}", start.elapsed());
        }
        let start = std::time::Instant::now();
        println!("remapped: {}, took {:?}", is_remapped(), start.elapsed());
    }

    #[test]
    fn a_mapping_of_another_app_is_read() {
        let mapping = |from: i64, to: i64| {
            let pair = CFDictionary::from_CFType_pairs(&[
                (
                    CFString::from_static_string("HIDKeyboardModifierMappingSrc"),
                    CFNumber::from(from),
                ),
                (
                    CFString::from_static_string("HIDKeyboardModifierMappingDst"),
                    CFNumber::from(to),
                ),
            ]);
            CFArray::from_CFTypes(&[pair]).into_untyped()
        };
        assert!(remaps_caps_lock(&mapping(0x7_0000_0039, 0x7_0000_00e3)));
        assert!(!remaps_caps_lock(&mapping(0x7_0000_0039, 0x7_0000_0039)));
        assert!(!remaps_caps_lock(&mapping(0x7_0000_00e3, 0x7_0000_0039)));
    }
}
