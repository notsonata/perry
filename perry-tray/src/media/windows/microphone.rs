//! The microphone of this PC, and the virtual one, which programs can choose.

use std::{
    mem,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use sound_stream::{FRAMES, RATE, Resampler};
use windows::Win32::{
    Foundation::{E_ACCESSDENIED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Media::{
        Audio::{
            AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            AudioSessionStateActive, IAudioClient, IAudioRenderClient, IAudioSessionManager2,
            IMMDevice, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eRender,
        },
        KernelStreaming::{SPEAKER_FRONT_CENTER, WAVE_FORMAT_EXTENSIBLE},
    },
    System::{
        Com::CLSCTX_ALL,
        RemoteDesktop::{
            WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSFreeMemory, WTSINFOEXW,
            WTSQuerySessionInformationW, WTSSessionInfoEx,
        },
    },
};
use windows_core::{GUID, PWSTR};

use super::{
    Com, Event, SAMPLES_16, capture,
    devices::{self, Virtual},
    failed,
    own::{self, Keeper},
    play,
};
use crate::media::system::{Control, Fill, Heard, Watch, Watched};
use perry_tray::control::VirtualMicrophone;
use usb_microphone::Microphone;

/// how often to look whether a program listens
const LOOK_AT_PROGRAMS: Duration = Duration::from_millis(300);
/// how often to look whether there are other devices
const LOOK_AT_DEVICES: Duration = Duration::from_millis(1000);

/// What Steam's driver plays, whatever it says: it passes the bytes on as they are, and this
/// is what is on the other side.
const STEAM_RATE: u32 = 44_100;
/// It takes one part per tick of its own clock, which is about 15 ms. With shorter parts it
/// is too slow, and everything has gaps. In units of 100 ns.
const STEAM_PART: i64 = 200_000;
/// How much may wait to be read. It is read as soon as something is there, so this costs no
/// time, but with 20 ms the system loses pieces of Steam's microphone. In units of 100 ns.
const UNREAD: i64 = 1_000_000;
/// samples as `i32`; the crate has it in a feature of its own
const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

/// The microphone, moving along when another one is chosen, until it has to end.
pub fn listen(heard: &mut Heard, control: &Control) -> Result<(), String> {
    let _com = Com::start()?;
    let what = "cannot listen to the microphone";
    let failed = |e| match e {
        e if windows_core::Error::code(&e) == E_ACCESSDENIED => {
            "Windows does not allow it. In Settings, under Privacy & security, Microphone, let \
             desktop apps access the microphone"
                .to_owned()
        }
        e => failed(what, &e),
    };
    let find = || {
        let found = devices::microphone().map_err(failed)?;
        found.ok_or_else(|| "this PC has none".to_owned())
    };
    while !control.stopped_within(Duration::ZERO) {
        let (device, id) = find()?;
        // SAFETY: a plain call
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(failed)?;
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: the format outlives the call
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                UNREAD,
                0,
                &SAMPLES_16,
                None,
            )
        }
        .map_err(failed)?;
        log::info!("listening to the microphone");
        let mut look = Instant::now() + LOOK_AT_DEVICES;
        capture(&client, heard, control, || {
            if Instant::now() < look {
                return true;
            }
            look = Instant::now() + LOOK_AT_DEVICES;
            // if there is none now, that is found out above
            devices::microphone().is_ok_and(|now| now.is_some_and(|(_, now)| now == id))
        })
        .map_err(failed)?;
    }
    Ok(())
}

/// Tell whether there is a virtual microphone, and whether a program listens to it.
pub fn watch(report: &Watch, control: &Control) -> Result<(), String> {
    let _com = Com::start()?;
    let mut last = None;
    let mut keeper = Keeper::new();
    let mut is_own_there = false;
    let mut found: Option<Virtual> = None;
    let mut look = Instant::now();
    loop {
        if Instant::now() >= look {
            keeper.look();
            is_own_there = devices::own_microphone().is_some();
            found = devices::virtual_microphone()
                .inspect_err(|e| log::debug!("cannot look for a virtual microphone: {e}"))
                .unwrap_or_default();
            look = Instant::now() + LOOK_AT_DEVICES;
        }
        let watched = match (keeper.show(is_own_there), &found) {
            (Some(own), _) => Watched {
                microphone: Some(VirtualMicrophone::PerryOnWindows),
                used: own.is_used(),
            },
            // rather nothing for a moment than another one
            (None, _) if keeper.is_new() => Watched::default(),
            (None, Some(found)) => Watched {
                microphone: Some(found.kind),
                used: is_listened_to(&found.microphone).unwrap_or_default(),
            },
            (None, None) => Watched::default(),
        };
        if last.replace(watched) != Some(watched) {
            report(watched);
        }
        if control.stopped_within(LOOK_AT_PROGRAMS) {
            return Ok(());
        }
    }
}

/// Whether a program records from it. One that plays into the other side does not count.
fn is_listened_to(microphone: &IMMDevice) -> windows_core::Result<bool> {
    // SAFETY: plain calls
    unsafe {
        let manager: IAudioSessionManager2 = microphone.Activate(CLSCTX_ALL, None)?;
        let sessions = manager.GetSessionEnumerator()?;
        for i in 0..sessions.GetCount()? {
            if sessions.GetSession(i)?.GetState()? == AudioSessionStateActive {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Play into the virtual microphone, until it has to end.
pub fn speak(fill: &Arc<Mutex<Fill>>, control: &Control) -> Result<(), String> {
    if let Some(own) = own::shown() {
        return speak_to_own(&own, fill.clone(), control);
    }
    // nobody else has it now
    let fill = &mut *fill.lock().unwrap_or_else(PoisonError::into_inner);
    let _com = Com::start()?;
    let what = "cannot open the virtual microphone";
    let found = devices::virtual_microphone().map_err(|e| failed(what, &e))?;
    let found = found.ok_or("the virtual microphone is not there any more")?;
    let id = devices::id(&found.speaker).map_err(|e| failed(what, &e))?;
    let is_free = || {
        let output = devices::default_device(eRender);
        if output.is_ok_and(|(_, output)| output == id) {
            return Err(
                "this PC plays its own sound into the virtual microphone. Choose another \
                 output in Settings, under Sound"
                    .to_owned(),
            );
        }
        Ok(())
    };
    is_free()?;
    let mut look = Instant::now() + LOOK_AT_DEVICES;
    let mut goes_on = || {
        if Instant::now() > look {
            look = Instant::now() + LOOK_AT_DEVICES;
            is_free()?;
        }
        Ok(!control.stopped_within(Duration::ZERO))
    };
    // SAFETY: a plain call
    let client: IAudioClient =
        unsafe { found.speaker.Activate(CLSCTX_ALL, None) }.map_err(|e| failed(what, &e))?;
    match found.kind {
        VirtualMicrophone::Steam => {
            speak_to_steam(&found.speaker, client, fill, control, &mut goes_on)
        }
        _ => play::play_on(&client, fill, control, &mut goes_on),
    }
}

/// It asks for the sound itself, whenever a program wants some.
fn speak_to_own(
    own: &Arc<Microphone>,
    fill: Arc<Mutex<Fill>>,
    control: &Control,
) -> Result<(), String> {
    let _playing = own.play(Box::new(move |sound| {
        // only one at a time asks, so this does not wait
        fill.lock().unwrap_or_else(PoisonError::into_inner)(sound);
    }));
    control.works();
    while !control.stopped_within(LOOK_AT_PROGRAMS) {
        if !own::shown().is_some_and(|shown| Arc::ptr_eq(&shown, own)) {
            return Err("the virtual microphone is not there any more".to_owned());
        }
    }
    Ok(())
}

fn speak_to_steam(
    speaker: &IMMDevice,
    mut client: IAudioClient,
    fill: &mut Fill,
    control: &Control,
    goes_on: &mut dyn FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    let what = "cannot set up the virtual microphone";
    let format = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: 1,
            nSamplesPerSec: STEAM_RATE,
            nAvgBytesPerSec: STEAM_RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 32,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: SPEAKER_FRONT_CENTER,
        SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
    };
    // SAFETY: the format outlives the call
    let set_up = |client: &IAudioClient, part| unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            part,
            part,
            (&raw const format).cast(),
            None,
        )
    };
    let mut done = set_up(&client, STEAM_PART);
    if (done.as_ref()).is_err_and(|e| e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED) {
        // with the size it would have taken, which needs another client
        // SAFETY: plain calls
        let size = unsafe { client.GetBufferSize() }.map_err(|e| failed(what, &e))?;
        client = unsafe { speaker.Activate(CLSCTX_ALL, None) }.map_err(|e| failed(what, &e))?;
        let part =
            (i64::from(size) * 10_000_000 + i64::from(STEAM_RATE) / 2) / i64::from(STEAM_RATE);
        done = set_up(&client, part);
    }
    done.map_err(|e| failed(what, &e))?;
    let event = Event::new().map_err(|e| failed(what, &e))?;
    // SAFETY: plain calls; the event outlives the client's use of it, which `Stop` ends
    let (output, size) = unsafe {
        client
            .SetEventHandle(event.0)
            .and_then(|()| client.GetService::<IAudioRenderClient>())
            .and_then(|output| Ok((output, client.GetBufferSize()?)))
    }
    .map_err(|e| failed(what, &e))?;
    log::info!("playing into Steam's microphone, {size} frames at once");

    let mut slower = Slower::new(size as usize);
    let mut part = |silent| {
        // SAFETY: The buffer has room for as many samples as were asked for, and is used only
        // until it is released.
        unsafe {
            let buffer = output.GetBuffer(size)?.cast::<i32>();
            let buffer = std::slice::from_raw_parts_mut(buffer, size as usize);
            if silent {
                buffer.fill(0);
            } else {
                slower.fill(buffer, fill);
            }
            output.ReleaseBuffer(size, 0)
        }
    };
    let ended = |e: windows_core::Error| failed("the virtual microphone has ended", &e);
    part(true).map_err(ended)?;
    // SAFETY: a plain call
    unsafe { client.Start() }.map_err(|e| failed("cannot start the virtual microphone", &e))?;
    control.works();
    let _urgent = play::Urgent::new();
    let mut played = || {
        while goes_on()? {
            match event.wait(Duration::from_secs(1)) {
                WAIT_OBJECT_0 => part(false).map_err(ended)?,
                WAIT_TIMEOUT => return Err("the virtual microphone does not play".to_owned()),
                _ => return Err(ended(windows_core::Error::from_thread())),
            }
        }
        Ok(())
    };
    let played = played();
    // SAFETY: it was started
    let _ = unsafe { client.Stop() };
    played
}

/// Makes one channel at [`STEAM_RATE`] of what there is.
struct Slower {
    resampler: Resampler,
    /// Asked for at once, as whoever fills it goes by the time at which it is asked.
    input: Vec<[f32; 2]>,
    /// how much of it was taken
    taken: usize,
    output: Vec<[f32; 2]>,
}

impl Slower {
    /// `size`: samples that are needed at once
    fn new(size: usize) -> Self {
        let input = (size as f64 * Self::STEP / FRAMES as f64).round().max(1.) as usize * FRAMES;
        Self {
            resampler: Resampler::new(),
            input: vec![[0.; 2]; input],
            taken: input,
            output: vec![[0.; 2]; size],
        }
    }

    const STEP: f64 = RATE as f64 / STEAM_RATE as f64;

    fn fill(&mut self, out: &mut [i32], fill: &mut Fill) {
        let (input, taken) = (&mut self.input, &mut self.taken);
        self.output.resize(out.len(), [0.; 2]);
        self.resampler.play(&mut self.output, Self::STEP, || {
            if *taken == input.len() {
                fill(input);
                *taken = 0;
            }
            let block = input[*taken..].first_chunk::<FRAMES>();
            *taken += FRAMES;
            *block.expect("it is a multiple")
        });
        for (out, [left, right]) in out.iter_mut().zip(&self.output) {
            // a cast stops at the largest number
            *out = ((left + right) / 2. * 2_147_483_648.) as i32;
        }
    }
}

/// Also if nobody is signed in at the screen, or it cannot be told.
pub fn is_locked() -> bool {
    let mut buffer = PWSTR::null();
    let mut len = 0;
    // SAFETY: The out pointers are valid. The buffer is read only if it is large enough, and
    // freed once.
    let info = unsafe {
        let asked = WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut len,
        );
        if asked.is_err() || buffer.is_null() {
            return true;
        }
        let info = (len as usize >= mem::size_of::<WTSINFOEXW>())
            .then(|| buffer.0.cast::<WTSINFOEXW>().read_unaligned());
        WTSFreeMemory(buffer.0.cast());
        info.filter(|info| info.Level == 1)
            .map(|info| info.Data.WTSInfoExLevel1)
    };
    !info.is_some_and(|info| {
        info.SessionState == WTSActive && info.SessionFlags as u32 == WTS_SESSIONSTATE_UNLOCK
    })
}

#[cfg(test)]
mod tests {
    use std::{f32::consts::PI, sync::mpsc, thread};

    use sound_stream::Frame;

    use super::*;
    use crate::media::{
        system::{System, run},
        windows::Windows,
    };
    use crate::windows::usbip::Usbip;

    fn tone() -> Fill {
        let mut at = 0_u32;
        Box::new(move |out| {
            for frame in out {
                *frame = [(at as f32 * 480. * 2. * PI / RATE as f32).sin() * 0.25; 2];
                at += 1;
            }
        })
    }

    #[test]
    fn whether_it_is_locked_can_be_told() {
        println!("locked: {}", is_locked());
    }

    #[test]
    fn it_is_made_slower_without_a_jump() {
        let mut slower = Slower::new(882);
        assert_eq!(slower.input.len(), 960);
        let mut fill = tone();
        let mut all = vec![0; 882 * 20];
        for part in all.chunks_mut(882) {
            slower.fill(part, &mut fill);
        }
        let all: Vec<_> = all.iter().map(|s| *s as f32 / 2_147_483_648.).collect();
        let end = &all[4410..];
        let rises = end.windows(2).filter(|w| w[0] < 0. && w[1] >= 0.).count();
        let seconds = end.len() as f32 / STEAM_RATE as f32;
        assert!((rises as f32 / seconds - 480.).abs() < 5., "{rises}");
        let largest = end.iter().fold(0_f32, |max, s| max.max(s.abs()));
        assert!((largest - 0.25).abs() < 0.005, "{largest}");
        let steepest = end.windows(2).map(|w| (w[0] - w[1]).abs());
        let steepest = steepest.fold(0., f32::max);
        assert!(steepest < 0.018, "{steepest}");
    }

    #[test]
    #[ignore = "needs a virtual microphone, plays a tone into it, and listens to it"]
    fn a_program_that_listens_is_noticed_and_gets_what_is_spoken() {
        assert!(tone_through_virtual_microphone().1 <= 3);
    }

    /// Perry may not have it at the same time, so stop sharing microphones before.
    #[test]
    #[ignore = "needs the driver usbip-win2, plugs in Perry's own microphone, and listens to it"]
    fn perrys_own_microphone_passes_on_a_tone_without_a_fault() {
        let (kind, jumps) = tone_through_virtual_microphone();
        assert_eq!((kind, jumps), (VirtualMicrophone::PerryOnWindows, 0));
        let devices = Usbip::open().unwrap().devices().unwrap();
        assert!(!devices.iter().any(own::is_own), "it is unplugged");
    }

    /// Nothing else may use the virtual microphone meanwhile. Nothing is to be heard, and the
    /// real microphone stays off. Returns which one it was, and how often the tone jumped.
    fn tone_through_virtual_microphone() -> (VirtualMicrophone, usize) {
        let (say, watched) = mpsc::channel();
        let watching = Windows.watch(Box::new(move |watched| say.send(watched).unwrap()));
        let next = || watched.recv_timeout(Duration::from_secs(3)).unwrap();
        // Perry's own has to be plugged in first
        let until = Instant::now() + Duration::from_secs(20);
        let kind = loop {
            let there = watched.recv_timeout(until - Instant::now()).unwrap();
            println!("{there:?}");
            assert!(!there.used);
            if let Some(kind) = there.microphone {
                break kind;
            }
        };

        let speaking = Windows.speak(tone(), Box::new(|problem| assert_eq!(problem, None)));
        let nothing = watched.recv_timeout(Duration::from_secs(1));
        assert!(nothing.is_err(), "speaking is not listening: {nothing:?}");

        let all = Arc::new(Mutex::new(Vec::<Frame>::new()));
        let heard = all.clone();
        let mut heard: Heard = Box::new(move |f| heard.lock().unwrap().extend_from_slice(f));
        let ok = Box::new(|problem| assert_eq!(problem, None));
        let listening = run("listening to it", ok, move |control| {
            let _com = Com::start()?;
            let microphone = match kind {
                VirtualMicrophone::PerryOnWindows => devices::own_microphone().unwrap(),
                _ => devices::virtual_microphone().unwrap().unwrap().microphone,
            };
            let real = devices::microphone().unwrap().map(|(_, id)| id);
            assert_ne!(real, Some(devices::id(&microphone).unwrap()));
            // SAFETY: plain calls; the format outlives them
            let client: IAudioClient = unsafe {
                let client: IAudioClient = microphone.Activate(CLSCTX_ALL, None).unwrap();
                let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                let shared = AUDCLNT_SHAREMODE_SHARED;
                client
                    .Initialize(shared, flags, UNREAD, 0, &SAMPLES_16, None)
                    .unwrap();
                client
            };
            capture(&client, &mut heard, control, || true).unwrap();
            Ok(())
        });
        assert!(next().used);
        thread::sleep(Duration::from_secs(4));
        listening.end(Duration::from_secs(1));
        let ended = Instant::now();
        assert!(!next().used);
        println!("noticed after {:?}", ended.elapsed());
        assert!(ended.elapsed() < Duration::from_millis(1500));
        drop(speaking);
        watching.end(Duration::from_secs(5));

        let all = all.lock().unwrap();
        let end = &all[all.len() - 96_000..];
        let power = end.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>();
        let level = (power * 2. / end.len() as f64).sqrt();
        let rises = end.windows(2).filter(|w| w[0][0] < 0 && w[1][0] >= 0);
        let hertz = rises.count() as f64 / 2.;
        // much steeper than the tone; once in a while there is one, whoever plays
        let jumps: Vec<_> = (end.windows(2).enumerate())
            .map(|(i, w)| (i, w[0][0].abs_diff(w[1][0])))
            .filter(|(_, step)| *step > 700)
            .collect();
        println!("{} frames, {hertz} Hz, {level}, {jumps:?}", all.len());
        assert!((hertz - 480.).abs() < 5.);
        assert!((level - 8192.).abs() < 300.);
        (kind, jumps.len())
    }
}
