//! Uses the camera as a program does, but without installing it, and without a camera that other
//! programs could see.

use std::{
    ffi::c_void,
    sync::Mutex,
    time::{Duration, Instant},
};

use camera_stream::{
    Size,
    local::{REQUEST_BYTES, header, parse_request},
};
use windows::Win32::{
    Foundation::{ERROR_PIPE_CONNECTED, HANDLE},
    Media::MediaFoundation::*,
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile},
    System::{
        Com::{COINIT_MULTITHREADED, CoInitializeEx, IClassFactory},
        Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE},
    },
};
use windows_core::{GUID, HSTRING, Interface, Owned, Result};

use crate::{
    exports::CLASS,
    pipe::{Event, Feed, PIPE, Woken},
    waiting,
};

/// the pipe is there once
static ONE: Mutex<()> = Mutex::new(());

struct Camera {
    source: IMFMediaSource,
    reader: IMFSourceReader,
}

fn source_alone() -> Result<IMFMediaSource> {
    // SAFETY: plain calls with values that outlive them
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let mut factory: *mut c_void = std::ptr::null_mut();
        let get = crate::exports::DllGetClassObject;
        get(&CLASS, &IClassFactory::IID, &mut factory).ok()?;
        let factory = IClassFactory::from_raw(factory);
        let activate: IMFActivate = factory.CreateInstance(None)?;
        // which it takes along
        activate.SetUINT32(&GUID::from_u128(1), 7)?;
        assert_eq!(activate.GetUINT32(&GUID::from_u128(1)), Ok(7));
        activate.ActivateObject()
    }
}

impl Camera {
    fn open() -> Result<Self> {
        let source = source_alone()?;
        // SAFETY: a plain call
        let reader = unsafe { MFCreateSourceReaderFromMediaSource(&source, None) }?;
        Ok(Self { source, reader })
    }

    fn choose(&self, size: Size) -> Result<()> {
        // SAFETY: plain calls
        unsafe {
            for i in 0.. {
                let kind = self.reader.GetNativeMediaType(0, i)?;
                let found = kind.GetUINT64(&MF_MT_FRAME_SIZE)?;
                if found == u64::from(size.width) << 32 | u64::from(size.height) {
                    return self.reader.SetCurrentMediaType(0, None, &kind);
                }
            }
        }
        unreachable!()
    }

    fn picture(&self) -> Result<Vec<u8>> {
        loop {
            let (mut flags, mut sample) = (0, None);
            // SAFETY: the values are writable, and the memory is copied while it is locked
            unsafe {
                self.reader
                    .ReadSample(0, 0, None, Some(&mut flags), None, Some(&mut sample))?;
                assert_eq!(flags & MF_SOURCE_READERF_ERROR.0 as u32, 0);
                let Some(sample) = sample else {
                    continue;
                };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut bytes, mut length) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut bytes, None, Some(&mut length))?;
                let picture = std::slice::from_raw_parts(bytes, length as usize).to_vec();
                buffer.Unlock()?;
                return Ok(picture);
            }
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: a plain call
        let _ = unsafe { self.source.Shutdown() };
    }
}

#[test]
fn a_still_picture_is_shown_evenly_without_perry() -> Result<()> {
    let _one = ONE.lock();
    for size in Size::ALL {
        let camera = Camera::open()?;
        camera.choose(size)?;
        let expected = waiting::picture(size);
        assert!(camera.picture()? == expected);
        let start = Instant::now();
        for _ in 0..15 {
            assert!(camera.picture()? == expected);
        }
        let took = start.elapsed();
        assert!((400..900).contains(&took.as_millis()), "took {took:?}");
    }
    Ok(())
}

/// the side of Perry
struct Perry(Owned<HANDLE>);

impl Perry {
    fn new() -> Result<Self> {
        Self::with_room(1 << 16)
    }

    /// `room`: how much can be said without anybody reading it
    fn with_room(room: u32) -> Result<Self> {
        let name = HSTRING::from(PIPE);
        let access = PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE;
        let mode = PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS;
        // SAFETY: the name outlives the call, and the handle belongs to nobody else
        Ok(Self(unsafe {
            let pipe = CreateNamedPipeW(&name, access, mode, 1, 1 << 16, room, 0, None);
            if pipe.is_invalid() {
                return Err(windows_core::Error::from_thread());
            }
            Owned::new(pipe)
        }))
    }

    /// what it asks for
    fn wait(&self) -> Result<Size> {
        let mut request = [0; REQUEST_BYTES];
        // SAFETY: the handle is open and the buffer writable
        unsafe {
            match ConnectNamedPipe(*self.0, None) {
                Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => return Err(e),
                _ => ReadFile(*self.0, Some(&mut request), None, None)?,
            }
        }
        Ok(parse_request(&request).expect("a request"))
    }

    fn show(&self, size: Size, colour: u8) -> Result<()> {
        let mut picture = header(size).to_vec();
        picture.resize(picture.len() + size.nv12_bytes(), colour);
        self.say(&picture)
    }

    fn say(&self, mut rest: &[u8]) -> Result<()> {
        while !rest.is_empty() {
            let mut written = 0;
            // SAFETY: the handle is open and the buffer readable
            unsafe { WriteFile(*self.0, Some(rest), Some(&mut written), None) }?;
            rest = &rest[written as usize..];
        }
        Ok(())
    }
}

#[test]
fn the_pictures_of_perry_are_shown_at_once_while_there_are_any() -> Result<()> {
    let _one = ONE.lock();
    let perry = Perry::new()?;
    let size = Size::ALL[1];
    let camera = Camera::open()?;
    camera.choose(size)?;
    std::thread::scope(|threads| {
        // SAFETY: a handle can be used on every thread
        struct Everywhere(Perry);
        unsafe impl Send for Everywhere {}
        let perry = Everywhere(perry);
        let (shown, wait) = std::sync::mpsc::channel::<u8>();
        threads.spawn(move || {
            let perry = perry;
            assert_eq!(perry.0.wait(), Ok(size));
            for colour in wait {
                perry.0.show(size, colour).unwrap();
            }
        });
        let mut slowest = Duration::ZERO;
        for colour in 1..=30 {
            let start = Instant::now();
            shown.send(colour).unwrap();
            while camera.picture()? != vec![colour; size.nv12_bytes()] {
                assert!(
                    start.elapsed() < Duration::from_secs(2),
                    "{colour} is missing"
                );
            }
            // the first one also has to connect
            if colour > 1 {
                slowest = slowest.max(start.elapsed());
            }
        }
        println!("the slowest took {slowest:?}");
        assert!(slowest < Duration::from_millis(60));
        // it repeats the last one for a while, and then there is the platypus
        drop(shown);
        let start = Instant::now();
        while camera.picture()? != waiting::picture(size) {
            assert!(start.elapsed() < Duration::from_secs(1));
        }
        Ok(())
    })
}

#[test]
fn something_else_on_the_pipe_is_not_shown() -> Result<()> {
    let _one = ONE.lock();
    let perry = Perry::new()?;
    let camera = Camera::open()?;
    let size = Size::ALL[0];
    let expected = waiting::picture(size);
    assert!(camera.picture()? == expected);
    assert_eq!(perry.wait(), Ok(size));
    // it goes when it sees that this is of another size
    let _ = perry.show(Size::ALL[1], 9);
    for _ in 0..5 {
        assert!(camera.picture()? == expected);
    }
    Ok(())
}

// SAFETY: the handles and what the system writes to do not belong to a thread
unsafe impl Send for Feed {}

/// `work`, which has to end within a second
fn soon(what: &str, work: impl FnOnce() + Send) {
    let start = Instant::now();
    std::thread::scope(|threads| {
        let working = threads.spawn(work);
        while !working.is_finished() {
            if start.elapsed() > Duration::from_secs(1) {
                eprintln!("{what} hangs");
                // it cannot be ended otherwise
                std::process::exit(101);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
}

/// Perry can go at any time. Here it goes when a picture was read, but before the next one is.
#[test]
fn it_can_be_closed_when_perry_is_gone() -> Result<()> {
    let _one = ONE.lock();
    let size = Size::ALL[0];
    let (stop, wake) = (Event::new(false)?, Event::new(true)?);
    for whole in [true, false] {
        let perry = Perry::new()?;
        let mut feed = Feed::new(size);
        let first = feed.wait(&stop, &wake, Duration::ZERO);
        assert_eq!((first, perry.wait()), (Woken::Time, Ok(size)));
        match whole {
            true => perry.show(size, 7)?,
            false => perry.say(&header(size))?,
        }
        drop(perry);
        soon("a feed without Perry", || {
            let next = feed.wait(&stop, &wake, Duration::from_millis(500));
            assert_eq!(next, Woken::Time);
            assert!(feed.picture().is_none());
            drop(feed);
        });
    }
    Ok(())
}

#[test]
fn someone_who_does_not_listen_does_not_hold_it_up() -> Result<()> {
    let _one = ONE.lock();
    let _other = Perry::with_room(0)?;
    let (stop, wake) = (Event::new(false)?, Event::new(true)?);
    soon("a feed that nobody listens to", || {
        let mut feed = Feed::new(Size::ALL[0]);
        let woken = feed.wait(&stop, &wake, Duration::ZERO);
        assert_eq!(woken, Woken::Time);
    });
    Ok(())
}

/// the next event of this kind
fn event(of: &IMFMediaEventGenerator, wanted: MF_EVENT_TYPE) -> Result<IMFMediaEvent> {
    loop {
        // SAFETY: plain calls
        unsafe {
            let event = of.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
            event.GetStatus()?.ok()?;
            if event.GetType()? == wanted.0 as u32 {
                return Ok(event);
            }
        }
    }
}

/// without the reader, which does not expect it
#[test]
fn it_can_be_stopped_and_started_and_closed_at_any_time() -> Result<()> {
    let _one = ONE.lock();
    let source = Camera::open()?.source.clone();
    // that one was closed with its reader
    // SAFETY: plain calls
    let closed = unsafe { source.CreatePresentationDescriptor() };
    assert_eq!(closed.unwrap_err().code(), MF_E_SHUTDOWN);

    let source = source_alone()?;
    // SAFETY: plain calls with values that outlive them
    unsafe {
        let description = source.CreatePresentationDescriptor()?;
        let (mut selected, mut stream) = (Default::default(), None);
        description.GetStreamDescriptorByIndex(0, &mut selected, &mut stream)?;
        assert!(selected.as_bool());
        let kinds = stream.unwrap().GetMediaTypeHandler()?;
        for (i, new) in [(0, true), (1, false), (0, false)] {
            kinds.SetCurrentMediaType(&kinds.GetMediaTypeByIndex(i)?)?;
            source.Start(&description, &GUID::zeroed(), &Default::default())?;
            let which = if new { MENewStream } else { MEUpdatedStream };
            let stream = event(&source.cast()?, which)?.GetValue()?;
            let stream = windows_core::IUnknown::try_from(&stream)?.cast::<IMFMediaStream2>()?;
            assert_eq!(stream.GetStreamState(), Ok(MF_STREAM_STATE_RUNNING));
            assert_eq!(stream.GetMediaSource()?, source);
            // more than it is asked for in between
            for _ in 0..3 {
                stream.RequestSample(None)?;
            }
            let shown = event(&stream.cast()?, MEMediaSample)?.GetValue()?;
            let shown = windows_core::IUnknown::try_from(&shown)?.cast::<IMFSample>()?;
            let expected = Size::ALL[i as usize].nv12_bytes() as u32;
            assert_eq!(shown.GetTotalLength()?, expected);
            source.Stop()?;
            event(&stream.cast()?, MEStreamStopped)?;
            let stopped = stream.RequestSample(None);
            assert_eq!(stopped.unwrap_err().code(), MF_E_MEDIA_SOURCE_WRONGSTATE);
        }
        source.Start(&description, &GUID::zeroed(), &Default::default())?;
        source.Shutdown()?;
        let again = source.Start(&description, &GUID::zeroed(), &Default::default());
        assert_eq!(again.unwrap_err().code(), MF_E_SHUTDOWN);
    }
    Ok(())
}
