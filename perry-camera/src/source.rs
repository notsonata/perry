//! The camera itself: one stream.

use std::{ffi::c_void, sync::Mutex};

use windows::Win32::{
    Foundation::{E_INVALIDARG, E_POINTER, ERROR_SET_NOT_FOUND},
    Media::{
        KernelStreaming::{IKsControl, IKsControl_Impl, KSCAMERAPROFILE_Legacy, KSIDENTIFIER},
        MediaFoundation::{
            IMFAsyncCallback, IMFAsyncResult, IMFAttributes, IMFGetService, IMFGetService_Impl,
            IMFMediaEvent, IMFMediaEventGenerator_Impl, IMFMediaEventQueue, IMFMediaSource,
            IMFMediaSource_Impl, IMFMediaSource2, IMFMediaSource2_Impl, IMFMediaSourceEx_Impl,
            IMFMediaType, IMFPresentationDescriptor, IMFSampleAllocatorControl,
            IMFSampleAllocatorControl_Impl, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MENewStream,
            MESourceStarted, MESourceStopped, MEUpdatedStream,
            MF_DEVICEMFT_SENSORPROFILE_COLLECTION, MF_E_INVALID_STATE_TRANSITION,
            MF_E_INVALIDSTREAMNUMBER, MF_E_SHUTDOWN, MF_E_UNSUPPORTED_SERVICE,
            MF_E_UNSUPPORTED_TIME_FORMAT, MFCreateEventQueue, MFCreatePresentationDescriptor,
            MFCreateSensorProfile, MFCreateSensorProfileCollection, MFGetSystemTime,
            MFMEDIASOURCE_IS_LIVE, MFSampleAllocatorUsage,
            MFSampleAllocatorUsage_UsesProvidedAllocator,
        },
    },
    System::Com::StructuredStorage::PROPVARIANT,
};
use windows_core::{
    ComObject, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement, w,
};

use crate::{activate, stream::Stream};

/// what is there until it is shut down
struct Alive {
    events: IMFMediaEventQueue,
    description: IMFPresentationDescriptor,
    stream: ComObject<Stream>,
    /// the stream was announced
    known: bool,
}

#[implement(IMFMediaSource2, IMFGetService, IKsControl, IMFSampleAllocatorControl)]
pub struct Source {
    attributes: IMFAttributes,
    alive: Mutex<Option<Alive>>,
}

impl Source {
    pub fn create() -> Result<IMFMediaSource2> {
        let attributes = activate::attributes()?;
        // SAFETY: plain calls with values that outlive them
        unsafe {
            let profiles = MFCreateSensorProfileCollection()?;
            let profile = MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, None)?;
            profile.AddProfileFilter(0, w!("((RES==;FRT<=30,1;SUT==))"))?;
            profiles.AddProfile(&profile)?;
            attributes.SetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION, &profiles)?;
        }
        let stream = Stream::create()?;
        // SAFETY: as above
        let (events, description) = unsafe {
            let described = [Some(stream.description().clone())];
            let description = MFCreatePresentationDescriptor(Some(&described))?;
            // it is not by itself, and then programs that do not ask get no picture
            description.SelectStream(0)?;
            (MFCreateEventQueue()?, description)
        };
        let source: IMFMediaSource2 = Self {
            attributes,
            alive: Mutex::new(Some(Alive {
                events,
                description,
                stream: stream.clone(),
                known: false,
            })),
        }
        .into();
        stream.set_source(&source.cast::<IMFMediaSource>()?)?;
        Ok(source)
    }

    fn with<T>(&self, what: impl FnOnce(&mut Alive) -> Result<T>) -> Result<T> {
        let mut alive = self.alive.lock().unwrap_or_else(|e| e.into_inner());
        what(alive.as_mut().ok_or(Error::from(MF_E_SHUTDOWN))?)
    }

    fn events(&self) -> Result<IMFMediaEventQueue> {
        self.with(|alive| Ok(alive.events.clone()))
    }
}

/// there is only one stream
fn check(stream: u32) -> Result<()> {
    match stream {
        0 => Ok(()),
        _ => Err(Error::from(MF_E_INVALIDSTREAMNUMBER)),
    }
}

impl IMFMediaEventGenerator_Impl for Source_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        // it may wait, so nothing is locked
        // SAFETY: a plain call
        unsafe { self.events()?.GetEvent(flags.0) }
    }

    fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        // SAFETY: a plain call
        unsafe {
            self.events()?
                .BeginGetEvent(callback.as_ref(), state.as_ref())
        }
    }

    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        // SAFETY: a plain call
        unsafe { self.events()?.EndGetEvent(result.as_ref()) }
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
            self.events()?
                .QueueEventParamVar(event, kind, status, value)
        }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        self.with(|_| Ok(MFMEDIASOURCE_IS_LIVE.0 as u32))
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        // SAFETY: a plain call
        self.with(|alive| unsafe { alive.description.Clone() })
    }

    fn Start(
        &self,
        description: Ref<IMFPresentationDescriptor>,
        format: *const GUID,
        position: *const PROPVARIANT,
    ) -> Result<()> {
        let description = description.ok()?;
        if position.is_null() {
            return Err(Error::from(E_POINTER));
        }
        // SAFETY: a caller that passes one passes a readable one
        if !format.is_null() && unsafe { *format } != GUID::zeroed() {
            return Err(Error::from(MF_E_UNSUPPORTED_TIME_FORMAT));
        }
        let stream = self.with(|alive| Ok(alive.stream.clone()))?;
        let mut selected = Default::default();
        let mut described = None;
        // SAFETY: both are writable
        unsafe {
            if description.GetStreamDescriptorCount()? != 1 {
                return Err(Error::from(E_INVALIDARG));
            }
            description.GetStreamDescriptorByIndex(0, &mut selected, &mut described)?;
        }
        let described = described.ok_or(Error::from(E_INVALIDARG))?;
        if !selected.as_bool() {
            stream.stop(true)?;
            return self.started();
        }
        // SAFETY: plain calls
        let chosen = unsafe { described.GetMediaTypeHandler()?.GetCurrentMediaType() }?;
        self.with(|alive| {
            let event = match std::mem::replace(&mut alive.known, true) {
                false => MENewStream,
                true => MEUpdatedStream,
            };
            let stream: IUnknown = alive.stream.to_interface();
            // SAFETY: plain calls
            unsafe {
                let (event, status) = (event.0 as u32, HRESULT(0));
                (alive.events).QueueEventParamUnk(event, &GUID::zeroed(), status, &stream)
            }
        })?;
        self.started()?;
        stream.start(Some(&chosen))
    }

    fn Stop(&self) -> Result<()> {
        // it waits for a thread, so nothing is locked
        self.with(|alive| Ok(alive.stream.clone()))?.stop(true)?;
        self.with(|alive| {
            // SAFETY: a plain call
            let now = PROPVARIANT::from(unsafe { MFGetSystemTime() });
            let event = MESourceStopped.0 as u32;
            // SAFETY: the values outlive the call
            unsafe { (alive.events).QueueEventParamVar(event, &GUID::zeroed(), HRESULT(0), &now) }
        })
    }

    fn Pause(&self) -> Result<()> {
        Err(Error::from(MF_E_INVALID_STATE_TRANSITION))
    }

    fn Shutdown(&self) -> Result<()> {
        let alive = self.alive.lock().unwrap_or_else(|e| e.into_inner()).take();
        let alive = alive.ok_or(Error::from(MF_E_SHUTDOWN))?;
        alive.stream.shut_down();
        // SAFETY: a plain call
        unsafe { alive.events.Shutdown() }
    }
}

impl Source {
    fn started(&self) -> Result<()> {
        self.with(|alive| {
            // SAFETY: a plain call
            let now = PROPVARIANT::from(unsafe { MFGetSystemTime() });
            let event = MESourceStarted.0 as u32;
            // SAFETY: the values outlive the call
            unsafe { (alive.events).QueueEventParamVar(event, &GUID::zeroed(), HRESULT(0), &now) }
        })
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        self.with(|_| Ok(self.attributes.clone()))
    }

    fn GetStreamAttributes(&self, stream: u32) -> Result<IMFAttributes> {
        check(stream)?;
        self.with(|alive| Ok(alive.stream.attributes().clone()))
    }

    /// The pictures are in the memory of the PC, not of its graphics card.
    fn SetD3DManager(&self, _: Ref<IUnknown>) -> Result<()> {
        self.with(|_| Ok(()))
    }
}

impl IMFMediaSource2_Impl for Source_Impl {
    fn SetMediaType(&self, stream: u32, chosen: Ref<IMFMediaType>) -> Result<()> {
        check(stream)?;
        let chosen = chosen.ok()?;
        self.with(|alive| {
            // SAFETY: plain calls
            unsafe {
                let handler = alive.stream.description().GetMediaTypeHandler()?;
                handler.IsMediaTypeSupported(chosen, None)?;
                handler.SetCurrentMediaType(chosen)
            }
        })
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _: *const GUID, _: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if !object.is_null() {
            // SAFETY: checked above
            unsafe { *object = std::ptr::null_mut() };
        }
        Err(Error::from(MF_E_UNSUPPORTED_SERVICE))
    }
}

impl IMFSampleAllocatorControl_Impl for Source_Impl {
    fn SetDefaultAllocator(&self, stream: u32, allocator: Ref<IUnknown>) -> Result<()> {
        check(stream)?;
        let allocator = allocator.ok()?.cast()?;
        self.with(|alive| {
            alive.stream.set_allocator(allocator);
            Ok(())
        })
    }

    fn GetAllocatorUsage(
        &self,
        stream: u32,
        input: *mut u32,
        usage: *mut MFSampleAllocatorUsage,
    ) -> Result<()> {
        check(stream)?;
        if input.is_null() || usage.is_null() {
            return Err(Error::from(E_POINTER));
        }
        // SAFETY: checked above
        unsafe {
            *input = stream;
            *usage = MFSampleAllocatorUsage_UsesProvidedAllocator;
        }
        Ok(())
    }
}

/// There is nothing to adjust.
fn not_there<T>() -> Result<T> {
    Err(Error::from(HRESULT::from_win32(ERROR_SET_NOT_FOUND.0)))
}

impl IKsControl_Impl for Source_Impl {
    fn KsProperty(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        not_there()
    }

    fn KsMethod(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        not_there()
    }

    fn KsEvent(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        not_there()
    }
}
