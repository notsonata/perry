//! Reading from a device of Core Audio, and its properties.

use std::{
    ffi::c_void,
    ptr::{NonNull, null, null_mut},
    slice,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread::{self, Thread},
    time::Duration,
};

use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioObjectAddPropertyListener, AudioObjectGetPropertyData,
    AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertyScope, AudioObjectPropertySelector, AudioObjectRemovePropertyListener,
    AudioObjectSetPropertyData, kAudioHardwarePropertyServiceRestarted,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{AudioBufferList, AudioTimeStamp};
use rtrb::{Consumer, Producer, RingBuffer};
use sound_stream::{FRAMES, Frame, RATE, Resampler};

use super::check;
use crate::media::system::Heard;

/// How often to look whether it has to end. The sound itself wakes it.
pub const LOOK: Duration = Duration::from_millis(100);
/// frames that are recorded at once
pub const BUFFER: u32 = 256;
/// frames that may wait: a fifth of a second at the usual rates
const WAITING: usize = 9600;

/// What a device records, until this is dropped. Wakes the thread that has started it.
pub struct Input {
    recorded: Consumer<[f32; 2]>,
    converter: Converter,
    _runs: Runs,
}

impl Input {
    /// `rate`: the one the device has
    pub fn start(device: AudioObjectID, rate: f64) -> Result<Self, String> {
        let (sender, recorded) = RingBuffer::new(WAITING);
        let sink = Box::into_raw(Box::new(Sink {
            recorded: sender,
            wake: thread::current(),
        }));
        let mut callback = None;
        // SAFETY: the sink is there until `Runs` is dropped
        let status = unsafe {
            AudioDeviceCreateIOProcID(
                device,
                Some(receive),
                sink.cast(),
                NonNull::from(&mut callback),
            )
        };
        if let Err(e) = check("cannot set up the recording", status) {
            // SAFETY: it was not given to anybody
            drop(unsafe { Box::from_raw(sink) });
            return Err(e);
        }
        let runs = Runs {
            device,
            callback,
            sink,
        };
        // SAFETY: the callback was just made for this device
        let status = unsafe { AudioDeviceStart(runs.device, runs.callback) };
        check("cannot start the recording", status)?;
        Ok(Self {
            recorded,
            converter: Converter::new(rate),
            _runs: runs,
        })
    }

    /// what was recorded since
    pub fn pass_on(&mut self, heard: &mut Heard) {
        self.converter.pass_on(&mut self.recorded, heard);
    }
}

/// what the thread of Core Audio needs
struct Sink {
    recorded: Producer<[f32; 2]>,
    wake: Thread,
}

struct Runs {
    device: AudioObjectID,
    callback: AudioDeviceIOProcID,
    sink: *mut Sink,
}

impl Drop for Runs {
    fn drop(&mut self) {
        // SAFETY: The callback was made for this device. If it is gone for certain, nobody
        // else uses the sink.
        unsafe {
            let stopped = AudioDeviceStop(self.device, self.callback);
            let destroyed = AudioDeviceDestroyIOProcID(self.device, self.callback);
            if (stopped, destroyed) == (0, 0) {
                drop(Box::from_raw(self.sink));
            }
        }
    }
}

/// On the thread of Core Audio, where nothing may wait. A tap has a single stream, with
/// left and right in turn. Of a microphone, the first stream counts, and in it the first two
/// channels, or the only one.
unsafe extern "C-unwind" fn receive(
    _: AudioObjectID,
    _: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    _: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    sink: *mut c_void,
) -> i32 {
    // SAFETY: The sink is used only here while this is called. The buffer belongs to this
    // call. Core Audio gives everybody floats, with the channels of a stream in turn.
    unsafe {
        let sink = &mut *sink.cast::<Sink>();
        let input = input.as_ref();
        let buffer = &input.mBuffers[0];
        let channels = buffer.mNumberChannels as usize;
        if input.mNumberBuffers == 0 || buffer.mData.is_null() || channels == 0 {
            return 0;
        }
        let count = buffer.mDataByteSize as usize / size_of::<f32>();
        let samples = slice::from_raw_parts(buffer.mData.cast::<f32>(), count);
        for frame in samples.chunks_exact(channels) {
            // what nobody takes is lost
            if sink
                .recorded
                .push([frame[0], frame[1.min(channels - 1)]])
                .is_err()
            {
                break;
            }
        }
        sink.wake.unpark();
    }
    0
}

/// makes what was recorded what is sent
struct Converter {
    /// recorded frames for each one that is sent, and what does that; `None` if it is the same
    resampler: Option<(f64, Resampler)>,
    out: Vec<Frame>,
}

impl Converter {
    fn new(rate: f64) -> Self {
        let step = rate / f64::from(RATE);
        Self {
            resampler: (step != 1.).then(|| (step, Resampler::new())),
            out: Vec::new(),
        }
    }

    fn pass_on(&mut self, recorded: &mut Consumer<[f32; 2]>, heard: &mut Heard) {
        self.out.clear();
        let sample = |s: f32| (s * 32768.).clamp(-32768., 32767.) as i16;
        let frame = |f: [f32; 2]| f.map(sample);
        match &mut self.resampler {
            None => {
                while let Ok(recorded) = recorded.pop() {
                    self.out.push(frame(recorded));
                }
            }
            // one at a time, as each of them asks for one more block at most
            Some((step, resampler)) => {
                while recorded.slots() >= FRAMES {
                    let mut out = [[0.; 2]];
                    resampler.play(&mut out, *step, || {
                        std::array::from_fn(|_| recorded.pop().unwrap_or_default())
                    });
                    self.out.push(frame(out[0]));
                }
            }
        }
        if !self.out.is_empty() {
            heard(&self.out);
        }
    }
}

pub const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// How often the sound system of the Mac was started anew since the first call, as it is when a
/// virtual microphone is installed. All that plays or records then has to be made again. Call it
/// before that is made, and now and then afterwards.
pub fn restarts() -> usize {
    static RESTARTS: AtomicUsize = AtomicUsize::new(0);
    static ASKED_AFTER: Mutex<Option<usize>> = Mutex::new(None);

    unsafe extern "C-unwind" fn restarted(
        _: AudioObjectID,
        _: u32,
        _: NonNull<AudioObjectPropertyAddress>,
        _: *mut c_void,
    ) -> i32 {
        RESTARTS.fetch_add(1, Relaxed);
        0
    }

    let restarts = RESTARTS.load(Relaxed);
    let mut asked_after = ASKED_AFTER.lock().unwrap_or_else(PoisonError::into_inner);
    if *asked_after != Some(restarts) {
        let of = address(kAudioHardwarePropertyServiceRestarted);
        let of = NonNull::from(&of);
        // SAFETY: the address is there for the calls, and the function always
        let status = unsafe {
            // a restart takes away that somebody listens; if it did not, there is only one anyway
            AudioObjectRemovePropertyListener(SYSTEM, of, Some(restarted), null_mut());
            AudioObjectAddPropertyListener(SYSTEM, of, Some(restarted), null_mut())
        };
        match status {
            0 => *asked_after = Some(restarts),
            status => log::warn!("cannot ask for restarts of the sound system: error {status}"),
        }
    }
    restarts
}

/// `T` has to be the type of the property.
pub fn get<T: Copy>(
    object: AudioObjectID,
    property: AudioObjectPropertySelector,
    value: T,
) -> Result<T, String> {
    get_for::<(), T>(object, property, None, value)
}

pub fn get_for<Q, T: Copy>(
    object: AudioObjectID,
    property: AudioObjectPropertySelector,
    qualifier: Option<&Q>,
    mut value: T,
) -> Result<T, String> {
    let mut size = size_of::<T>() as u32;
    // SAFETY: the value has room for as much as is said here
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address(property)),
            qualifier.map_or(0, |_| size_of::<Q>() as u32),
            qualifier.map_or(null(), |q| std::ptr::from_ref(q).cast()),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    match status {
        0 if size as usize == size_of::<T>() => Ok(value),
        0 => Err("no value".to_owned()),
        status => Err(format!("error {status}")),
    }
}

/// `T` has to be the type of the property.
pub fn set<T>(
    object: AudioObjectID,
    property: AudioObjectPropertySelector,
    value: &T,
) -> Result<(), String> {
    // SAFETY: the value is there for the call, which copies it
    let status = unsafe {
        AudioObjectSetPropertyData(
            object,
            NonNull::from(&address(property)),
            0,
            null(),
            size_of::<T>() as u32,
            NonNull::from(value).cast(),
        )
    };
    match status {
        0 => Ok(()),
        status => Err(format!("error {status}")),
    }
}

/// the objects that a property lists
pub fn list(
    object: AudioObjectID,
    property: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Vec<AudioObjectID> {
    let mut address = address(property);
    address.mScope = scope;
    let mut size = 0;
    // SAFETY: plain calls; the list has room for as much as is said
    unsafe {
        let (of, there) = (NonNull::from(&address), NonNull::from(&mut size));
        if AudioObjectGetPropertyDataSize(object, of, 0, null(), there) != 0 {
            return Vec::new();
        }
        let mut objects = vec![0; size as usize / size_of::<AudioObjectID>()];
        let Some(first) = NonNull::new(objects.as_mut_ptr()) else {
            return Vec::new();
        };
        let (of, there) = (NonNull::from(&address), NonNull::from(&mut size));
        if AudioObjectGetPropertyData(object, of, 0, null(), there, first.cast()) != 0 {
            return Vec::new();
        }
        // it may have become shorter meanwhile
        objects.truncate(size as usize / size_of::<AudioObjectID>());
        objects
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn it_is_sent_at_48_khz_whatever_it_is_recorded_at() {
        for rate in [44_100_u32, 48_000, 96_000, 192_000, 16_000] {
            let (mut sender, mut recorded) = RingBuffer::new(WAITING);
            let mut converter = Converter::new(rate.into());
            let all = Arc::new(std::sync::Mutex::new(Vec::new()));
            let heard = all.clone();
            let mut heard: Heard =
                Box::new(move |frames| heard.lock().unwrap().extend_from_slice(frames));
            // half a second of a tone, in parts as they come
            let tone = |i: u32| (i as f32 * 1000. * 2. * std::f32::consts::PI / rate as f32).sin();
            for i in 0..rate / 2 {
                sender.push([tone(i) * 0.5, 0.]).unwrap();
                if i % BUFFER == 0 {
                    converter.pass_on(&mut recorded, &mut heard);
                }
            }
            converter.pass_on(&mut recorded, &mut heard);
            let all = all.lock().unwrap();
            // a few blocks still wait
            assert!(
                (22_000..=24_000).contains(&all.len()),
                "{rate}: {}",
                all.len()
            );
            let middle = &all[4800..19_200];
            assert!(middle.iter().all(|f| f[1] == 0));
            let power = middle.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>();
            let level = (power * 2. / middle.len() as f64).sqrt();
            assert!((level - 16_384.).abs() < 200., "{rate}: {level}");
            // twice in each period
            let crossings = middle.windows(2).filter(|w| (w[0][0] < 0) != (w[1][0] < 0));
            let crossings = crossings.count();
            assert!((598..=602).contains(&crossings), "{rate}: {crossings}");
        }
    }
}
