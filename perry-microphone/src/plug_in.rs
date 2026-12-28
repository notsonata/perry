//! What Core Audio calls.

use std::{
    ffi::c_void,
    ptr::{self, NonNull},
    slice,
    sync::atomic::{
        AtomicPtr, AtomicU32,
        Ordering::{Acquire, Relaxed, Release},
    },
};

use objc2_core_audio::*;
use objc2_core_foundation::{CFString, CFUUID, CFUUIDBytes, HRESULT, ULONG};

use crate::{
    abi::{Boolean, Cycle, Driver, Host, Interface, Status},
    clock::Clock,
    objects::{self, Object, Value, is_settable, property},
    ring::{Frame, Ring, time},
};

/// what is played and not recorded yet
static RING: Ring = Ring::new();
static CLOCK: Clock = Clock::new();
static HOST: AtomicPtr<Host> = AtomicPtr::new(ptr::null_mut());
/// Only counted because it has to be. The plug-in is never unloaded.
static USERS: AtomicU32 = AtomicU32::new(0);

static INTERFACE: Interface = Interface {
    reserved: ptr::null_mut(),
    query_interface,
    add_ref,
    release,
    initialize,
    create_device,
    destroy_device,
    add_device_client: has_client,
    remove_device_client: has_client,
    perform_device_configuration_change: change_nothing,
    abort_device_configuration_change: change_nothing,
    has_property,
    is_property_settable,
    get_property_data_size,
    get_property_data,
    set_property_data,
    start_io,
    stop_io,
    get_zero_time_stamp,
    will_do_io_operation,
    begin_io_operation: phase,
    do_io_operation,
    end_io_operation: phase,
};

struct Instance(*const Interface);
// SAFETY: what it points to is never written to
unsafe impl Sync for Instance {}
static INSTANCE: Instance = Instance(&INTERFACE);

fn driver() -> Driver {
    &raw const INSTANCE.0
}

const NO_ERROR: Status = kAudioHardwareNoError;
/// `E_NOINTERFACE` and `E_POINTER` of `CFPlugInCOM.h`
const NO_INTERFACE: HRESULT = 0x8000_0004_u32 as i32;
const NO_POINTER: HRESULT = 0x8000_0005_u32 as i32;

const UNKNOWN: CFUUIDBytes = uuid(0x0000_0000_0000_0000_C000_0000_0000_0046);
const PLUG_IN_TYPE: CFUUIDBytes = uuid(0x443A_BAB8_E7B3_491A_B985_BEB9_1870_30DB);
const DRIVER_INTERFACE: CFUUIDBytes = uuid(0xEEA5_773D_CC43_49F1_8E00_8F96_E7D2_3B17);

const fn uuid(uuid: u128) -> CFUUIDBytes {
    let [
        byte0,
        byte1,
        byte2,
        byte3,
        byte4,
        byte5,
        byte6,
        byte7,
        byte8,
        byte9,
        byte10,
        byte11,
        byte12,
        byte13,
        byte14,
        byte15,
    ] = uuid.to_be_bytes();
    CFUUIDBytes {
        byte0,
        byte1,
        byte2,
        byte3,
        byte4,
        byte5,
        byte6,
        byte7,
        byte8,
        byte9,
        byte10,
        byte11,
        byte12,
        byte13,
        byte14,
        byte15,
    }
}

/// What a plug-in begins with. `Info.plist` has its name.
///
/// # Safety
/// `kind` has to be null or a `CFUUID`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PerryMicrophone_Create(
    _allocator: *const c_void,
    kind: *const CFUUID,
) -> *mut c_void {
    // SAFETY: as promised
    match unsafe { kind.as_ref() } {
        Some(kind) if kind.uuid_bytes() == PLUG_IN_TYPE => {
            USERS.fetch_add(1, Relaxed);
            driver().cast_mut().cast()
        }
        _ => ptr::null_mut(),
    }
}

unsafe extern "C" fn query_interface(
    this: *mut c_void,
    wanted: CFUUIDBytes,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: it is null, or there is room for a pointer
    let Some(out) = (unsafe { out.as_mut() }) else {
        return NO_POINTER;
    };
    let is_known = wanted == UNKNOWN || wanted == DRIVER_INTERFACE;
    if !is_known || !ptr::eq(this.cast_const().cast(), driver()) {
        *out = ptr::null_mut();
        return NO_INTERFACE;
    }
    USERS.fetch_add(1, Relaxed);
    *out = this;
    0
}

unsafe extern "C" fn add_ref(_: *mut c_void) -> ULONG {
    USERS.fetch_add(1, Relaxed).wrapping_add(1)
}

unsafe extern "C" fn release(_: *mut c_void) -> ULONG {
    let one_less = |users: u32| Some(users.saturating_sub(1));
    let before = USERS.fetch_update(Relaxed, Relaxed, one_less);
    before.unwrap_or(0).saturating_sub(1)
}

unsafe extern "C" fn initialize(this: Driver, host: *const Host) -> Status {
    if !ptr::eq(this, driver()) {
        return kAudioHardwareBadObjectError;
    }
    // it stays for as long as the plug-in is loaded
    HOST.store(host.cast_mut(), Release);
    CLOCK.now();
    NO_ERROR
}

unsafe extern "C" fn create_device(
    _: Driver,
    _: *const c_void,
    _: *const c_void,
    _: *mut AudioObjectID,
) -> Status {
    kAudioHardwareUnsupportedOperationError
}

unsafe extern "C" fn destroy_device(_: Driver, _: AudioObjectID) -> Status {
    kAudioHardwareUnsupportedOperationError
}

/// `Err` with what is to be returned, if there is no such device
fn device(this: Driver, id: AudioObjectID) -> Result<&'static objects::Device, Status> {
    let device = ptr::eq(this, driver()).then(|| objects::device(id));
    device.flatten().ok_or(kAudioHardwareBadObjectError)
}

fn status(result: Result<(), Status>) -> Status {
    result.err().unwrap_or(NO_ERROR)
}

/// who the programs are does not matter
unsafe extern "C" fn has_client(this: Driver, id: AudioObjectID, _: *const c_void) -> Status {
    status(device(this, id).map(drop))
}

/// Nothing of a device ever changes, so this is never asked for.
unsafe extern "C" fn change_nothing(
    this: Driver,
    id: AudioObjectID,
    _: u64,
    _: *mut c_void,
) -> Status {
    status(device(this, id).map(drop))
}

/// The object and the address, if both are right as such.
///
/// # Safety
/// `address` has to be null or an address.
unsafe fn asked(
    this: Driver,
    id: AudioObjectID,
    address: *const AudioObjectPropertyAddress,
) -> Result<(Object, AudioObjectPropertyAddress), Status> {
    let object = ptr::eq(this, driver()).then(|| Object::find(id));
    let object = object.flatten().ok_or(kAudioHardwareBadObjectError)?;
    // SAFETY: as promised
    let address = unsafe { address.as_ref() };
    Ok((object, *address.ok_or(kAudioHardwareIllegalOperationError)?))
}

unsafe extern "C" fn has_property(
    this: Driver,
    id: AudioObjectID,
    _: i32,
    address: *const AudioObjectPropertyAddress,
) -> Boolean {
    // SAFETY: Core Audio gives an address
    let asked = unsafe { asked(this, id, address) };
    asked
        .is_ok_and(|(object, address)| property(object, address, None).is_some())
        .into()
}

unsafe extern "C" fn is_property_settable(
    this: Driver,
    id: AudioObjectID,
    _: i32,
    address: *const AudioObjectPropertyAddress,
    out: *mut Boolean,
) -> Status {
    let answer = || {
        // SAFETY: Core Audio gives an address, and room for the answer
        let (asked, out) = unsafe { (asked(this, id, address)?, out.as_mut()) };
        let (object, address) = asked;
        property(object, address, None).ok_or(kAudioHardwareUnknownPropertyError)?;
        *out.ok_or(kAudioHardwareIllegalOperationError)? =
            is_settable(object, address.mSelector).into();
        Ok(())
    };
    status(answer())
}

unsafe extern "C" fn get_property_data_size(
    this: Driver,
    id: AudioObjectID,
    _: i32,
    address: *const AudioObjectPropertyAddress,
    _: u32,
    _: *const c_void,
    size: *mut u32,
) -> Status {
    let answer = || {
        // SAFETY: Core Audio gives an address, and room for the size
        let (asked, size) = unsafe { (asked(this, id, address)?, size.as_mut()) };
        let value = property(asked.0, asked.1, None).ok_or(kAudioHardwareUnknownPropertyError)?;
        *size.ok_or(kAudioHardwareIllegalOperationError)? = value.size() as u32;
        Ok(())
    };
    status(answer())
}

unsafe extern "C" fn get_property_data(
    this: Driver,
    id: AudioObjectID,
    _: i32,
    address: *const AudioObjectPropertyAddress,
    qualifier_size: u32,
    qualifier: *const c_void,
    room: u32,
    size: *mut u32,
    data: *mut c_void,
) -> Status {
    let answer = || {
        // SAFETY: Core Audio gives an address, and room for the size
        let (asked, size) = unsafe { (asked(this, id, address)?, size.as_mut()) };
        let (object, address) = asked;
        let size = size.ok_or(kAudioHardwareIllegalOperationError)?;
        let uid = if address.mSelector == kAudioPlugInPropertyTranslateUIDToDevice {
            if qualifier_size as usize != size_of::<*const CFString>() || qualifier.is_null() {
                return Err(kAudioHardwareBadPropertySizeError);
            }
            // SAFETY: with this question comes a string, which is there until it is answered
            unsafe {
                qualifier
                    .cast::<*const CFString>()
                    .read_unaligned()
                    .as_ref()
            }
        } else {
            None
        };
        let value: Value =
            property(object, address, uid).ok_or(kAudioHardwareUnknownPropertyError)?;
        if data.is_null() {
            return Err(kAudioHardwareIllegalOperationError);
        }
        // SAFETY: Core Audio gives as much room as it says
        *size = unsafe { value.write(data, room as usize)? } as u32;
        Ok(())
    };
    status(answer())
}

unsafe extern "C" fn set_property_data(
    this: Driver,
    id: AudioObjectID,
    _: i32,
    address: *const AudioObjectPropertyAddress,
    _: u32,
    _: *const c_void,
    size: u32,
    data: *const c_void,
) -> Status {
    let answer = || {
        // SAFETY: Core Audio gives an address
        let (object, address) = unsafe { asked(this, id, address)? };
        property(object, address, None).ok_or(kAudioHardwareUnknownPropertyError)?;
        if data.is_null() {
            return Err(kAudioHardwareIllegalOperationError);
        }
        // SAFETY: Core Audio gives as many bytes as it says
        if unsafe { objects::set(object, address.mSelector, data, size as usize)? } {
            tell_changed(id, address);
        }
        Ok(())
    };
    status(answer())
}

fn tell_changed(id: AudioObjectID, address: AudioObjectPropertyAddress) {
    let host = HOST.load(Acquire).cast_const();
    // SAFETY: it is null, or what `initialize` was given, which stays
    if let Some(functions) = unsafe { host.as_ref() } {
        // SAFETY: the address is there for the call
        unsafe { (functions.properties_changed)(host, id, 1, &address) };
    }
}

unsafe extern "C" fn start_io(this: Driver, id: AudioObjectID, _: u32) -> Status {
    status(device(this, id).map(|device| {
        let one_more = |runs: u32| Some(runs.saturating_add(1));
        let _ = device.runs.fetch_update(Relaxed, Relaxed, one_more);
    }))
}

unsafe extern "C" fn stop_io(this: Driver, id: AudioObjectID, _: u32) -> Status {
    let stop = |device: &objects::Device| {
        let one_less = |runs: u32| runs.checked_sub(1);
        let stopped = device.runs.fetch_update(Relaxed, Relaxed, one_less);
        stopped.map(drop).map_err(|_| kAudioHardwareNotRunningError)
    };
    status(device(this, id).and_then(stop))
}

unsafe extern "C" fn get_zero_time_stamp(
    this: Driver,
    id: AudioObjectID,
    _: u32,
    sample_time: *mut f64,
    host_time: *mut u64,
    seed: *mut u64,
) -> Status {
    if let Err(e) = device(this, id) {
        return e;
    }
    // SAFETY: Core Audio gives room for each of them
    let out = unsafe { (sample_time.as_mut(), host_time.as_mut(), seed.as_mut()) };
    let (Some(sample_time), Some(host_time), Some(seed)) = out else {
        return kAudioHardwareIllegalOperationError;
    };
    let (frame, host) = CLOCK.now();
    // the time never begins anew
    (*sample_time, *host_time, *seed) = (frame as f64, host, 1);
    NO_ERROR
}

/// the only thing that is done with the sound of this device
fn operation(device: &objects::Device) -> u32 {
    match device.records {
        true => AudioServerPlugInIOOperation::ReadInput.0,
        false => AudioServerPlugInIOOperation::WriteMix.0,
    }
}

unsafe extern "C" fn will_do_io_operation(
    this: Driver,
    id: AudioObjectID,
    _: u32,
    asked: u32,
    will_do: *mut Boolean,
    in_place: *mut Boolean,
) -> Status {
    let device = match device(this, id) {
        Ok(device) => device,
        Err(e) => return e,
    };
    // SAFETY: they are null, or there is room
    let (will_do, in_place) = unsafe { (will_do.as_mut(), in_place.as_mut()) };
    if let Some(will_do) = will_do {
        *will_do = (asked == operation(device)).into();
    }
    if let Some(in_place) = in_place {
        *in_place = true.into();
    }
    NO_ERROR
}

/// nothing to prepare, and nothing to finish
unsafe extern "C" fn phase(
    this: Driver,
    id: AudioObjectID,
    _: u32,
    _: u32,
    _: u32,
    _: *const Cycle,
) -> Status {
    status(device(this, id).map(drop))
}

/// On a thread that may not wait.
unsafe extern "C" fn do_io_operation(
    this: Driver,
    id: AudioObjectID,
    stream: AudioObjectID,
    _: u32,
    asked: u32,
    frames: u32,
    cycle: *const Cycle,
    buffer: *mut c_void,
    _: *mut c_void,
) -> Status {
    let device = match device(this, id) {
        Ok(device) => device,
        Err(e) => return e,
    };
    if device.stream != [stream] {
        return kAudioHardwareBadStreamError;
    }
    // SAFETY: it is null, or belongs to this call
    let cycle = unsafe { cycle.as_ref() };
    let (Some(cycle), Some(buffer)) = (cycle, NonNull::new(buffer.cast::<Frame>())) else {
        return kAudioHardwareIllegalOperationError;
    };
    if asked != operation(device) || !buffer.is_aligned() {
        return kAudioHardwareUnsupportedOperationError;
    }
    // SAFETY: Core Audio gives a buffer with as many frames, in the format of the stream, which
    // belongs to this call
    unsafe {
        if device.records {
            let out = slice::from_raw_parts_mut(buffer.as_ptr(), frames as usize);
            RING.record(time(cycle.input_time.mSampleTime), out);
        } else {
            let played = slice::from_raw_parts(buffer.as_ptr(), frames as usize);
            RING.play(time(cycle.output_time.mSampleTime), played);
        }
    }
    NO_ERROR
}
