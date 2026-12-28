//! The two devices with a stream each, and what they answer when Core Audio asks for a property.
//!
//! Each answer is one [`Value`], which knows its own size, so that the size that is told is always
//! that of what is written.

use std::{
    ffi::c_void,
    mem::offset_of,
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::{CFRetained, CFString};

use crate::{
    abi::Status,
    clock::{PERIOD, RATE},
    ring::Frame,
};

/// `perry-tray/src/media/macos/microphone.rs` finds them by these.
const MICROPHONE_UID: &str = "io.github.notsonata.perry.microphone";
const PLAYED_UID: &str = "io.github.notsonata.perry.microphone.in";
/// Has the version, so that Perry can tell whether the one it installed is the one that runs.
const MODEL_UID: &str = concat!(
    "io.github.notsonata.perry.microphone:",
    env!("CARGO_PKG_VERSION")
);

const CHANNELS: u32 = 2;
/// Both devices have the same clock, which is told with a number that nobody else uses.
const CLOCK_DOMAIN: u32 = u32::from_be_bytes(*b"Prry");

pub struct Device {
    pub id: [AudioObjectID; 1],
    pub stream: [AudioObjectID; 1],
    name: &'static str,
    uid: &'static str,
    /// whether it is the microphone, or else what is played into it
    pub records: bool,
    /// how often it was started and not stopped yet
    pub runs: AtomicU32,
    pub is_active: AtomicBool,
}

const MICROPHONE: AudioObjectID = 2;
const PLAYED: AudioObjectID = 4;

static DEVICES: [Device; 2] = [
    Device {
        id: [MICROPHONE],
        stream: [3],
        name: "Perry Microphone",
        uid: MICROPHONE_UID,
        records: true,
        runs: AtomicU32::new(0),
        is_active: AtomicBool::new(true),
    },
    Device {
        id: [PLAYED],
        stream: [5],
        name: "Perry Microphone (what is played into it)",
        uid: PLAYED_UID,
        records: false,
        runs: AtomicU32::new(0),
        is_active: AtomicBool::new(true),
    },
];
static DEVICE_IDS: [AudioObjectID; 2] = [MICROPHONE, PLAYED];

/// what an ID stands for
#[derive(Clone, Copy)]
pub enum Object {
    PlugIn,
    Device(&'static Device),
    Stream(&'static Device),
}

impl Object {
    pub fn find(id: AudioObjectID) -> Option<Self> {
        if id == kAudioObjectPlugInObject {
            return Some(Self::PlugIn);
        }
        DEVICES.iter().find_map(|device| {
            if device.id == [id] {
                Some(Self::Device(device))
            } else if device.stream == [id] {
                Some(Self::Stream(device))
            } else {
                None
            }
        })
    }
}

pub fn device(id: AudioObjectID) -> Option<&'static Device> {
    DEVICES.iter().find(|device| device.id == [id])
}

#[derive(Clone, Copy)]
pub enum Value {
    Number(u32),
    /// objects, or channels. As many as there is room for are given.
    Numbers(&'static [u32]),
    Rate(f64),
    Rates(AudioValueRange),
    Text(&'static str),
    Format(AudioStreamBasicDescription),
    /// the only one that there is
    Formats(AudioStreamRangedDescription),
    Layout(Layout),
}

/// an `AudioChannelLayout` that has a description for each channel
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Layout {
    tag: AudioChannelLayoutTag,
    bitmap: AudioChannelBitmap,
    count: u32,
    channels: [AudioChannelDescription; CHANNELS as usize],
}
const _: () =
    assert!(offset_of!(Layout, channels) == offset_of!(AudioChannelLayout, mChannelDescriptions));

impl Value {
    pub fn size(self) -> usize {
        match self {
            Self::Number(_) => size_of::<u32>(),
            Self::Numbers(all) => size_of_val(all),
            Self::Rate(_) => size_of::<f64>(),
            Self::Rates(_) => size_of::<AudioValueRange>(),
            Self::Text(_) => size_of::<*const CFString>(),
            Self::Format(_) => size_of::<AudioStreamBasicDescription>(),
            Self::Formats(_) => size_of::<AudioStreamRangedDescription>(),
            Self::Layout(_) => size_of::<Layout>(),
        }
    }

    /// Returns how much was written.
    ///
    /// # Safety
    /// There have to be `room` bytes at `out`, which nobody else uses.
    pub unsafe fn write(self, out: *mut c_void, room: usize) -> Result<usize, Status> {
        let is_list = matches!(self, Self::Numbers(_) | Self::Formats(_) | Self::Rates(_));
        if room < self.size() && !is_list {
            return Err(kAudioHardwareBadPropertySizeError);
        }
        // SAFETY: it was looked above, or is looked by `put_all`, whether there is room
        unsafe {
            match self {
                Self::Number(number) => out.cast::<u32>().write_unaligned(number),
                Self::Numbers(all) => return Ok(put_all(all, out, room)),
                Self::Rate(rate) => out.cast::<f64>().write_unaligned(rate),
                Self::Rates(range) => return Ok(put_all(&[range], out, room)),
                Self::Text(text) => {
                    // whoever asked has to release it
                    let text = CFRetained::into_raw(CFString::from_str(text));
                    out.cast::<*const CFString>().write_unaligned(text.as_ptr());
                }
                Self::Format(format) => out
                    .cast::<AudioStreamBasicDescription>()
                    .write_unaligned(format),
                Self::Formats(format) => return Ok(put_all(&[format], out, room)),
                Self::Layout(layout) => out.cast::<Layout>().write_unaligned(layout),
            }
        }
        Ok(self.size())
    }
}

/// As many as there is room for. Returns how many bytes that is.
///
/// # Safety
/// There have to be `room` bytes at `out`, which nobody else uses.
unsafe fn put_all<T: Copy>(all: &[T], out: *mut c_void, room: usize) -> usize {
    let mut used = 0;
    for value in all {
        if room - used < size_of::<T>() {
            break;
        }
        // SAFETY: there is room for one more after those that are there
        unsafe { out.byte_add(used).cast::<T>().write_unaligned(*value) };
        used += size_of::<T>();
    }
    used
}

/// left and right in turn, as they are in the ring
pub const FORMAT: AudioStreamBasicDescription = AudioStreamBasicDescription {
    mSampleRate: RATE as f64,
    mFormatID: kAudioFormatLinearPCM,
    mFormatFlags: kAudioFormatFlagsNativeFloatPacked,
    mBytesPerPacket: size_of::<Frame>() as u32,
    mFramesPerPacket: 1,
    mBytesPerFrame: size_of::<Frame>() as u32,
    mChannelsPerFrame: CHANNELS,
    mBitsPerChannel: 32,
    mReserved: 0,
};

const RATES: AudioValueRange = AudioValueRange {
    mMinimum: RATE as f64,
    mMaximum: RATE as f64,
};

const fn channel(label: AudioChannelLabel) -> AudioChannelDescription {
    AudioChannelDescription {
        mChannelLabel: label,
        mChannelFlags: AudioChannelFlags(0),
        mCoordinates: [0.; 3],
    }
}

const STEREO: Layout = Layout {
    tag: kAudioChannelLayoutTag_UseChannelDescriptions,
    bitmap: AudioChannelBitmap(0),
    count: CHANNELS,
    channels: [
        channel(kAudioChannelLabel_Left),
        channel(kAudioChannelLabel_Right),
    ],
};

/// The answer, or `None` if there is no such property. `uid` is what comes with the question for
/// the device that has it.
#[allow(non_upper_case_globals)]
pub fn property(
    object: Object,
    address: AudioObjectPropertyAddress,
    uid: Option<&CFString>,
) -> Option<Value> {
    let is_scope = matches!(
        address.mScope,
        kAudioObjectPropertyScopeGlobal
            | kAudioObjectPropertyScopeInput
            | kAudioObjectPropertyScopeOutput
    );
    // the whole, or one of the channels, which has nothing of its own
    if !is_scope || address.mElement > CHANNELS {
        return None;
    }
    if address.mSelector == kAudioObjectPropertyBaseClass {
        return Some(Value::Number(kAudioObjectClassID));
    }
    match object {
        Object::PlugIn => of_plug_in(address.mSelector, uid),
        Object::Device(device) => of_device(device, address.mSelector, address.mScope),
        Object::Stream(device) => of_stream(device, address.mSelector),
    }
}

#[allow(non_upper_case_globals)]
fn of_plug_in(selector: AudioObjectPropertySelector, uid: Option<&CFString>) -> Option<Value> {
    Some(match selector {
        kAudioObjectPropertyClass => Value::Number(kAudioPlugInClassID),
        kAudioObjectPropertyOwner => Value::Number(kAudioObjectUnknown),
        kAudioObjectPropertyManufacturer => Value::Text("Perry"),
        kAudioPlugInPropertyBundleID => Value::Text(MICROPHONE_UID),
        // the path of one with translations: none
        kAudioPlugInPropertyResourceBundle => Value::Text(""),
        kAudioObjectPropertyOwnedObjects | kAudioPlugInPropertyDeviceList => {
            Value::Numbers(&DEVICE_IDS)
        }
        kAudioPlugInPropertyBoxList | kAudioPlugInPropertyClockDeviceList => Value::Numbers(&[]),
        kAudioPlugInPropertyTranslateUIDToDevice => {
            let uid = uid.map(|uid| uid.to_string());
            let device = DEVICES.iter().find(|d| Some(d.uid) == uid.as_deref());
            Value::Number(device.map_or(kAudioObjectUnknown, |device| device.id[0]))
        }
        _ => return None,
    })
}

#[allow(non_upper_case_globals)]
fn of_device(
    device: &'static Device,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Option<Value> {
    let own_scope = match device.records {
        true => kAudioObjectPropertyScopeInput,
        false => kAudioObjectPropertyScopeOutput,
    };
    let has_streams = scope == own_scope || scope == kAudioObjectPropertyScopeGlobal;
    let is_global = scope == kAudioObjectPropertyScopeGlobal;
    Some(match selector {
        kAudioObjectPropertyClass => Value::Number(kAudioDeviceClassID),
        kAudioObjectPropertyOwner => Value::Number(kAudioObjectPlugInObject),
        kAudioObjectPropertyName => Value::Text(device.name),
        kAudioObjectPropertyManufacturer => Value::Text("Perry"),
        kAudioDevicePropertyDeviceUID => Value::Text(device.uid),
        kAudioDevicePropertyModelUID => Value::Text(MODEL_UID),
        kAudioDevicePropertyTransportType => Value::Number(kAudioDeviceTransportTypeVirtual),
        kAudioDevicePropertyRelatedDevices => Value::Numbers(&device.id),
        kAudioDevicePropertyClockDomain => Value::Number(CLOCK_DOMAIN),
        kAudioDevicePropertyDeviceIsAlive => Value::Number(1),
        kAudioDevicePropertyDeviceIsRunning => {
            Value::Number(u32::from(device.runs.load(Relaxed) > 0))
        }
        kAudioObjectPropertyOwnedObjects | kAudioDevicePropertyStreams => {
            Value::Numbers(if has_streams { &device.stream } else { &[] })
        }
        kAudioObjectPropertyControlList => Value::Numbers(&[]),
        kAudioDevicePropertyNominalSampleRate => Value::Rate(RATE.into()),
        kAudioDevicePropertyAvailableNominalSampleRates => Value::Rates(RATES),
        kAudioDevicePropertyIsHidden => Value::Number(u32::from(!device.records)),
        kAudioDevicePropertyZeroTimeStampPeriod => Value::Number(PERIOD),
        // Otherwise System Settings leaves it out, and programs that use what is chosen there could
        // not use it.
        kAudioDevicePropertyDeviceCanBeDefaultDevice if !is_global => {
            Value::Number(u32::from(device.records && scope == own_scope))
        }
        // for the sounds of the Mac itself
        kAudioDevicePropertyDeviceCanBeDefaultSystemDevice if !is_global => Value::Number(0),
        // what is played for a time is there at that time
        kAudioDevicePropertyLatency | kAudioDevicePropertySafetyOffset if !is_global => {
            Value::Number(0)
        }
        kAudioDevicePropertyPreferredChannelsForStereo if scope == own_scope => {
            Value::Numbers(&[1, 2])
        }
        kAudioDevicePropertyPreferredChannelLayout if scope == own_scope => Value::Layout(STEREO),
        _ => return None,
    })
}

#[allow(non_upper_case_globals)]
fn of_stream(device: &'static Device, selector: AudioObjectPropertySelector) -> Option<Value> {
    Some(match selector {
        kAudioObjectPropertyClass => Value::Number(kAudioStreamClassID),
        kAudioObjectPropertyOwner => Value::Number(device.id[0]),
        kAudioObjectPropertyOwnedObjects => Value::Numbers(&[]),
        kAudioStreamPropertyIsActive => Value::Number(u32::from(device.is_active.load(Relaxed))),
        // 1 is one that records
        kAudioStreamPropertyDirection => Value::Number(u32::from(device.records)),
        kAudioStreamPropertyTerminalType => Value::Number(match device.records {
            true => kAudioStreamTerminalTypeMicrophone,
            false => kAudioStreamTerminalTypeLine,
        }),
        kAudioStreamPropertyStartingChannel => Value::Number(1),
        kAudioStreamPropertyLatency => Value::Number(0),
        kAudioStreamPropertyVirtualFormat | kAudioStreamPropertyPhysicalFormat => {
            Value::Format(FORMAT)
        }
        kAudioStreamPropertyAvailableVirtualFormats
        | kAudioStreamPropertyAvailablePhysicalFormats => {
            Value::Formats(AudioStreamRangedDescription {
                mFormat: FORMAT,
                mSampleRateRange: RATES,
            })
        }
        _ => return None,
    })
}

/// Whether it can be set. Of rates and formats there is only one each, which programs may choose.
#[allow(non_upper_case_globals)]
pub fn is_settable(object: Object, selector: AudioObjectPropertySelector) -> bool {
    match object {
        Object::PlugIn => false,
        Object::Device(_) => selector == kAudioDevicePropertyNominalSampleRate,
        Object::Stream(_) => matches!(
            selector,
            kAudioStreamPropertyIsActive
                | kAudioStreamPropertyVirtualFormat
                | kAudioStreamPropertyPhysicalFormat
        ),
    }
}

/// Returns whether anything is different now.
///
/// # Safety
/// There have to be `size` bytes at `data`.
#[allow(non_upper_case_globals)]
pub unsafe fn set(
    object: Object,
    selector: AudioObjectPropertySelector,
    data: *const c_void,
    size: usize,
) -> Result<bool, Status> {
    /// # Safety
    /// There have to be `size` bytes at `data`, and each of them can be part of a `T`.
    unsafe fn read<T: Copy>(data: *const c_void, size: usize) -> Result<T, Status> {
        if size != size_of::<T>() {
            return Err(kAudioHardwareBadPropertySizeError);
        }
        // SAFETY: there are as many bytes, as was just looked
        Ok(unsafe { data.cast::<T>().read_unaligned() })
    }
    if !is_settable(object, selector) {
        return Err(kAudioHardwareUnsupportedOperationError);
    }
    // SAFETY: as promised for `data`; these types are plain numbers
    unsafe {
        match (object, selector) {
            (Object::Stream(device), kAudioStreamPropertyIsActive) => {
                let is_active = read::<u32>(data, size)? != 0;
                Ok(device.is_active.swap(is_active, Relaxed) != is_active)
            }
            (Object::Stream(_), _) => match is_ours(&read(data, size)?) {
                true => Ok(false),
                false => Err(kAudioDeviceUnsupportedFormatError),
            },
            _ => match read::<f64>(data, size)? == f64::from(RATE) {
                true => Ok(false),
                false => Err(kAudioDeviceUnsupportedFormatError),
            },
        }
    }
}

fn is_ours(format: &AudioStreamBasicDescription) -> bool {
    format.mSampleRate == FORMAT.mSampleRate
        && format.mFormatID == FORMAT.mFormatID
        && format.mFormatFlags == FORMAT.mFormatFlags
        && format.mBytesPerFrame == FORMAT.mBytesPerFrame
        && format.mChannelsPerFrame == FORMAT.mChannelsPerFrame
        && format.mBitsPerChannel == FORMAT.mBitsPerChannel
}
