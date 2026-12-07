//! Raw contact frames from the private MultitouchSupport framework, loaded at
//! runtime with `dlopen`.
//!
//! The ABI is private and may change. The layout and callback follow
//! [OpenMTInternal.h](https://github.com/Kyome22/OpenMultitouchSupport/blob/main/Framework/OpenMultitouchSupportXCF/OpenMTInternal.h).
//! The same layout and the device-list API also appear in
//! [MultitouchSupport.h](https://github.com/asmagill/hs._asm.undocumented.touchdevice/blob/master/MultitouchSupport.h).
//!
//! ABI assumption: contacts are a contiguous array with a 96-byte stride, as
//! declared by `MTTouch` in OpenMTInternal.h. Nothing at runtime proves it; the
//! sanity checks only catch some of the ways it can be wrong.

use std::{
    ffi::{CStr, c_char, c_void},
    mem,
    sync::{Mutex, MutexGuard, OnceLock},
};

use core_foundation_sys::{
    array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef},
    base::CFRelease,
};
use serde_json::{Value, json};

use crate::{
    logger::Log,
    summary::{Contact, MAX_DECODABLE_CONTACTS, Summary, Tracker, layout_problems},
};

const FRAMEWORK: &CStr =
    c"/System/Library/PrivateFrameworks/MultitouchSupport.framework/MultitouchSupport";

#[repr(C)]
#[derive(Clone, Copy)]
struct MtPoint {
    x: f32,
    y: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MtVector {
    position: MtPoint,
    velocity: MtPoint,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MtTouch {
    frame: i32,
    timestamp: f64,
    identifier: i32,
    state: i32,
    finger_id: i32,
    hand_id: i32,
    normalized: MtVector,
    size: f32,
    pressure: f32,
    angle: f32,
    major_axis: f32,
    minor_axis: f32,
    absolute: MtVector,
    field14: i32,
    field15: i32,
    density: f32,
}

const _: () = {
    assert!(mem::size_of::<MtTouch>() == 96);
    assert!(mem::offset_of!(MtTouch, timestamp) == 8);
    assert!(mem::offset_of!(MtTouch, normalized) == 32);
    assert!(mem::offset_of!(MtTouch, size) == 48);
    assert!(mem::offset_of!(MtTouch, absolute) == 68);
    assert!(mem::offset_of!(MtTouch, density) == 92);
};

type DeviceRef = *const c_void;

// Use the signature of the no-refcon callback in OpenMTInternal.h.
// `count` and `frame` stay `i32` on purpose: on arm64, reading the low 32 bits
// of the register is correct whether the framework passes `int` or `size_t`,
// while reading `size_t` from an `int` argument could pick up garbage in the
// upper 32 bits.
type FrameCallback = unsafe extern "C" fn(
    device: DeviceRef,
    touches: *const MtTouch,
    count: i32,
    timestamp: f64,
    frame: i32,
);

type CreateList = unsafe extern "C" fn() -> CFArrayRef;
type RegisterCallback = unsafe extern "C" fn(DeviceRef, FrameCallback);
type DeviceStart = unsafe extern "C" fn(DeviceRef, i32) -> i32;
type DeviceStop = unsafe extern "C" fn(DeviceRef) -> i32;
type DeviceGetU64 = unsafe extern "C" fn(DeviceRef, *mut u64) -> i32;
type DeviceGetDimensions = unsafe extern "C" fn(DeviceRef, *mut i32, *mut i32) -> i32;
type DeviceIsBuiltIn = unsafe extern "C" fn(DeviceRef) -> bool;

struct State {
    log: Log,
    /// Device addresses in list order and their sequence trackers.
    devices: Vec<(usize, Tracker)>,
    warnings: u64,
    frames: u64,
    suspect_frames: u64,
    accepting_frames: bool,
}

/// The framework's callback carries no user pointer.
static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    /// Rate limited: a layout mismatch would otherwise warn on every frame.
    fn warn(&mut self, message: String) {
        self.warnings += 1;
        if self.warnings <= 10 || self.warnings.is_multiple_of(500) {
            let ms = self.log.ms();
            self.log.notice(
                format!(
                    "{ms:10.1} WARNING mt layout suspect (#{}): {message}",
                    self.warnings
                ),
                json!({"source": "mt_warning", "ms": ms, "message": message}),
            );
        }
    }

    fn summary(&self, device: usize, s: Summary) {
        let ms = self.log.ms();
        self.log.notice(
            format!(
                "{ms:10.1} mt SEQUENCE dev={device} max_fingers={} duration={:.0}ms \
                 centroid_delta=({:+.3},{:+.3}) spread={:.3}->{:.3} ({:+.3})",
                s.max_fingers,
                s.duration_ms,
                s.dx,
                s.dy,
                s.spread_start,
                s.spread_end,
                s.spread_end - s.spread_start,
            ),
            json!({
                "source": "mt_summary",
                "ms": ms,
                "device": device,
                "max_fingers": s.max_fingers,
                "duration_ms": s.duration_ms,
                "centroid_dx": s.dx,
                "centroid_dy": s.dy,
                "spread_start": s.spread_start,
                "spread_end": s.spread_end,
                "spread_delta": s.spread_end - s.spread_start,
            }),
        );
    }
}

unsafe extern "C" fn contact_frame(
    device: DeviceRef,
    touches: *const MtTouch,
    count: i32,
    timestamp: f64,
    frame: i32,
) {
    let Some(state) = STATE.get() else { return };
    let mut state = lock(state);
    if !state.accepting_frames {
        return;
    }
    let Some(index) = state
        .devices
        .iter()
        .position(|(addr, _)| *addr == device as usize)
    else {
        return;
    };
    let ms = state.log.ms();
    state.frames += 1;

    // checked before the contact array is touched
    let problem = if !(0..=MAX_DECODABLE_CONTACTS).contains(&count) {
        Some("contact count out of range")
    } else if count > 0 && (touches.is_null() || !touches.is_aligned()) {
        Some("null or misaligned contact pointer")
    } else {
        None
    };
    if let Some(problem) = problem {
        state.suspect_frames += 1;
        state.warn(format!(
            "dev={index} frame={frame} contacts={count}: {problem}"
        ));
        state.log.event(
            format!("{ms:10.1} mt dev={index} frame={frame} t={timestamp:.4} contacts={count} (undecoded)"),
            json!({
                "source": "mt", "ms": ms, "device": index, "frame": frame,
                "timestamp": timestamp, "contacts": count, "decode_error": problem,
            }),
        );
        return;
    }
    let raw: &[MtTouch] = if count == 0 {
        &[]
    } else {
        // SAFETY: the framework passes `count` contiguous touches that are
        // valid for the duration of the callback.
        std::slice::from_raw_parts(touches, count as usize)
    };

    let contacts: Vec<Contact> = raw
        .iter()
        .map(|t| Contact {
            identifier: t.identifier,
            state: t.state,
            x: t.normalized.position.x,
            y: t.normalized.position.y,
            vx: t.normalized.velocity.x,
            vy: t.normalized.velocity.y,
            size: t.size,
            angle: t.angle,
            major: t.major_axis,
            minor: t.minor_axis,
        })
        .collect();
    let mut problems = layout_problems(&contacts);
    // every contact repeats the frame number; a wrong struct size shows up here
    if let Some(i) = raw.iter().position(|t| t.frame != frame) {
        problems.push(format!(
            "contact {i} has frame {} in callback frame {frame}",
            raw[i].frame
        ));
    }
    if !timestamp.is_finite() {
        problems.push(format!("implausible timestamp {timestamp}"));
    }
    let suspect = !problems.is_empty();
    if suspect {
        state.suspect_frames += 1;
        for problem in &problems {
            state.warn(problem.clone());
        }
    }

    let down = contacts.iter().filter(|c| c.is_down()).count();
    let mut text = format!(
        "{ms:10.1} mt dev={index} frame={frame} t={timestamp:.4} contacts={count} down={down}"
    );
    let mut fingers: Vec<Value> = Vec::with_capacity(raw.len());
    for c in &contacts {
        text.push_str(&format!(
            " | id={} st={} pos=({:.3},{:.3}) vel=({:+.2},{:+.2}) size={:.2} angle={:.2} \
             axes={:.1}x{:.1}",
            c.identifier, c.state, c.x, c.y, c.vx, c.vy, c.size, c.angle, c.major, c.minor
        ));
        fingers.push(json!({
            "id": c.identifier,
            "state": c.state,
            "x": c.x,
            "y": c.y,
            "vx": c.vx,
            "vy": c.vy,
            "size": c.size,
            "angle": c.angle,
            "major": c.major,
            "minor": c.minor,
        }));
    }
    if suspect {
        text.push_str(" SUSPECT");
    }
    state.log.event(
        text,
        json!({
            "source": "mt",
            "ms": ms,
            "device": index,
            "frame": frame,
            "timestamp": timestamp,
            "contacts": count,
            "down": down,
            "fingers": fingers,
            "suspect": problems,
        }),
    );

    // A suspect frame must not shape or end a sequence. It also breaks
    // continuity (it may have been the lift), so the open sequence is
    // discarded rather than merged with whatever comes next.
    if suspect {
        if state.devices[index].1.abandon() {
            state.log.notice(
                format!("{ms:10.1} mt device {index}: open sequence discarded after a suspect frame"),
                json!({"source": "mt_sequence_discarded", "ms": ms, "device": index, "frame": frame}),
            );
        }
        return;
    }
    if let Some(summary) = state.devices[index].1.push(timestamp, &contacts) {
        state.summary(index, summary);
    }
}

/// # Safety
/// `T` must be the function pointer type matching the symbol.
unsafe fn symbol<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    let pointer = libc::dlsym(handle, name.as_ptr());
    assert_eq!(mem::size_of::<T>(), mem::size_of::<*mut c_void>());
    (!pointer.is_null()).then(|| mem::transmute_copy(&pointer))
}

unsafe fn dl_error() -> String {
    let error: *const c_char = libc::dlerror();
    if error.is_null() {
        "unknown error".into()
    } else {
        CStr::from_ptr(error).to_string_lossy().into_owned()
    }
}

struct DeviceList(CFArrayRef);

impl Drop for DeviceList {
    fn drop(&mut self) {
        // SAFETY: MTDeviceCreateList returned this owned CF array.
        unsafe { CFRelease(self.0.cast()) }
    }
}

/// Started devices. Dropping this unregisters the callbacks and stops them.
pub struct Multitouch {
    devices: Vec<DeviceRef>,
    _list: DeviceList,
    log: Log,
    unregister: RegisterCallback,
    stop: DeviceStop,
}

impl Multitouch {
    /// Register on every multitouch device and start it. May only be called
    /// once per process.
    pub fn start(log: Log) -> Result<Self, String> {
        // SAFETY: symbol types follow the reference headers above. Keep the
        // framework loaded for the process lifetime because it owns the callback
        // threads. Hold the CF array until after the registrations are removed.
        unsafe {
            let handle = libc::dlopen(FRAMEWORK.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                return Err(format!("dlopen MultitouchSupport: {}", dl_error()));
            }
            macro_rules! required {
                ($ty:ty, $name:literal) => {
                    symbol::<$ty>(handle, $name)
                        .ok_or_else(|| format!("missing symbol {:?}", $name))?
                };
            }
            let create_list = required!(CreateList, c"MTDeviceCreateList");
            let register = required!(RegisterCallback, c"MTRegisterContactFrameCallback");
            let unregister = required!(RegisterCallback, c"MTUnregisterContactFrameCallback");
            let start = required!(DeviceStart, c"MTDeviceStart");
            let stop = required!(DeviceStop, c"MTDeviceStop");
            let device_id = symbol::<DeviceGetU64>(handle, c"MTDeviceGetDeviceID");
            let built_in = symbol::<DeviceIsBuiltIn>(handle, c"MTDeviceIsBuiltIn");
            let surface =
                symbol::<DeviceGetDimensions>(handle, c"MTDeviceGetSensorSurfaceDimensions");

            let list = create_list();
            if list.is_null() {
                return Err("MTDeviceCreateList returned NULL".into());
            }
            let list = DeviceList(list);
            let all: Vec<DeviceRef> = (0..CFArrayGetCount(list.0))
                .map(|i| CFArrayGetValueAtIndex(list.0, i))
                .filter(|device| !device.is_null())
                .collect();
            if all.is_empty() {
                return Err("no multitouch devices found".into());
            }

            if STATE
                .set(Mutex::new(State {
                    log: log.clone(),
                    devices: all
                        .iter()
                        .map(|&d| (d as usize, Tracker::default()))
                        .collect(),
                    warnings: 0,
                    frames: 0,
                    suspect_frames: 0,
                    accepting_frames: true,
                }))
                .is_err()
            {
                return Err("multitouch already started".into());
            }
            log.record(
                format!(
                    "mt ABI assumption (unverified): {}-byte contact stride, layout from \
                     OpenMultitouchSupport OpenMTInternal.h",
                    mem::size_of::<MtTouch>()
                ),
                json!({
                    "source": "meta",
                    "mt_contact_stride": mem::size_of::<MtTouch>(),
                    "mt_layout_source": "OpenMultitouchSupport OpenMTInternal.h",
                }),
            );
            let mut multitouch = Multitouch {
                devices: Vec::new(),
                _list: list,
                log,
                unregister,
                stop,
            };
            for (index, &device) in all.iter().enumerate() {
                let mut id = 0;
                let id = device_id.filter(|f| f(device, &mut id) == 0).map(|_| id);
                let built_in = built_in.map(|f| f(device));
                let (mut width, mut height) = (0, 0);
                let dimensions = surface
                    .filter(|f| f(device, &mut width, &mut height) == 0)
                    .map(|_| (width, height));

                register(device, contact_frame);
                let status = start(device, 0);
                multitouch.log.record(
                    format!(
                        "mt device {index}: id={id:?} built_in={built_in:?} \
                         surface(1/100 mm)={dimensions:?} start_status={status}"
                    ),
                    json!({
                        "source": "mt_device",
                        "device": index,
                        "device_id": id,
                        "built_in": built_in,
                        "surface_width": dimensions.map(|d| d.0),
                        "surface_height": dimensions.map(|d| d.1),
                        "start_status": status,
                    }),
                );
                if status == 0 {
                    multitouch.devices.push(device);
                } else {
                    unregister(device, contact_frame);
                }
            }
            if multitouch.devices.is_empty() {
                return Err("no multitouch device could be started".into());
            }
            Ok(multitouch)
        }
    }
}

impl Drop for Multitouch {
    fn drop(&mut self) {
        let Some(state) = STATE.get() else { return };
        lock(state).accepting_frames = false;
        // no lock is held here: stopping may wait for a running callback
        for &device in &self.devices {
            // SAFETY: devices come from the retained device list.
            unsafe {
                (self.unregister)(device, contact_frame);
                let status = (self.stop)(device);
                if status != 0 {
                    self.log.line(format!("MTDeviceStop returned {status}"));
                }
            }
        }
        // release the lock before logging, which may wait for the writer
        let (frames, suspect, warnings) = {
            let state = lock(state);
            (state.frames, state.suspect_frames, state.warnings)
        };
        self.log.record(
            format!(
                "multitouch stopped, frames={frames}, suspect={suspect}, layout warnings={warnings}"
            ),
            json!({
                "source": "mt_totals", "frames": frames, "suspect_frames": suspect,
                "layout_warnings": warnings,
            }),
        );
    }
}
