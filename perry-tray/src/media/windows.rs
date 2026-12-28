//! WASAPI, and Media Foundation for cameras.

mod camera;
mod decoder;
mod devices;
mod foundation;
mod microphone;
mod own;
mod pipe;
mod play;
mod quiet;

use std::{
    mem::ManuallyDrop,
    process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, SyncSender},
    },
    time::Duration,
};

use perry_tray::control::{CamerasHere, VirtualCamera};
use sound_stream::{Frame, RATE};
use tokio::runtime::Handle;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
        AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
        IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
        IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVE_FORMAT_PCM, WAVEFORMATEX,
    },
    System::{
        Com::{
            BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IAgileObject,
            IAgileObject_Impl,
            StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0},
        },
        Threading::{CreateEventW, WaitForSingleObject},
        Variant::VT_BLOB,
    },
};
use windows_core::{HRESULT, IUnknown, Interface, PCWSTR, Ref, implement};

pub use own::is_own as is_own_microphone;

use super::{
    film::Audience,
    system::{Control, Fill, Heard, Running, Show, System, Trouble, Watch, WatchCameras, run},
};

/// how long the system may take to begin
const BEGIN: Duration = Duration::from_secs(5);
/// How often to look whether it has to end. The sound itself wakes it.
const LOOK: Duration = Duration::from_millis(100);
/// how often to look whether there is a camera, or the virtual one was installed
const LOOK_AT_CAMERAS: Duration = Duration::from_secs(2);
/// what the system may hold back at most, in units of 100 ns
const BUFFER: i64 = 200_000;
/// what is recorded: [`Frame`]s
const SAMPLES_16: WAVEFORMATEX = WAVEFORMATEX {
    wFormatTag: WAVE_FORMAT_PCM as u16,
    nChannels: 2,
    nSamplesPerSec: RATE,
    nAvgBytesPerSec: RATE * 4,
    nBlockAlign: 4,
    wBitsPerSample: 16,
    cbSize: 0,
};

pub struct Windows;

impl System for Windows {
    fn record(&self, mut heard: Heard, quiet: Arc<AtomicBool>, trouble: Trouble) -> Running {
        run("recording sound", trouble, move |control| {
            record(process::id(), &mut heard, &quiet, control)
        })
    }

    fn play(&self, mut fill: Fill, trouble: Trouble) -> Running {
        run("playing sound", trouble, move |control| {
            play::play(&mut fill, control)
        })
    }

    /// the speakers are muted
    fn quiet_is_for_all(&self) -> bool {
        true
    }

    fn listen(&self, mut heard: Heard, trouble: Trouble) -> Running {
        run("listening", trouble, move |control| {
            microphone::listen(&mut heard, control)
        })
    }

    /// Windows does not ask. It is allowed or not.
    fn ask_to_listen(&self) {}

    fn speak(&self, fill: Fill, trouble: Trouble) -> Running {
        let fill = Arc::new(Mutex::new(fill));
        run("passing on a microphone", trouble, move |control| {
            microphone::speak(&fill, control)
        })
    }

    fn watch(&self, report: Watch) -> Running {
        run("watching the programs", Box::new(|_| {}), move |control| {
            microphone::watch(&report, control)
        })
    }

    fn is_locked(&self) -> bool {
        microphone::is_locked()
    }

    fn film(&self, _: Arc<Audience>, trouble: Trouble) -> Running {
        run("filming", trouble, |_| {
            Err("it cannot be shared from Windows yet".to_owned())
        })
    }

    fn ask_to_film(&self) {}

    fn watch_cameras(&self, report: WatchCameras) -> Running {
        run("watching the cameras", Box::new(|_| {}), move |control| {
            let mut last = None;
            loop {
                let here = CamerasHere {
                    is_there: false,
                    virtual_camera: virtual_camera(),
                };
                if last.replace(here) != Some(here) {
                    report(here);
                }
                if control.stopped_within(LOOK_AT_CAMERAS) {
                    return Ok(());
                }
            }
        })
    }

    fn show(&self, show: Show, trouble: Trouble) -> Running {
        let runtime = Handle::current();
        run("the virtual camera", trouble, move |control| {
            camera::show(&show, &runtime, control)
        })
    }
}

/// whether programs here can choose it
pub fn virtual_camera() -> VirtualCamera {
    match camera::is_possible() {
        true => crate::windows::virtual_camera::state(),
        false => VirtualCamera::Unavailable,
    }
}

/// Undo what was left behind when it ended at a bad moment.
pub fn restore() {
    quiet::restore();
}

/// COM for this thread
struct Com;

impl Com {
    fn start() -> Result<Self, String> {
        // SAFETY: ended by `drop`, on the same thread
        let started = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        started.ok().map_err(|e| failed("cannot use COM", &e))?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: started by `start`
        unsafe { CoUninitialize() }
    }
}

struct Event(HANDLE);

impl Event {
    fn new() -> windows_core::Result<Self> {
        // SAFETY: a plain call
        unsafe { CreateEventW(None, false, false, None) }.map(Self)
    }

    fn wait(&self, at_most: Duration) -> WAIT_EVENT {
        // SAFETY: the event is there as long as this is
        unsafe { WaitForSingleObject(self.0, at_most.as_millis() as u32) }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: it is ours, and nobody else uses it any more
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn failed(what: &str, e: &windows_core::Error) -> String {
    format!("{what} ({e})")
}

/// Everything that is to be heard, on whichever device, except for what the process `except`
/// and those it has started play. Muting the speakers does not matter.
pub fn record(
    except: u32,
    heard: &mut Heard,
    quiet: &AtomicBool,
    control: &Control,
) -> Result<(), String> {
    let _com = Com::start()?;
    let client = activate(except)?;
    // SAFETY: the format outlives the call
    unsafe {
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            BUFFER,
            0,
            &SAMPLES_16,
            None,
        )
    }
    .map_err(|e| failed("cannot set up the recording", &e))?;
    // ends with this
    let mut speakers = quiet::Quiet::default();
    capture(&client, heard, control, || {
        speakers.set(quiet.load(Relaxed));
        true
    })
    .map_err(|e| failed("the recording has ended", &e))
}

/// Pass on what a client records that was set up for [`SAMPLES_16`] and events, until it has
/// to end, or `goes_on` says no. That is asked often.
fn capture(
    client: &IAudioClient,
    heard: &mut Heard,
    control: &Control,
    goes_on: impl FnMut() -> bool,
) -> windows_core::Result<()> {
    let event = Event::new()?;
    // SAFETY: plain calls; the event outlives the client's use of it, which `Stop` ends
    let capture: IAudioCaptureClient = unsafe {
        client
            .SetEventHandle(event.0)
            .and_then(|()| client.GetService())
    }?;
    unsafe { client.Start() }?;
    control.works();
    let recorded = pass_on(&capture, &event, heard, control, goes_on);
    // SAFETY: it was started
    let _ = unsafe { client.Stop() };
    recorded
}

fn pass_on(
    capture: &IAudioCaptureClient,
    event: &Event,
    heard: &mut Heard,
    control: &Control,
    mut goes_on: impl FnMut() -> bool,
) -> windows_core::Result<()> {
    let mut silence = Vec::new();
    while !control.stopped_within(Duration::ZERO) && goes_on() {
        match event.wait(LOOK) {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => {}
            _ => return Err(windows_core::Error::from_thread()),
        }
        // SAFETY: The data is used only until it is released, and is of the format that was
        // asked for: two channels of 16 bits.
        unsafe {
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    silence.resize(count, [0; 2]);
                    heard(&silence);
                } else {
                    heard(std::slice::from_raw_parts(data.cast::<Frame>(), count));
                }
                capture.ReleaseBuffer(frames)?;
            }
        }
    }
    Ok(())
}

/// is told when the system is done with [`activate`]
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Done(SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

impl IAgileObject_Impl for Done_Impl {}

/// the sound of the other programs
fn activate(except: u32) -> Result<IAudioClient, String> {
    let mut parameters = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: except,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // Never dropped, as that would free `parameters`.
    let variant = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of_val(&parameters) as u32,
                        pBlobData: std::ptr::from_mut(&mut parameters).cast(),
                    },
                },
            }),
        },
    });
    let what = "cannot listen to the sound of the other programs";
    activate_device(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, Some(&variant), what)
}

/// `what` failed otherwise
fn activate_device(
    device: PCWSTR,
    parameters: Option<&PROPVARIANT>,
    what: &str,
) -> Result<IAudioClient, String> {
    let (done, is_done) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Done(done).into();
    // SAFETY: the parameters are there until the operation is over, or this has given up on
    // it; the system copies them in the call
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            device,
            &IAudioClient::IID,
            parameters.map(std::ptr::from_ref),
            &handler,
        )
    }
    .map_err(|e| failed(what, &e))?;
    is_done
        .recv_timeout(BEGIN)
        .map_err(|_| format!("{what} (Windows does not answer)"))?;
    let (mut result, mut client) = (HRESULT(0), None::<IUnknown>);
    // SAFETY: the operation is over
    unsafe { operation.GetActivateResult(&mut result, &mut client) }
        .and_then(|()| result.ok())
        .map_err(|e| failed(what, &e))?;
    client
        .ok_or_else(|| what.to_owned())?
        .cast()
        .map_err(|e| failed(what, &e))
}

#[cfg(test)]
mod tests {
    use std::{
        f64::consts::PI,
        process::{Command, Stdio},
        sync::{Mutex, atomic::AtomicUsize},
        thread,
    };

    use super::*;
    use windows::Win32::{
        Media::Audio::{
            Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, PlaySoundW,
            SND_MEMORY, SND_NODEFAULT, SND_SYNC, eConsole, eRender,
        },
        System::Com::{CLSCTX_ALL, CoCreateInstance},
    };

    /// so quiet that nobody hears it
    const LEVEL: f64 = 60.;
    const HERTZ: f64 = 1000.;

    /// a second of a tone, as a file
    fn tone() -> Vec<u8> {
        let bytes = RATE * 4;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 2, 0]);
        wav.extend(RATE.to_le_bytes());
        wav.extend(bytes.to_le_bytes());
        wav.extend([4, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        for i in 0..RATE {
            let sample = (LEVEL * (2. * PI * HERTZ * f64::from(i) / f64::from(RATE)).sin()) as i16;
            wav.extend(sample.to_le_bytes());
            wav.extend(sample.to_le_bytes());
        }
        wav
    }

    /// Plays the tone in this process. Returns how loud it is in what is recorded meanwhile,
    /// and how loud everything is.
    fn recorded(except: u32) -> (f64, f64) {
        let all = Arc::new(Mutex::new(Vec::new()));
        let heard = all.clone();
        let running = run(
            "recording",
            Box::new(|problem| assert_eq!(problem, None)),
            move |control| {
                let heard = heard.clone();
                let mut heard: Heard = Box::new(move |frames| {
                    heard.lock().unwrap().extend(frames.iter().map(|f| f[0]));
                });
                record(except, &mut heard, &AtomicBool::new(false), control)
            },
        );
        thread::sleep(Duration::from_millis(300));
        let wav = tone();
        // SAFETY: the file is there until it was played
        let played = unsafe {
            PlaySoundW(
                PCWSTR(wav.as_ptr().cast()),
                None,
                SND_MEMORY | SND_SYNC | SND_NODEFAULT,
            )
        };
        assert!(played.as_bool(), "cannot play");
        drop(running);
        let all = all.lock().unwrap();
        let largest = all
            .iter()
            .map(|s| f64::from(s.unsigned_abs()))
            .fold(0., f64::max);
        // the loudest 100 ms
        let level = |part: &[i16]| {
            let (mut re, mut im) = (0., 0.);
            for (i, sample) in part.iter().enumerate() {
                let angle = 2. * PI * HERTZ * i as f64 / f64::from(RATE);
                re += f64::from(*sample) * angle.cos();
                im += f64::from(*sample) * angle.sin();
            }
            re.hypot(im) * 2. / part.len() as f64
        };
        let parts = all.as_chunks::<4800>().0.iter().map(|part| level(part));
        println!("{} frames were recorded", all.len());
        (parts.fold(0., f64::max), largest)
    }

    #[test]
    #[ignore = "needs an output, plays a tone that is too quiet to hear, and mutes it for 2 s"]
    fn all_but_the_own_sound_is_recorded_also_when_it_is_muted() {
        // a process that plays nothing, to leave out
        let mut other = Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let (tone, all) = recorded(other.id());
        println!("others: {tone:.1} of {LEVEL}, everything {all}");
        let (own, _) = recorded(process::id());
        println!("own: {own:.1}");

        let _com = Com::start().unwrap();
        // SAFETY: plain calls
        let muted = unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).unwrap();
            let before = volume.GetMute().unwrap();
            println!("volume {:?}", volume.GetMasterVolumeLevelScalar());
            // somebody listens to something
            let muted = (all < 2. * LEVEL).then(|| {
                volume.SetMute(true, std::ptr::null()).unwrap();
                recorded(other.id()).0
            });
            volume.SetMute(before.as_bool(), std::ptr::null()).unwrap();
            muted
        };
        println!("muted: {muted:?}");
        drop(other.stdin.take());
        let _ = other.kill();
        let _ = other.wait();
        assert!(tone > LEVEL / 2., "{tone}");
        assert!(own < LEVEL / 10., "{own}");
        assert!(muted.is_none_or(|muted| muted > LEVEL / 2.), "{muted:?}");
    }

    #[test]
    #[ignore = "needs an output, which plays silence"]
    fn the_output_asks_for_sound() {
        let frames = Arc::<AtomicUsize>::default();
        let asked = frames.clone();
        let fill: Fill = Box::new(move |out| {
            out.fill([0.; 2]);
            asked.fetch_add(out.len(), Relaxed);
        });
        let running = Windows.play(fill, Box::new(|problem| assert_eq!(problem, None)));
        thread::sleep(Duration::from_millis(1500));
        let begun = frames.load(Relaxed);
        thread::sleep(Duration::from_secs(1));
        let a_second = frames.load(Relaxed) - begun;
        println!("{a_second} frames in a second");
        running.end(Duration::from_secs(1));
        let end = frames.load(Relaxed);
        thread::sleep(Duration::from_millis(300));
        assert_eq!(frames.load(Relaxed), end, "it has ended");
        assert!((45_000..51_000).contains(&a_second), "{a_second}");
    }
}
