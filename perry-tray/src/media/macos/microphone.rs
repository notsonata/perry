//! The microphone of this Mac, and the virtual one that programs can choose: Perry's own
//! (`perry-microphone`), or BlackHole as long as that is not installed.

use std::{
    ptr::{NonNull, from_ref, null_mut},
    thread,
    time::{Duration, Instant},
};

use objc2_core_audio::{
    AudioObjectID, kAudioAggregateDevicePropertyActiveSubDeviceList,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceIsRunningSomewhere,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyModelUID,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyStreams,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeAggregate,
    kAudioDeviceTransportTypeUnknown, kAudioDeviceTransportTypeVirtual,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyProcessObjectList,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioProcessPropertyDevices,
    kAudioProcessPropertyIsRunningInput,
};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_graphics::CGSessionCopyCurrentDictionary;
use perry_tray::control::VirtualMicrophone;

use super::{
    device::{BUFFER, Input, LOOK, SYSTEM, get, get_for, list, restarts, set},
    permission,
};
use crate::media::system::{Control, Heard, Watch, Watched};

/// how often to look whether a program listens
const LOOK_AT_PROGRAMS: Duration = Duration::from_millis(300);
/// how often to look whether there is another microphone
const LOOK_AT_DEVICE: Duration = Duration::from_millis(500);

const NOTHING: AudioObjectID = 0;

/// what programs choose, and what is played into it; as in `perry-microphone/src/objects.rs`
const PERRY: &str = "io.github.notsonata.perry.microphone";
const PLAYED_INTO_PERRY: &str = "io.github.notsonata.perry.microphone.in";
const BLACKHOLE: &str = "BlackHole2ch_UID";

/// also finds a hidden one
fn find(uid: &'static str) -> Option<AudioObjectID> {
    with_uid(&CFString::from_static_str(uid))
}

fn with_uid(uid: &CFString) -> Option<AudioObjectID> {
    let uid: *const CFString = from_ref(uid);
    let property = kAudioHardwarePropertyTranslateUIDToDevice;
    let device = get_for(SYSTEM, property, Some(&uid), NOTHING).ok();
    device.filter(|device| *device != NOTHING)
}

/// what programs can choose as a microphone
fn virtual_microphone() -> Option<(VirtualMicrophone, AudioObjectID)> {
    let is = |kind| move |device| (kind, device);
    find(PERRY)
        .map(is(VirtualMicrophone::Perry))
        .or_else(|| find(BLACKHOLE).map(is(VirtualMicrophone::BlackHole)))
}

/// The version of Perry's virtual microphone that Core Audio has loaded. It may be another one
/// than that which is installed, or none if macOS refuses it.
pub fn version_that_runs() -> Option<String> {
    find(PLAYED_INTO_PERRY)?;
    let model = get(find(PERRY)?, kAudioDevicePropertyModelUID, null_mut()).ok()?;
    // SAFETY: a string, which belongs to whoever has asked
    let model: CFRetained<CFString> = unsafe { CFRetained::from_raw(NonNull::new(model)?) };
    let model = model.to_string();
    Some(model.strip_prefix(PERRY)?.strip_prefix(':')?.to_owned())
}

/// The microphone that is chosen in System Settings, by its ID that stays the same.
pub fn chosen() -> Option<CFRetained<CFString>> {
    let device = get(SYSTEM, kAudioHardwarePropertyDefaultInputDevice, NOTHING).ok()?;
    let uid = get(device, kAudioDevicePropertyDeviceUID, null_mut()).ok()?;
    // SAFETY: a string, which belongs to whoever has asked
    Some(unsafe { CFRetained::from_raw(NonNull::new(uid)?) })
}

/// Choose this one again if macOS has chosen Perry's by itself, as it may when that appears:
/// calls would be silent then.
pub fn choose_again(uid: &CFString) -> Result<(), String> {
    let property = kAudioHardwarePropertyDefaultInputDevice;
    let now = get(SYSTEM, property, NOTHING)?;
    if uid.to_string() == PERRY || Some(now) != find(PERRY) {
        return Ok(());
    }
    let device = with_uid(uid).ok_or("the microphone from before is not there")?;
    set(SYSTEM, property, &device)
}

/// whether it is this device, or one made of several with this among them
fn has(device: AudioObjectID, part: AudioObjectID) -> bool {
    let parts = kAudioAggregateDevicePropertyActiveSubDeviceList;
    device == part || list(device, parts, kAudioObjectPropertyScopeGlobal).contains(&part)
}

/// What has to be played on so that it comes out of the virtual microphone. BlackHole does not do
/// if it is what everything here is played on: that would be heard as well. Nobody else plays on
/// Perry's, which is hidden.
pub fn played_into() -> Result<AudioObjectID, String> {
    let (kind, device) =
        virtual_microphone().ok_or("the virtual microphone is not there any more")?;
    if kind == VirtualMicrophone::Perry {
        return find(PLAYED_INTO_PERRY)
            .ok_or_else(|| "Perry’s virtual microphone is not complete".to_owned());
    }
    let output = get(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, NOTHING);
    if output.is_ok_and(|output| has(output, device)) {
        return Err(
            "this Mac plays its own sound on BlackHole. Choose another output in System Settings, \
             under Sound"
                .to_owned(),
        );
    }
    Ok(device)
}

/// Whether a program has the device open as an input. What plays on it does not count.
fn is_listened_to(device: AudioObjectID) -> bool {
    // the quick answer, most of the time
    if get(device, kAudioDevicePropertyDeviceIsRunningSomewhere, 0_u32) == Ok(0) {
        return false;
    }
    let (global, input) = (
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyScopeInput,
    );
    let programs = list(SYSTEM, kAudioHardwarePropertyProcessObjectList, global);
    programs.into_iter().any(|program| {
        get(program, kAudioProcessPropertyIsRunningInput, 0_u32).is_ok_and(|runs| runs != 0)
            && list(program, kAudioProcessPropertyDevices, input).contains(&device)
    })
}

pub fn watch(report: &Watch, control: &Control) {
    let mut last = None;
    loop {
        let there = virtual_microphone();
        let watched = Watched {
            microphone: there.map(|(kind, _)| kind),
            used: there.is_some_and(|(_, device)| is_listened_to(device)),
        };
        if last.replace(watched) != Some(watched) {
            report(watched);
        }
        if control.stopped_within(LOOK_AT_PROGRAMS) {
            return;
        }
    }
}

/// The one that is chosen in System Settings, unless that is not a real one.
fn microphone() -> Result<AudioObjectID, String> {
    let is_real = |device: &AudioObjectID| {
        let kind = get(*device, kAudioDevicePropertyTransportType, 0_u32);
        kind.is_ok_and(|kind| {
            ![
                kAudioDeviceTransportTypeVirtual,
                kAudioDeviceTransportTypeAggregate,
                kAudioDeviceTransportTypeUnknown,
            ]
            .contains(&kind)
        })
    };
    let has_input = |device: &AudioObjectID| {
        let streams = kAudioDevicePropertyStreams;
        !list(*device, streams, kAudioObjectPropertyScopeInput).is_empty()
    };
    let chosen = get(SYSTEM, kAudioHardwarePropertyDefaultInputDevice, NOTHING).ok();
    // what comes from another device must not go back there
    let is_virtual = |device| {
        let all = [PERRY, PLAYED_INTO_PERRY, BLACKHOLE].map(find);
        all.into_iter().flatten().any(|part| has(device, part))
    };
    let chosen = chosen.filter(|device| *device != NOTHING && !is_virtual(*device));
    let others = || {
        let global = kAudioObjectPropertyScopeGlobal;
        let devices = list(SYSTEM, kAudioHardwarePropertyDevices, global);
        devices.into_iter().find(|d| is_real(d) && has_input(d))
    };
    chosen
        .or_else(others)
        .ok_or_else(|| "this Mac has none".to_owned())
}

/// The microphone, moving along when another one is chosen, until it has to end.
pub fn listen(heard: &mut Heard, control: &Control) -> Result<(), String> {
    permission::MICROPHONE.check()?;
    let rate = |device| {
        get(device, kAudioDevicePropertyNominalSampleRate, 0.)
            .ok()
            .filter(|rate| *rate >= 8000.)
            .ok_or_else(|| "it has no sample rate".to_owned())
    };
    loop {
        let started_after = restarts();
        let device = microphone()?;
        if let Err(e) = set(device, kAudioDevicePropertyBufferFrameSize, &BUFFER) {
            log::warn!("cannot set the buffer of the microphone: {e}");
        }
        let started_at = rate(device)?;
        let mut input = Input::start(device, started_at)?;
        log::info!("listening to the microphone at {started_at} Hz");
        control.works();
        let mut look = Instant::now() + LOOK_AT_DEVICE;
        loop {
            if control.stopped_within(Duration::ZERO) {
                return Ok(());
            }
            thread::park_timeout(LOOK);
            input.pass_on(heard);
            if Instant::now() > look {
                look = Instant::now() + LOOK_AT_DEVICE;
                let is_same = microphone()? == device && rate(device)? == started_at;
                if !is_same || restarts() != started_after {
                    log::info!("there is another microphone, or the sound was restarted");
                    break;
                }
            }
        }
    }
}

pub fn is_locked() -> bool {
    let Some(session) = CGSessionCopyCurrentDictionary() else {
        // nobody is signed in at the screen
        return true;
    };
    // SAFETY: the keys of this dictionary are texts
    let session = unsafe { session.cast_unchecked::<CFString, CFType>() };
    let session: &CFDictionary<CFString, CFType> = session;
    let locked = session.get(&CFString::from_static_str("CGSSessionScreenIsLocked"));
    locked.is_some_and(|locked| {
        let locked = locked.downcast_ref::<CFBoolean>();
        locked.is_some_and(CFBoolean::as_bool)
    })
}

#[cfg(test)]
mod tests {
    use std::{
        f32::consts::PI,
        sync::{Arc, Mutex, mpsc},
    };

    use sound_stream::{Frame, RATE};

    use super::*;
    use crate::media::{
        macos::Mac,
        system::{Fill, System},
    };

    #[test]
    fn whether_it_is_locked_can_be_told() {
        println!("locked: {}", is_locked());
    }

    #[test]
    fn perry_finds_its_own_devices() {
        let objects = include_str!("../../../../perry-microphone/src/objects.rs");
        for uid in [PERRY, PLAYED_INTO_PERRY] {
            assert!(
                objects.contains(&format!("_UID: &str = \"{uid}\";")),
                "{uid}"
            );
        }
        assert!(objects.contains(&format!("\"{PERRY}:\"")), "the version");
    }

    /// With Perry's virtual microphone or BlackHole, whichever is used. Nothing else may use it
    /// meanwhile, and the terminal has to be allowed to use the microphone. Nothing is to be
    /// heard, and the real microphone stays off.
    #[test]
    #[ignore = "needs a virtual microphone, plays a tone into it, and listens to it"]
    fn a_program_that_listens_is_noticed_and_gets_what_is_spoken() {
        let (kind, device) = virtual_microphone().expect("there is none");
        println!("{kind:?}, version {:?}", version_that_runs());
        let (say, watched) = mpsc::channel();
        let watching = Mac.watch(Box::new(move |watched| say.send(watched).unwrap()));
        let next = || watched.recv_timeout(Duration::from_secs(3)).unwrap();
        let is = |used| Watched {
            microphone: Some(kind),
            used,
        };
        assert_eq!(next(), is(false));

        let mut at = 0_u32;
        let fill: Fill = Box::new(move |out| {
            for frame in out {
                *frame = [(at as f32 * 480. * 2. * PI / RATE as f32).sin() * 0.25; 2];
                at += 1;
            }
        });
        let speaking = Mac.speak(fill, Box::new(|problem| assert_eq!(problem, None)));
        let nothing = watched.recv_timeout(Duration::from_secs(1));
        assert!(nothing.is_err(), "speaking is not listening: {nothing:?}");

        let all = Arc::new(Mutex::new(Vec::<Frame>::new()));
        let heard = all.clone();
        let mut heard: Heard = Box::new(move |f| heard.lock().unwrap().extend_from_slice(f));
        let start = Instant::now();
        let mut input = Input::start(device, RATE.into()).unwrap();
        while start.elapsed() < Duration::from_secs(1) {
            thread::park_timeout(LOOK);
            input.pass_on(&mut heard);
        }
        assert_eq!(next(), is(true));
        drop(input);
        assert_eq!(next(), is(false));
        drop((speaking, watching));

        let all = all.lock().unwrap();
        println!("{} frames", all.len());
        let end = &all[all.len() - 24_000..];
        let power = end.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>();
        let level = (power * 2. / end.len() as f64).sqrt();
        assert!((level - 8192.).abs() < 100., "{level}");
        // a jump would be much steeper than the tone
        let steepest = end.windows(2).map(|w| w[0][0].abs_diff(w[1][0])).max();
        assert!(steepest.unwrap() < 600, "{steepest:?}");
    }
}
