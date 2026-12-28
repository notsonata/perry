//! Records what the other programs play, with a "process tap" of Core Audio.
//!
//! The tap is read through an aggregate device that has nothing else in it, as Chromium
//! does. It has the clock and the sample rate of the output that is the default when it is
//! made, so both are made anew when that changes.

use std::{
    ffi::CStr,
    process,
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};

use objc2::{AnyThread, rc::Retained};
use objc2_core_audio::{
    AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
    AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap, AudioObjectID,
    CATapDescription, CATapMuteBehavior, kAudioAggregateDeviceIsPrivateKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceTapAutoStartKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyNominalSampleRate,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertySleepingIsAllowed,
    kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioSubTapDriftCompensationKey,
    kAudioSubTapUIDKey, kAudioTapPropertyFormat,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFString, CFType};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};

use super::{
    check,
    device::{BUFFER, Input, LOOK, SYSTEM, get, get_for, restarts, set},
    permission,
};
use crate::media::system::{Control, Heard};

/// how often to look whether the output is another one
const LOOK_AT_OUTPUT: Duration = Duration::from_millis(500);

/// until it has to end
pub fn record(heard: &mut Heard, quiet: &AtomicBool, control: &Control) -> Result<(), String> {
    permission::SOUND.check()?;
    loop {
        let started_after = restarts();
        let output = Output::now()?;
        let is_quiet = quiet.load(Relaxed);
        let mut recording = Recording::start(is_quiet)?;
        control.works();
        let mut look = Instant::now() + LOOK_AT_OUTPUT;
        loop {
            if control.stopped_within(Duration::ZERO) {
                return Ok(());
            }
            thread::park_timeout(LOOK);
            recording.input.pass_on(heard);
            if quiet.load(Relaxed) != is_quiet {
                break;
            }
            if Instant::now() > look {
                look = Instant::now() + LOOK_AT_OUTPUT;
                if Output::now()? != output || restarts() != started_after {
                    log::info!("the sound of this computer has another output, or was restarted");
                    break;
                }
            }
        }
    }
}

/// what a recording depends on
#[derive(PartialEq)]
struct Output {
    device: AudioObjectID,
    rate: f64,
}

impl Output {
    fn now() -> Result<Self, String> {
        let device = get(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, 0)
            .map_err(|e| format!("there is no output: {e}"))?;
        let rate = get(device, kAudioDevicePropertyNominalSampleRate, 0.)
            .map_err(|e| format!("the output does not answer: {e}"))?;
        Ok(Self { device, rate })
    }
}

struct Tap(AudioObjectID);

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: it is ours, and what used it is gone
        unsafe { AudioHardwareDestroyProcessTap(self.0) };
    }
}

struct Aggregate(AudioObjectID);

impl Drop for Aggregate {
    fn drop(&mut self) {
        // SAFETY: it is ours, and does not run any more
        unsafe { AudioHardwareDestroyAggregateDevice(self.0) };
    }
}

impl Tap {
    /// all programs but this one
    fn new(quiet: bool) -> Result<(Self, Retained<NSUUID>), String> {
        let except = NSArray::from_retained_slice(&[NSNumber::new_u32(this_process()?)]);
        // SAFETY: plain calls, with the numbers the initializer asks for
        let description = unsafe {
            let description = CATapDescription::initStereoGlobalTapButExcludeProcesses(
                CATapDescription::alloc(),
                &except,
            );
            description.setName(&NSString::from_str("Perry"));
            description.setPrivate(true);
            description.setMuteBehavior(match quiet {
                true => CATapMuteBehavior::MutedWhenTapped,
                false => CATapMuteBehavior::Unmuted,
            });
            description
        };
        let mut tap = 0;
        // SAFETY: both are there for the call
        let status = unsafe { AudioHardwareCreateProcessTap(Some(&description), &mut tap) };
        check("cannot listen to the other programs", status)?;
        // SAFETY: a plain call
        Ok((Self(tap), unsafe { description.UUID() }))
    }
}

impl Aggregate {
    fn new(tap: &NSUUID) -> Result<Self, String> {
        let text = |text: &CStr| CFString::from_str(&text.to_string_lossy());
        let (yes, no) = (CFBoolean::new(true), CFBoolean::new(false));
        let tap = CFDictionary::<CFString, CFType>::from_slices(
            &[
                &text(kAudioSubTapUIDKey),
                &text(kAudioSubTapDriftCompensationKey),
            ],
            &[&CFString::from_str(&tap.UUIDString().to_string()), yes],
        );
        let taps = CFArray::<CFType>::from_objects(&[tap.as_ref()]);
        let uid = CFString::from_str(&NSUUID::UUID().UUIDString().to_string());
        let device = CFDictionary::<CFString, CFType>::from_slices(
            &[
                &text(kAudioAggregateDeviceNameKey),
                &text(kAudioAggregateDeviceUIDKey),
                &text(kAudioAggregateDeviceTapListKey),
                &text(kAudioAggregateDeviceTapAutoStartKey),
                &text(kAudioAggregateDeviceIsPrivateKey),
            ],
            &[&CFString::from_str("Perry"), &uid, taps.as_ref(), no, yes],
        );
        let mut aggregate = 0;
        // SAFETY: the dictionary has the types that the keys ask for
        let status = unsafe {
            AudioHardwareCreateAggregateDevice(device.as_opaque(), NonNull::from(&mut aggregate))
        };
        check("cannot set up the recording", status)?;
        Ok(Self(aggregate))
    }
}

/// Fields are dropped in this order.
struct Recording {
    input: Input,
    _aggregate: Aggregate,
    _tap: Tap,
}

impl Recording {
    fn start(quiet: bool) -> Result<Self, String> {
        let (tap, uuid) = Tap::new(quiet)?;
        let format = tap_format(&tap)?;
        let aggregate = Aggregate::new(&uuid)?;
        let rate = set_up(&aggregate, format.mSampleRate)?;
        let input = Input::start(aggregate.0, rate)?;
        log::info!("recording at {rate} Hz, quiet here: {quiet}");
        Ok(Self {
            input,
            _aggregate: aggregate,
            _tap: tap,
        })
    }
}

fn tap_format(tap: &Tap) -> Result<AudioStreamBasicDescription, String> {
    // SAFETY: plain numbers
    let nothing: AudioStreamBasicDescription = unsafe { std::mem::zeroed() };
    let format = get(tap.0, kAudioTapPropertyFormat, nothing)
        .map_err(|e| format!("cannot set up the recording: {e}"))?;
    let split = format.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
    let is_known = format.mFormatFlags & kAudioFormatFlagIsFloat != 0
        && format.mBitsPerChannel == 32
        && format.mChannelsPerFrame == 2
        && !split
        && format.mSampleRate >= 8000.;
    if !is_known {
        log::error!("format of the recording: {format:?}");
        return Err("the sound has a format that is not known".to_owned());
    }
    Ok(format)
}

/// returns the sample rate it has
fn set_up(aggregate: &Aggregate, rate: f64) -> Result<f64, String> {
    if let Err(e) = set(aggregate.0, kAudioDevicePropertyNominalSampleRate, &rate) {
        log::warn!("cannot set the sample rate of the recording: {e}");
    }
    if let Err(e) = set(aggregate.0, kAudioDevicePropertyBufferFrameSize, &BUFFER) {
        log::warn!("cannot set the buffer of the recording: {e}");
    }
    get(aggregate.0, kAudioDevicePropertyNominalSampleRate, 0.)
        .ok()
        .filter(|rate| *rate >= 8000.)
        .ok_or_else(|| "the recording has no sample rate".to_owned())
}

/// what Core Audio calls this process
fn this_process() -> Result<AudioObjectID, String> {
    let property = kAudioHardwarePropertyTranslatePIDToProcessObject;
    let pid = process::id() as libc::pid_t;
    match get_for(SYSTEM, property, Some(&pid), 0) {
        Ok(0) => Err("the own sound cannot be left out".to_owned()),
        Ok(process) => Ok(process),
        Err(e) => Err(format!("the own sound cannot be left out: {e}")),
    }
}

/// Whether the Mac may go to sleep by itself while this process uses Core Audio. It may
/// while it only records.
pub fn allow_sleep(allowed: bool) {
    let allowed = u32::from(allowed);
    if let Err(e) = set(SYSTEM, kAudioHardwarePropertySleepingIsAllowed, &allowed) {
        log::warn!("cannot say whether the Mac may sleep: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs an output; makes what it takes to record, but records nothing"]
    fn everything_for_a_recording_can_be_made() {
        for quiet in [false, true] {
            let output = Output::now().unwrap();
            let (tap, uuid) = Tap::new(quiet).unwrap();
            let format = tap_format(&tap).unwrap();
            println!("output {} at {} Hz: {format:?}", output.device, output.rate);
            let aggregate = Aggregate::new(&uuid).unwrap();
            assert_eq!(
                set_up(&aggregate, format.mSampleRate),
                Ok(format.mSampleRate)
            );
            let frames = get(aggregate.0, kAudioDevicePropertyBufferFrameSize, 0_u32);
            println!("{frames:?} frames at once");
        }
        allow_sleep(true);
        let allowed = get(SYSTEM, kAudioHardwarePropertySleepingIsAllowed, 7_u32);
        assert_eq!(allowed, Ok(1));
        allow_sleep(false);
    }
}
