//! The virtual camera, which is there as long as another device offers its camera.

use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{atomic::Ordering::Relaxed, mpsc::RecvTimeoutError},
    time::{Duration, Instant},
};

use camera_stream::{
    Picture,
    local::{CLASS, PIPE},
};
use perry_tray::control::CAMERA_NAME;
use tokio::runtime::Handle;
use windows::Win32::Media::MediaFoundation::{
    IMFVirtualCamera, MFVirtualCameraAccess, MFVirtualCameraAccess_CurrentUser,
    MFVirtualCameraLifetime, MFVirtualCameraLifetime_Session, MFVirtualCameraType,
    MFVirtualCameraType_SoftwareCameraSource,
};
use windows_core::{Error, GUID, HRESULT, HSTRING, Interface, PCWSTR, Result, s};

use super::{Com, decoder::Decoder, failed, foundation, pipe::Server};
use crate::media::system::{Control, Show};

/// how often to look whether it has to end
const LOOK: Duration = Duration::from_millis(100);
/// without pictures for so long, the decoder is not kept
const IDLE: Duration = Duration::from_secs(3);

/// after so many pictures without one to show, something is wrong
const MISSED: u32 = 10;

type Create = unsafe extern "system" fn(
    MFVirtualCameraType,
    MFVirtualCameraLifetime,
    MFVirtualCameraAccess,
    PCWSTR,
    PCWSTR,
    *const GUID,
    u32,
    *mut *mut c_void,
) -> HRESULT;

/// from Windows 11 on
fn create() -> Result<Create> {
    // SAFETY: this is its type
    unsafe { foundation::find("mfsensorgroup.dll", s!("MFCreateVirtualCamera")) }
}

pub fn is_possible() -> bool {
    create().is_ok()
}

/// Programs see it as long as this is there, or until this process ends.
struct Camera(IMFVirtualCamera);

impl Camera {
    fn start() -> Result<Self> {
        let create = create()?;
        let name = HSTRING::from(CAMERA_NAME);
        let class = HSTRING::from(format!("{{{:?}}}", GUID::from_u128(CLASS)));
        let mut camera = null_mut();
        // SAFETY: everything outlives the calls, and what is made belongs to us
        unsafe {
            create(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_CurrentUser,
                PCWSTR(name.as_ptr()),
                PCWSTR(class.as_ptr()),
                std::ptr::null(),
                0,
                &mut camera,
            )
            .ok()?;
            if camera.is_null() {
                return Err(Error::empty());
            }
            let camera = Self(IMFVirtualCamera::from_raw(camera));
            camera.0.Start(None)?;
            Ok(camera)
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: a plain call
        if let Err(e) = unsafe { self.0.Remove() } {
            log::warn!("the virtual camera could not be removed: {e}");
        }
    }
}

pub fn show(show: &Show, runtime: &Handle, control: &Control) -> std::result::Result<(), String> {
    let _com = Com::start()?;
    let _started = foundation::Started::new().map_err(|e| failed("cannot decode video", &e))?;
    let server = Server::start(PIPE, runtime, show.viewed.clone())
        .map_err(|e| format!("its pictures cannot be passed on: {e}"))?;
    let start = Instant::now();
    let _camera = Camera::start().map_err(|e| failed("Windows does not start it", &e))?;
    log::info!("the virtual camera is there after {:?}", start.elapsed());
    control.works();
    pass_on(show, &server, control);
    Ok(())
}

/// until it has to end
fn pass_on(show: &Show, server: &Server, control: &Control) {
    let mut decoding = Decoding::default();
    let mut count = Count::default();
    let mut last = Instant::now();
    while !control.stopped_within(Duration::ZERO) {
        match show.pictures.recv_timeout(LOOK) {
            Ok(picture) => {
                last = Instant::now();
                match decoding.picture(&picture) {
                    Ok(Some(bytes)) => server.show(picture.size, bytes),
                    Ok(None) => {}
                    // the pictures that follow cannot be shown either, until a whole one comes
                    Err(e) => {
                        log::debug!("a picture of the camera cannot be shown: {e}");
                        show.broken.store(true, Relaxed);
                    }
                }
                count.add(last.elapsed());
            }
            Err(RecvTimeoutError::Timeout) => {
                if decoding.decoder.is_some() && last.elapsed() > IDLE {
                    decoding = Decoding::default();
                    std::mem::take(&mut count).log();
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    count.log();
}

#[derive(Default)]
struct Decoding {
    decoder: Option<Decoder>,
    /// how many pictures in a row went in without one coming out
    missed: u32,
}

impl Decoding {
    /// What the virtual camera is to be given. After an error only a whole picture helps.
    fn picture(&mut self, picture: &Picture) -> std::result::Result<Option<Vec<u8>>, String> {
        let shown = self.decode(picture);
        if shown.is_err() {
            *self = Self::default();
        }
        shown
    }

    fn decode(&mut self, picture: &Picture) -> std::result::Result<Option<Vec<u8>>, String> {
        let decoder = match &mut self.decoder {
            Some(decoder) if decoder.size() == picture.size => decoder,
            // It would wait for a whole one without saying so.
            _ if !picture.encoded.whole => return Err("those before are not known".to_owned()),
            decoder => decoder.insert(Decoder::new(picture.size).map_err(|e| e.to_string())?),
        };
        let mut bytes = Server::header(picture.size);
        let is_there = decoder.decode(&picture.encoded, &mut bytes);
        if is_there.map_err(|e| e.to_string())? {
            self.missed = 0;
            return Ok(Some(bytes));
        }
        self.missed += 1;
        match self.missed {
            ..MISSED => Ok(None),
            _ => Err("nothing comes out of the decoder".to_owned()),
        }
    }
}

/// for the log
#[derive(Default)]
struct Count {
    pictures: u32,
    time: Duration,
    slowest: Duration,
}

impl Count {
    fn add(&mut self, time: Duration) {
        self.pictures += 1;
        self.time += time;
        self.slowest = self.slowest.max(time);
    }

    fn log(self) {
        if self.pictures > 0 {
            log::info!(
                "{} pictures of the camera, each decoded in {:?}, at most {:?}",
                self.pictures,
                self.time / self.pictures,
                self.slowest
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, atomic::AtomicBool, mpsc::sync_channel};

    use camera_stream::{RATE, Size};

    use super::*;
    use crate::media::{
        system::run,
        windows::decoder::tests::{is_picture, pictures},
    };

    #[test]
    fn a_new_decoder_begins_with_a_whole_picture() {
        let _com = Com::start().unwrap();
        let _started = foundation::Started::new().unwrap();
        let mut decoding = Decoding::default();
        let films = Size::ALL.map(pictures);
        for (size, film) in Size::ALL.into_iter().zip(&films) {
            assert!(film[0].encoded.whole && !film[1].encoded.whole);
            // also after one of the other size
            decoding.picture(&film[1]).unwrap_err();
            decoding.picture(&film[2]).unwrap_err();
            for (number, picture) in film.iter().take(3).enumerate() {
                let shown = decoding.picture(picture).unwrap().unwrap();
                let header = Server::header(size);
                assert!(shown.starts_with(&header));
                assert!(is_picture(&shown[header.len()..], size, number));
            }
        }
        // nothing is in there
        let mut nothing = films[1][3].clone();
        nothing.encoded.bytes = vec![0, 0, 0, 1, 9, 16];
        let ends = (0..MISSED).any(|_| decoding.picture(&nothing).is_err());
        assert!(ends && decoding.decoder.is_none());
    }

    /// Not a test: shows a film for 45 seconds, for `scripts/windows/check-camera.mjs`. It needs
    /// the installed virtual camera, and no Perry that uses it.
    #[test]
    #[ignore = "shows a camera to all programs"]
    fn a_film_for_other_programs() {
        let start = Instant::now();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (send, receive) = sync_channel(8);
        let wanted = Arc::new(Mutex::new(None));
        let viewed = {
            let wanted = wanted.clone();
            Arc::new(move |size| {
                println!("{:?}: wanted {size:?}", start.elapsed());
                *wanted.lock().unwrap() = size;
            })
        };
        let to_show = Show {
            pictures: receive,
            broken: Arc::new(AtomicBool::new(false)),
            viewed,
        };
        let broken = to_show.broken.clone();
        let handle = runtime.handle().clone();
        let trouble = Box::new(move |e: Option<String>| {
            println!("{:?}: problem: {e:?}", start.elapsed());
        });
        let running = run("virtual camera", trouble, move |control| {
            show(&to_show, &handle, control)
        });
        let films = Size::ALL.map(|size| (size, pictures(size)));
        let mut next = Instant::now();
        let mut decoded = 0;
        while start.elapsed() < Duration::from_secs(45) {
            let size = *wanted.lock().unwrap();
            let film = films.iter().find(|(of, _)| Some(*of) == size);
            for picture in film.into_iter().flat_map(|(_, film)| film) {
                next = (next + Duration::from_secs(1) / RATE).max(Instant::now());
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                send.send(picture.clone()).unwrap();
                decoded += 1;
            }
            if film.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        drop(running);
        println!("{decoded} pictures, broken: {broken:?}");
        assert!(!broken.load(Relaxed));
    }
}
