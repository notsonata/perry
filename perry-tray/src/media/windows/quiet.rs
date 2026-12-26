//! Mutes the speakers while the sound of this PC is only to be heard on another device.
//!
//! Windows remembers that they are muted, also when Perry ends at a bad moment. So it is
//! written down before, and undone at the next start.

use std::{
    fs, io,
    path::PathBuf,
    sync::{Mutex, MutexGuard, TryLockError},
    time::{Duration, Instant},
};

use perry_tray::paths;
use windows::Win32::{
    Media::Audio::{
        Endpoints::IAudioEndpointVolume, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        eConsole, eRender,
    },
    System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
};
use windows_core::{HSTRING, Result};

use super::Com;

/// how often to look whether another device is the default
const LOOK: Duration = Duration::from_millis(500);

/// for the recording that has muted them; the next one has to wait
static MUTED: Mutex<()> = Mutex::new(());

/// Used on one thread, which has started COM.
#[derive(Default)]
pub struct Quiet {
    state: State,
    look: Option<Instant>,
}

#[derive(Default)]
enum State {
    #[default]
    Off,
    Muted(Muted),
    /// The user has muted this device, or turned it on again. That is left alone.
    Theirs(String),
}

impl Quiet {
    /// Call this often.
    pub fn set(&mut self, quiet: bool) {
        if !quiet {
            self.state = State::Off;
            self.look = None;
            return;
        }
        if self.look.is_some_and(|look| Instant::now() < look) {
            return;
        }
        self.look = Some(Instant::now() + LOOK);
        if let Err(e) = self.update() {
            // the default device may just be changing
            log::debug!("cannot mute the speakers: {e}");
        }
    }

    fn update(&mut self) -> Result<()> {
        let (device, id) = default_device()?;
        match &self.state {
            State::Theirs(theirs) if *theirs == id => return Ok(()),
            State::Muted(muted) if muted.id == id => {
                if !muted.is_muted()? {
                    log::info!("the speakers were turned on again");
                    self.state = State::Theirs(id);
                }
                return Ok(());
            }
            // it is another one now
            _ => self.state = State::Off,
        }
        let only_one = match MUTED.try_lock() {
            Ok(only_one) => only_one,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            // the recording before this one has not ended yet
            Err(TryLockError::WouldBlock) => {
                self.look = None;
                return Ok(());
            }
        };
        let volume = volume(&device)?;
        // SAFETY: a plain call
        if unsafe { volume.GetMute() }?.as_bool() {
            self.state = State::Theirs(id);
            return Ok(());
        }
        if let Err(e) = note().and_then(|note| fs::write(note, &id)) {
            // it could stay muted
            log::error!("cannot mute the speakers: {e}");
            self.state = State::Theirs(id);
            return Ok(());
        }
        // SAFETY: a plain call
        unsafe { volume.SetMute(true, std::ptr::null()) }?;
        log::info!("the speakers are muted");
        self.state = State::Muted(Muted {
            volume,
            id,
            _only_one: only_one,
        });
        Ok(())
    }
}

struct Muted {
    volume: IAudioEndpointVolume,
    id: String,
    _only_one: MutexGuard<'static, ()>,
}

impl Muted {
    fn is_muted(&self) -> Result<bool> {
        // SAFETY: a plain call
        unsafe { self.volume.GetMute() }.map(|muted| muted.as_bool())
    }
}

impl Drop for Muted {
    fn drop(&mut self) {
        // SAFETY: a plain call
        match unsafe { self.volume.SetMute(false, std::ptr::null()) } {
            Ok(()) => {
                log::info!("the speakers are on again");
                forget();
            }
            // it was removed, for example: at the next start
            Err(e) => log::warn!("cannot turn the speakers on again: {e}"),
        }
    }
}

/// Turn on what was left muted.
pub fn restore() {
    let Some(id) = note().ok().and_then(|note| fs::read_to_string(note).ok()) else {
        return;
    };
    let restored = Com::start().and_then(|_com| {
        // SAFETY: plain calls
        unsafe {
            devices()
                .and_then(|devices| devices.GetDevice(&HSTRING::from(id)))
                .and_then(|device| volume(&device)?.SetMute(false, std::ptr::null()))
        }
        .map_err(|e| e.to_string())
    });
    match restored {
        Ok(()) => log::info!("the speakers were left muted, and are on again"),
        Err(e) => log::warn!("cannot turn on the speakers that were left muted: {e}"),
    }
    forget();
}

/// where it is written down which device is muted
fn note() -> io::Result<PathBuf> {
    let logs = paths::log_dir(true, |key| std::env::var(key).ok());
    let folder = logs.and_then(|logs| logs.parent().map(|folder| folder.to_owned()));
    folder
        .map(|folder| folder.join("muted-speakers"))
        .ok_or_else(|| io::Error::other("there is no folder for it"))
}

fn forget() {
    if let Err(e) = note().and_then(fs::remove_file) {
        log::warn!("cannot remove the note about the speakers: {e}");
    }
}

fn devices() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM was started on this thread
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn default_device() -> Result<(IMMDevice, String)> {
    // SAFETY: plain calls; the text is freed after it was copied
    unsafe {
        let device = devices()?.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let text = device.GetId()?;
        let id = text.to_string();
        CoTaskMemFree(Some(text.0.cast()));
        Ok((device, id.unwrap_or_default()))
    }
}

fn volume(device: &IMMDevice) -> Result<IAudioEndpointVolume> {
    // SAFETY: a plain call
    unsafe { device.Activate(CLSCTX_ALL, None) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs an output, and mutes it for a second"]
    fn the_speakers_are_muted_and_turned_on_again() {
        let _com = Com::start().unwrap();
        let (device, id) = default_device().unwrap();
        let volume = volume(&device).unwrap();
        let is_muted = || unsafe { volume.GetMute() }.unwrap().as_bool();
        let mute = |muted: bool| unsafe { volume.SetMute(muted, std::ptr::null()) }.unwrap();
        let before = is_muted();
        println!("muted before: {before}");
        mute(false);
        let at_once = |quiet: &mut Quiet, on| {
            quiet.look = None;
            quiet.set(on);
        };
        let mut seen = vec![];

        let mut quiet = Quiet::default();
        at_once(&mut quiet, true);
        seen.push(("muted", is_muted(), true));
        seen.push(("written down", note().unwrap().exists(), true));
        // the next one waits for this one
        let mut next = Quiet::default();
        at_once(&mut next, true);
        at_once(&mut quiet, false);
        seen.push(("on again", !is_muted(), true));
        seen.push(("forgotten", !note().unwrap().exists(), true));
        at_once(&mut next, true);
        seen.push(("muted by the next one", is_muted(), true));

        // the user turns them on, and off
        mute(false);
        at_once(&mut next, true);
        at_once(&mut next, true);
        seen.push(("left alone", !is_muted(), true));
        drop(next);
        mute(true);
        let mut quiet = Quiet::default();
        at_once(&mut quiet, true);
        drop(quiet);
        seen.push(("still muted by the user", is_muted(), true));

        // Perry was killed
        fs::write(note().unwrap(), &id).unwrap();
        restore();
        seen.push(("restored", !is_muted(), true));
        mute(before);
        for (what, is, should) in seen {
            println!("{what}: {is}");
            assert_eq!(is, should, "{what}");
        }
    }
}
