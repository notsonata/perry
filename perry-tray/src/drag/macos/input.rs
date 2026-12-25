//! Injected events, and the state of the mouse.

use input_event::FILE_HELPER_MARK;
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFilterMask, CGEventSource, CGEventSourceStateID,
    CGEventSuppressionState, CGEventTapLocation, CGEventType, CGMainDisplayID, CGMouseButton,
    CGPreflightPostEventAccess,
};
use objc2_foundation::NSPoint;

const ESCAPE: u16 = 0x35;

/// Whether events may be injected. Does not ask the user; the app does that.
pub fn is_permitted() -> bool {
    CGPreflightPostEventAccess()
}

/// the state of the left button that programs see
pub fn is_held() -> bool {
    NSEvent::pressedMouseButtons() & 1 != 0
}

/// Where the pointer is, as AppKit has it: the origin is at the bottom left.
pub fn pointer() -> NSPoint {
    NSEvent::mouseLocation()
}

/// The same place as injected events have it, from the top left.
fn flipped(at: NSPoint) -> CGPoint {
    CGPoint::new(at.x, CGDisplayBounds(CGMainDisplayID()).size.height - at.y)
}

/// A new source would hold back the real mouse and keyboard for 0.25 s after each event.
fn source() -> Option<CFRetained<CGEventSource>> {
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState);
    let all = CGEventFilterMask::PermitLocalMouseEvents
        | CGEventFilterMask::PermitLocalKeyboardEvents
        | CGEventFilterMask::PermitSystemDefinedEvents;
    for state in [
        CGEventSuppressionState::EventSuppressionStateSuppressionInterval,
        CGEventSuppressionState::EventSuppressionStateRemoteMouseDrag,
    ] {
        CGEventSource::set_local_events_filter_during_suppression_state(
            source.as_deref(),
            all,
            state,
        );
    }
    source
}

/// The service's capture lets it pass because of the mark, and follows `TakeDrag` only after it
/// has seen the marked release.
fn post(event: Option<CFRetained<CGEvent>>) {
    let event = event.as_deref();
    let mark = CGEventField::EventSourceUserData;
    CGEvent::set_integer_value_field(event, mark, FILE_HELPER_MARK);
    CGEvent::post(CGEventTapLocation::HIDEventTap, event);
}

fn mouse(kind: CGEventType, at: NSPoint) -> Option<CFRetained<CGEvent>> {
    CGEvent::new_mouse_event(source().as_deref(), kind, flipped(at), CGMouseButton::Left)
}

/// A movement while the button is held, by whomever.
pub fn drag_to(at: NSPoint) {
    let from = pointer();
    let event = mouse(CGEventType::LeftMouseDragged, at);
    let e = event.as_deref();
    let (dx, dy) = ((at.x - from.x) as i64, (from.y - at.y) as i64);
    CGEvent::set_integer_value_field(e, CGEventField::MouseEventDeltaX, dx);
    CGEvent::set_integer_value_field(e, CGEventField::MouseEventDeltaY, dy);
    post(event);
}

pub fn release(at: NSPoint) {
    let event = mouse(CGEventType::LeftMouseUp, at);
    let e = event.as_deref();
    CGEvent::set_integer_value_field(e, CGEventField::MouseEventClickState, 1);
    post(event);
}

/// Ends a native drag. Only for that: otherwise the program in front gets it.
pub fn escape() {
    for down in [true, false] {
        let event = CGEvent::new_keyboard_event(source().as_deref(), ESCAPE, down);
        post(event);
    }
}
