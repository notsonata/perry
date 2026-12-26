//! The microphone of this Mac, and BlackHole, which programs can choose as a microphone.

use std::{
    ptr::from_ref,
    thread,
    time::{Duration, Instant},
};

use objc2_core_audio::{
    AudioObjectID, kAudioAggregateDevicePropertyActiveSubDeviceList,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceIsRunningSomewhere,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyStreams,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeAggregate,
    kAudioDeviceTransportTypeUnknown, kAudioDeviceTransportTypeVirtual,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyProcessObjectList,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioProcessPropertyDevices,
    kAudioProcessPropertyIsRunningInput,
};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFString, CFType};
use objc2_core_graphics::CGSessionCopyCurrentDictionary;
use perry_tray::control::VirtualMicrophone;

use super::{
    device::{BUFFER, Input, LOOK, SYSTEM, get, get_for, list, set},
    permission,
};
use crate::media::system::{Control, Heard, Watch, Watched};

/// how often to look whether a program listens
const LOOK_AT_PROGRAMS: Duration = Duration::from_millis(300);
/// how often to look whether there is another microphone
const LOOK_AT_DEVICE: Duration = Duration::from_millis(500);

const NOTHING: AudioObjectID = 0;

pub fn blackhole() -> Option<AudioObjectID> {
    let uid = CFString::from_static_str("BlackHole2ch_UID");
    let uid: *const CFString = from_ref(&*uid);
    let property = kAudioHardwarePropertyTranslateUIDToDevice;
    let device = get_for(SYSTEM, property, Some(&uid), NOTHING).ok();
    device.filter(|device| *device != NOTHING)
}

/// BlackHole, if it is not what everything here is played on: that would be heard as well.
pub fn free_blackhole() -> Result<AudioObjectID, String> {
    let blackhole = blackhole().ok_or("BlackHole is not there any more")?;
    let output = get(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, NOTHING);
    let is_in = |output| {
        // of a device made of several
        let parts = kAudioAggregateDevicePropertyActiveSubDeviceList;
        output == blackhole
            || list(output, parts, kAudioObjectPropertyScopeGlobal).contains(&blackhole)
    };
    if output.is_ok_and(is_in) {
        return Err(
            "this Mac plays its own sound on BlackHole. Choose another output in System Settings, \
             under Sound"
                .to_owned(),
        );
    }
    Ok(blackhole)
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
        let device = blackhole();
        let watched = Watched {
            microphone: device.map(|_| VirtualMicrophone::BlackHole),
            used: device.is_some_and(is_listened_to),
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
    let chosen = chosen.filter(|device| *device != NOTHING && Some(*device) != blackhole());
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
                if microphone()? != device || rate(device)? != started_at {
                    log::info!("there is another microphone");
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

    /// Needs BlackHole, which nothing else may use meanwhile, and a terminal that may use the
    /// microphone. Nothing is to be heard, and the real microphone stays off.
    #[test]
    #[ignore = "needs BlackHole, plays a tone into it, and listens to it"]
    fn a_program_that_listens_is_noticed_and_gets_what_is_spoken() {
        let (say, watched) = mpsc::channel();
        let watching = Mac.watch(Box::new(move |watched| say.send(watched).unwrap()));
        let next = || watched.recv_timeout(Duration::from_secs(3)).unwrap();
        let is = |used| Watched {
            microphone: Some(VirtualMicrophone::BlackHole),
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
        let mut input = Input::start(blackhole().unwrap(), RATE.into()).unwrap();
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
