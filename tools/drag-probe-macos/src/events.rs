//! Injected mouse events and the tap that watches the real ones.

use std::{
    collections::BTreeMap,
    ffi::c_void,
    ptr::{NonNull, null_mut},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CGPoint, CGRect, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFilterMask, CGEventSource, CGEventSourceStateID,
    CGEventSuppressionState, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType, CGGetActiveDisplayList, CGMouseButton,
};

use crate::{
    report::{lock, mark_quietly},
    safety,
};

/// in the user data of every event of ours, "PERRY" in ASCII
const OURS: i64 = 0x50_4552_5259;
const ESCAPE: u16 = 0x35;

/// whether this process holds the left button
static HELD: AtomicBool = AtomicBool::new(false);

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn CGPreflightPostEventAccess() -> bool;
}

pub fn permitted() -> bool {
    // SAFETY: plain queries without arguments, they do not ask the user.
    unsafe { AXIsProcessTrusted() != 0 && CGPreflightPostEventAccess() }
}

/// The same source as Perry's emulation uses: it lets local events through (a new source mutes
/// them for 0.25 s after each event), but not the mouse during an injected drag.
fn source() -> Option<CFRetained<CGEventSource>> {
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState);
    let keyboard =
        CGEventFilterMask::PermitLocalKeyboardEvents | CGEventFilterMask::PermitSystemDefinedEvents;
    for (state, filter) in [
        (
            CGEventSuppressionState::EventSuppressionStateSuppressionInterval,
            keyboard | CGEventFilterMask::PermitLocalMouseEvents,
        ),
        (
            CGEventSuppressionState::EventSuppressionStateRemoteMouseDrag,
            keyboard,
        ),
    ] {
        CGEventSource::set_local_events_filter_during_suppression_state(
            source.as_deref(),
            filter,
            state,
        );
    }
    source
}

fn post(event: Option<CFRetained<CGEvent>>) {
    let event = event.as_deref();
    CGEvent::set_integer_value_field(event, CGEventField::EventSourceUserData, OURS);
    CGEvent::post(CGEventTapLocation::HIDEventTap, event);
}

fn mouse(kind: CGEventType, at: CGPoint) {
    let last = pointer();
    let event = CGEvent::new_mouse_event(source().as_deref(), kind, at, CGMouseButton::Left);
    let e = event.as_deref();
    match kind {
        CGEventType::LeftMouseDown | CGEventType::LeftMouseUp => {
            CGEvent::set_integer_value_field(e, CGEventField::MouseEventClickState, 1);
        }
        _ => {
            let (dx, dy) = ((at.x - last.x) as i64, (at.y - last.y) as i64);
            CGEvent::set_integer_value_field(e, CGEventField::MouseEventDeltaX, dx);
            CGEvent::set_integer_value_field(e, CGEventField::MouseEventDeltaY, dy);
        }
    }
    post(event);
}

pub fn press(at: CGPoint) {
    HELD.store(true, Ordering::SeqCst);
    mouse(CGEventType::LeftMouseDown, at);
}

pub fn release(at: CGPoint) {
    HELD.store(false, Ordering::SeqCst);
    mouse(CGEventType::LeftMouseUp, at);
}

pub fn release_if_held() {
    if HELD.swap(false, Ordering::SeqCst) {
        mouse(CGEventType::LeftMouseUp, pointer());
    }
}

pub fn escape() {
    for down in [true, false] {
        post(CGEvent::new_keyboard_event(
            source().as_deref(),
            ESCAPE,
            down,
        ));
    }
}

/// one movement with the button down, whoever holds it
pub fn drag_to(at: CGPoint) {
    mouse(CGEventType::LeftMouseDragged, at);
}

/// Move the pointer evenly, about 120 events per second.
pub fn glide(to: CGPoint, time: Duration) -> Result<(), String> {
    let from = pointer();
    let begin = Instant::now();
    loop {
        if safety::stopped() {
            return Err("stopped while moving the pointer".into());
        }
        let part = (begin.elapsed().as_secs_f64() / time.as_secs_f64()).min(1.);
        let at = CGPoint::new(
            (from.x + (to.x - from.x) * part).round(),
            (from.y + (to.y - from.y) * part).round(),
        );
        match HELD.load(Ordering::SeqCst) {
            true => drag_to(at),
            false => mouse(CGEventType::MouseMoved, at),
        }
        if part >= 1. {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(8));
    }
}

/// Where the pointer is; the origin is at the top left of the main display.
pub fn pointer() -> CGPoint {
    CGEvent::location(CGEvent::new(None).as_deref())
}

/// The state of the left button: (session, hardware).
pub fn left_button() -> (bool, bool) {
    let state = |id| CGEventSource::button_state(id, CGMouseButton::Left);
    (
        state(CGEventSourceStateID::CombinedSessionState),
        state(CGEventSourceStateID::HIDSystemState),
    )
}

pub fn left_button_text() -> String {
    let text = |down| if down { "DOWN" } else { "up" };
    let (session, hardware) = left_button();
    format!("session {}, hardware {}", text(session), text(hardware))
}

pub fn displays() -> Vec<CGRect> {
    let (mut ids, mut count) = ([0; 16], 0);
    // SAFETY: the buffer has room for 16 displays.
    unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) };
    ids[..count as usize]
        .iter()
        .map(|&id| CGDisplayBounds(id))
        .collect()
}

pub fn contains(rect: &CGRect, at: CGPoint) -> bool {
    at.x >= rect.origin.x
        && at.y >= rect.origin.y
        && at.x < rect.origin.x + rect.size.width
        && at.y < rect.origin.y + rect.size.height
}

/// The outer left or right edge the pointer is at.
pub fn at_edge(at: CGPoint) -> Option<&'static str> {
    let displays = displays();
    let outside = |x| {
        !displays
            .iter()
            .any(|display| contains(display, CGPoint::new(x, at.y)))
    };
    if outside(at.x - 2.) {
        Some("left")
    } else if outside(at.x + 2.) {
        Some("right")
    } else {
        None
    }
}

// --- the tap ---

/// What the tap does with real events: nothing yet, watch what the user does after the drag was
/// ended, or watch what comes after the real release.
const BEFORE: u8 = 0;
const ENDED: u8 = 1;
const RELEASED: u8 = 2;
static PHASE: AtomicU8 = AtomicU8::new(BEFORE);
static SWALLOW: AtomicBool = AtomicBool::new(false);
static TAP: AtomicPtr<CFMachPort> = AtomicPtr::new(null_mut());
static SEEN: Mutex<BTreeMap<(u8, &'static str), u32>> = Mutex::new(BTreeMap::new());

/// Call right before the local drag is ended.
pub fn drag_ends_now() {
    PHASE.store(ENDED, Ordering::SeqCst);
}

/// The real events between the injected end and the real release, or after that.
pub fn seen(after_release: bool) -> String {
    let phase = if after_release { RELEASED } else { ENDED };
    let seen: Vec<_> = lock(&SEEN)
        .iter()
        .filter(|((p, _), _)| *p == phase)
        .map(|((_, name), count)| format!("{name} x{count}"))
        .collect();
    match seen.is_empty() {
        true => "none".into(),
        false => seen.join(", "),
    }
}

unsafe extern "C-unwind" fn on_event(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    let name = match kind {
        CGEventType::LeftMouseDown => "LeftMouseDown",
        CGEventType::LeftMouseUp => "LeftMouseUp",
        CGEventType::MouseMoved => "MouseMoved",
        CGEventType::LeftMouseDragged => "LeftMouseDragged",
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            // SAFETY: the tap lives as long as the process.
            if let Some(tap) = unsafe { TAP.load(Ordering::SeqCst).as_ref() } {
                CGEvent::tap_enable(tap, true);
            }
            return pass;
        }
        _ => return pass,
    };
    // SAFETY: valid for this call.
    let event = unsafe { event.as_ref() };
    let ours = CGEvent::integer_value_field(Some(event), CGEventField::EventSourceUserData) == OURS;
    let phase = PHASE.load(Ordering::SeqCst);
    if ours || phase == BEFORE {
        return pass;
    }
    *lock(&SEEN).entry((phase, name)).or_default() += 1;
    if phase == RELEASED || kind == CGEventType::LeftMouseDown {
        return pass;
    }
    if kind == CGEventType::LeftMouseUp {
        mark_quietly("real release");
        PHASE.store(RELEASED, Ordering::SeqCst);
    }
    match SWALLOW.load(Ordering::SeqCst) {
        true => null_mut(),
        false => pass,
    }
}

/// Watch the real mouse on a thread of its own, at the place where Perry's capture does. With
/// `swallow`, movement and the release are dropped from the end of the drag to that release.
pub fn start_tap(swallow: bool) -> Result<(), String> {
    SWALLOW.store(swallow, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let options = match swallow {
            true => CGEventTapOptions::Default,
            false => CGEventTapOptions::ListenOnly,
        };
        let mask = [
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::MouseMoved,
            CGEventType::LeftMouseDragged,
        ]
        .iter()
        .fold(0, |mask, kind| mask | 1 << kind.0);
        // SAFETY: the callback has the right signature and needs no user data.
        let tap = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                options,
                mask,
                Some(on_event),
                null_mut(),
            )
        };
        let source = tap
            .as_deref()
            .and_then(|tap| CFMachPort::new_run_loop_source(None, Some(tap), 0));
        let (Some(tap), Some(source), Some(run_loop)) = (tap, source, CFRunLoop::current()) else {
            let _ = tx.send(Err("macOS refused the event tap".to_string()));
            return;
        };
        // SAFETY: a constant of the system.
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        TAP.store(CFRetained::into_raw(tap).as_ptr(), Ordering::SeqCst);
        let _ = tx.send(Ok(()));
        CFRunLoop::run();
    });
    rx.recv().map_err(|e| e.to_string())?
}
