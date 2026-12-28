use crate::scroll_accumulator::Scroll120Accumulator;

use super::{Emulation, EmulationHandle, error::EmulationError};
use crate::pointer_track::{Buttons, Held, Point, Pointer, Screen, Step};
use async_trait::async_trait;
use bitflags::bitflags;
use core_foundation::{base::TCFType, string::CFString};
use core_foundation_sys::preferences::{
    CFPreferencesGetAppBooleanValue, kCFPreferencesAnyApplication,
};
use core_graphics::base::CGFloat;
use core_graphics::display::{
    CGDirectDisplayID, CGDisplay, CGDisplayBounds, CGGetDisplaysWithRect, CGPoint, CGRect, CGSize,
};
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton, EventField,
    ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceRef, CGEventSourceStateID};
use core_graphics::sys::CGEventRef;
use foreign_types::ForeignType;
use input_event::{
    BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, KeyboardEvent, PointerEvent,
    media, scancode,
};
use keycode::{KeyMap, KeyMapping};
use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::{sync::Notify, task::JoinHandle};

use super::error::MacOSEmulationCreationError;

const DEFAULT_REPEAT_DELAY: Duration = Duration::from_millis(500);
const DEFAULT_REPEAT_INTERVAL: Duration = Duration::from_millis(32);

/// lines scrolled per wheel detent (120 units)
const LINES_PER_STEP: i32 = 3;

pub(crate) struct MacOSEmulation {
    /// global event source for all events
    event_source: CGEventSource,
    /// task handle for key repeats
    repeat_task: Option<JoinHandle<()>>,
    /// where the pointer is, also while posted movement is still on its way
    pointer: Pointer,
    /// the mouse buttons that are down (by evdev button code) and the counting of clicks
    buttons: Buttons,
    /// current modifier state
    modifier_state: Rc<Cell<XMods>>,
    /// notify to cancel key repeats
    notify_repeat_task: Arc<Notify>,
    /// cached key for `natural_scroll_enabled`
    natural_scroll_key: CFString,
    /// accumulates high-resolution scroll into whole lines
    scroll_accumulator: Scroll120Accumulator,
    /// the media keys that are down: a keyboard on Windows repeats their presses
    media_keys: HashSet<u32>,
}

/// how a key is posted
#[derive(Clone, Copy)]
enum Code {
    Key(CGKeyCode),
    /// for media or volume
    Media(scancode::Linux),
}

fn post(event_source: CGEventSource, code: Code, state: u8, modifiers: XMods, repeated: bool) {
    match code {
        Code::Key(key) => key_event(event_source, key, state, modifiers),
        Code::Media(key) => match media_event(event_source, key, state != 0, repeated) {
            Some(event) => event.post(CGEventTapLocation::HID),
            None => log::warn!("unable to create a media key event"),
        },
    }
}

/// These keys are no key events on a Mac, but events of a type that `core-graphics` lacks.
fn media_event(
    event_source: CGEventSource,
    key: scancode::Linux,
    down: bool,
    repeated: bool,
) -> Option<CGEvent> {
    let (data1, flags) = media::to_mac(key, down, repeated)?;
    let event = CGEvent::new(event_source).ok()?;
    // SAFETY: the event is valid, and the type is one of the system
    unsafe { CGEventSetType(event.as_ptr(), media::SYSTEM_DEFINED) };
    event.set_flags(CGEventFlags::from_bits_retain(flags));
    event.set_integer_value_field(media::SUBTYPE_FIELD, media::AUX_BUTTONS);
    event.set_integer_value_field(media::DATA1_FIELD, data1);
    event.set_integer_value_field(media::DATA2_FIELD, -1);
    Some(event)
}

/// Maps an evdev button code to the CGEventType used for drag events.
fn drag_event_type(button: u32) -> CGEventType {
    match button {
        BTN_LEFT => CGEventType::LeftMouseDragged,
        BTN_RIGHT => CGEventType::RightMouseDragged,
        // middle, back, forward, and any other button all use OtherMouseDragged
        _ => CGEventType::OtherMouseDragged,
    }
}

/// Create an event of the pointer. `held` is the button that is pressed, released or dragged
/// with: without its number every other button than left and right would be the left one, and
/// without the clicks a double click and drag would not select by word.
fn mouse_event(
    event_source: &CGEventSource,
    event_type: CGEventType,
    (x, y): Point,
    held: Option<Held>,
) -> Option<CGEvent> {
    let (mouse_button, extra_button) = match held.map(|held| held.button) {
        None | Some(BTN_LEFT) => (CGMouseButton::Left, None),
        Some(BTN_RIGHT) => (CGMouseButton::Right, None),
        Some(BTN_BACK) => (CGMouseButton::Center, Some(3)),
        Some(BTN_FORWARD) => (CGMouseButton::Center, Some(4)),
        Some(_) => (CGMouseButton::Center, None),
    };
    let location = CGPoint::new(x, y);
    let Ok(event) =
        CGEvent::new_mouse_event(event_source.clone(), event_type, location, mouse_button)
    else {
        log::warn!("mouse event creation failed!");
        return None;
    };
    if let Some(number) = extra_button {
        event.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, number);
    }
    if let Some(Held { clicks, .. }) = held {
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, clicks);
    }
    Some(event)
}

/// An event for movement, with a button down or without.
fn motion_event(event_source: &CGEventSource, step: Step, held: Option<Held>) -> Option<CGEvent> {
    let event_type = held.map_or(CGEventType::MouseMoved, |held| drag_event_type(held.button));
    let event = mouse_event(event_source, event_type, step.to, held)?;
    let (dx, dy) = step.delta;
    event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, dx.into());
    event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, dy.into());
    Some(event)
}

/// The displays and the pointer of this Mac.
struct System<'a>(&'a CGEventSource);

impl Screen for System<'_> {
    fn pointer(&self) -> Option<Point> {
        let location = CGEvent::new(self.0.clone()).ok()?.location();
        Some((location.x, location.y))
    }

    fn moved(&self, (x, y): Point, dx: f64, dy: f64) -> Point {
        clamp_to_screen_space(x, y, dx, dy)
    }
}

/// Keep this Mac's own keyboard and trackpad alive while it is controlled. A new source permits
/// no local events for 0.25 s after each event posted with it, nor during a drag. The setting
/// belongs to this source, so what the capture sets on its own has no effect here.
///
/// During a drag the trackpad stays muted, so that a resting hand does not disturb it, unless
/// it is the user's own hand that drags (`during_drag`).
fn permit_local_events(event_source: &CGEventSource, during_drag: bool) {
    const MOUSE: u32 = 1;
    const KEYBOARD: u32 = 2;
    const SYSTEM_DEFINED: u32 = 4;
    const SUPPRESSION_INTERVAL: u32 = 0;
    const REMOTE_MOUSE_DRAG: u32 = 1;
    let source: *const CGEventSourceRef = &**event_source;
    for (state, filter) in [
        (SUPPRESSION_INTERVAL, MOUSE | KEYBOARD | SYSTEM_DEFINED),
        (
            REMOTE_MOUSE_DRAG,
            KEYBOARD | SYSTEM_DEFINED | if during_drag { MOUSE } else { 0 },
        ),
    ] {
        // SAFETY: `event_source` is valid for the call, the other two are plain numbers.
        unsafe {
            CGEventSourceSetLocalEventsFilterDuringSuppressionState(source.cast(), filter, state)
        };
    }
}

/// Whether "Natural Scrolling" (`com.apple.swipescrolldirection`) is on. Real HID devices get
/// this applied before their CGEvent exists; synthetic events bypass it, so we replicate it here
/// to match what a real mouse would do on this Mac. See lan-mouse#481.
fn natural_scroll_enabled(key: &CFString) -> bool {
    let mut key_exists_and_valid = 0;
    let value = unsafe {
        CFPreferencesGetAppBooleanValue(
            key.as_concrete_TypeRef(),
            kCFPreferencesAnyApplication,
            &mut key_exists_and_valid,
        )
    };
    // default to enabled (macOS's factory default) if unset/invalid
    key_exists_and_valid == 0 || value != 0
}

unsafe impl Send for MacOSEmulation {}

impl MacOSEmulation {
    pub(crate) fn new() -> Result<Self, MacOSEmulationCreationError> {
        request_macos_emulation_permissions()?;

        let event_source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| MacOSEmulationCreationError::EventSourceCreation)?;
        permit_local_events(&event_source, false);
        Ok(Self {
            event_source,
            pointer: Pointer::default(),
            buttons: Buttons::default(),
            repeat_task: None,
            notify_repeat_task: Arc::new(Notify::new()),
            modifier_state: Rc::new(Cell::new(XMods::empty())),
            natural_scroll_key: CFString::new("com.apple.swipescrolldirection"),
            scroll_accumulator: Scroll120Accumulator::new(120 / LINES_PER_STEP),
            media_keys: HashSet::new(),
        })
    }

    async fn spawn_repeat_task(&mut self, key: Code) {
        // there can only be one repeating key and it's
        // always the last to be pressed
        self.cancel_repeat_task().await;
        // initial key event
        let modifiers = self.modifier_state.get();
        post(self.event_source.clone(), key, 1, modifiers, false);
        // repeat task
        let event_source = self.event_source.clone();
        let notify = self.notify_repeat_task.clone();
        let modifiers = self.modifier_state.clone();
        let repeat_task = tokio::task::spawn_local(async move {
            let stop = tokio::select! {
                _ = tokio::time::sleep(DEFAULT_REPEAT_DELAY) => false,
                _ = notify.notified() => true,
            };
            if !stop {
                loop {
                    post(event_source.clone(), key, 1, modifiers.get(), true);
                    tokio::select! {
                        _ = tokio::time::sleep(DEFAULT_REPEAT_INTERVAL) => {},
                        _ = notify.notified() => break,
                    }
                }
            }
            // Always release the key with the correct CGKeyCode, regardless of
            // whether the repeat loop ran. This matches @feschber's review
            // request: "still release the key repeat task but with the correct
            // code."
            //
            // Do NOT call update_modifiers here: `key` is a Mac CGKeyCode but
            // update_modifiers expects a Linux evdev scancode, and the two
            // codespaces collide (e.g. Mac LeftShift=56 == Linux KeyLeftAlt=56,
            // Mac Down=125 == Linux KeyLeftMeta=125), corrupting modifier
            // state for chords like Shift+Option+X or Cmd+Down. Modifier state
            // is owned by the main consume() loop, which already calls
            // update_modifiers with the correct Linux scancode on the real key
            // release event from the client.
            post(event_source.clone(), key, 0, modifiers.get(), false);
        });
        self.repeat_task = Some(repeat_task);
    }

    async fn media_key(&mut self, key: scancode::Linux, state: u8) {
        let is_down = state != 0;
        let changed = match is_down {
            true => self.media_keys.insert(key as u32),
            false => self.media_keys.remove(&(key as u32)),
        };
        if !changed {
            return;
        }
        if media::acts_once(key as u32) {
            self.cancel_repeat_task().await;
            let modifiers = self.modifier_state.get();
            let source = self.event_source.clone();
            post(source, Code::Media(key), state, modifiers, false);
        } else if is_down {
            self.spawn_repeat_task(Code::Media(key)).await;
        } else {
            // it releases the key
            self.cancel_repeat_task().await;
        }
    }

    async fn cancel_repeat_task(&mut self) {
        if let Some(task) = self.repeat_task.take() {
            self.notify_repeat_task.notify_waiters();
            let _ = task.await;
        }
    }
}

fn request_macos_emulation_permissions() -> Result<(), MacOSEmulationCreationError> {
    // Request both permissions up front so the user sees both TCC prompts
    // on the first launch. See the matching comment in input-capture/src/
    // macos.rs::request_macos_capture_permissions for the rationale.
    let accessibility = request_accessibility_permission();
    let input_control = request_input_control_permission();

    if !accessibility {
        return Err(MacOSEmulationCreationError::AccessibilityPermission);
    }
    if !input_control {
        return Err(MacOSEmulationCreationError::InputControlPermission);
    }
    Ok(())
}

fn request_accessibility_permission() -> bool {
    // Silent check. The GUI owns the one-time user-visible prompt at
    // startup (see lan_mouse_gtk::macos_privacy).
    unsafe { AXIsProcessTrusted() }
}

fn request_input_control_permission() -> bool {
    unsafe { CGPreflightPostEventAccess() }
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGEventSetType(event: CGEventRef, event_type: u32);
    fn CGEventSourceSetLocalEventsFilterDuringSuppressionState(
        source: *const c_void,
        filter: u32,
        state: u32,
    );
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

/// Mac virtual key codes for the four arrow keys.
const MAC_KEY_LEFT: u16 = 0x7B;
const MAC_KEY_RIGHT: u16 = 0x7C;
const MAC_KEY_DOWN: u16 = 0x7D;
const MAC_KEY_UP: u16 = 0x7E;

fn is_arrow_key(key: u16) -> bool {
    matches!(
        key,
        MAC_KEY_LEFT | MAC_KEY_RIGHT | MAC_KEY_DOWN | MAC_KEY_UP
    )
}

/// Mac virtual key codes for F1 through F20.
const MAC_FUNCTION_KEYS: [u16; 20] = [
    0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, // F1-F10
    0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A, // F11-F20
];

fn is_function_key(key: u16) -> bool {
    MAC_FUNCTION_KEYS.contains(&key)
}

fn key_event(event_source: CGEventSource, key: u16, state: u8, modifiers: XMods) {
    let event = match CGEvent::new_keyboard_event(event_source, key, state != 0) {
        Ok(e) => e,
        Err(_) => {
            log::warn!("unable to create key event");
            return;
        }
    };
    let mut flags = to_cgevent_flags(modifiers);
    // Hardware-generated arrow keys on macOS carry NumericPad + SecondaryFn.
    // CGEventTap-based hotkey matchers (e.g. tiling window managers) check
    // these flags to recognize navigation keys; without them synthesized
    // arrow chords fall through to the focused app.
    if is_arrow_key(key) {
        flags |= CGEventFlags::CGEventFlagNumericPad | CGEventFlags::CGEventFlagSecondaryFn;
    }
    // Hardware-generated F-keys carry SecondaryFn, and macOS stores F-key
    // shortcuts (System Settings > Keyboard Shortcuts) with that flag, so
    // without it e.g. a screenshot bound to F13 never fires.
    if is_function_key(key) {
        flags |= CGEventFlags::CGEventFlagSecondaryFn;
    }
    event.set_flags(flags);
    event.post(CGEventTapLocation::HID);
    log::trace!("key event: {key} {state}");
}

/// Posts a `FlagsChanged` event for a modifier key.
///
/// The event MUST carry the modifier's real virtual keycode. A bare
/// `CGEvent::new()` defaults to keycode 0 (`kVK_ANSI_A`), so every modifier
/// change arrived in apps as a phantom "A" key event — holding Ctrl registered
/// as Ctrl+A and shortcut recorders captured "A" (issue #450).
///
/// Carrying the real keycode also matters for consumers that track *physical*
/// modifier transitions through AppKit's `flagsChanged(with:)` rather than the
/// flags on the key-down event — notably Apple Virtualization.framework guest
/// views (`VZVirtualMachineView`), which derive guest modifier state from these
/// `FlagsChanged` events. The event is built as a key-down so it gets a valid
/// keycode; the type is then overridden to `FlagsChanged` and the *current*
/// modifier flags (already updated by the caller) describe the new state.
fn modifier_key_event(event_source: CGEventSource, key: u16, depressed: XMods) {
    let Ok(event) = CGEvent::new_keyboard_event(event_source, key, true) else {
        log::warn!("could not create modifier key event");
        return;
    };
    event.set_type(CGEventType::FlagsChanged);
    event.set_flags(modifier_flags_changed_flags(depressed));
    event.post(CGEventTapLocation::HID);
    log::trace!("modifier key event: {key} {depressed:?}");
}

/// Builds the flag set for a modifier `FlagsChanged` event.
///
/// Combines the device-INDEPENDENT modifier word (what ordinary AppKit apps
/// read) with the device-DEPENDENT low-word bits (IOKit `NX_DEVICE*KEYMASK` from
/// `IOKit/hidsystem/IOLLEvent.h`) that a real hardware keyboard sets.
///
/// This matters for Apple Virtualization.framework guest views
/// (`VZVirtualMachineView`, used by UTM's Apple backend, Parallels' macOS
/// guests, VirtualBuddy, etc.): they derive the guest's modifier state from the
/// `flagsChanged(with:)` responder method and read the device-dependent low
/// word, not the per-key flags. macOS does NOT synthesize the low-word bits for
/// posted (synthetic) events, so until we set them ourselves Cmd/Ctrl/Shift/Opt
/// chords reached the guest unmodified (Shift+2 → "2", Cmd+C did nothing).
///
/// Ordinary apps mask incoming events to the device-independent word
/// (`deviceIndependentFlagsMask`) and ignore these bits, so emitting them is
/// hardware-faithful and safe for every app — no VM/bundle-id detection is
/// required. See issue #450 and https://developer.apple.com/forums/thread/766014
fn modifier_flags_changed_flags(depressed: XMods) -> CGEventFlags {
    // Device-dependent left/right modifier bits (IOLLEvent.h). lan-mouse collapses
    // left and right modifiers into a single mask, so we emit the left-hand device
    // bit; AltGr (Mod5 / ISO_Level3_Shift) is physically the right Alt, so it maps
    // to the right Option bit.
    const NX_DEVICE_L_CTRL: u64 = 0x0000_0001;
    const NX_DEVICE_L_SHIFT: u64 = 0x0000_0002;
    const NX_DEVICE_L_CMD: u64 = 0x0000_0008;
    const NX_DEVICE_L_ALT: u64 = 0x0000_0020;
    const NX_DEVICE_R_ALT: u64 = 0x0000_0040;

    let mut device_bits: u64 = 0;
    if depressed.contains(XMods::ShiftMask) {
        device_bits |= NX_DEVICE_L_SHIFT;
    }
    if depressed.contains(XMods::ControlMask) {
        device_bits |= NX_DEVICE_L_CTRL;
    }
    if depressed.contains(XMods::Mod1Mask) {
        device_bits |= NX_DEVICE_L_ALT;
    }
    if depressed.contains(XMods::Mod5Mask) {
        device_bits |= NX_DEVICE_R_ALT;
    }
    if depressed.contains(XMods::Mod4Mask) {
        device_bits |= NX_DEVICE_L_CMD;
    }

    // CGEventFlagNonCoalesced is bit 8 (0x100), the marker a real hardware
    // FlagsChanged carries on both press and release; VZ expects it present.
    let flags = to_cgevent_flags(depressed) | CGEventFlags::CGEventFlagNonCoalesced;
    CGEventFlags::from_bits_retain(flags.bits() | device_bits)
}

fn get_display_at_point(x: CGFloat, y: CGFloat) -> Option<CGDirectDisplayID> {
    let mut displays: [CGDirectDisplayID; 16] = [0; 16];
    let mut display_count: u32 = 0;
    let rect = CGRect::new(&CGPoint::new(x, y), &CGSize::new(0.0, 0.0));

    let error = unsafe {
        CGGetDisplaysWithRect(
            rect,
            1,
            displays.as_mut_ptr(),
            &mut display_count as *mut u32,
        )
    };

    if error != 0 {
        log::warn!("error getting displays at point ({x}, {y}): {error}");
        return Option::None;
    }

    if display_count == 0 {
        log::debug!("no displays found at point ({x}, {y})");
        return Option::None;
    }

    displays.first().copied()
}

fn get_display_bounds(display: CGDirectDisplayID) -> (CGFloat, CGFloat, CGFloat, CGFloat) {
    unsafe {
        let bounds = CGDisplayBounds(display);
        let min_x = bounds.origin.x;
        let max_x = bounds.origin.x + bounds.size.width;
        let min_y = bounds.origin.y;
        let max_y = bounds.origin.y + bounds.size.height;
        (min_x as f64, min_y as f64, max_x as f64, max_y as f64)
    }
}

/// `CGDisplayBounds` returns an empty rect for displays that no longer exist.
fn is_empty((min_x, min_y, max_x, max_y): (CGFloat, CGFloat, CGFloat, CGFloat)) -> bool {
    max_x <= min_x || max_y <= min_y
}

/// Returns the active display closest to the given point.
/// Used when the cursor is not on any display, which can happen
/// after the display configuration changed (e.g. a display was removed).
fn get_nearest_display(x: CGFloat, y: CGFloat) -> Option<CGDirectDisplayID> {
    let displays = match CGDisplay::active_displays() {
        Ok(displays) => displays,
        Err(error) => {
            log::warn!("error getting active displays: {error}");
            return None;
        }
    };
    nearest_display(
        x,
        y,
        displays
            .into_iter()
            .map(|display| (display, get_display_bounds(display)))
            .filter(|(_, bounds)| !is_empty(*bounds)),
    )
}

/// Returns the display whose bounds `(min_x, min_y, max_x, max_y)` are closest
/// to the given point. `max_x` / `max_y` are exclusive.
fn nearest_display(
    x: CGFloat,
    y: CGFloat,
    displays: impl IntoIterator<Item = (CGDirectDisplayID, (CGFloat, CGFloat, CGFloat, CGFloat))>,
) -> Option<CGDirectDisplayID> {
    let distance_sq = |(min_x, min_y, max_x, max_y): (CGFloat, CGFloat, CGFloat, CGFloat)| {
        let dx: CGFloat = (min_x - x).max(x - (max_x - 1.)).max(0.);
        let dy: CGFloat = (min_y - y).max(y - (max_y - 1.)).max(0.);
        dx * dx + dy * dy
    };
    displays
        .into_iter()
        .min_by(|(_, a), (_, b)| distance_sq(*a).total_cmp(&distance_sq(*b)))
        .map(|(display, _)| display)
}

#[allow(clippy::too_many_arguments)]
fn clamp_point_to_bounds(
    current_x: CGFloat,
    current_y: CGFloat,
    new_x: CGFloat,
    new_y: CGFloat,
    min_x: CGFloat,
    min_y: CGFloat,
    max_x: CGFloat,
    max_y: CGFloat,
) -> (CGFloat, CGFloat) {
    let hi_x = max_x - 1.;
    let hi_y = max_y - 1.;
    // When a display disconnects or switches inputs mid-session, CoreGraphics can briefly
    // report 0x0 bounds (min = 0.0, max = 0.0 -> max - 1.0 = -1.0), which panics f64::clamp.
    if !min_x.is_finite()
        || !hi_x.is_finite()
        || !min_y.is_finite()
        || !hi_y.is_finite()
        || hi_x < min_x
        || hi_y < min_y
    {
        log::warn!(
            "ignoring invalid display bounds ({min_x}, {min_y})..({max_x}, {max_y}) while clamping"
        );
        return (current_x, current_y);
    }

    (new_x.clamp(min_x, hi_x), new_y.clamp(min_y, hi_y))
}

fn clamp_to_screen_space(
    current_x: CGFloat,
    current_y: CGFloat,
    dx: CGFloat,
    dy: CGFloat,
) -> (CGFloat, CGFloat) {
    // Check which display the mouse is currently on
    // Determine what the location of the mouse would be after applying the move
    // Get the display at the new location
    // If the point is not on a display
    //   Clamp the mouse to the current display
    // Else If the point is on a display
    //   Clamp the mouse to the new display
    let current_display = match get_display_at_point(current_x, current_y)
        .or_else(|| get_nearest_display(current_x, current_y))
    {
        Some(display) => display,
        None => {
            log::warn!("could not get current display!");
            return (current_x, current_y);
        }
    };

    let new_x = current_x + dx;
    let new_y = current_y + dy;

    let final_display = get_display_at_point(new_x, new_y).unwrap_or(current_display);
    let (min_x, min_y, max_x, max_y) = get_display_bounds(final_display);

    clamp_point_to_bounds(
        current_x, current_y, new_x, new_y, min_x, min_y, max_x, max_y,
    )
}

#[async_trait]
impl Emulation for MacOSEmulation {
    fn permit_own_mouse(&mut self, permit: bool) {
        permit_local_events(&self.event_source, permit);
    }

    async fn consume(
        &mut self,
        event: Event,
        _handle: EmulationHandle,
    ) -> Result<(), EmulationError> {
        log::trace!("{event:?}");
        match event {
            Event::Pointer(pointer_event) => {
                match pointer_event {
                    PointerEvent::Motion { time: _, dx, dy } => {
                        let screen = System(&self.event_source);
                        let Some(step) = self.pointer.step(&screen, Instant::now(), dx, dy) else {
                            log::warn!("could not get mouse location!");
                            return Ok(());
                        };
                        self.buttons.moved(step.to);
                        // If any button is held, this is a drag event for it;
                        // otherwise a normal mouse-moved event.
                        let held = self.buttons.dragging();
                        if let Some(event) = motion_event(&self.event_source, step, held) {
                            event.post(CGEventTapLocation::HID);
                        }
                    }
                    PointerEvent::Button {
                        time: _,
                        button,
                        state,
                    } => {
                        let event_type = match (button, state) {
                            (BTN_LEFT, 1) => CGEventType::LeftMouseDown,
                            (BTN_LEFT, 0) => CGEventType::LeftMouseUp,
                            (BTN_RIGHT, 1) => CGEventType::RightMouseDown,
                            (BTN_RIGHT, 0) => CGEventType::RightMouseUp,
                            (BTN_MIDDLE | BTN_BACK | BTN_FORWARD, 1) => CGEventType::OtherMouseDown,
                            (BTN_MIDDLE | BTN_BACK | BTN_FORWARD, 0) => CGEventType::OtherMouseUp,
                            _ => {
                                log::warn!("invalid button event: {button},{state}");
                                return Ok(());
                            }
                        };
                        // Not simply where the system says: it may be behind, and the event
                        // would pull the pointer (and what is dragged) back there.
                        let now = Instant::now();
                        let Some(location) = self.pointer.locate(&System(&self.event_source), now)
                        else {
                            log::warn!("could not get mouse location!");
                            return Ok(());
                        };
                        // back, forward, and middle are tracked independently
                        let clicks = match state {
                            1 => self.buttons.press(button, location, now),
                            _ => self.buttons.release(button),
                        };
                        let held = Some(Held { button, clicks });
                        if let Some(event) =
                            mouse_event(&self.event_source, event_type, location, held)
                        {
                            event.post(CGEventTapLocation::HID);
                        }
                    }
                    PointerEvent::Axis {
                        time: _,
                        axis,
                        value,
                    } => {
                        let value = if natural_scroll_enabled(&self.natural_scroll_key) {
                            -value as i32
                        } else {
                            value as i32
                        };
                        let (count, wheel1, wheel2, wheel3) = match axis {
                            0 => (1, value, 0, 0), // 0 = vertical => 1 scroll wheel device (y axis)
                            1 => (2, 0, value, 0), // 1 = horizontal => 2 scroll wheel devices (y, x) -> (0, x)
                            _ => {
                                log::warn!("invalid scroll event: {axis}, {value}");
                                return Ok(());
                            }
                        };
                        let event = match CGEvent::new_scroll_event(
                            self.event_source.clone(),
                            ScrollEventUnit::PIXEL,
                            count,
                            wheel1,
                            wheel2,
                            wheel3,
                        ) {
                            Ok(e) => e,
                            Err(()) => {
                                log::warn!("scroll event creation failed!");
                                return Ok(());
                            }
                        };
                        event.post(CGEventTapLocation::HID);
                    }
                    PointerEvent::AxisDiscrete120 { axis, value } => {
                        let value = if natural_scroll_enabled(&self.natural_scroll_key) {
                            value
                        } else {
                            -value
                        };
                        let lines = self.scroll_accumulator.accumulate(axis, value);
                        let (count, wheel1, wheel2, wheel3) = match axis {
                            0 => (1, lines, 0, 0), // 0 = vertical => 1 scroll wheel device (y axis)
                            1 => (2, 0, lines, 0), // 1 = horizontal => 2 scroll wheel devices (y, x) -> (0, x)
                            _ => {
                                log::warn!("invalid scroll event: {axis}, {value}");
                                return Ok(());
                            }
                        };
                        // no whole line yet => don't post an empty event
                        if lines != 0 {
                            let event = match CGEvent::new_scroll_event(
                                self.event_source.clone(),
                                ScrollEventUnit::LINE,
                                count,
                                wheel1,
                                wheel2,
                                wheel3,
                            ) {
                                Ok(e) => e,
                                Err(()) => {
                                    log::warn!("scroll event creation failed!");
                                    return Ok(());
                                }
                            };
                            event.post(CGEventTapLocation::HID);
                        }
                    }
                }

                // scrolling ends a series of clicks; moving does if it goes far enough
                if matches!(
                    pointer_event,
                    PointerEvent::Axis { .. } | PointerEvent::AxisDiscrete120 { .. }
                ) {
                    self.buttons.end_series();
                }
            }
            Event::Keyboard(keyboard_event) => match keyboard_event {
                KeyboardEvent::Key {
                    time: _,
                    key,
                    state,
                } => {
                    let media = scancode::Linux::try_from(key)
                        .ok()
                        .filter(|key| media::to_mac(*key, true, false).is_some());
                    if let Some(media) = media {
                        self.media_key(media, state).await;
                        return Ok(());
                    }
                    // Fallback table for Linux evdev keys that have no macOS CGKeyCode in
                    // the keycode crate's Chromium-derived table. F13/F14/F15 are the
                    // conventional macOS stand-ins for Print Screen / Scroll Lock / Pause,
                    // which do not exist on Apple keyboards.
                    let code: CGKeyCode = match scancode::Linux::try_from(key) {
                        Ok(scancode::Linux::KeySysRq) => 0x69,      // F13
                        Ok(scancode::Linux::KeyScrollLock) => 0x6B, // F14
                        Ok(scancode::Linux::KeyPause) => 0x71,      // F15
                        _ => match KeyMap::from_key_mapping(KeyMapping::Evdev(key as u16)) {
                            Ok(k) => k.mac as CGKeyCode,
                            Err(_) => {
                                log::warn!("unable to map key event");
                                return Ok(());
                            }
                        },
                    };
                    let is_modifier = update_modifiers(&self.modifier_state, key, state);
                    if is_modifier {
                        // Modifier keys are posted as FlagsChanged events carrying
                        // their real keycode (see modifier_key_event). They must NOT
                        // enter the key-repeat machinery: there is only one repeat
                        // slot, so pressing a second modifier would cancel the first
                        // modifier's repeat task and post a keyUp while it is still
                        // physically held, tearing chords apart (issue #450, #357).
                        modifier_key_event(
                            self.event_source.clone(),
                            code,
                            self.modifier_state.get(),
                        );
                    } else {
                        match state {
                            // pressed
                            1 => self.spawn_repeat_task(Code::Key(code)).await,
                            _ => self.cancel_repeat_task().await,
                        }
                    }
                }
                KeyboardEvent::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                } => {
                    // Only update internal modifier state here. The per-key handler
                    // above already posts a FlagsChanged event (with the real
                    // keycode) for each modifier Key event the client sends
                    // alongside this state update. Posting one here as well would
                    // duplicate it — and with the old bare CGEvent it injected a
                    // phantom keycode-0 ("A") key on every modifier change (#450).
                    set_modifiers(&self.modifier_state, depressed, latched, locked, group);
                }
            },
        }
        // FIXME
        Ok(())
    }

    async fn create(&mut self, _handle: EmulationHandle) {}

    async fn destroy(&mut self, _handle: EmulationHandle) {}

    async fn terminate(&mut self) {}
}

fn update_modifiers(modifiers: &Cell<XMods>, key: u32, state: u8) -> bool {
    if let Ok(key) = scancode::Linux::try_from(key) {
        // Caps Lock is a LOCKING modifier: a press toggles a persistent state
        // rather than being active only while physically held. Toggle on
        // key-down and ignore key-up, so the AlphaShift flag stays set on every
        // following keystroke until Caps Lock is pressed again. (A synthetic
        // CGEvent can't flip the hardware Caps Lock LED, but carrying the flag
        // produces the correct upper-case output — and, like real Caps Lock,
        // leaves the number-row symbols unshifted.)
        if matches!(key, scancode::Linux::KeyCapsLock) {
            if state == 1 {
                let mut mods = modifiers.get();
                mods.toggle(XMods::LockMask);
                modifiers.set(mods);
            }
            return true;
        }
        let mask = match key {
            scancode::Linux::KeyLeftShift | scancode::Linux::KeyRightShift => XMods::ShiftMask,
            scancode::Linux::KeyLeftCtrl | scancode::Linux::KeyRightCtrl => XMods::ControlMask,
            scancode::Linux::KeyLeftAlt | scancode::Linux::KeyRightAlt => XMods::Mod1Mask,
            scancode::Linux::KeyLeftMeta | scancode::Linux::KeyRightMeta => XMods::Mod4Mask,
            _ => XMods::empty(),
        };
        // unchanged
        if mask.is_empty() {
            return false;
        }
        let mut mods = modifiers.get();
        match state {
            1 => mods.insert(mask),
            _ => mods.remove(mask),
        }
        modifiers.set(mods);
        true
    } else {
        false
    }
}

fn set_modifiers(
    active_modifiers: &Cell<XMods>,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
) {
    let depressed = XMods::from_bits(depressed).unwrap_or_default();
    let _latched = XMods::from_bits(latched).unwrap_or_default();
    let locked = XMods::from_bits_truncate(locked);
    let _group = XMods::from_bits(group).unwrap_or_default();

    active_modifiers.replace(depressed | (locked & XMods::LockMask));
}

fn to_cgevent_flags(depressed: XMods) -> CGEventFlags {
    let mut flags = CGEventFlags::empty();
    if depressed.contains(XMods::ShiftMask) {
        flags |= CGEventFlags::CGEventFlagShift;
    }
    if depressed.contains(XMods::LockMask) {
        flags |= CGEventFlags::CGEventFlagAlphaShift;
    }
    if depressed.contains(XMods::ControlMask) {
        flags |= CGEventFlags::CGEventFlagControl;
    }
    // Mod1 is Alt. Mod5 is ISO_Level3_Shift (AltGr), which is how the Alt key is
    // reported on many xkb keymaps (including COSMIC's default) in the wholesale
    // Modifiers state events. Map both to Option so Alt/Option chords are not
    // silently dropped (issue #450).
    if depressed.contains(XMods::Mod1Mask) || depressed.contains(XMods::Mod5Mask) {
        flags |= CGEventFlags::CGEventFlagAlternate;
    }
    if depressed.contains(XMods::Mod4Mask) {
        flags |= CGEventFlags::CGEventFlagCommand;
    }
    flags
}

// From X11/X.h
bitflags! {
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
    struct XMods: u32 {
        const ShiftMask = (1<<0);
        const LockMask = (1<<1);
        const ControlMask = (1<<2);
        const Mod1Mask = (1<<3);
        const Mod2Mask = (1<<4);
        const Mod3Mask = (1<<5);
        const Mod4Mask = (1<<6);
        const Mod5Mask = (1<<7);
    }
}

#[cfg(test)]
mod tests {
    //! Events are created here but never posted.
    use super::*;

    fn source() -> CGEventSource {
        CGEventSource::new(CGEventSourceStateID::CombinedSessionState).unwrap()
    }

    fn step() -> Step {
        Step {
            to: (100.75, 50.25),
            delta: (3, -2),
        }
    }

    /// The fields are not documented, so AppKit has to read them as they were meant.
    #[test]
    fn media_keys_are_what_the_system_expects() {
        use objc2_app_kit::{NSEvent, NSEventType};
        use objc2_core_graphics::CGEvent as SystemEvent;

        for (key, down, repeated) in [
            (scancode::Linux::KeyPlayPause, true, false),
            (scancode::Linux::KeyVolumeUp, true, true),
            (scancode::Linux::KeyMute, false, false),
        ] {
            let event = media_event(source(), key, down, repeated).unwrap();
            // SAFETY: both are a `CGEventRef`
            let system: &SystemEvent = unsafe { &*event.as_ptr().cast() };
            let read = NSEvent::eventWithCGEvent(system).unwrap();
            assert_eq!(read.r#type(), NSEventType::SystemDefined);
            assert_eq!(i64::from(read.subtype().0), media::AUX_BUTTONS);
            let press = media::from_mac(read.data1() as i64).unwrap();
            assert_eq!(
                (press.key, press.down, press.repeated),
                (key, down, repeated)
            );
        }
        assert!(media_event(source(), scancode::Linux::KeyA, true, false).is_none());
    }

    #[test]
    fn drags_carry_their_button_and_click() {
        for (button, event_type, number) in [
            (BTN_LEFT, CGEventType::LeftMouseDragged, 0),
            (BTN_RIGHT, CGEventType::RightMouseDragged, 1),
            (BTN_MIDDLE, CGEventType::OtherMouseDragged, 2),
            (BTN_BACK, CGEventType::OtherMouseDragged, 3),
            (BTN_FORWARD, CGEventType::OtherMouseDragged, 4),
        ] {
            let held = Held { button, clicks: 2 };
            let event = motion_event(&source(), step(), Some(held)).unwrap();
            let field = |field| event.get_integer_value_field(field);
            assert_eq!(event.get_type() as u32, event_type as u32);
            assert_eq!(field(EventField::MOUSE_EVENT_BUTTON_NUMBER), number);
            assert_eq!(field(EventField::MOUSE_EVENT_CLICK_STATE), 2);
            assert_eq!(field(EventField::MOUSE_EVENT_DELTA_X), 3);
            assert_eq!(field(EventField::MOUSE_EVENT_DELTA_Y), -2);
            let pressure = event.get_double_value_field(EventField::MOUSE_EVENT_PRESSURE);
            assert_eq!(pressure, 1.);
            let at = event.location();
            assert_eq!((at.x, at.y), (100.75, 50.25));
        }
    }

    #[test]
    fn movement_without_a_button_is_no_drag() {
        let event = motion_event(&source(), step(), None).unwrap();
        assert_eq!(event.get_type() as u32, CGEventType::MouseMoved as u32);
        let clicks = event.get_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE);
        assert_eq!(clicks, 0);
    }

    #[test]
    fn this_macs_own_pointer_is_only_permitted_during_a_drag_that_it_holds() {
        extern "C" {
            fn CGEventSourceGetLocalEventsFilterDuringSuppressionState(
                source: *const c_void,
                state: u32,
            ) -> u32;
        }
        let owned = source();
        let source: *const CGEventSourceRef = &*owned;
        for (during_drag, wanted) in [(false, [7, 6]), (true, [7, 7]), (false, [7, 6])] {
            permit_local_events(&owned, during_drag);
            // SAFETY: the source lives until the end of this test.
            let filters = [0, 1].map(|state| unsafe {
                CGEventSourceGetLocalEventsFilterDuringSuppressionState(source.cast(), state)
            });
            assert_eq!(filters, wanted);
        }
    }

    #[test]
    fn function_keys_are_recognized() {
        // F1, F12, F13 (Print Screen fallback), F15 (Pause fallback), F20
        for key in [0x7A, 0x6F, 0x69, 0x71, 0x5A] {
            assert!(is_function_key(key), "{key:#x}");
        }
        // 'a', Return, Escape and the arrow keys are not function keys
        for key in [0x00, 0x24, 0x35, 0x7B, 0x7E] {
            assert!(!is_function_key(key), "{key:#x}");
        }
        assert!(is_arrow_key(0x7B) && !is_arrow_key(0x69));
    }

    const LEFT: (u32, (f64, f64, f64, f64)) = (1, (0., 0., 1920., 1080.));
    const RIGHT: (u32, (f64, f64, f64, f64)) = (2, (1920., 0., 3840., 1080.));

    #[test]
    fn removed_display_bounds_are_empty() {
        assert!(is_empty((0., 0., 0., 0.)));
        assert!(!is_empty(LEFT.1));
        assert!(!is_empty((-1440., -900., 0., 0.)));
    }

    #[test]
    fn nearest_display_no_displays() {
        assert_eq!(nearest_display(0., 0., []), None);
    }

    #[test]
    fn nearest_display_point_on_display() {
        assert_eq!(nearest_display(100., 100., [LEFT, RIGHT]), Some(1));
        assert_eq!(nearest_display(2000., 100., [LEFT, RIGHT]), Some(2));
    }

    #[test]
    fn nearest_display_max_edge_is_exclusive() {
        assert_eq!(nearest_display(1919., 500., [LEFT, RIGHT]), Some(1));
        assert_eq!(nearest_display(1920., 500., [LEFT, RIGHT]), Some(2));
    }

    #[test]
    fn nearest_display_cursor_on_removed_display() {
        // cursor was on the right display, which has been disconnected
        assert_eq!(nearest_display(3000., 500., [LEFT]), Some(1));
        // a display remains on the other side, further away
        let far_left = (3, (-1440., 0., 0., 900.));
        assert_eq!(nearest_display(3000., 500., [far_left, LEFT]), Some(1));
    }

    #[test]
    fn nearest_display_point_off_corner() {
        let below_right = (3, (1920., 1080., 3840., 2160.));
        assert_eq!(nearest_display(-50., -50., [below_right, LEFT]), Some(1));
        assert_eq!(nearest_display(4000., 2500., [LEFT, below_right]), Some(3));
    }

    #[test]
    fn clamp_point_within_valid_bounds() {
        assert_eq!(
            clamp_point_to_bounds(100.0, 200.0, 250.0, 300.0, 0.0, 0.0, 1920.0, 1080.0),
            (250.0, 300.0)
        );
        assert_eq!(
            clamp_point_to_bounds(100.0, 200.0, 5000.0, -10.0, 0.0, 0.0, 1920.0, 1080.0),
            (1919.0, 0.0)
        );
    }

    #[test]
    fn clamp_point_handles_empty_or_invalid_bounds_without_panic() {
        // CoreGraphics can report 0x0 bounds transiently when an external display disconnects.
        assert_eq!(
            clamp_point_to_bounds(50.0, 60.0, 55.0, 65.0, 0.0, 0.0, 0.0, 0.0),
            (50.0, 60.0)
        );
        // Non-finite bounds should also fall back to the current cursor coordinates.
        assert_eq!(
            clamp_point_to_bounds(50.0, 60.0, 55.0, 65.0, 0.0, 0.0, CGFloat::NAN, 1080.0),
            (50.0, 60.0)
        );
    }
}
