mod caps_lock;
mod media_keys;

use self::caps_lock::{CapsLock, Meaning};
use super::{
    Capture, CaptureError, CaptureEvent, Holder, NO_POSITION, Position,
    error::MacosCaptureCreationError,
    hand::{EDGE, Hand},
};
use async_trait::async_trait;
use bitflags::bitflags;
use core_foundation::{
    base::{CFRelease, TCFType, kCFAllocatorDefault},
    date::CFTimeInterval,
    number::{CFBooleanRef, kCFBooleanTrue},
    runloop::{CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes},
    string::{CFStringCreateWithCString, CFStringRef, kCFStringEncodingUTF8},
};
use core_graphics::{
    base::{CGError, kCGErrorSuccess},
    display::{CGDisplay, CGPoint, CGRect},
    event::{
        CGEvent, CGEventField, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions,
        CGEventTapPlacement, CGEventTapProxy, CGEventType, CallbackResult, EventField,
    },
    event_source::{CGEventSource, CGEventSourceStateID},
};
use foreign_types::ForeignType;
use futures_core::Stream;
use input_event::{
    BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, FILE_HELPER_MARK, KeyboardEvent,
    PointerEvent,
};
use keycode::{KeyMap, KeyMapping};
use libc::c_void;
use once_cell::unsync::Lazy;
use std::{
    collections::HashSet,
    ffi::{CString, c_char},
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll, ready},
    thread::{self},
    time::{Duration, Instant},
};
use tokio::sync::{
    Mutex,
    mpsc::{self, Receiver, Sender},
    oneshot,
};

#[derive(Debug, Default)]
struct Bounds {
    xmin: f64,
    xmax: f64,
    ymin: f64,
    ymax: f64,
}

impl Bounds {
    /// whether `location` is at this edge, or not far from it
    fn is_near(&self, location: CGPoint, position: Position) -> bool {
        let edge = f64::from(EDGE);
        match position {
            Position::Left => location.x <= self.xmin + edge,
            Position::Right => location.x >= self.xmax - edge,
            Position::Top => location.y <= self.ymin + edge,
            Position::Bottom => location.y >= self.ymax - edge,
        }
    }
}

/// How long the cursor stays at the edge. Perry's app covers the programs below within about
/// 30 ms, so that none of them hears of it when it moves on.
const REST_AFTER: Duration = Duration::from_millis(100);

/// A cursor that is moved to another place is no movement of the mouse, but the system usually
/// adds the way to the next movement. Sent on, or taken for a push against the edge, it would
/// make the pointer jump back and forth between the computers.
#[derive(Debug, Default)]
struct Jump {
    way: (f64, f64),
    /// how many more movements may have it; some that are older can come first
    left: u8,
}

impl Jump {
    /// Shorter ones are what it takes to keep the cursor in place.
    const MIN: f64 = 50.;

    fn add(&mut self, x: f64, y: f64) {
        if x.hypot(y) >= Self::MIN {
            // the one before may still be on its way
            let (before_x, before_y) = if self.left > 0 { self.way } else { (0., 0.) };
            self.way = (before_x + x, before_y + y);
            self.left = 8;
        }
    }

    /// the movement of the mouse, if `moved` has the jump in it
    fn without(&mut self, moved: (f64, f64)) -> Option<(f64, f64)> {
        self.left = self.left.checked_sub(1)?;
        let mouse = (moved.0 - self.way.0, moved.1 - self.way.1);
        let is_in_it = mouse.0.hypot(mouse.1) < self.way.0.hypot(self.way.1) / 2.;
        if is_in_it {
            self.left = 0;
        }
        is_in_it.then_some(mouse)
    }

    /// Take the jump out of a movement of the mouse or trackpad here.
    fn take_out(&mut self, ev: &CGEvent) {
        let (x, y) = (
            EventField::MOUSE_EVENT_DELTA_X,
            EventField::MOUSE_EVENT_DELTA_Y,
        );
        let moved = (ev.get_double_value_field(x), ev.get_double_value_field(y));
        if let Some(mouse) = self.without(moved) {
            log::debug!("the cursor was moved: {moved:?} is {mouse:?} of the mouse");
            ev.set_double_value_field(x, mouse.0);
            ev.set_double_value_field(y, mouse.1);
        }
    }
}

/// the middle of the display with `at` on it
fn middle_of(mut displays: impl Iterator<Item = CGRect>, at: CGPoint) -> Option<CGPoint> {
    displays.find(|d| d.contains(&at)).map(|d| {
        CGPoint::new(
            d.origin.x + d.size.width / 2.,
            d.origin.y + d.size.height / 2.,
        )
    })
}

#[derive(Debug)]
struct InputCaptureState {
    /// active capture positions
    active_clients: Lazy<HashSet<Position>>,
    /// the currently entered capture position, if any
    current_pos: Option<Position>,
    /// position where the cursor was captured
    enter_position: Option<CGPoint>,
    /// when it is to be moved to `rest`
    entered_at: Option<Instant>,
    /// Where the cursor waits meanwhile. Some programs open when it is at the edge, for example
    /// around the notch, and ask where it is instead of waiting for events. They would stay
    /// open.
    rest: Option<CGPoint>,
    /// where it was put last during this capture
    placed: Option<CGPoint>,
    /// how far the cursor was moved there or back
    jump: Jump,
    /// bounds of the input capture area
    bounds: Bounds,
    /// current state of modifier keys
    modifier_state: XMods,
    /// what is held, by the user or for a peer
    hand: Hand,
    /// the pointer must not cross
    hold: bool,
}

#[derive(Debug)]
enum ProducerEvent {
    Release,
    Create(Position),
    Destroy(Position),
    Grab(Position),
    /// capture although the left button is held
    Cross(Position),
    /// whether the pointer has to stay here
    Hold(bool),
    EventTapDisabled,
    DisplayReconfigured,
}

impl InputCaptureState {
    fn new() -> Result<Self, MacosCaptureCreationError> {
        let mut res = Self {
            active_clients: Lazy::new(HashSet::new),
            current_pos: None,
            enter_position: None,
            entered_at: None,
            rest: None,
            placed: None,
            jump: Jump::default(),
            bounds: Bounds::default(),
            modifier_state: Default::default(),
            hand: Default::default(),
            hold: false,
        };
        res.update_bounds()?;
        Ok(res)
    }

    fn crossed(&mut self, event: &CGEvent) -> Option<Position> {
        let location = event.location();
        let relative_x = event.get_double_value_field(EventField::MOUSE_EVENT_DELTA_X);
        let relative_y = event.get_double_value_field(EventField::MOUSE_EVENT_DELTA_Y);

        // The cursor can rest exactly on the left / top bound, so the motion
        // must also point towards the barrier. Otherwise moving along the
        // edge would count as crossing it.
        self.active_clients
            .iter()
            .copied()
            .find(|position| match position {
                Position::Left => relative_x < 0.0 && location.x + relative_x <= self.bounds.xmin,
                Position::Right => relative_x > 0.0 && location.x + relative_x >= self.bounds.xmax,
                Position::Top => relative_y < 0.0 && location.y + relative_y <= self.bounds.ymin,
                Position::Bottom => relative_y > 0.0 && location.y + relative_y >= self.bounds.ymax,
            })
    }

    /// Capture with what the user drags, if that is possible. Returns what to report.
    fn cross(&mut self, position: Position) -> CaptureEvent {
        let possible = self.current_pos.is_none()
            && !self.hold
            && self.active_clients.contains(&position)
            && self.hand.cross();
        let pointer = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .and_then(CGEvent::new)
            .ok()
            .filter(|_| possible);
        let Some(pointer) = pointer else {
            return CaptureEvent::LetGo;
        };
        for result in [self.start_capture(&pointer, position), self.hide_cursor()] {
            result.unwrap_or_else(|e| log::warn!("{e}"));
        }
        self.current_pos = Some(position);
        self.entered_at = Some(Instant::now());
        CaptureEvent::Begin
    }

    // Get the max bounds of all displays
    fn update_bounds(&mut self) -> Result<(), MacosCaptureCreationError> {
        let active_ids =
            CGDisplay::active_displays().map_err(MacosCaptureCreationError::ActiveDisplays)?;
        active_ids.iter().for_each(|d| {
            let bounds = CGDisplay::new(*d).bounds();
            self.bounds.xmin = self.bounds.xmin.min(bounds.origin.x);
            self.bounds.xmax = self.bounds.xmax.max(bounds.origin.x + bounds.size.width);
            self.bounds.ymin = self.bounds.ymin.min(bounds.origin.y);
            self.bounds.ymax = self.bounds.ymax.max(bounds.origin.y + bounds.size.height);
        });

        log::debug!("Updated displays bounds: {0:?}", self.bounds);
        Ok(())
    }

    /// start the input capture by
    fn start_capture(&mut self, event: &CGEvent, position: Position) -> Result<(), CaptureError> {
        let mut location = event.location();
        let edge_offset = 1.0;
        // move cursor location to display bounds
        match position {
            Position::Left => location.x = self.bounds.xmin + edge_offset,
            Position::Right => location.x = self.bounds.xmax - edge_offset,
            Position::Top => location.y = self.bounds.ymin + edge_offset,
            Position::Bottom => location.y = self.bounds.ymax - edge_offset,
        };
        self.enter_position = Some(location);
        self.rest = None;
        self.placed = None;
        self.reset_cursor()
    }

    /// The capture goes on for a while, and Perry's app has covered the programs below.
    fn rest(&mut self) -> Result<(), CaptureError> {
        self.entered_at = None;
        let (Some(_), Some(at)) = (self.current_pos, self.enter_position) else {
            return Ok(());
        };
        let displays = CGDisplay::active_displays().map_err(CaptureError::CoreGraphics)?;
        self.rest = middle_of(displays.into_iter().map(|d| CGDisplay::new(d).bounds()), at);
        self.reset_cursor()
    }

    /// The capture is over: the cursor goes on from the edge, where it left.
    fn end_capture(&mut self) -> Result<(), CaptureError> {
        if self.current_pos.take().is_none() {
            return Ok(());
        }
        self.entered_at = None;
        if self.rest.take().is_some() {
            self.reset_cursor().unwrap_or_else(|e| log::warn!("{e}"));
        }
        self.show_cursor()
    }

    /// Resets the cursor to the position where the capture started, or where it rests. What is
    /// dragged can only be let go of at the edge.
    fn reset_cursor(&mut self) -> Result<(), CaptureError> {
        let rest = self.rest.filter(|_| !self.hand.holds_any());
        let pos = rest.or(self.enter_position).expect("capture active");
        log::trace!("Resetting cursor position to: {}, {}", pos.x, pos.y);
        if let Some(from) = self.placed.replace(pos) {
            self.jump.add(pos.x - from.x, pos.y - from.y);
        }
        CGDisplay::warp_mouse_cursor_position(pos).map_err(CaptureError::WarpCursor)
    }

    fn hide_cursor(&self) -> Result<(), CaptureError> {
        CGDisplay::hide_cursor(&CGDisplay::main()).map_err(CaptureError::CoreGraphics)
    }

    fn show_cursor(&self) -> Result<(), CaptureError> {
        CGDisplay::show_cursor(&CGDisplay::main()).map_err(CaptureError::CoreGraphics)
    }

    async fn handle_producer_event(
        &mut self,
        producer_event: ProducerEvent,
        event_tx: &Sender<(Position, CaptureEvent)>,
    ) -> Result<(), CaptureError> {
        log::debug!("handling event: {producer_event:?}");
        match producer_event {
            ProducerEvent::Release => {
                self.end_capture()?;
            }
            ProducerEvent::Grab(pos) => {
                if self.current_pos.is_none() {
                    self.hide_cursor()?;
                    self.current_pos = Some(pos);
                    self.entered_at = Some(Instant::now());
                }
            }
            ProducerEvent::Cross(pos) => {
                let event = self.cross(pos);
                // Before any input: the tap waits for `self`. Only fails during shutdown.
                let _ = event_tx.send((pos, event)).await;
            }
            ProducerEvent::Hold(hold) => {
                self.hold = hold;
                self.hand.watch(hold);
            }
            ProducerEvent::Create(p) => {
                self.active_clients.insert(p);
            }
            ProducerEvent::Destroy(p) => {
                if self.current_pos == Some(p) {
                    self.end_capture()?;
                }
                self.active_clients.remove(&p);
            }
            ProducerEvent::EventTapDisabled => {
                // Tap death can happen mid-capture (TCC Accessibility
                // revoked, tap-timeout, etc). Release state so we
                // don't leave the cursor hidden even if the outer
                // task only logs this error rather than propagating.
                self.end_capture()?;
                return Err(CaptureError::EventTapDisabled);
            }
            ProducerEvent::DisplayReconfigured => {
                // The macOS display configuration changed — a monitor
                // was plugged in/out, the resolution changed, the
                // arrangement was rearranged, etc. Re-fetch the
                // active-display bounds so barrier crossings and the
                // cursor-warp on capture-start use the current
                // geometry instead of whatever was true at process
                // start.
                if let Err(e) = self.update_bounds() {
                    log::warn!("failed to refresh display bounds: {e}");
                } else {
                    log::info!("display reconfigured: {:?}", self.bounds);
                    if self.rest.is_some() {
                        self.rest()?;
                    }
                }
            }
        };
        // a capture may have ended
        if let Some(report) = self.hand.report(self.current_pos.is_some()) {
            let _ = event_tx.send((NO_POSITION, report)).await;
        }
        Ok(())
    }
}

fn get_events(
    ev_type: &CGEventType,
    ev: &CGEvent,
    result: &mut Vec<CaptureEvent>,
    modifier_state: &mut XMods,
    caps_lock: &mut CapsLock,
) -> Result<(), CaptureError> {
    fn map_pointer_event(ev: &CGEvent) -> PointerEvent {
        PointerEvent::Motion {
            time: time_of(ev),
            dx: ev.get_double_value_field(EventField::MOUSE_EVENT_DELTA_X),
            dy: ev.get_double_value_field(EventField::MOUSE_EVENT_DELTA_Y),
        }
    }

    fn map_key(ev: &CGEvent) -> Result<u32, CaptureError> {
        let code = ev.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
        match KeyMap::from_key_mapping(KeyMapping::Mac(code as u16)) {
            Ok(k) => Ok(k.evdev as u32),
            Err(()) => Err(CaptureError::KeyMapError(code)),
        }
    }

    /// The system says whether it is on, not whether it is held. Each press switches it.
    fn press_caps_lock(result: &mut Vec<CaptureEvent>) {
        for state in [1, 0] {
            result.push(CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key: input_event::scancode::Linux::KeyCapsLock as u32,
                state,
            })));
        }
    }

    let key = ev.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
    if matches!(ev_type, CGEventType::KeyDown | CGEventType::KeyUp) {
        match caps_lock.meaning(key, matches!(ev_type, CGEventType::KeyDown)) {
            Meaning::Itself => {}
            Meaning::CapsLock => {
                press_caps_lock(result);
                return Ok(());
            }
            Meaning::Nothing => return Ok(()),
        }
    }

    match ev_type {
        CGEventType::KeyDown => {
            let k = map_key(ev)?;
            result.push(CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key: k,
                state: 1,
            })));
        }
        CGEventType::KeyUp => {
            let k = map_key(ev)?;
            result.push(CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key: k,
                state: 0,
            })));
        }
        CGEventType::FlagsChanged => {
            let mut depressed = XMods::empty();
            let mut mods_locked = XMods::empty();
            let cg_flags = ev.get_flags();

            if cg_flags.contains(CGEventFlags::CGEventFlagShift) {
                depressed |= XMods::ShiftMask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagControl) {
                depressed |= XMods::ControlMask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagAlternate) {
                depressed |= XMods::Mod1Mask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagCommand) {
                depressed |= XMods::Mod4Mask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagAlphaShift) {
                depressed |= XMods::LockMask;
                mods_locked |= XMods::LockMask;
            }

            let added = depressed & !*modifier_state;
            let meaning = caps_lock.meaning(key, !added.is_empty());
            if meaning == Meaning::CapsLock {
                press_caps_lock(result);
            }
            if caps_lock.is_held() && meaning == Meaning::CapsLock {
                // another key stands for it, which is not held for the peer
                caps_lock.extra = added;
                return Ok(());
            }
            if meaning == Meaning::Nothing {
                return Ok(());
            }
            depressed &= !caps_lock.extra;

            // check if pressed or released
            let state = if depressed > *modifier_state { 1 } else { 0 };
            *modifier_state = depressed;

            if meaning == Meaning::CapsLock {
                // reported above
            } else if let Ok(key) = map_key(ev) {
                let key_event = CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                    time: 0,
                    key,
                    state,
                }));
                result.push(key_event);
            }

            let modifier_event = KeyboardEvent::Modifiers {
                depressed: depressed.bits(),
                latched: 0,
                locked: mods_locked.bits(),
                group: 0,
            };

            result.push(CaptureEvent::Input(Event::Keyboard(modifier_event)));
        }
        CGEventType::MouseMoved => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::LeftMouseDragged => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::RightMouseDragged => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::OtherMouseDragged => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::LeftMouseDown => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_LEFT,
                state: 1,
            })))
        }
        CGEventType::LeftMouseUp => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_LEFT,
                state: 0,
            })))
        }
        CGEventType::RightMouseDown => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_RIGHT,
                state: 1,
            })))
        }
        CGEventType::RightMouseUp => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_RIGHT,
                state: 0,
            })))
        }
        CGEventType::OtherMouseDown => {
            let btn_num = ev.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            let button = match btn_num {
                3 => BTN_BACK,
                4 => BTN_FORWARD,
                _ => BTN_MIDDLE,
            };
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button,
                state: 1,
            })))
        }
        CGEventType::OtherMouseUp => {
            let btn_num = ev.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            let button = match btn_num {
                3 => BTN_BACK,
                4 => BTN_FORWARD,
                _ => BTN_MIDDLE,
            };
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button,
                state: 0,
            })))
        }
        CGEventType::ScrollWheel => {
            // macOS scroll deltas use the opposite sign convention
            // from evdev when Natural Scrolling is OFF. When it is ON
            // the system already negates the deltas, matching evdev.
            // Field 137 = isDirectionInvertedFromDevice (non-zero when
            // Natural Scrolling is active).
            const DIRECTION_INVERTED_FROM_DEVICE: CGEventField = 137;
            let natural = ev.get_integer_value_field(DIRECTION_INVERTED_FROM_DEVICE) != 0;
            let sign: i64 = if natural { 1 } else { -1 };

            if ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS) != 0 {
                let v = -sign
                    * ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_1);
                let h = -sign
                    * ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_2);
                let time = time_of(ev);
                if v != 0 {
                    result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Axis {
                        time,
                        axis: 0, // Vertical
                        value: v as f64,
                    })));
                }
                if h != 0 {
                    result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Axis {
                        time,
                        axis: 1, // Horizontal
                        value: h as f64,
                    })));
                }
            } else {
                // line based scrolling
                const LINES_PER_STEP: i32 = 3;
                const V120_STEPS_PER_LINE: i32 = 120 / LINES_PER_STEP;
                let v =
                    sign * ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1);
                let h =
                    sign * ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2);
                if v != 0 {
                    result.push(CaptureEvent::Input(Event::Pointer(
                        PointerEvent::AxisDiscrete120 {
                            axis: 0, // Vertical
                            value: V120_STEPS_PER_LINE * v as i32,
                        },
                    )));
                }
                if h != 0 {
                    result.push(CaptureEvent::Input(Event::Pointer(
                        PointerEvent::AxisDiscrete120 {
                            axis: 1, // Horizontal
                            value: V120_STEPS_PER_LINE * h as i32,
                        },
                    )));
                }
            }
        }
        _ => (),
    }
    Ok(())
}

/// When the scrolling or movement happened, in ms since the start of this Mac. It may have
/// waited in the event queue, so this is better than the time now.
fn time_of(ev: &CGEvent) -> u32 {
    // SAFETY: `ev` is a valid event for the call, the clocks take no pointers.
    unsafe {
        event_time(
            CGEventGetTimestamp(ev.as_ptr().cast()),
            mach_absolute_time(),
            clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW),
        )
    }
}

/// An event that is older than this has no usable timestamp.
const OLDEST_EVENT_NANOS: u64 = 1_000_000_000;

/// `timestamp` in ms. It is documented as nanoseconds, but Macs with Apple chips have been seen
/// to use the ticks of `mach_absolute_time`, 125/3 ns each. The two are so far apart that only
/// the right one is close to the same clock's time now. 0 is left out: it means "unknown".
fn event_time(timestamp: u64, now_ticks: u64, now_nanos: u64) -> u32 {
    let nanos_per_tick = now_nanos as f64 / now_ticks.max(1) as f64;
    let age_in_ticks = now_ticks
        .checked_sub(timestamp)
        .map(|ticks| (ticks as f64 * nanos_per_tick) as u64);
    let age = [age_in_ticks, now_nanos.checked_sub(timestamp)]
        .into_iter()
        .flatten()
        .filter(|&age| age < OLDEST_EVENT_NANOS)
        .min()
        .unwrap_or(0);
    ((now_nanos.saturating_sub(age) / 1_000_000) as u32).max(1)
}

/// the button an event is about, and whether it went down
fn button_of(event_type: CGEventType, ev: &CGEvent) -> Option<(u32, bool)> {
    let other = || match ev.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER) {
        3 => BTN_BACK,
        4 => BTN_FORWARD,
        _ => BTN_MIDDLE,
    };
    Some(match event_type {
        CGEventType::LeftMouseDown => (BTN_LEFT, true),
        CGEventType::LeftMouseUp => (BTN_LEFT, false),
        CGEventType::RightMouseDown => (BTN_RIGHT, true),
        CGEventType::RightMouseUp => (BTN_RIGHT, false),
        CGEventType::OtherMouseDown => (other(), true),
        CGEventType::OtherMouseUp => (other(), false),
        _ => return None,
    })
}

/// whether Perry's file helper injected this event
fn is_from_file_helper(ev: &CGEvent) -> bool {
    ev.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == FILE_HELPER_MARK
}

/// whether this process did, i.e. the emulation for another device
fn is_emulated(ev: &CGEvent) -> bool {
    ev.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID)
        == i64::from(std::process::id())
}

fn create_event_tap<'a>(
    client_state: Arc<Mutex<InputCaptureState>>,
    notify_tx: Sender<ProducerEvent>,
    event_tx: Sender<(Position, CaptureEvent)>,
) -> Result<CGEventTap<'a>, MacosCaptureCreationError> {
    // Shared slot for the tap's mach port pointer. Stored as `usize`
    // because raw pointers aren't `Send`, but the integer
    // representation is — and CGEventTapEnable is documented as
    // thread-safe. Set immediately after CGEventTap::new returns;
    // read by the callback to recover from a TapDisabledByTimeout.
    let tap_mach_port: Arc<OnceLock<usize>> = Arc::new(OnceLock::new());
    let tap_mach_port_cb = Arc::clone(&tap_mach_port);

    let cg_events_of_interest: Vec<CGEventType> = vec![
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDragged,
        CGEventType::ScrollWheel,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];

    // only used by the callback, which is called on this thread
    let caps_lock = std::sync::Mutex::new(CapsLock::new());

    let event_tap_callback = move |_proxy: CGEventTapProxy,
                                   event_type: CGEventType,
                                   cg_ev: &CGEvent| {
        log::trace!("Got event from tap: {event_type:?}");
        let mut state = client_state.blocking_lock();
        let mut capture_position = None;
        let mut res_events = vec![];

        if matches!(event_type, CGEventType::TapDisabledByTimeout) {
            // the user may have let go meanwhile
            let (let_go, report) = state.hand.forget();
            if let Some(pos) = let_go.filter(|_| state.current_pos.is_none()) {
                let _ = event_tx.blocking_send((pos, CaptureEvent::LetGo));
            }
            if let Some(report) = report {
                let _ = event_tx.blocking_send((NO_POSITION, report));
            }
            // The kernel disables the tap when our callback runs
            // longer than ~1s on a single event — typical causes
            // are heavy load, scheduler contention, or this
            // process being briefly suspended (e.g. App Nap on a
            // long idle). It is NOT a fatal condition: Apple's
            // documented recovery is to call CGEventTapEnable
            // and resume processing. Re-enable in place and KEEP
            // existing capture state so the user doesn't see the
            // cursor pop back to the local screen mid-session.
            if let Some(&port) = tap_mach_port_cb.get() {
                log::warn!("CGEventTap disabled by timeout — re-enabling");
                unsafe {
                    CGEventTapEnable(port as *mut c_void, true);
                }
            } else {
                log::error!(
                    "CGEventTap disabled by timeout, but mach port not yet stored — cannot re-enable"
                );
            }
            return CallbackResult::Keep;
        }

        if matches!(event_type, CGEventType::TapDisabledByUserInput) {
            // Deliberate kill — secure-input mode (e.g. password
            // field), TCC Accessibility revoked mid-session, or
            // the user disabling event-monitoring. We can't
            // recover from this; drop captured state synchronously
            // and return Keep on this event. Otherwise the
            // `current_pos.is_some()` branch below would drop this
            // event (and any racing callback still in flight) back
            // into `CallbackResult::Drop`, silently eating the
            // user's clicks and keypresses while the tap winds
            // down. Clear state + show the cursor here, then
            // notify the producer loop so the service can tear
            // down cleanly.
            log::error!("CGEventTap disabled by user input, releasing capture state");
            let _ = state.end_capture();
            if let (_, Some(report)) = state.hand.forget() {
                let _ = event_tx.blocking_send((NO_POSITION, report));
            }
            notify_tx
                .blocking_send(ProducerEvent::EventTapDisabled)
                .unwrap_or_else(|e| {
                    log::error!("Failed to send notification: {e}");
                });
            return CallbackResult::Keep;
        }

        if is_from_file_helper(cg_ev) {
            if matches!(event_type, CGEventType::LeftMouseUp) {
                state.hand.released_by_helper();
            }
            return CallbackResult::Keep;
        }
        if let Some((button, down)) = button_of(event_type, cg_ev) {
            let holder = match is_emulated(cg_ev) {
                true => Holder::Peer,
                false => Holder::Own,
            };
            let captured = state.current_pos.is_some();
            let is_spent = captured && state.hand.is_spent(holder, button, down);
            let let_go = state.hand.button(holder, button, down);
            // while captured, the release is input like any other
            if let Some(pos) = let_go.filter(|_| !captured) {
                let _ = event_tx.blocking_send((pos, CaptureEvent::LetGo));
            }
            if let Some(report) = state.hand.report(captured) {
                let _ = event_tx.blocking_send((NO_POSITION, report));
            }
            if captured && state.rest.is_some() {
                // to the edge while a button is held, and away from it afterwards
                state.reset_cursor().unwrap_or_else(|e| log::warn!("{e}"));
            }
            if is_spent {
                cg_ev.set_type(CGEventType::Null);
                return CallbackResult::Drop;
            }
        }

        // what is emulated says itself how far it moves
        if matches!(
            event_type,
            CGEventType::MouseMoved
                | CGEventType::LeftMouseDragged
                | CGEventType::RightMouseDragged
                | CGEventType::OtherMouseDragged
        ) && !is_emulated(cg_ev)
        {
            state.jump.take_out(cg_ev);
        }

        // Are we in a client?
        if let Some(current_pos) = state.current_pos {
            capture_position = Some(current_pos);
            get_events(
                &event_type,
                cg_ev,
                &mut res_events,
                &mut state.modifier_state,
                &mut caps_lock.lock().unwrap_or_else(|e| e.into_inner()),
            )
            .unwrap_or_else(|e| {
                log::error!("Failed to get events: {e}");
            });

            // Keep (hidden) cursor at the edge of the screen
            if matches!(
                event_type,
                CGEventType::MouseMoved
                    | CGEventType::LeftMouseDragged
                    | CGEventType::RightMouseDragged
                    | CGEventType::OtherMouseDragged
            ) {
                state.reset_cursor().unwrap_or_else(|e| log::warn!("{e}"));
            }
        } else if state.hold {
            // the pointer has to stay here
        } else if matches!(event_type, CGEventType::LeftMouseDragged) && state.hand.drags() {
            let pushed = state.crossed(cg_ev);
            let state = &mut *state;
            let is_near = |pos| state.bounds.is_near(cg_ev.location(), pos);
            if let Some(pushed) = state.hand.moved(pushed, is_near) {
                let _ = event_tx.blocking_send(pushed);
            }
        } else if matches!(event_type, CGEventType::MouseMoved) && state.hand.may_cross() {
            // Did we cross a barrier?
            if let Some(new_pos) = state.crossed(cg_ev) {
                log::debug!("Crossed barrier into position: {new_pos:?}");
                capture_position = Some(new_pos);
                state
                    .start_capture(cg_ev, new_pos)
                    .unwrap_or_else(|e| log::warn!("{e}"));
                res_events.push(CaptureEvent::Begin);
                notify_tx
                    .blocking_send(ProducerEvent::Grab(new_pos))
                    .expect("Failed to send notification");
            }
        }

        if let Some(pos) = capture_position {
            res_events.iter().for_each(|e| {
                // error must be ignored, since the event channel
                // may already be closed when the InputCapture instance is dropped.
                let _ = event_tx.blocking_send((pos, *e));
            });
            // Returning Drop should stop the event from being processed
            // but core fundation still returns the event
            cg_ev.set_type(CGEventType::Null);
            CallbackResult::Drop
        } else {
            CallbackResult::Keep
        }
    };

    let tap = CGEventTap::new(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::Default,
        cg_events_of_interest,
        event_tap_callback,
    )
    .map_err(|_| MacosCaptureCreationError::EventTapCreation)?;

    // Hand the mach port pointer to the callback so it can re-enable
    // the tap on TapDisabledByTimeout. The pointer is valid for the
    // lifetime of `tap` (which lives on the event-tap thread until
    // the run loop exits).
    let port_ptr = tap.mach_port().as_concrete_TypeRef() as usize;
    let _ = tap_mach_port.set(port_ptr);

    let tap_source: CFRunLoopSource = tap
        .mach_port()
        .create_runloop_source(0)
        .expect("Failed creating loop source");

    unsafe {
        CFRunLoop::get_current().add_source(&tap_source, kCFRunLoopCommonModes);
    }

    Ok(tap)
}

fn event_tap_thread(
    client_state: Arc<Mutex<InputCaptureState>>,
    event_tx: Sender<(Position, CaptureEvent)>,
    notify_tx: Sender<ProducerEvent>,
    ready: std::sync::mpsc::Sender<Result<CFRunLoop, MacosCaptureCreationError>>,
    exit: oneshot::Sender<()>,
) {
    // Clone now: create_event_tap consumes notify_tx into its closure.
    let display_notify_tx = notify_tx.clone();
    let for_media = (client_state.clone(), event_tx.clone());

    let _tap = match create_event_tap(client_state, notify_tx, event_tx) {
        Err(e) => {
            ready.send(Err(e)).expect("channel closed");
            return;
        }
        Ok(tap) => {
            let run_loop = CFRunLoop::get_current();
            ready.send(Ok(run_loop)).expect("channel closed");
            tap
        }
    };

    let media_keys = media_keys::MediaKeyTap::new(for_media.0, for_media.1);

    // Register a Quartz display-reconfiguration callback so the
    // capture state's bounds get refreshed when the user plugs in a
    // monitor, changes resolution, or rearranges displays. The
    // callback runs on this thread's CFRunLoop. Box-leak the sender
    // so the C side has a stable user_info pointer; reclaim it after
    // the run loop exits.
    let display_user_info = Box::into_raw(Box::new(display_notify_tx)) as *mut c_void;
    unsafe {
        CGDisplayRegisterReconfigurationCallback(
            display_reconfiguration_callback,
            display_user_info,
        );
    }

    log::debug!("running CFRunLoop...");
    CFRunLoop::run_current();
    log::debug!("event tap thread exiting!...");
    drop(media_keys);

    unsafe {
        CGDisplayRemoveReconfigurationCallback(display_reconfiguration_callback, display_user_info);
        // Reclaim the leaked sender Box so we don't leak a tokio
        // channel sender on every capture create/destroy cycle.
        drop(Box::from_raw(
            display_user_info as *mut Sender<ProducerEvent>,
        ));
    }

    let _ = exit.send(());
}

/// Quartz display-reconfiguration callback. Fires twice per change:
/// once with `kCGDisplayBeginConfigurationFlag` set (BEFORE the
/// change is applied — the bounds are still stale at this point),
/// then again afterwards with the actual change flags (Add, Remove,
/// Mode, DesktopShapeChanged, etc.). Skip the begin phase; on the
/// real notification, kick the producer task to refresh bounds.
extern "C" fn display_reconfiguration_callback(_display: u32, flags: u32, user_info: *mut c_void) {
    const K_CG_DISPLAY_BEGIN_CONFIGURATION_FLAG: u32 = 1 << 0;
    if flags & K_CG_DISPLAY_BEGIN_CONFIGURATION_FLAG != 0 {
        return;
    }
    if user_info.is_null() {
        return;
    }
    // SAFETY: user_info is a Box::into_raw of Sender<ProducerEvent>
    // owned by `event_tap_thread`. It's valid for the lifetime of
    // that thread; the registration is removed before the box is
    // freed. The callback only fires while the run loop is running
    // on that thread, so we know the box is live here.
    let sender = unsafe { &*(user_info as *const Sender<ProducerEvent>) };
    if let Err(e) = sender.blocking_send(ProducerEvent::DisplayReconfigured) {
        log::warn!("failed to notify display reconfiguration: {e}");
    }
}

pub struct MacOSInputCapture {
    event_rx: Receiver<(Position, CaptureEvent)>,
    notify_tx: Sender<ProducerEvent>,
    run_loop: CFRunLoop,
}

impl MacOSInputCapture {
    pub async fn new() -> Result<Self, MacosCaptureCreationError> {
        request_macos_capture_permissions()?;

        let state = Arc::new(Mutex::new(InputCaptureState::new()?));
        let (event_tx, event_rx) = mpsc::channel(32);
        let (notify_tx, mut notify_rx) = mpsc::channel(32);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (tap_exit_tx, mut tap_exit_rx) = oneshot::channel();

        unsafe {
            configure_cf_settings()?;
        }

        log::info!("Enabling CGEvent tap");
        let event_tap_thread_state = state.clone();
        let event_tap_notify = notify_tx.clone();
        let crossed_tx = event_tx.clone();
        thread::spawn(move || {
            event_tap_thread(
                event_tap_thread_state,
                event_tx,
                event_tap_notify,
                ready_tx,
                tap_exit_tx,
            )
        });

        // wait for event tap creation result
        let run_loop = ready_rx.recv().expect("channel closed")?;

        let _tap_task: tokio::task::JoinHandle<()> = tokio::task::spawn_local(async move {
            loop {
                let entered_at = state.lock().await.entered_at;
                tokio::select! {
                    _ = tokio::time::sleep_until((entered_at.unwrap_or_else(Instant::now) + REST_AFTER).into()), if entered_at.is_some() => {
                        let mut state = state.lock().await;
                        state.rest().unwrap_or_else(|e| log::warn!("{e}"));
                    }
                    producer_event = notify_rx.recv() => {
                        let Some(producer_event) = producer_event else {
                            break;
                        };
                        let mut state = state.lock().await;
                        state.handle_producer_event(producer_event, &crossed_tx).await.unwrap_or_else(|e| {
                            log::error!("Failed to handle producer event: {e}");
                        })
                    }
                    _ = &mut tap_exit_rx => break,
                }
            }
            let _ = state.lock().await.end_capture();
            // show cursor
            let _ = CGDisplay::show_cursor(&CGDisplay::main());
        });

        Ok(Self {
            event_rx,
            notify_tx,
            run_loop,
        })
    }
}

fn request_macos_capture_permissions() -> Result<(), MacosCaptureCreationError> {
    // Call both request functions unconditionally so macOS surfaces both
    // TCC prompts on the very first launch. TCC always returns `false` the
    // first time a permission is requested (the grant only becomes visible
    // on the next process launch), so returning early on the first failure
    // would skip the second prompt and force the user through an extra
    // relaunch just to see it.
    let accessibility = request_accessibility_permission();
    let input_monitoring = request_input_monitoring_permission();

    if !accessibility {
        return Err(MacosCaptureCreationError::AccessibilityPermission);
    }
    if !input_monitoring {
        return Err(MacosCaptureCreationError::InputMonitoringPermission);
    }
    Ok(())
}

fn request_accessibility_permission() -> bool {
    // Silent check. The GUI owns the one-time user-visible prompt at
    // startup (see lan_mouse_gtk::macos_privacy) so retries triggered by
    // clicking the "Reenable" button don't pop a fresh Accessibility
    // alert every time.
    unsafe { AXIsProcessTrusted() }
}

fn request_input_monitoring_permission() -> bool {
    // Silent check, same reasoning as above.
    unsafe { CGPreflightListenEventAccess() }
}

impl Drop for MacOSInputCapture {
    fn drop(&mut self) {
        self.run_loop.stop();
    }
}

#[async_trait]
impl Capture for MacOSInputCapture {
    async fn create(&mut self, pos: Position) -> Result<(), CaptureError> {
        let notify_tx = self.notify_tx.clone();
        tokio::task::spawn_local(async move {
            log::debug!("creating capture, {pos}");
            let _ = notify_tx.send(ProducerEvent::Create(pos)).await;
            log::debug!("done !");
        });
        Ok(())
    }

    async fn destroy(&mut self, pos: Position) -> Result<(), CaptureError> {
        let notify_tx = self.notify_tx.clone();
        tokio::task::spawn_local(async move {
            log::debug!("destroying capture {pos}");
            let _ = notify_tx.send(ProducerEvent::Destroy(pos)).await;
            log::debug!("done !");
        });
        Ok(())
    }

    async fn release(&mut self) -> Result<(), CaptureError> {
        let notify_tx = self.notify_tx.clone();
        tokio::task::spawn_local(async move {
            log::debug!("notifying Release");
            let _ = notify_tx.send(ProducerEvent::Release).await;
        });
        Ok(())
    }

    fn cross(&mut self, pos: Position) {
        let notify_tx = self.notify_tx.clone();
        tokio::task::spawn_local(async move {
            let _ = notify_tx.send(ProducerEvent::Cross(pos)).await;
        });
    }

    fn hold(&mut self, hold: bool) {
        let notify_tx = self.notify_tx.clone();
        tokio::task::spawn_local(async move {
            let _ = notify_tx.send(ProducerEvent::Hold(hold)).await;
        });
    }

    async fn terminate(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }
}

impl Stream for MacOSInputCapture {
    type Item = Result<(Position, CaptureEvent), CaptureError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match ready!(self.event_rx.poll_recv(cx)) {
            None => Poll::Ready(None),
            Some(e) => Poll::Ready(Some(Ok(e))),
        }
    }
}

type CGSConnectionID = u32;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGSSetConnectionProperty(
        cid: CGSConnectionID,
        targetCID: CGSConnectionID,
        key: CFStringRef,
        value: CFBooleanRef,
    ) -> CGError;
    fn _CGSDefaultConnection() -> CGSConnectionID;
}

extern "C" {
    fn CGEventSourceSetLocalEventsSuppressionInterval(
        event_source: CGEventSource,
        seconds: CFTimeInterval,
    );
    fn CGPreflightListenEventAccess() -> bool;
    fn CGEventGetTimestamp(event: *mut c_void) -> u64;
    fn mach_absolute_time() -> u64;
    fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
    /// Re-enable an event tap that was disabled by a
    /// `kCGEventTapDisabledByTimeout` event. The Apple-documented
    /// recovery path: see Quartz Event Services Reference. The `tap`
    /// argument is a `CFMachPortRef`; we pass the raw pointer so we
    /// can store it as `usize` for cross-thread sharing.
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);

    /// Register a callback invoked when the display configuration
    /// changes (monitor add/remove, resolution change, mirror,
    /// rearrange, etc). See Quartz Display Services Reference.
    fn CGDisplayRegisterReconfigurationCallback(
        callback: extern "C" fn(u32, u32, *mut c_void),
        user_info: *mut c_void,
    ) -> CGError;
    fn CGDisplayRemoveReconfigurationCallback(
        callback: extern "C" fn(u32, u32, *mut c_void),
        user_info: *mut c_void,
    ) -> CGError;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

unsafe fn configure_cf_settings() -> Result<(), MacosCaptureCreationError> {
    // When we warp the cursor using CGWarpMouseCursorPosition local events are suppressed for a short time
    // this leeds to the cursor not flowing when crossing back from a clinet, set this to to 0 stops the warp
    // from working, set a low value by trial and error, 0.05s seems good. 0.25s is the default
    let event_source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
        .map_err(|_| MacosCaptureCreationError::EventSourceCreation)?;
    CGEventSourceSetLocalEventsSuppressionInterval(event_source, 0.05);
    // FIXME Memory Leak

    // This is a private settings that allows the cursor to be hidden while in the background.
    // It is used by Barrier and other apps.
    let key = CString::new("SetsCursorInBackground").unwrap();
    let cf_key = CFStringCreateWithCString(
        kCFAllocatorDefault,
        key.as_ptr() as *const c_char,
        kCFStringEncodingUTF8,
    );
    if CGSSetConnectionProperty(
        _CGSDefaultConnection(),
        _CGSDefaultConnection(),
        cf_key,
        kCFBooleanTrue,
    ) != kCGErrorSuccess
    {
        return Err(MacosCaptureCreationError::CGCursorProperty);
    }
    CFRelease(cf_key as *const c_void);
    Ok(())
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
    use super::*;
    use core_graphics::display::CGSize;

    const MS: u64 = 1_000_000;

    #[test]
    fn a_jump_of_the_cursor_is_no_movement_of_the_mouse() {
        let mut jump = Jump::default();
        assert_eq!(jump.without((3., 4.)), None);
        // to the middle of the screen, as measured; an older movement comes first
        jump.add(340., 555.);
        assert_eq!(jump.without((-4., -20.)), None);
        assert_eq!(jump.without((335., 553.)), Some((-5., -2.)));
        assert_eq!(jump.without((335., 553.)), None, "only once");
        // back to the edge: would be a push against it
        jump.add(-340., -555.);
        assert_eq!(jump.without((-338., -550.)), Some((2., 5.)));
    }

    #[test]
    fn a_jump_is_taken_out_of_the_event() {
        let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        // it is only read, and never posted
        let ev = CGEvent::new(source).unwrap();
        ev.set_type(CGEventType::MouseMoved);
        ev.set_double_value_field(EventField::MOUSE_EVENT_DELTA_X, -345.);
        ev.set_double_value_field(EventField::MOUSE_EVENT_DELTA_Y, -552.);
        let mut state = XMods::empty();
        let mut jump = Jump::default();
        jump.add(-340., -555.);
        jump.take_out(&ev);
        let mut events = vec![];
        let moved = CGEventType::MouseMoved;
        get_events(
            &moved,
            &ev,
            &mut events,
            &mut state,
            &mut CapsLock::default(),
        )
        .unwrap();
        let [CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { dx, dy, .. }))] = events[..]
        else {
            panic!("{events:?}");
        };
        assert_eq!((dx, dy), (-5., 3.));
    }

    #[test]
    fn a_jump_that_the_system_does_not_add_is_forgotten() {
        let mut jump = Jump::default();
        jump.add(340., 555.);
        for _ in 0..8 {
            assert_eq!(jump.without((20., 30.)), None);
        }
        assert_eq!(jump.without((340., 555.)), None);
        // nor are the small steps that keep it in place
        jump.add(-20., -30.);
        assert_eq!(jump.without((-20., -30.)), None);
    }

    #[test]
    fn there_and_back_without_a_movement_is_no_jump() {
        let mut jump = Jump::default();
        jump.add(340., 555.);
        jump.add(-340., -555.);
        assert_eq!(jump.without((3., 4.)), None);
    }

    #[test]
    fn the_cursor_rests_in_the_middle_of_the_display_it_left() {
        let rect = |x, y, w, h| CGRect::new(&CGPoint::new(x, y), &CGSize::new(w, h));
        let displays = [rect(0., 0., 1710., 1112.), rect(-1920., 100., 1920., 1080.)];
        let middle = |x, y| middle_of(displays.into_iter(), CGPoint::new(x, y)).map(|p| (p.x, p.y));
        // at the notch, and at the left edge of the other one
        assert_eq!(middle(855., 1.), Some((855., 556.)));
        assert_eq!(middle(-1919., 500.), Some((-960., 640.)));
        assert_eq!(middle(-1000., 1.), None, "stays at the edge");
    }

    /// what the peer gets when the system reports `key` with these flags, as (key, state)
    fn keys(
        key: i64,
        flags: CGEventFlags,
        state: &mut XMods,
        caps: &mut CapsLock,
    ) -> Vec<(u32, u8)> {
        let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        // it is only read, and never posted
        let ev = CGEvent::new(source).unwrap();
        ev.set_type(CGEventType::FlagsChanged);
        ev.set_flags(flags);
        ev.set_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE, key);
        let mut events = vec![];
        get_events(&CGEventType::FlagsChanged, &ev, &mut events, state, caps).unwrap();
        events
            .into_iter()
            .filter_map(|e| match e {
                CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key { key, state, .. })) => {
                    Some((key, state))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_press_of_caps_lock_is_a_whole_one() {
        let (mut state, mut caps) = (XMods::empty(), CapsLock::default());
        let on = CGEventFlags::CGEventFlagAlphaShift;
        for flags in [on, CGEventFlags::empty(), on] {
            let keys = keys(caps_lock::CAPS_LOCK, flags, &mut state, &mut caps);
            assert_eq!(keys, [(58, 1), (58, 0)], "{flags:?}");
        }
    }

    #[test]
    fn other_modifiers_are_held_while_caps_lock_is_on() {
        let (mut state, mut caps) = (XMods::empty(), CapsLock::default());
        let on = CGEventFlags::CGEventFlagAlphaShift;
        let shift = on | CGEventFlags::CGEventFlagShift;
        keys(caps_lock::CAPS_LOCK, on, &mut state, &mut caps);
        assert_eq!(keys(56, shift, &mut state, &mut caps), [(42, 1)]);
        assert_eq!(keys(56, on, &mut state, &mut caps), [(42, 0)]);
    }

    #[test]
    fn event_times_are_read_in_either_unit() {
        // an Apple chip: 125/3 ns per tick, up for 100 s; the event is 5 ms old
        let (ticks, nanos) = (2_400_000_000, 100_000 * MS);
        assert_eq!(event_time(nanos - 5 * MS, ticks, nanos), 99_995);
        assert_eq!(event_time(ticks - 5 * 24_000, ticks, nanos), 99_995);
        // Intel: both are the same
        assert_eq!(event_time(nanos - 5 * MS, nanos, nanos), 99_995);
    }

    #[test]
    fn event_times_that_make_no_sense_are_now() {
        let (ticks, nanos) = (2_400_000_000, 100_000 * MS);
        for timestamp in [0, 1, nanos + 1, nanos / 2, u64::MAX] {
            assert_eq!(event_time(timestamp, ticks, nanos), 100_000, "{timestamp}");
        }
        assert_eq!(event_time(0, 0, 0), 1);
    }

    #[test]
    fn event_times_wrap_around_without_becoming_unknown() {
        let wrap = (1 << 32) * MS;
        assert_eq!(event_time(wrap - MS, wrap, wrap), u32::MAX);
        assert_eq!(event_time(wrap, wrap, wrap), 1);
        assert_eq!(event_time(wrap + 7 * MS, wrap + 7 * MS, wrap + 7 * MS), 7);
    }

    #[test]
    fn the_clocks_of_this_mac_agree() {
        // SAFETY: the clocks take no pointers.
        let (ticks, nanos) = unsafe {
            (
                mach_absolute_time(),
                clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW),
            )
        };
        let now = (nanos / MS) as u32;
        assert!(event_time(ticks, ticks, nanos).abs_diff(now) <= 1);
        assert!(event_time(nanos, ticks, nanos).abs_diff(now) <= 1);
    }
}
