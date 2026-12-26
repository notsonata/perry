//! Core Audio.

mod tap;

use std::{
    ffi::c_void,
    ptr::NonNull,
    slice,
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
    time::Duration,
};

use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitInitialize, AudioUnitPropertyID,
    AudioUnitRenderActionFlags, AudioUnitSetProperty, AudioUnitUninitialize,
    kAudioUnitManufacturer_Apple, kAudioUnitProperty_SetRenderCallback,
    kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, kAudioUnitSubType_DefaultOutput,
    kAudioUnitType_Output,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
use sound_stream::RATE;

use super::system::{Control, Fill, Heard, Running, System, Trouble, run};

pub struct Mac;

impl System for Mac {
    fn record(&self, mut heard: Heard, quiet: Arc<AtomicBool>, trouble: Trouble) -> Running {
        // before the first sound is played, too
        Playing::count(0);
        run("recording sound", trouble, move |control| {
            tap::record(&mut heard, &quiet, control)
        })
    }

    /// Follows the default device, also when it changes.
    fn play(&self, mut fill: Fill, trouble: Trouble) -> Running {
        run("playing sound", trouble, move |control| {
            // dropped before `fill` can be used again
            let _output = Output::start(&mut fill)?;
            let _playing = Playing::new();
            control.works();
            while !control.stopped_within(Duration::from_secs(3600)) {}
            Ok(())
        })
    }

    /// only what the other programs play
    fn quiet_is_for_all(&self) -> bool {
        false
    }
}

/// The Mac does not go to sleep by itself as long as one of these is there.
struct Playing;

impl Playing {
    fn new() -> Self {
        Self::count(1);
        Self
    }

    fn count(change: isize) {
        static OUTPUTS: Mutex<isize> = Mutex::new(0);
        let mut outputs = OUTPUTS.lock().unwrap_or_else(PoisonError::into_inner);
        *outputs += change;
        tap::allow_sleep(*outputs == 0);
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        Self::count(-1);
    }
}

/// left and right in turn, for each frame
const FORMAT: AudioStreamBasicDescription = AudioStreamBasicDescription {
    mSampleRate: RATE as f64,
    mFormatID: kAudioFormatLinearPCM,
    mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
    mBytesPerPacket: 8,
    mFramesPerPacket: 1,
    mBytesPerFrame: 8,
    mChannelsPerFrame: 2,
    mBitsPerChannel: 32,
    mReserved: 0,
};

struct Output {
    unit: AudioUnit,
}

fn check(what: &str, status: i32) -> Result<(), String> {
    match status {
        0 => Ok(()),
        status => Err(format!("{what}: error {status}")),
    }
}

impl Output {
    /// `fill` is used until this is dropped, which has to happen before it is used otherwise.
    fn start(fill: &mut Fill) -> Result<Self, String> {
        let description = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_DefaultOutput,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: The description outlives the call, and null means to begin with the first.
        let component =
            unsafe { AudioComponentFindNext(std::ptr::null_mut(), NonNull::from(&description)) };
        if component.is_null() {
            return Err("there is no output".to_owned());
        }
        let mut unit: AudioUnit = std::ptr::null_mut();
        // SAFETY: the component was just found
        let status = unsafe { AudioComponentInstanceNew(component, NonNull::from(&mut unit)) };
        check("cannot open the output", status)?;
        // disposes of it from here on
        let output = Self { unit };
        output.set(kAudioUnitProperty_StreamFormat, &FORMAT)?;
        let callback = AURenderCallbackStruct {
            inputProc: Some(render),
            inputProcRefCon: std::ptr::from_mut(fill).cast(),
        };
        output.set(kAudioUnitProperty_SetRenderCallback, &callback)?;
        // SAFETY: the unit is there until `output` is dropped
        unsafe {
            check("cannot set up the output", AudioUnitInitialize(unit))?;
            check("cannot start the output", AudioOutputUnitStart(unit))?;
        }
        Ok(output)
    }

    fn set<T>(&self, property: AudioUnitPropertyID, value: &T) -> Result<(), String> {
        // SAFETY: the value has the type of the property, and is copied
        let status = unsafe {
            AudioUnitSetProperty(
                self.unit,
                property,
                kAudioUnitScope_Input,
                0,
                std::ptr::from_ref(value).cast(),
                size_of::<T>() as u32,
            )
        };
        check("cannot set up the output", status)
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: The unit was opened by `start`. Nothing is rendered any more after it was
        // stopped and uninitialized.
        unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit);
        }
    }
}

unsafe extern "C-unwind" fn render(
    fill: NonNull<c_void>,
    _: NonNull<AudioUnitRenderActionFlags>,
    _: NonNull<AudioTimeStamp>,
    _: u32,
    frames: u32,
    buffers: *mut AudioBufferList,
) -> i32 {
    // SAFETY: `fill` is what `Output::start` was given, and used only here while the unit runs.
    // The buffers belong to this call, and have the format that was set: one with all frames.
    unsafe {
        let fill = fill.cast::<Fill>().as_mut();
        let Some(buffers) = buffers.as_ref() else {
            return 0;
        };
        let buffer = &buffers.mBuffers[0];
        if buffers.mNumberBuffers == 1 && !buffer.mData.is_null() {
            let there = buffer.mDataByteSize as usize / size_of::<[f32; 2]>();
            let out = buffer.mData.cast::<[f32; 2]>();
            fill(slice::from_raw_parts_mut(out, there.min(frames as usize)));
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    };

    use super::*;

    #[test]
    #[ignore = "needs an output, which plays silence"]
    fn the_output_asks_for_sound() {
        let frames = Arc::<AtomicUsize>::default();
        let asked = frames.clone();
        let fill: Fill = Box::new(move |out| {
            out.fill([0.; 2]);
            asked.fetch_add(out.len(), Relaxed);
        });
        let running = Mac.play(fill, Box::new(|problem| assert_eq!(problem, None)));
        std::thread::sleep(Duration::from_millis(1500));
        let begun = frames.load(Relaxed);
        std::thread::sleep(Duration::from_secs(1));
        let a_second = frames.load(Relaxed) - begun;
        assert!((45_000..51_000).contains(&a_second), "{a_second}");
        drop(running);
        std::thread::sleep(Duration::from_millis(500));
        let end = frames.load(Relaxed);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(frames.load(Relaxed), end, "it has ended");
    }
}
