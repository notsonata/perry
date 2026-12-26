//! Records what the other programs play, with a "process tap" of Core Audio.
//!
//! The tap is read through an aggregate device that has nothing else in it, as Chromium
//! does. It has the clock and the sample rate of the output that is the default when it is
//! made, so both are made anew when that changes.

use std::{
    ffi::{CStr, c_void},
    process,
    ptr::{NonNull, null},
    slice,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread::{self, Thread},
    time::{Duration, Instant},
};

use block2::RcBlock;
use objc2::{AnyThread, rc::Retained};
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
    AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap,
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, AudioObjectSetPropertyData, CATapDescription, CATapMuteBehavior,
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceNameKey,
    kAudioAggregateDeviceTapAutoStartKey, kAudioAggregateDeviceTapListKey,
    kAudioAggregateDeviceUIDKey, kAudioDevicePropertyBufferFrameSize,
    kAudioDevicePropertyNominalSampleRate, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertySleepingIsAllowed, kAudioHardwarePropertyTranslatePIDToProcessObject,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
    kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey, kAudioTapPropertyFormat,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsNonInterleaved,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFString, CFType};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};
use rtrb::{Consumer, Producer, RingBuffer};
use sound_stream::{FRAMES, Frame, RATE, Resampler};

use super::{Control, Heard, check};

/// How often to look whether it has to end. The sound itself wakes it.
const LOOK: Duration = Duration::from_millis(100);
/// how often to look whether the output is another one
const LOOK_AT_OUTPUT: Duration = Duration::from_millis(500);
/// frames that are recorded at once
const BUFFER: u32 = 256;
/// frames that may wait: a fifth of a second at the usual rates
const WAITING: usize = 9600;

/// until it has to end
pub fn record(heard: &mut Heard, quiet: &AtomicBool, control: &Control) -> Result<(), String> {
    permission::check()?;
    loop {
        let output = Output::now()?;
        let is_quiet = quiet.load(Relaxed);
        let mut recording = Recording::start(is_quiet)?;
        control.works();
        let mut converter = Converter::new(recording.rate);
        let mut look = Instant::now() + LOOK_AT_OUTPUT;
        loop {
            if control.stopped_within(Duration::ZERO) {
                return Ok(());
            }
            thread::park_timeout(LOOK);
            converter.pass_on(&mut recording.recorded, heard);
            if quiet.load(Relaxed) != is_quiet {
                break;
            }
            if Instant::now() > look {
                look = Instant::now() + LOOK_AT_OUTPUT;
                if Output::now()? != output {
                    log::info!("the sound of this computer has another output");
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

/// what the thread of Core Audio needs
struct Sink {
    recorded: Producer<[f32; 2]>,
    wake: Thread,
}

/// Fields are dropped in this order.
struct Recording {
    recorded: Consumer<[f32; 2]>,
    rate: f64,
    _runs: Runs,
    _aggregate: Aggregate,
    _tap: Tap,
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

impl Recording {
    fn start(quiet: bool) -> Result<Self, String> {
        let (tap, uuid) = Tap::new(quiet)?;
        let format = tap_format(&tap)?;
        let aggregate = Aggregate::new(&uuid)?;
        let rate = set_up(&aggregate, format.mSampleRate)?;

        let (sender, recorded) = RingBuffer::new(WAITING);
        let sink = Box::into_raw(Box::new(Sink {
            recorded: sender,
            wake: thread::current(),
        }));
        let mut callback = None;
        // SAFETY: the sink is there until `Runs` is dropped
        let status = unsafe {
            AudioDeviceCreateIOProcID(
                aggregate.0,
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
            device: aggregate.0,
            callback,
            sink,
        };
        // SAFETY: the callback was just made for this device
        let status = unsafe { AudioDeviceStart(runs.device, runs.callback) };
        check("cannot start the recording", status)?;
        log::info!("recording at {rate} Hz, quiet here: {quiet}");
        Ok(Self {
            recorded,
            rate,
            _runs: runs,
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

/// On the thread of Core Audio, where nothing may wait. The tap has a single stream, with
/// left and right in turn.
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
    // call, and is of the format that `tap_format` has checked.
    unsafe {
        let sink = &mut *sink.cast::<Sink>();
        let input = input.as_ref();
        let buffer = &input.mBuffers[0];
        if input.mNumberBuffers == 0 || buffer.mData.is_null() || buffer.mNumberChannels != 2 {
            return 0;
        }
        let count = buffer.mDataByteSize as usize / size_of::<[f32; 2]>();
        let frames = slice::from_raw_parts(buffer.mData.cast::<[f32; 2]>(), count);
        for frame in frames {
            // what nobody takes is lost
            if sink.recorded.push(*frame).is_err() {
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

const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// `T` has to be the type of the property.
fn get<T: Copy>(
    object: AudioObjectID,
    property: AudioObjectPropertySelector,
    value: T,
) -> Result<T, String> {
    get_for::<(), T>(object, property, None, value)
}

fn get_for<Q, T: Copy>(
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
fn set<T>(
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

/// "System Audio Recording". Without it, the recording is silent, and nothing says why. There
/// is no public way to ask, so if this one is gone, it is just tried.
mod permission {
    use super::*;

    const GRANTED: isize = 0;
    const NOT_ASKED: isize = 2;

    type Preflight = unsafe extern "C" fn(*const CFString, *const CFDictionary) -> isize;
    type Request = unsafe extern "C" fn(
        *const CFString,
        *const CFDictionary,
        *const block2::Block<dyn Fn(u8)>,
    );

    fn find(name: &CStr) -> Option<NonNull<c_void>> {
        let library = c"/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC";
        // SAFETY: plain calls; the library stays loaded
        unsafe {
            let library = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY);
            if library.is_null() {
                return None;
            }
            NonNull::new(libc::dlsym(library, name.as_ptr()))
        }
    }

    pub fn check() -> Result<(), String> {
        let Some(preflight) = find(c"TCCAccessPreflight") else {
            return Ok(());
        };
        // SAFETY: this is its type since it exists
        let preflight: Preflight = unsafe { std::mem::transmute(preflight) };
        let service = CFString::from_str("kTCCServiceAudioCapture");
        // SAFETY: the text is there for the call
        let state = unsafe { preflight(&*service, null()) };
        if state == GRANTED {
            return Ok(());
        }
        if state == NOT_ASKED {
            ask(&service);
        }
        Err(
            "macOS does not allow it yet. Turn Perry on in System Settings, under Privacy & \
             Security, Screen & System Audio Recording"
                .to_owned(),
        )
    }

    /// once; the answer is found by `check`
    fn ask(service: &CFString) {
        static ASKED: AtomicBool = AtomicBool::new(false);
        if ASKED.swap(true, Relaxed) {
            return;
        }
        let Some(request) = find(c"TCCAccessRequest") else {
            return;
        };
        log::info!("asking for permission to record the sound");
        let answered = RcBlock::new(|granted: u8| {
            log::info!("permission to record the sound: {}", granted != 0);
        });
        // SAFETY: this is its type since it exists; it keeps a copy of the block
        unsafe {
            let request: Request = std::mem::transmute(request);
            request(service, null(), &*answered);
        }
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
