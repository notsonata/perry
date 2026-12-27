//! The stream of the camera. A program asks for one picture after the other, and gets each as
//! soon as it is there.

use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{Arc, Mutex, MutexGuard},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use camera_stream::{RATE, Size};
use windows::Win32::{
    Foundation::{E_POINTER, ERROR_SET_NOT_FOUND},
    Media::{
        KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE},
        MediaFoundation::*,
    },
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, StructuredStorage::PROPVARIANT},
};
use windows_core::{
    ComObject, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result, Weak, implement,
};

use crate::{
    activate,
    pipe::{Event, Feed, Woken},
    waiting,
};

/// how many pictures can be on their way in the program
const PICTURES: u32 = 10;
/// how long a picture is shown, in units of 100 ns
const DURATION: i64 = 10_000_000 / RATE as i64;
/// how often the still picture is shown
const TICK: Duration = Duration::from_millis(1000 / RATE as u64);
/// when the last picture is shown again, if there is no new one
const REPEAT: Duration = Duration::from_millis(100);
/// if nothing is to be done
const IDLE: Duration = Duration::from_millis(500);
/// until the program has given back a picture
const FULL: Duration = Duration::from_millis(5);

/// Of the camera services, which use these from any thread.
struct Agile<T>(T);

// SAFETY: The objects of Media Foundation and those of the camera services can be used from
// any thread, which is how these call them as well.
unsafe impl<T> Send for Agile<T> {}
// SAFETY: as above
unsafe impl<T> Sync for Agile<T> {}

struct State {
    events: Option<IMFMediaEventQueue>,
    allocator: Option<IMFVideoSampleAllocator>,
    /// pictures the program waits for, each with what it wants back along with it
    requests: VecDeque<Option<IUnknown>>,
    now: MF_STREAM_STATE,
}

struct Shared {
    state: Mutex<Agile<State>>,
    /// there is a request
    wake: Event,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, Agile<State>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Worker {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[implement(IMFMediaStream2, IKsControl)]
pub struct Stream {
    attributes: IMFAttributes,
    description: IMFStreamDescriptor,
    shared: Arc<Shared>,
    worker: Mutex<Option<Worker>>,
    /// which has this stream
    source: Mutex<Option<Weak<IMFMediaSource>>>,
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

fn media_type(size: Size) -> Result<IMFMediaType> {
    let bits = size.nv12_bytes() as u32 * 8 * RATE;
    // SAFETY: plain calls with values that outlive them
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.width, size.height))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair(RATE, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        kind.SetUINT32(&MF_MT_DEFAULT_STRIDE, size.width)?;
        kind.SetUINT32(&MF_MT_SAMPLE_SIZE, size.nv12_bytes() as u32)?;
        kind.SetUINT32(&MF_MT_AVG_BITRATE, bits)?;
        kind.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
        kind.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(kind)
    }
}

impl Stream {
    pub fn create() -> Result<ComObject<Self>> {
        let attributes = activate::attributes()?;
        let kinds = Size::ALL.map(|size| media_type(size).map(Some));
        let kinds: Vec<_> = kinds.into_iter().collect::<Result<_>>()?;
        // SAFETY: plain calls with values that outlive them
        let (description, events) = unsafe {
            attributes.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
            attributes.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
            // several programs can use the camera at once
            attributes.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
            let color = MFFrameSourceTypes_Color.0 as u32;
            attributes.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, color)?;
            let description = MFCreateStreamDescriptor(0, &kinds)?;
            let first = kinds.first().and_then(Option::as_ref);
            description
                .GetMediaTypeHandler()?
                .SetCurrentMediaType(first)?;
            (description, MFCreateEventQueue()?)
        };
        Ok(ComObject::new(Self {
            attributes,
            description,
            shared: Arc::new(Shared {
                state: Mutex::new(Agile(State {
                    events: Some(events),
                    allocator: None,
                    requests: VecDeque::new(),
                    now: MF_STREAM_STATE_STOPPED,
                })),
                wake: Event::new(true)?,
            }),
            worker: Mutex::new(None),
            source: Mutex::new(None),
        }))
    }

    pub fn attributes(&self) -> &IMFAttributes {
        &self.attributes
    }

    pub fn description(&self) -> &IMFStreamDescriptor {
        &self.description
    }

    pub fn set_source(&self, source: &IMFMediaSource) -> Result<()> {
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = Some(source.downgrade()?);
        Ok(())
    }

    pub fn set_allocator(&self, allocator: IMFVideoSampleAllocator) {
        self.shared.state().0.allocator = Some(allocator);
    }

    fn events(&self) -> Result<IMFMediaEventQueue> {
        let events = self.shared.state().0.events.clone();
        events.ok_or(Error::from(MF_E_SHUTDOWN))
    }

    /// With this format, or the one that was chosen before.
    pub fn start(&self, chosen: Option<&IMFMediaType>) -> Result<()> {
        self.stop(false)?;
        // SAFETY: plain calls
        let chosen = unsafe {
            let handler = self.description.GetMediaTypeHandler()?;
            if let Some(chosen) = chosen {
                handler.SetCurrentMediaType(chosen)?;
            }
            handler.GetCurrentMediaType()?
        };
        // SAFETY: a plain call
        let size = unsafe { chosen.GetUINT64(&MF_MT_FRAME_SIZE) }?;
        let size = Size::find((size >> 32) as u32, size as u32);
        let size = size.ok_or(Error::from(MF_E_INVALIDMEDIATYPE))?;
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        // One of another start at the same time. It may be about to use what is locked next.
        drop(worker.take());
        let mut state = self.shared.state();
        let State {
            events: Some(events),
            allocator,
            now,
            ..
        } = &mut state.0
        else {
            return Err(Error::from(MF_E_SHUTDOWN));
        };
        let allocator = match allocator {
            Some(allocator) => allocator,
            // programs that use the camera without the services of Windows
            None => allocator.insert(new_allocator()?),
        };
        // SAFETY: plain calls
        unsafe { allocator.InitializeSampleAllocator(PICTURES, &chosen) }?;
        let stop = Arc::new(Event::new(false)?);
        let thread = std::thread::Builder::new().name("perry camera".into());
        let thread = thread.spawn({
            let (shared, stop) = (self.shared.clone(), stop.clone());
            move || run(&shared, &stop, size)
        });
        let thread = Some(thread.map_err(|_| Error::from(MF_E_UNEXPECTED))?);
        *worker = Some(Worker { stop, thread });
        *now = MF_STREAM_STATE_RUNNING;
        tell(events, MEStreamStarted)
    }

    /// `say`: tell that it stopped, if it did
    pub fn stop(&self, say: bool) -> Result<()> {
        // it may be about to use what is locked below
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(worker);
        let mut state = self.shared.state();
        let state = &mut state.0;
        state.requests.clear();
        let before = std::mem::replace(&mut state.now, MF_STREAM_STATE_STOPPED);
        if before == MF_STREAM_STATE_STOPPED {
            return Ok(());
        }
        if let Some(allocator) = &state.allocator {
            // SAFETY: a plain call
            unsafe { allocator.UninitializeSampleAllocator() }?;
        }
        match &state.events {
            Some(events) if say => tell(events, MEStreamStopped),
            _ => Ok(()),
        }
    }

    pub fn shut_down(&self) {
        let _ = self.stop(false);
        let mut state = self.shared.state();
        state.0.allocator = None;
        if let Some(events) = state.0.events.take() {
            // SAFETY: a plain call
            let _ = unsafe { events.Shutdown() };
        }
    }
}

fn tell(events: &IMFMediaEventQueue, event: MF_EVENT_TYPE) -> Result<()> {
    let nothing = PROPVARIANT::default();
    // SAFETY: the values outlive the call
    unsafe { events.QueueEventParamVar(event.0 as u32, &GUID::zeroed(), HRESULT(0), &nothing) }
}

fn new_allocator() -> Result<IMFVideoSampleAllocator> {
    let mut allocator: *mut c_void = std::ptr::null_mut();
    // SAFETY: on success it is a new object of this interface
    unsafe {
        MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocator::IID, &mut allocator)?;
        if allocator.is_null() {
            return Err(Error::from(E_POINTER));
        }
        Ok(IMFVideoSampleAllocator::from_raw(allocator))
    }
}

/// The thread of the stream.
fn run(shared: &Shared, stop: &Event, size: Size) {
    // The objects are used as those of any thread. Not ended, as the thread ends then.
    // SAFETY: a plain call
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let waiting = waiting::picture(size);
    let mut feed = Feed::new(size);
    let mut next = Instant::now();
    let mut pause = Duration::ZERO;
    loop {
        match feed.wait(stop, &shared.wake, pause) {
            Woken::Stop => return,
            Woken::Picture => next = Instant::now(),
            Woken::Wake | Woken::Time => {}
        }
        pause = next.saturating_duration_since(Instant::now());
        if !pause.is_zero() {
            continue;
        }
        let picture = feed.picture();
        let time = if picture.is_some() { REPEAT } else { TICK };
        pause = match shared.show(picture.unwrap_or(&waiting), size) {
            Shown::Yes => {
                let now = Instant::now();
                // Windows wakes late, by up to 16 ms: that must not add up
                next = (next + time).max(now + time / 4);
                next.saturating_duration_since(now)
            }
            Shown::NobodyAsked => IDLE,
            Shown::NoRoom => FULL,
        };
    }
}

enum Shown {
    Yes,
    NobodyAsked,
    NoRoom,
}

impl Shared {
    /// Give the picture to the program, if it has asked for one.
    fn show(&self, picture: &[u8], size: Size) -> Shown {
        let mut state = self.state();
        let State {
            events: Some(events),
            allocator: Some(allocator),
            requests,
            now: MF_STREAM_STATE_RUNNING,
        } = &mut state.0
        else {
            return Shown::NobodyAsked;
        };
        let Some(token) = requests.front() else {
            return Shown::NobodyAsked;
        };
        let sent = sample(allocator, picture, size, token.as_ref()).and_then(|sample| {
            let event = MEMediaSample.0 as u32;
            // SAFETY: the values outlive the call
            unsafe { events.QueueEventParamUnk(event, &GUID::zeroed(), HRESULT(0), &sample) }
        });
        match sent {
            Ok(()) => {
                requests.pop_front();
                Shown::Yes
            }
            Err(_) => Shown::NoRoom,
        }
    }
}

fn sample(
    allocator: &IMFVideoSampleAllocator,
    picture: &[u8],
    size: Size,
    token: Option<&IUnknown>,
) -> Result<IMFSample> {
    // SAFETY: plain calls; the memory is used while it is locked
    unsafe {
        let sample = allocator.AllocateSample()?;
        sample.SetSampleTime(MFGetSystemTime())?;
        sample.SetSampleDuration(DURATION)?;
        if let Some(token) = token {
            sample.SetUnknown(&MFSampleExtension_Token, token)?;
        }
        let buffer = sample.GetBufferByIndex(0)?;
        let plane: IMF2DBuffer2 = buffer.cast()?;
        let (mut first, mut start) = (std::ptr::null_mut(), std::ptr::null_mut());
        let (mut pitch, mut length) = (0, 0);
        plane.Lock2DSize(
            MF2DBuffer_LockFlags_Write,
            &mut first,
            &mut pitch,
            &mut start,
            &mut length,
        )?;
        let copied = if start.is_null() || first != start {
            Err(Error::from(MF_E_UNEXPECTED))
        } else {
            let to = std::slice::from_raw_parts_mut(start, length as usize);
            copy(picture, size, to, pitch)
        };
        plane.Unlock2D()?;
        copied?;
        buffer.SetCurrentLength(plane.GetContiguousLength()?)?;
        Ok(sample)
    }
}

/// The lines there may be longer.
fn copy(picture: &[u8], size: Size, to: &mut [u8], pitch: i32) -> Result<()> {
    let (width, height) = (size.width as usize, size.height as usize);
    let pitch = usize::try_from(pitch).unwrap_or(0);
    if pitch < width || to.len() < pitch * (height * 3 / 2 - 1) + width {
        return Err(Error::from(MF_E_BUFFERTOOSMALL));
    }
    for (to, line) in to.chunks_mut(pitch).zip(picture.chunks_exact(width)) {
        if let Some(to) = to.get_mut(..width) {
            to.copy_from_slice(line);
        }
    }
    Ok(())
}

impl IMFMediaEventGenerator_Impl for Stream_Impl {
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

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.events()?;
        let source = self.source.lock().unwrap_or_else(|e| e.into_inner());
        let source = source.as_ref().and_then(Weak::upgrade);
        source.ok_or(Error::from(MF_E_SHUTDOWN))
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        self.events()?;
        Ok(self.description.clone())
    }

    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        let mut state = self.shared.state();
        if state.0.events.is_none() {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        if state.0.now == MF_STREAM_STATE_STOPPED {
            return Err(Error::from(MF_E_MEDIA_SOURCE_WRONGSTATE));
        }
        state.0.requests.push_back(token.cloned());
        self.shared.wake.set();
        Ok(())
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, wanted: MF_STREAM_STATE) -> Result<()> {
        let now = self.GetStreamState()?;
        match wanted {
            _ if wanted == now => Ok(()),
            MF_STREAM_STATE_STOPPED => self.stop(true),
            MF_STREAM_STATE_RUNNING if now == MF_STREAM_STATE_PAUSED => {
                self.shared.state().0.now = wanted;
                self.shared.wake.set();
                Ok(())
            }
            MF_STREAM_STATE_RUNNING => self.start(None),
            MF_STREAM_STATE_PAUSED if now == MF_STREAM_STATE_RUNNING => {
                self.shared.state().0.now = wanted;
                Ok(())
            }
            _ => Err(Error::from(MF_E_INVALID_STATE_TRANSITION)),
        }
    }

    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        self.events()?;
        Ok(self.shared.state().0.now)
    }
}

/// There is nothing to adjust.
fn not_there<T>() -> Result<T> {
    Err(Error::from(HRESULT::from_win32(ERROR_SET_NOT_FOUND.0)))
}

impl IKsControl_Impl for Stream_Impl {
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
