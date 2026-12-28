//! A camera that is made up, for Media Foundation. It gives each picture as soon as it is asked
//! for.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

use windows::Win32::{
    Foundation::E_NOTIMPL, Media::MediaFoundation::*, System::Com::StructuredStorage::PROPVARIANT,
};
use windows_core::{BOOL, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

use crate::media::windows::foundation;

/// what it gives, and what is given for it
pub struct Kind {
    pub kind: IMFMediaType,
    pub bytes: Vec<u8>,
}

/// what happens to it
#[derive(Default)]
pub struct State {
    /// it gives no pictures
    pub silent: AtomicBool,
    pub unplugged: AtomicBool,
    pub given: AtomicU32,
    pub is_shut_down: AtomicBool,
}

struct Inside {
    kinds: Vec<Kind>,
    description: IMFPresentationDescriptor,
    stream: IMFStreamDescriptor,
    events: IMFMediaEventQueue,
    stream_events: IMFMediaEventQueue,
    /// until it is shut down
    source: Mutex<Option<IMFMediaSource>>,
    state: Arc<State>,
}

pub fn source(kinds: Vec<Kind>, state: Arc<State>) -> Result<IMFMediaSource> {
    let all: Vec<_> = kinds.iter().map(|kind| Some(kind.kind.clone())).collect();
    // SAFETY: plain calls with values that outlive them
    unsafe {
        let stream = MFCreateStreamDescriptor(0, &all)?;
        stream
            .GetMediaTypeHandler()?
            .SetCurrentMediaType(all[0].as_ref())?;
        let description = MFCreatePresentationDescriptor(Some(&[Some(stream.clone())]))?;
        description.SelectStream(0)?;
        // what `implement` makes counts with an `Arc` in any case
        #[allow(clippy::arc_with_non_send_sync)]
        let inside = Arc::new(Inside {
            kinds,
            description,
            stream,
            events: MFCreateEventQueue()?,
            stream_events: MFCreateEventQueue()?,
            source: Mutex::new(None),
            state,
        });
        let stream = Stream(inside.clone()).into();
        let source: IMFMediaSource = Source(inside.clone(), stream).into();
        *inside.source.lock().unwrap() = Some(source.clone());
        Ok(source)
    }
}

#[implement(IMFMediaSource)]
struct Source(Arc<Inside>, IMFMediaStream);

#[implement(IMFMediaStream)]
struct Stream(Arc<Inside>);

/// both have events of their own
macro_rules! events {
    ($of:ident, $events:ident) => {
        impl IMFMediaEventGenerator_Impl for $of {
            fn GetEvent(
                &self,
                flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS,
            ) -> Result<IMFMediaEvent> {
                // SAFETY: a plain call
                unsafe { self.0.$events.GetEvent(flags.0) }
            }

            fn BeginGetEvent(&self, to: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
                // SAFETY: a plain call
                unsafe { self.0.$events.BeginGetEvent(to.as_ref(), state.as_ref()) }
            }

            fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
                // SAFETY: a plain call
                unsafe { self.0.$events.EndGetEvent(result.as_ref()) }
            }

            fn QueueEvent(
                &self,
                event: u32,
                kind: *const GUID,
                status: HRESULT,
                value: *const PROPVARIANT,
            ) -> Result<()> {
                // SAFETY: the pointers are those of the caller, for the same method
                unsafe {
                    self.0
                        .$events
                        .QueueEventParamVar(event, kind, status, value)
                }
            }
        }
    };
}

events!(Source_Impl, events);
events!(Stream_Impl, stream_events);

fn tell(events: &IMFMediaEventQueue, event: MF_EVENT_TYPE, status: HRESULT) -> Result<()> {
    let nothing = PROPVARIANT::default();
    // SAFETY: the values outlive the call
    unsafe { events.QueueEventParamVar(event.0 as u32, &GUID::zeroed(), status, &nothing) }
}

fn tell_with(events: &IMFMediaEventQueue, event: MF_EVENT_TYPE, what: &IUnknown) -> Result<()> {
    // SAFETY: the values outlive the call
    unsafe { events.QueueEventParamUnk(event.0 as u32, &GUID::zeroed(), HRESULT(0), what) }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        if self.0.state.is_shut_down.load(Relaxed) {
            return Err(MF_E_SHUTDOWN.into());
        }
        // SAFETY: a plain call
        unsafe { self.0.description.Clone() }
    }

    fn Start(
        &self,
        description: Ref<IMFPresentationDescriptor>,
        _: *const GUID,
        _: *const PROPVARIANT,
    ) -> Result<()> {
        let (mut selected, mut stream) = (BOOL(0), None);
        // SAFETY: both are writable, and the rest are plain calls
        unsafe {
            let description = description.ok()?;
            description.GetStreamDescriptorByIndex(0, &mut selected, &mut stream)?;
            // it was chosen there
            let stream = stream.ok_or(Error::from(E_NOTIMPL))?;
            let chosen = stream.GetMediaTypeHandler()?.GetCurrentMediaType()?;
            let own = self.0.stream.GetMediaTypeHandler()?;
            own.SetCurrentMediaType(&chosen)?;
        }
        tell_with(&self.0.events, MENewStream, &self.1.cast()?)?;
        tell(&self.0.events, MESourceStarted, HRESULT(0))?;
        tell(&self.0.stream_events, MEStreamStarted, HRESULT(0))
    }

    fn Stop(&self) -> Result<()> {
        tell(&self.0.stream_events, MEStreamStopped, HRESULT(0))?;
        tell(&self.0.events, MESourceStopped, HRESULT(0))
    }

    fn Pause(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Shutdown(&self) -> Result<()> {
        self.0.state.is_shut_down.store(true, Relaxed);
        self.0.source.lock().unwrap().take();
        // SAFETY: plain calls
        unsafe {
            self.0.stream_events.Shutdown()?;
            self.0.events.Shutdown()
        }
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        let source = self.0.source.lock().unwrap().clone();
        source.ok_or(Error::from(MF_E_SHUTDOWN))
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        Ok(self.0.stream.clone())
    }

    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        let Inside { kinds, state, .. } = &*self.0;
        if state.unplugged.load(Relaxed) {
            let gone = MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED;
            return tell(&self.0.events, MEError, gone);
        }
        if state.silent.load(Relaxed) {
            return Ok(());
        }
        let number = state.given.fetch_add(1, Relaxed);
        // SAFETY: plain calls, and there is room for the bytes
        unsafe {
            let now = self.0.stream.GetMediaTypeHandler()?.GetCurrentMediaType()?;
            let size = |kind: &IMFMediaType| kind.GetUINT64(&MF_MT_FRAME_SIZE).ok();
            let kind = kinds.iter().find(|kind| size(&kind.kind) == size(&now));
            let bytes = &kind.ok_or(Error::from(MF_E_INVALIDMEDIATYPE))?.bytes;
            let buffer = foundation::buffer(bytes.len() as u32)?;
            let mut start = std::ptr::null_mut();
            buffer.Lock(&mut start, None, None)?;
            start.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample = foundation::sample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(i64::from(number) * 333_333)?;
            sample.SetSampleDuration(333_333)?;
            if let Some(token) = token.as_ref() {
                sample.SetUnknown(&MFSampleExtension_Token, token)?;
            }
            tell_with(&self.0.stream_events, MEMediaSample, &sample.cast()?)
        }
    }
}
