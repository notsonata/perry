//! `CGEventTap` through raw FFI. The `core-graphics` crate's `CGEventType` enum
//! has no gesture-family variants, so event types stay plain integers here.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
    ffi::c_void,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use clap::ValueEnum;
use core_foundation_sys::{
    base::{CFRelease, kCFAllocatorDefault},
    mach_port::{CFMachPortCreateRunLoopSource, CFMachPortInvalidate, CFMachPortRef},
    runloop::{
        CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRemoveSource, CFRunLoopRunInMode,
        CFRunLoopSourceRef, kCFRunLoopCommonModes, kCFRunLoopDefaultMode, kCFRunLoopRunFinished,
    },
};
use serde_json::{Map, Value, json};

use crate::{
    app::shutdown_requested,
    logger::{ActiveNote, Log},
};

pub type CGEventRef = *mut c_void;

type TapCallback = unsafe extern "C" fn(
    proxy: *const c_void,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CGPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: TapCallback,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventGetTimestamp(event: CGEventRef) -> u64;
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetDoubleValueField(event: CGEventRef, field: u32) -> f64;
}

const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

/// `kCGEventTapOptionDefault`: may drop events
const OPTION_ACTIVE: u32 = 0;
const OPTION_LISTEN_ONLY: u32 = 1;
/// one past the highest type the probe can drop
const COUNTED_TYPES: usize = 33;

const SCROLL_WHEEL: u32 = 22;
const MOUSE_MOVES: [u32; 4] = [5, 6, 7, 27];
/// rotate, beginGesture, endGesture, gesture, magnify, swipe, smartMagnify
const GESTURE_TYPES: [u32; 7] = [18, 19, 20, 29, 30, 31, 32];
/// Exactly the types `input-capture/src/macos.rs` subscribes to.
const LAN_MOUSE_TYPES: [u32; 14] = [1, 2, 3, 4, 25, 26, 5, 6, 7, 27, 22, 10, 11, 12];

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Location {
    Hid,
    Session,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Placement {
    Head,
    Tail,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Mask {
    All,
    LanMouse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Consume {
    Gestures,
    Scroll,
    #[value(name = "gestures+scroll")]
    GesturesAndScroll,
}

#[derive(Clone, Copy, Debug)]
pub struct TapConfig {
    pub location: Location,
    pub placement: Placement,
    pub mask: Mask,
    pub consume: Option<Consume>,
    pub quiet_moves: bool,
    pub deadline: Option<Instant>,
}

impl Mask {
    fn bits(self) -> u64 {
        match self {
            Mask::All => u64::MAX,
            Mask::LanMouse => LAN_MOUSE_TYPES.iter().fold(0, |m, t| m | 1 << t),
        }
    }
}

/// The only events the probe ever swallows. Keyboard, mouse motion, drags and
/// clicks must never be listed here.
fn should_drop(event_type: u32, consume: Option<Consume>) -> bool {
    let gesture = GESTURE_TYPES.contains(&event_type);
    let scroll = event_type == SCROLL_WHEEL;
    match consume {
        None => false,
        Some(Consume::Gestures) => gesture,
        Some(Consume::Scroll) => scroll,
        Some(Consume::GesturesAndScroll) => gesture || scroll,
    }
}

/// The active tap subscribes to exactly the types it drops, so that keyboard
/// and mouse input never waits for this process.
fn active_mask(consume: Consume) -> u64 {
    (0..64)
        .filter(|&event_type| should_drop(event_type, Some(consume)))
        .fold(0, |mask, event_type| mask | 1 << event_type)
}

/// NSEventType / CGEventType names. For the undocumented range the NSEvent name
/// may not match what the window server means by the same number.
pub(crate) fn type_name(event_type: u32) -> &'static str {
    match event_type {
        0 => "Null",
        1 => "LeftMouseDown",
        2 => "LeftMouseUp",
        3 => "RightMouseDown",
        4 => "RightMouseUp",
        5 => "MouseMoved",
        6 => "LeftMouseDragged",
        7 => "RightMouseDragged",
        8 => "MouseEntered",
        9 => "MouseExited",
        10 => "KeyDown",
        11 => "KeyUp",
        12 => "FlagsChanged",
        13 => "AppKitDefined",
        14 => "SystemDefined",
        15 => "ApplicationDefined",
        16 => "Periodic",
        17 => "CursorUpdate",
        18 => "Rotate",
        19 => "BeginGesture",
        20 => "EndGesture",
        22 => "ScrollWheel",
        23 => "TabletPointer",
        24 => "TabletProximity",
        25 => "OtherMouseDown",
        26 => "OtherMouseUp",
        27 => "OtherMouseDragged",
        29 => "Gesture",
        30 => "Magnify",
        31 => "Swipe",
        32 => "SmartMagnify",
        33 => "QuickLook",
        34 => "Pressure",
        37 => "DirectTouch",
        38 => "ChangeMode",
        _ => "Unknown",
    }
}

fn scroll_phase_name(phase: i64) -> &'static str {
    match phase {
        0 => "none",
        1 => "began",
        2 => "changed",
        4 => "ended",
        8 => "cancelled",
        128 => "mayBegin",
        _ => "?",
    }
}

fn momentum_phase_name(phase: i64) -> &'static str {
    match phase {
        0 => "none",
        1 => "begin",
        2 => "continue",
        3 => "end",
        _ => "?",
    }
}

/// Render one event. Keycodes and typed text are deliberately not read.
///
/// # Safety
/// `event` must be a valid `CGEventRef`.
unsafe fn describe(event_type: u32, event: CGEventRef, ms: f64, dropped: bool) -> (String, Value) {
    let int = |field| CGEventGetIntegerValueField(event, field);
    let double = |field| CGEventGetDoubleValueField(event, field);

    let location = CGEventGetLocation(event);
    let flags = CGEventGetFlags(event);
    // kCGEventSourceUnixProcessID
    let source_pid = int(41);
    let name = type_name(event_type);

    let mut text = format!(
        "{ms:10.1} tap {event_type:>3} {name} loc=({:.1},{:.1}) flags={flags:#x}",
        location.x, location.y
    );
    if source_pid != 0 {
        text.push_str(&format!(" srcpid={source_pid}"));
    }
    if dropped {
        text.push_str(" DROPPED");
    }
    let mut object = json!({
        "source": "tap",
        "ms": ms,
        "event_timestamp": CGEventGetTimestamp(event),
        "type": event_type,
        "name": name,
        "x": location.x,
        "y": location.y,
        "flags": flags,
        "source_pid": source_pid,
        "dropped": dropped,
    });

    if event_type == SCROLL_WHEEL {
        let continuous = int(88);
        let line = [int(11), int(12), int(13)];
        let point = [int(96), int(97), int(98)];
        let fixed = [double(93), double(94), double(95)];
        let phase = int(99);
        let momentum = int(123);
        let inverted = int(137);
        text.push_str(&format!(
            " continuous={continuous} line(v={},h={},axis3={}) point(v={},h={},axis3={}) \
             fixed(v={:.3},h={:.3},axis3={:.3}) \
             phase={phase}({}) momentum={momentum}({}) f137={inverted}",
            line[0],
            line[1],
            line[2],
            point[0],
            point[1],
            point[2],
            fixed[0],
            fixed[1],
            fixed[2],
            scroll_phase_name(phase),
            momentum_phase_name(momentum),
        ));
        object["scroll"] = json!({
            "continuous": continuous,
            "line_v": line[0],
            "line_h": line[1],
            "line_axis3": line[2],
            "point_v": point[0],
            "point_h": point[1],
            "point_axis3": point[2],
            "fixed_v": fixed[0],
            "fixed_h": fixed[1],
            "fixed_axis3": fixed[2],
            "phase": phase,
            "momentum_phase": momentum,
            "inverted_137": inverted,
        });
    } else if !LAN_MOUSE_TYPES.contains(&event_type) {
        let mut ints = Map::new();
        let mut doubles = Map::new();
        for field in 0..=255 {
            let i = int(field);
            if i != 0 {
                ints.insert(field.to_string(), i.into());
                text.push_str(&format!(" i{field}={i}"));
            }
        }
        for field in 0..=255 {
            let d = double(field);
            if d != 0.0 {
                let value = if d.is_finite() {
                    json!(d)
                } else {
                    json!(d.to_string())
                };
                doubles.insert(field.to_string(), value);
                text.push_str(&format!(" d{field}={d}"));
            }
        }
        object["int_fields"] = ints.into();
        object["double_fields"] = doubles.into();
    }

    (text, object)
}

/// An installed tap on the creating thread's run loop. Dropping it, on that same
/// thread, removes it.
struct RawTap {
    port: CFMachPortRef,
    source: CFRunLoopSourceRef,
}

impl RawTap {
    /// # Safety
    /// `user_info` must be what `callback` expects and outlive the returned tap.
    unsafe fn new(
        config: &TapConfig,
        options: u32,
        mask: u64,
        callback: TapCallback,
        user_info: *mut c_void,
    ) -> Result<Self, String> {
        let location = match config.location {
            Location::Hid => 0,
            Location::Session => 1,
        };
        let placement = match config.placement {
            Placement::Head => 0,
            Placement::Tail => 1,
        };
        let port = CGEventTapCreate(location, placement, options, mask, callback, user_info);
        if port.is_null() {
            return Err("CGEventTapCreate returned NULL".into());
        }
        let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, port, 0);
        if source.is_null() {
            CFMachPortInvalidate(port);
            CFRelease(port as *const c_void);
            return Err("could not create a run loop source for the tap".into());
        }
        // the caller stores the port in its context before the run loop runs
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
        Ok(RawTap { port, source })
    }
}

impl Drop for RawTap {
    fn drop(&mut self) {
        // SAFETY: port and source were created in `new` and are released once.
        unsafe {
            CGEventTapEnable(self.port, false);
            CFRunLoopRemoveSource(CFRunLoopGetCurrent(), self.source, kCFRunLoopCommonModes);
            CFMachPortInvalidate(self.port);
            CFRelease(self.source as *const c_void);
            CFRelease(self.port as *const c_void);
        }
    }
}

/// What the active tap did, readable from other threads.
struct ActiveStats {
    dropped: [AtomicU64; COUNTED_TYPES],
    timeouts: AtomicU64,
    /// false once the system disabled the tap for good
    enabled: AtomicBool,
    /// Nothing is dropped until this is set: only once both taps are installed,
    /// so a trial that fails during startup never swallows an event. Cleared
    /// again if the listen-only tap stops working, so nothing is dropped
    /// without telemetry.
    armed: AtomicBool,
}

struct ActiveContext {
    log: Log,
    consume: Consume,
    deadline: Option<Instant>,
    port: Cell<CFMachPortRef>,
    stats: Arc<ActiveStats>,
}

/// The system holds input until this returns: no field dumps, formatting,
/// allocation or blocking here.
unsafe extern "C" fn active_callback(
    _proxy: *const c_void,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    // SAFETY: user_info is the ActiveContext that outlives the tap.
    let context = &*(user_info as *const ActiveContext);
    match event_type {
        TAP_DISABLED_BY_TIMEOUT => {
            let port = context.port.get();
            CGEventTapEnable(port, true);
            let ok = CGEventTapIsEnabled(port);
            if !ok {
                context.stats.enabled.store(false, Ordering::Relaxed);
            }
            context.stats.timeouts.fetch_add(1, Ordering::Relaxed);
            context.log.active(ActiveNote::ReEnabled {
                ms: context.log.ms(),
                ok,
            });
            return event;
        }
        TAP_DISABLED_BY_USER_INPUT => {
            context.stats.enabled.store(false, Ordering::Relaxed);
            context.log.active(ActiveNote::DisabledByUserInput {
                ms: context.log.ms(),
            });
            return event;
        }
        _ => {}
    }
    if event.is_null()
        || !context.stats.armed.load(Ordering::Acquire)
        || shutdown_requested(context.deadline)
        || !should_drop(event_type, Some(context.consume))
    {
        return event;
    }
    if let Some(count) = context.stats.dropped.get(event_type as usize) {
        count.fetch_add(1, Ordering::Relaxed);
    }
    context.log.active(ActiveNote::Dropped {
        ms: context.log.ms(),
        event_type,
        event_timestamp: CGEventGetTimestamp(event),
    });
    ptr::null_mut()
}

/// The dropping tap, on a thread of its own so that it never waits behind the
/// telemetry callback. Dropping this removes the tap.
struct ActiveTap {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    stats: Arc<ActiveStats>,
}

impl ActiveTap {
    fn spawn(config: TapConfig, consume: Consume, log: Log) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(ActiveStats {
            dropped: std::array::from_fn(|_| AtomicU64::new(0)),
            timeouts: AtomicU64::new(0),
            enabled: AtomicBool::new(true),
            armed: AtomicBool::new(false),
        });
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let (stop, stats) = (stop.clone(), stats.clone());
            thread::spawn(move || {
                // SAFETY: only changes the scheduling class of this thread.
                unsafe {
                    libc::pthread_set_qos_class_self_np(
                        libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                        0,
                    );
                }
                // declared before the tap, so dropped after it
                let context = ActiveContext {
                    log,
                    consume,
                    deadline: config.deadline,
                    port: Cell::new(ptr::null_mut()),
                    stats,
                };
                let user_info = &context as *const ActiveContext as *mut c_void;
                // SAFETY: the context lives until the end of this closure.
                let tap = unsafe {
                    RawTap::new(
                        &config,
                        OPTION_ACTIVE,
                        active_mask(consume),
                        active_callback,
                        user_info,
                    )
                };
                let tap = match tap {
                    Ok(tap) => tap,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                context.port.set(tap.port);
                // SAFETY: the port is valid while `tap` lives.
                unsafe { CGEventTapEnable(tap.port, true) };
                let _ = ready_tx.send(Ok(()));
                while !stop.load(Ordering::SeqCst) && !shutdown_requested(config.deadline) {
                    // SAFETY: runs this thread's run loop for a short slice.
                    let result = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0) };
                    if result == kCFRunLoopRunFinished {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            })
        };
        let active = ActiveTap {
            stop,
            thread: Some(thread),
            stats,
        };
        ready_rx
            .recv()
            .map_err(|_| "the active tap thread ended unexpectedly".to_string())??;
        Ok(active)
    }

    fn remove(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ActiveTap {
    fn drop(&mut self) {
        self.remove();
    }
}

struct ListenContext {
    log: Log,
    config: TapConfig,
    port: Cell<CFMachPortRef>,
    /// set once the active tap exists, before this thread's run loop runs
    active: OnceCell<Arc<ActiveStats>>,
    /// per event type: (seen, marked dropped). The callback only runs on the run
    /// loop of the creating thread.
    counts: RefCell<BTreeMap<u32, (u64, u64)>>,
}

unsafe extern "C" fn listen_callback(
    _proxy: *const c_void,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    // SAFETY: user_info is the boxed ListenContext owned by `ListenTap`, which
    // outlives the tap's registration.
    let context = &*(user_info as *const ListenContext);
    if shutdown_requested(context.config.deadline) {
        return event;
    }
    let log = &context.log;
    let ms = log.ms();

    match event_type {
        TAP_DISABLED_BY_TIMEOUT => {
            let port = context.port.get();
            CGEventTapEnable(port, true);
            let ok = CGEventTapIsEnabled(port);
            let disarmed = !ok && disarm_active(context);
            log.notice(
                format!(
                    "{ms:10.1} listen tap disabled by timeout, {}{}",
                    if ok { "re-enabled" } else { "re-enable FAILED" },
                    if disarmed {
                        "; active tap disarmed, nothing more is dropped"
                    } else {
                        ""
                    }
                ),
                json!({"source": "meta", "ms": ms, "tap": "disabled_by_timeout", "active": false,
                       "reenabled": ok, "active_disarmed": disarmed}),
            );
            return event;
        }
        TAP_DISABLED_BY_USER_INPUT => {
            let disarmed = disarm_active(context);
            log.notice(
                format!(
                    "{ms:10.1} listen tap disabled by user input, no more tap events{}",
                    if disarmed {
                        "; active tap disarmed, nothing more is dropped"
                    } else {
                        ""
                    }
                ),
                json!({"source": "meta", "ms": ms, "tap": "disabled_by_user_input", "active": false,
                       "active_disarmed": disarmed}),
            );
            return event;
        }
        _ => {}
    }
    if event.is_null() {
        return event;
    }

    // This tap is upstream of the active one, so the mark is what the active
    // tap's filter will do. Its own `tap_drop` records are what it did.
    let dropped = context.active.get().is_some_and(|stats| {
        stats.enabled.load(Ordering::Relaxed)
            && stats.armed.load(Ordering::Acquire)
            && should_drop(event_type, context.config.consume)
    });
    {
        let mut counts = context.counts.borrow_mut();
        let count = counts.entry(event_type).or_default();
        count.0 += 1;
        count.1 += u64::from(dropped);
    }

    if !(context.config.quiet_moves && MOUSE_MOVES.contains(&event_type)) {
        let (text, object) = describe(event_type, event, ms, dropped);
        log.event(text, object);
    }

    event
}

/// Stop the active tap from dropping once telemetry is gone. Returns whether
/// there was an armed active tap.
fn disarm_active(context: &ListenContext) -> bool {
    context
        .active
        .get()
        .is_some_and(|stats| stats.armed.swap(false, Ordering::AcqRel))
}

/// The telemetry tap. It cannot drop or delay anything.
struct ListenTap {
    // field order: the tap is removed before its context is freed
    _tap: RawTap,
    context: Box<ListenContext>,
}

impl ListenTap {
    fn new(config: TapConfig, log: Log) -> Result<Self, String> {
        let context = Box::new(ListenContext {
            log,
            config,
            port: Cell::new(ptr::null_mut()),
            active: OnceCell::new(),
            counts: Default::default(),
        });
        let user_info = &*context as *const ListenContext as *mut c_void;
        // SAFETY: the context is boxed and kept alive until the tap is removed.
        let tap = unsafe {
            RawTap::new(
                &config,
                OPTION_LISTEN_ONLY,
                config.mask.bits(),
                listen_callback,
                user_info,
            )?
        };
        context.port.set(tap.port);
        // SAFETY: the port is valid while `tap` lives.
        unsafe { CGEventTapEnable(tap.port, true) };
        Ok(ListenTap { _tap: tap, context })
    }
}

/// The installed taps. Dropping this removes them, the active one first.
pub struct Taps {
    active: Option<ActiveTap>,
    listen: ListenTap,
}

impl Taps {
    /// Install the listen-only tap on the current thread's run loop and, with
    /// `--consume`, the active tap on its own thread. Both or neither.
    ///
    /// The listen-only tap must be upstream, to see events before they are
    /// dropped. A head insert goes before the existing taps and a tail insert
    /// after them, which decides the creation order.
    pub fn new(config: TapConfig, log: Log) -> Result<Self, String> {
        let listen_tap =
            || ListenTap::new(config, log.clone()).map_err(|e| format!("listen-only tap: {e}"));
        let Some(consume) = config.consume else {
            return Ok(Taps {
                active: None,
                listen: listen_tap()?,
            });
        };
        let active_tap = || {
            ActiveTap::spawn(config, consume, log.clone()).map_err(|e| format!("active tap: {e}"))
        };
        let (active, listen) = match config.placement {
            Placement::Head => {
                let active = active_tap()?;
                (active, listen_tap()?)
            }
            Placement::Tail => {
                let listen = listen_tap()?;
                (active_tap()?, listen)
            }
        };
        let _ = listen.context.active.set(active.stats.clone());
        // Both taps are installed: only now may the active tap drop anything.
        active.stats.armed.store(true, Ordering::Release);
        Ok(Taps {
            active: Some(active),
            listen,
        })
    }

    /// Remove the taps and return the event totals for the exit report.
    pub fn finish(mut self) -> (String, Value) {
        if let Some(active) = self.active.as_mut() {
            active.remove();
        }
        let counts = self.listen.context.counts.borrow();
        let mut text = String::from("tap event totals (listen-only telemetry):");
        if counts.is_empty() {
            text.push_str(" none");
        }
        let mut totals = Vec::new();
        for (&event_type, &(seen, dropped)) in counts.iter() {
            let name = type_name(event_type);
            text.push_str(&format!("\n  {event_type:>3} {name}: {seen}"));
            if dropped > 0 {
                text.push_str(&format!(" ({dropped} marked dropped)"));
            }
            totals
                .push(json!({"type": event_type, "name": name, "seen": seen, "dropped": dropped}));
        }
        let mut object = json!({"source": "tap_totals", "totals": totals});

        if let Some(active) = &self.active {
            text.push_str("\nactive tap, actually dropped:");
            let mut drops = Vec::new();
            for (event_type, count) in active.stats.dropped.iter().enumerate() {
                let count = count.load(Ordering::Relaxed);
                if count > 0 {
                    let name = type_name(event_type as u32);
                    text.push_str(&format!("\n  {event_type:>3} {name}: {count}"));
                    drops.push(json!({"type": event_type, "name": name, "dropped": count}));
                }
            }
            if drops.is_empty() {
                text.push_str(" none");
            }
            let timeouts = active.stats.timeouts.load(Ordering::Relaxed);
            if timeouts > 0 {
                text.push_str(&format!("\n  disabled by timeout {timeouts} time(s)"));
            }
            object["active_drops"] = drops.into();
            object["active_timeouts"] = timeouts.into();
        }
        (text, object)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreate(source: *const c_void) -> CGEventRef;
        fn CGEventSetType(event: CGEventRef, event_type: u32);
        fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    }

    const ALL_CONSUME: [Consume; 3] = [
        Consume::Gestures,
        Consume::Scroll,
        Consume::GesturesAndScroll,
    ];

    #[test]
    fn never_drops_keyboard_mouse_or_anything_unlisted() {
        for consume in ALL_CONSUME {
            for event_type in (0..64).chain([TAP_DISABLED_BY_TIMEOUT, TAP_DISABLED_BY_USER_INPUT]) {
                if matches!(event_type, 18..=20 | 22 | 29..=32) {
                    continue;
                }
                assert!(!should_drop(event_type, Some(consume)), "{event_type}");
            }
        }
    }

    #[test]
    fn drops_only_the_selected_family() {
        assert!(!should_drop(SCROLL_WHEEL, None));
        assert!(!should_drop(29, None));
        assert!(should_drop(29, Some(Consume::Gestures)));
        assert!(!should_drop(SCROLL_WHEEL, Some(Consume::Gestures)));
        assert!(should_drop(SCROLL_WHEEL, Some(Consume::Scroll)));
        assert!(!should_drop(29, Some(Consume::Scroll)));
        assert!(should_drop(29, Some(Consume::GesturesAndScroll)));
        assert!(should_drop(SCROLL_WHEEL, Some(Consume::GesturesAndScroll)));
    }

    #[test]
    fn active_mask_has_no_keyboard_or_mouse_bits() {
        // buttons, motion, drags, enter/exit, keys, modifiers, tablet
        let input: [u32; 18] = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 23, 24, 25, 26, 27, 14,
        ];
        let input = input.iter().fold(0u64, |m, t| m | 1 << t);
        let gestures = GESTURE_TYPES.iter().fold(0u64, |m, t| m | 1 << t);
        for consume in ALL_CONSUME {
            assert_eq!(active_mask(consume) & input, 0, "{consume:?}");
        }
        assert_eq!(active_mask(Consume::Gestures), gestures);
        assert_eq!(active_mask(Consume::Scroll), 1 << SCROLL_WHEEL);
        assert_eq!(
            active_mask(Consume::GesturesAndScroll),
            gestures | 1 << SCROLL_WHEEL
        );
    }

    #[test]
    fn lan_mouse_mask_has_no_gesture_bits() {
        let mask = Mask::LanMouse.bits();
        assert_eq!(mask.count_ones(), 14);
        assert!(GESTURE_TYPES.iter().all(|t| mask & (1 << t) == 0));
    }

    #[test]
    fn describes_scroll_and_dumps_unknown_types() {
        // synthetic events that are only inspected, never posted
        unsafe {
            let event = CGEventCreate(ptr::null());
            assert!(!event.is_null());
            CGEventSetType(event, SCROLL_WHEEL);
            CGEventSetIntegerValueField(event, 99, 2);
            CGEventSetIntegerValueField(event, 98, -3);
            let (text, object) = describe(SCROLL_WHEEL, event, 1.0, false);
            assert!(text.contains("phase=2(changed)"), "{text}");
            assert_eq!(object["scroll"]["phase"], 2);
            assert_eq!(object["scroll"]["point_axis3"], -3);
            assert!(object.get("int_fields").is_none());

            CGEventSetType(event, 29);
            let (text, object) = describe(29, event, 1.0, true);
            assert!(text.contains("Gesture"), "{text}");
            assert!(text.contains("DROPPED"), "{text}");
            assert!(object["int_fields"].is_object());
            assert!(object["double_fields"].is_object());
            CFRelease(event as *const c_void);
        }
    }
}
