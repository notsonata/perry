//! The interface of `CoreAudio/AudioServerPlugIn.h`, which objc2 has only the constants of. The
//! tests use it from the other side.

use std::ffi::c_void;

use objc2_core_audio::{AudioObjectID, AudioObjectPropertyAddress};
use objc2_core_audio_types::AudioTimeStamp;
use objc2_core_foundation::{CFUUIDBytes, HRESULT, ULONG};

pub type Status = i32;
pub type Boolean = u8;
/// a pointer to a pointer to the [`Interface`], as COM has it
pub type Driver = *const *const Interface;

/// `AudioServerPlugInHostInterface`. Only the first function is used.
#[repr(C)]
pub struct Host {
    pub properties_changed: unsafe extern "C" fn(
        host: *const Host,
        object: AudioObjectID,
        count: u32,
        addresses: *const AudioObjectPropertyAddress,
    ) -> Status,
    pub copy_from_storage: *const c_void,
    pub write_to_storage: *const c_void,
    pub delete_from_storage: *const c_void,
    pub request_device_configuration_change: *const c_void,
}

/// `AudioServerPlugInIOCycleInfo`
#[repr(C)]
pub struct Cycle {
    pub counter: u64,
    pub nominal_frames: u32,
    pub current_time: AudioTimeStamp,
    pub input_time: AudioTimeStamp,
    pub output_time: AudioTimeStamp,
    pub main_host_ticks_per_frame: f64,
    pub device_host_ticks_per_frame: f64,
}

type ClientFn = unsafe extern "C" fn(Driver, AudioObjectID, *const c_void) -> Status;
type ChangeFn = unsafe extern "C" fn(Driver, AudioObjectID, u64, *mut c_void) -> Status;
type RunFn = unsafe extern "C" fn(Driver, AudioObjectID, client: u32) -> Status;
type PhaseFn = unsafe extern "C" fn(
    Driver,
    AudioObjectID,
    client: u32,
    operation: u32,
    frames: u32,
    *const Cycle,
) -> Status;

/// `AudioServerPlugInDriverInterface`
#[repr(C)]
pub struct Interface {
    pub reserved: *mut c_void,
    pub query_interface:
        unsafe extern "C" fn(*mut c_void, CFUUIDBytes, *mut *mut c_void) -> HRESULT,
    pub add_ref: unsafe extern "C" fn(*mut c_void) -> ULONG,
    pub release: unsafe extern "C" fn(*mut c_void) -> ULONG,
    pub initialize: unsafe extern "C" fn(Driver, *const Host) -> Status,
    pub create_device: unsafe extern "C" fn(
        Driver,
        description: *const c_void,
        client: *const c_void,
        *mut AudioObjectID,
    ) -> Status,
    pub destroy_device: unsafe extern "C" fn(Driver, AudioObjectID) -> Status,
    pub add_device_client: ClientFn,
    pub remove_device_client: ClientFn,
    pub perform_device_configuration_change: ChangeFn,
    pub abort_device_configuration_change: ChangeFn,
    pub has_property: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        process: i32,
        *const AudioObjectPropertyAddress,
    ) -> Boolean,
    pub is_property_settable: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        process: i32,
        *const AudioObjectPropertyAddress,
        *mut Boolean,
    ) -> Status,
    pub get_property_data_size: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        process: i32,
        *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> Status,
    pub get_property_data: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        process: i32,
        *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        room: u32,
        size: *mut u32,
        data: *mut c_void,
    ) -> Status,
    pub set_property_data: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        process: i32,
        *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> Status,
    pub start_io: RunFn,
    pub stop_io: RunFn,
    pub get_zero_time_stamp: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        client: u32,
        sample_time: *mut f64,
        host_time: *mut u64,
        seed: *mut u64,
    ) -> Status,
    pub will_do_io_operation: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        client: u32,
        operation: u32,
        will_do: *mut Boolean,
        in_place: *mut Boolean,
    ) -> Status,
    pub begin_io_operation: PhaseFn,
    pub do_io_operation: unsafe extern "C" fn(
        Driver,
        AudioObjectID,
        stream: AudioObjectID,
        client: u32,
        operation: u32,
        frames: u32,
        *const Cycle,
        main_buffer: *mut c_void,
        secondary_buffer: *mut c_void,
    ) -> Status,
    pub end_io_operation: PhaseFn,
}

// SAFETY: it is never written to, and the reserved pointer is null
unsafe impl Sync for Interface {}
