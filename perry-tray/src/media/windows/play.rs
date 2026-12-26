//! Plays on the default device, and moves along when that changes.

use std::{slice, time::Duration};

use sound_stream::RATE;
use windows::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        DEVINTERFACE_AUDIO_RENDER, IAudioClient, IAudioRenderClient, WAVEFORMATEX,
    },
    System::{
        Com::{CoTaskMemFree, StringFromIID},
        Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW},
    },
};
use windows_core::w;

use super::{BUFFER, Com, Event, LOOK, activate_device, failed};
use crate::media::system::{Control, Fill};

/// samples as `f32`; the crate has it in a feature of its own
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// The thread is served before others, as long as this is there.
pub struct Urgent(windows::Win32::Foundation::HANDLE);

impl Urgent {
    pub fn new() -> Option<Self> {
        let mut index = 0;
        // SAFETY: a plain call, undone by `drop` on the same thread
        unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }
            .inspect_err(|e| log::warn!("playing without priority: {e}"))
            .ok()
            .map(Self)
    }
}

impl Drop for Urgent {
    fn drop(&mut self) {
        // SAFETY: made by `new`
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

pub fn play(fill: &mut Fill, control: &Control) -> Result<(), String> {
    let _com = Com::start()?;
    let what = "cannot open the output";
    // SAFETY: the text is there until it is freed
    let client: IAudioClient = unsafe {
        let device = StringFromIID(&DEVINTERFACE_AUDIO_RENDER).map_err(|e| failed(what, &e))?;
        let client = activate_device(windows_core::PCWSTR(device.0), None, what);
        CoTaskMemFree(Some(device.0.cast()));
        client?
    };
    play_on(&client, fill, control, &mut || {
        Ok(!control.stopped_within(Duration::ZERO))
    })
}

/// Play with a client that is not set up yet, as long as `goes_on` says so. That is asked
/// often.
pub fn play_on(
    client: &IAudioClient,
    fill: &mut Fill,
    control: &Control,
    goes_on: &mut dyn FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: 2,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    let what = "cannot set up the output";
    let event = Event::new().map_err(|e| failed(what, &e))?;
    // SAFETY: the format outlives the call, and the event the client's use of it, which
    // `Stop` ends
    let (output, size) = unsafe {
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None)
            .and_then(|()| client.SetEventHandle(event.0))
            .and_then(|()| client.GetService::<IAudioRenderClient>())
            .and_then(|output| Ok((output, client.GetBufferSize()?)))
    }
    .map_err(|e| failed(what, &e))?;
    // SAFETY: a plain call
    unsafe { client.Start() }.map_err(|e| failed("cannot start the output", &e))?;
    control.works();
    let _urgent = Urgent::new();
    let played = render(client, &output, size, &event, fill, goes_on);
    // SAFETY: it was started
    let _ = unsafe { client.Stop() };
    played
}

fn render(
    client: &IAudioClient,
    output: &IAudioRenderClient,
    size: u32,
    event: &Event,
    fill: &mut Fill,
    goes_on: &mut dyn FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    let ended = |e| failed("the output has ended", &e);
    while goes_on()? {
        match event.wait(LOOK) {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => {}
            _ => return Err(ended(windows_core::Error::from_thread())),
        }
        // SAFETY: The buffer has room for as many frames of two floats as were asked for, and
        // is used only until it is released.
        unsafe {
            let frames = size - client.GetCurrentPadding().map_err(ended)?.min(size);
            if frames > 0 {
                let buffer = output.GetBuffer(frames).map_err(ended)?.cast::<[f32; 2]>();
                fill(slice::from_raw_parts_mut(buffer, frames as usize));
                output.ReleaseBuffer(frames, 0).map_err(ended)?;
            }
        }
    }
    Ok(())
}
