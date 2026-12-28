//! The camera of this PC.
//!
//! What a camera does can take long, or never end if its driver hangs. So it has a thread of its
//! own ([`Capture`]), and the one that decides only waits for it as long as it wants to.

use std::{
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

use camera_stream::{RATE, Size};
use perry_tray::control::CamerasHere;
use windows::Win32::{
    Foundation::{
        E_ACCESSDENIED, ERROR_BUSY, ERROR_DEVICE_NOT_CONNECTED, ERROR_DEVICE_REMOVED,
        ERROR_SHARING_VIOLATION,
    },
    Media::MediaFoundation::*,
};
use windows_core::{Error, HRESULT, Interface, Ref, implement};

use super::{
    Com, LOOK, LOOK_AT_CAMERAS,
    cameras::{self, Device, Finder, choose},
    encoder::Encoder,
    failed, foundation,
    frame::{Colours, Frame, Place, Turn},
};
use crate::media::{
    film::{Audience, Encoders},
    system::{Control, WatchCameras},
};

/// how often to look whether the camera is still there
const LOOK_AT_DEVICE: Duration = Duration::from_secs(1);
/// how long the camera may take to end before nobody waits for it any more
const END: Duration = Duration::from_millis(700);

type Outcome<T> = Result<T, String>;

/// Tell whether there is one, and about the virtual camera.
pub fn watch(report: &WatchCameras, control: &Control) {
    let mut finder = Finder::default();
    let mut last = None;
    let mut problem = None;
    loop {
        let found = finder.look().map(|all| choose(all, None).is_some());
        let is_there = found.unwrap_or_else(|e| {
            if problem.as_ref() != Some(&e) {
                log::warn!("{e}");
                problem = Some(e);
            }
            false
        });
        let here = CamerasHere {
            is_there,
            virtual_camera: super::virtual_camera(),
        };
        if last.replace(here) != Some(here) {
            report(here);
        }
        if control.stopped_within(LOOK_AT_CAMERAS) {
            return;
        }
    }
}

/// Until it has to end, moving along when the camera is gone or another size is wanted.
pub fn film(audience: &Arc<Audience>, control: &Control) -> Outcome<()> {
    film_from(&mut Real::default(), audience, control)
}

fn film_from<C>(cameras: &mut C, audience: &Arc<Audience>, control: &Control) -> Outcome<()>
where
    C: Cameras<Camera: Camera<Picture = Arc<Frame>>>,
{
    let encode = {
        let audience = audience.clone();
        move || {
            let mut encoders = Encoders::<Encoder>::new(audience.clone());
            move |picture: &Arc<Frame>| encoders.encode(picture)
        }
    };
    film_with(cameras, &|| audience.size(), &encode, control)
}

/// the cameras of a computer
trait Cameras: Clone + Send + 'static {
    type Camera: Camera;
    /// how long a camera may take to give a picture
    const PATIENCE: Duration;

    /// The one to use, which is the same as `now` if that is still there. Quick.
    fn choose(&mut self, now: Option<&str>) -> Outcome<Option<Device>>;
    /// Turn it on, for pictures of about this size. It is off when what this returns is dropped,
    /// on the same thread.
    fn open(&self, link: &str, size: Size) -> Outcome<Self::Camera>;
    /// whether one is on, or about to end
    fn is_busy(&self) -> Arc<AtomicBool>;
}

trait Camera {
    type Picture;

    /// The next picture, or `None` if there is none for so long.
    fn next(&mut self, at_most: Duration) -> Outcome<Option<Self::Picture>>;
}

/// `encode` is called on the thread of the camera, and makes what is then given each picture.
fn film_with<C, E>(
    cameras: &mut C,
    size: &dyn Fn() -> Size,
    encode: &(impl Fn() -> E + Clone + Send + 'static),
    control: &Control,
) -> Outcome<()>
where
    C: Cameras,
    E: FnMut(&<C::Camera as Camera>::Picture) -> Outcome<()>,
{
    let mut now = None;
    loop {
        now = film_one(cameras, now.as_deref(), size, encode, control)?;
        if now.is_none() {
            return Ok(());
        }
    }
}

/// Returns the camera if it goes on, with another one or another size.
fn film_one<C, E>(
    cameras: &mut C,
    now: Option<&str>,
    wanted: &dyn Fn() -> Size,
    encode: &(impl Fn() -> E + Clone + Send + 'static),
    control: &Control,
) -> Outcome<Option<String>>
where
    C: Cameras,
    E: FnMut(&<C::Camera as Camera>::Picture) -> Outcome<()>,
{
    let device = cameras.choose(now)?.ok_or("this PC has none")?;
    let size = wanted();
    let Some(busy) = Busy::wait(&cameras.is_busy(), C::PATIENCE, control)? else {
        return Ok(None);
    };
    let capture = Capture::start(cameras.clone(), device.link.clone(), size, encode, busy)?;
    log::info!("filming at {} x {}", size.width, size.height);
    let (mut seen, mut last) = (0, Instant::now());
    let mut look = Instant::now() + LOOK_AT_DEVICE;
    loop {
        if control.stopped_within(LOOK) {
            return Ok(None);
        }
        if let Some(problem) = capture.problem() {
            let chosen = cameras.choose(Some(&device.link))?;
            if chosen.is_some_and(|chosen| chosen.link != device.link) {
                log::info!("{problem}, and there is another one");
                return Ok(Some(device.link));
            }
            return Err(problem);
        }
        let count = capture.pictures.load(Relaxed);
        if count != seen {
            if seen == 0 {
                control.works();
            }
            (seen, last) = (count, Instant::now());
        } else if last.elapsed() > C::PATIENCE {
            return Err("it gives no pictures. Another program may use it".to_owned());
        }
        let is_other = Instant::now() > look && {
            look = Instant::now() + LOOK_AT_DEVICE;
            let chosen = cameras.choose(Some(&device.link))?;
            chosen.is_none_or(|chosen| chosen.link != device.link)
        };
        if is_other || wanted() != size {
            log::info!("another camera or size is wanted");
            return Ok(Some(device.link));
        }
    }
}

/// There is only one camera on at a time, also while the one before does not end.
struct Busy(Arc<AtomicBool>);

impl Busy {
    /// `None` if it has to end meanwhile
    fn wait(busy: &Arc<AtomicBool>, at_most: Duration, control: &Control) -> Outcome<Option<Self>> {
        let start = Instant::now();
        while busy.swap(true, Relaxed) {
            if start.elapsed() > at_most {
                return Err("the camera does not answer".to_owned());
            }
            if control.stopped_within(LOOK) {
                return Ok(None);
            }
        }
        Ok(Some(Self(busy.clone())))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Relaxed);
    }
}

/// The camera is on as long as this is there.
struct Capture {
    stop: Arc<AtomicBool>,
    /// how many there were
    pictures: Arc<AtomicU64>,
    /// why there are no more
    problem: Arc<Mutex<Option<String>>>,
    /// is closed when the camera is off
    ended: Receiver<()>,
}

impl Capture {
    fn start<C, E>(
        cameras: C,
        link: String,
        size: Size,
        encode: &(impl Fn() -> E + Clone + Send + 'static),
        busy: Busy,
    ) -> Outcome<Self>
    where
        C: Cameras,
        E: FnMut(&<C::Camera as Camera>::Picture) -> Outcome<()>,
    {
        let stop = Arc::<AtomicBool>::default();
        let pictures = Arc::<AtomicU64>::default();
        let problem = Arc::<Mutex<_>>::default();
        let (ends, ended) = channel();
        let thread = thread::Builder::new().name("camera".into()).spawn({
            let (stop, pictures, problem) = (stop.clone(), pictures.clone(), problem.clone());
            let encode = encode.clone();
            move || {
                // in this order when it ends
                let _ends: Sender<()> = ends;
                let _busy = busy;
                let film = || {
                    let mut camera = cameras.open(&link, size)?;
                    pass_on(&mut camera, encode(), &pictures, &stop)
                };
                if let Err(e) = film() {
                    *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                }
            }
        });
        thread.map_err(|e| format!("cannot start a thread: {e}"))?;
        Ok(Self {
            stop,
            pictures,
            problem,
            ended,
        })
    }

    fn problem(&self) -> Option<String> {
        let mut problem = self.problem.lock().unwrap_or_else(PoisonError::into_inner);
        problem.take()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if self.ended.recv_timeout(END) == Err(RecvTimeoutError::Timeout) {
            log::warn!("the camera does not end in time");
        }
    }
}

/// until it has to stop
fn pass_on<C: Camera>(
    camera: &mut C,
    mut encode: impl FnMut(&C::Picture) -> Outcome<()>,
    pictures: &AtomicU64,
    stop: &AtomicBool,
) -> Outcome<()> {
    let mut limit = Limit::default();
    while !stop.load(Relaxed) {
        if let Some(picture) = camera.next(LOOK)? {
            pictures.fetch_add(1, Relaxed);
            if limit.takes(Instant::now()) {
                encode(&picture)?;
            }
        }
    }
    Ok(())
}

/// More than 30 pictures per second are of no use. It may give fewer when it is dark.
#[derive(Default)]
struct Limit {
    next: Option<Instant>,
}

impl Limit {
    fn takes(&mut self, now: Instant) -> bool {
        const TIME: Duration = Duration::from_micros(1_000_000 / RATE as u64);
        // they never come evenly
        let early = TIME * 2 / 5;
        if self.next.is_some_and(|next| now + early < next) {
            return false;
        }
        self.next = Some(self.next.map_or(now, |next| next.max(now - early)) + TIME);
        true
    }
}

/// those of this PC
#[derive(Clone, Default)]
struct Real(Finder);

impl Cameras for Real {
    type Camera = RealCamera;
    const PATIENCE: Duration = Duration::from_secs(10);

    fn choose(&mut self, now: Option<&str>) -> Outcome<Option<Device>> {
        Ok(choose(self.0.look()?, now).cloned())
    }

    fn open(&self, link: &str, size: Size) -> Outcome<RealCamera> {
        RealCamera::open(link, size)
    }

    fn is_busy(&self) -> Arc<AtomicBool> {
        static BUSY: OnceLock<Arc<AtomicBool>> = OnceLock::new();
        BUSY.get_or_init(Arc::default).clone()
    }
}

/// It is on as long as this is there. What is used has to go in this order.
struct RealCamera {
    reader: Option<Reader>,
    source: IMFMediaSource,
    device: IMFActivate,
    _started: foundation::Started,
    _com: Com,
}

impl RealCamera {
    fn open(link: &str, size: Size) -> Outcome<Self> {
        let com = Com::start()?;
        let started = foundation::Started::new().map_err(|e| failed("cannot use cameras", &e))?;
        let device = cameras::find(link).map_err(|e| told(&e))?;
        let device = device.ok_or(UNPLUGGED)?;
        // SAFETY: a plain call
        let source = unsafe { device.ActivateObject() }.map_err(|e| told(&e))?;
        // from now on it is turned off however this ends
        let mut this = Self {
            reader: None,
            source,
            device,
            _started: started,
            _com: com,
        };
        this.reader = Some(Reader::new(&this.source, size).map_err(|e| told(&e))?);
        Ok(this)
    }
}

impl Drop for RealCamera {
    fn drop(&mut self) {
        self.reader = None;
        // SAFETY: plain calls. Nobody uses it any more.
        unsafe {
            let _ = self.source.Shutdown();
            let _ = self.device.ShutdownObject();
        }
    }
}

impl Camera for RealCamera {
    type Picture = Arc<Frame>;

    fn next(&mut self, at_most: Duration) -> Outcome<Option<Arc<Frame>>> {
        let Some(reader) = &mut self.reader else {
            return Ok(None);
        };
        let picture = reader.next(at_most).map_err(|e| told(&e))?;
        Ok(picture.map(Arc::new))
    }
}

const UNPLUGGED: &str = "it was unplugged";

/// what went wrong, for the user
fn told(e: &Error) -> String {
    // the last one if it is asked again, as nobody else shuts it down
    const GONE: [HRESULT; 4] = [
        MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED,
        HRESULT::from_win32(ERROR_DEVICE_NOT_CONNECTED.0),
        HRESULT::from_win32(ERROR_DEVICE_REMOVED.0),
        MF_E_SHUTDOWN,
    ];
    const USED: [HRESULT; 4] = [
        MF_E_HW_MFT_FAILED_START_STREAMING,
        MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED,
        HRESULT::from_win32(ERROR_BUSY.0),
        HRESULT::from_win32(ERROR_SHARING_VIOLATION.0),
    ];
    match e.code() {
        E_ACCESSDENIED => "Windows does not allow it. In Settings, under Privacy & security, \
             Camera, let desktop apps access the camera"
            .to_owned(),
        code if GONE.contains(&code) => UNPLUGGED.to_owned(),
        code if USED.contains(&code) => "another program uses it".to_owned(),
        _ => failed("it cannot be used", e),
    }
}

/// the only stream that is used
const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Reads the pictures of a source, whatever it is. Waits for each of them no longer than it has to.
struct Reader {
    reader: IMFSourceReader,
    said: Receiver<Said>,
    /// for a picture that has not come yet
    asked: bool,
    look: Look,
}

/// how the pictures look
#[derive(Clone, Copy, Debug)]
struct Look {
    place: Place,
    colours: Colours,
    turn: Turn,
}

impl Reader {
    /// COM and Media Foundation have to be started on this thread.
    fn new(source: &IMFMediaSource, size: Size) -> windows_core::Result<Self> {
        let (say, said) = channel();
        let listener: IMFSourceReaderCallback = Listener(say).into();
        let how = foundation::attributes()?;
        // SAFETY: plain calls with values that outlive them, or are kept
        let reader = unsafe {
            how.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &listener)?;
            how.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let reader = foundation::reader(source, &how)?;
            let all = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
            reader.SetStreamSelection(all, false)?;
            reader.SetStreamSelection(STREAM, true)?;
            reader
        };
        let look = choose_format(&reader, size)?;
        Ok(Self {
            reader,
            said,
            asked: false,
            look,
        })
    }

    fn next(&mut self, at_most: Duration) -> windows_core::Result<Option<Frame>> {
        if !self.asked {
            // SAFETY: a plain call, which does not wait
            unsafe { self.reader.ReadSample(STREAM, 0, None, None, None, None) }?;
            self.asked = true;
        }
        let Ok(said) = self.said.recv_timeout(at_most) else {
            return Ok(None);
        };
        self.asked = false;
        said.status.ok()?;
        let is = |flag: MF_SOURCE_READER_FLAG| said.flags & flag.0 as u32 != 0;
        if is(MF_SOURCE_READERF_ERROR) || is(MF_SOURCE_READERF_ENDOFSTREAM) {
            return Err(MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED.into());
        }
        if is(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED) {
            self.look = look(&self.reader)?;
        }
        said.sample.map(|sample| self.copy(&sample.0)).transpose()
    }

    fn copy(&self, sample: &IMFSample) -> windows_core::Result<Frame> {
        let Look {
            mut place,
            colours,
            turn,
        } = self.look;
        // SAFETY: the memory is used while it is locked, and is as long as it says
        let copied = unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut start, mut length) = (std::ptr::null_mut(), 0);
            if let Ok(buffer) = buffer.cast::<IMF2DBuffer2>() {
                let (mut line, mut pitch) = (std::ptr::null_mut(), 0);
                let flags = MF2DBuffer_LockFlags_Read;
                buffer.Lock2DSize(flags, &mut line, &mut pitch, &mut start, &mut length)?;
                place.pitch = pitch as isize;
                let bytes = std::slice::from_raw_parts(start.cast_const(), length as usize);
                let copied = Frame::copy(bytes, place);
                buffer.Unlock2D()?;
                copied
            } else {
                buffer.Lock(&mut start, None, Some(&mut length))?;
                let bytes = std::slice::from_raw_parts(start.cast_const(), length as usize);
                let copied = Frame::copy(bytes, place);
                buffer.Unlock()?;
                copied
            }
        };
        let mut picture = copied.ok_or_else(|| Error::from(MF_E_BUFFERTOOSMALL))?;
        picture.correct(colours);
        Ok(picture.turned(turn))
    }
}

/// what a camera can give
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    width: u32,
    height: u32,
    /// pictures per second
    rate: u32,
    /// how much work it is to use, from 0 on
    work: u8,
}

impl Format {
    /// The higher the better, compared one after the other.
    fn rank(self, size: Size) -> impl Ord {
        let Self {
            width,
            height,
            rate,
            work,
        } = self;
        // Smooth pictures matter most: large ones often come at five per second only.
        let smooth = rate.min(24) / 8;
        let covers = width >= size.width && height >= size.height;
        let pixels = i64::from(width) * i64::from(height);
        // the smallest of those that are large enough, or else the largest
        let fits = if covers { -pixels } else { pixels };
        (
            smooth,
            covers,
            fits,
            -(rate.abs_diff(RATE) as i32),
            -i32::from(work),
        )
    }
}

/// from the best one on
fn ranked<T>(mut formats: Vec<(Format, T)>, size: Size) -> Vec<(Format, T)> {
    formats.sort_by_key(|(format, _)| std::cmp::Reverse(format.rank(size)));
    formats
}

/// how many formats to try before giving up
const TRIES: usize = 6;

fn choose_format(reader: &IMFSourceReader, size: Size) -> windows_core::Result<Look> {
    // SAFETY: a plain call
    let kinds = (0..1000).map_while(|i| unsafe { reader.GetNativeMediaType(STREAM, i) }.ok());
    let formats = kinds.filter_map(|kind| Some((format(&kind)?, kind)));
    let mut last = Error::from(MF_E_INVALIDMEDIATYPE);
    for (format, kind) in ranked(formats.collect(), size).into_iter().take(TRIES) {
        match set_format(reader, &kind).and_then(|()| look(reader)) {
            Ok(look) => {
                log::info!("the camera gives {format:?}");
                log::debug!("{look:?}");
                return Ok(look);
            }
            Err(e) => {
                log::warn!("the camera does not give {format:?}: {e}");
                last = e;
            }
        }
    }
    Err(last)
}

fn format(kind: &IMFMediaType) -> Option<Format> {
    // SAFETY: plain calls
    let (size, rate, format) = unsafe {
        (
            kind.GetUINT64(&MF_MT_FRAME_SIZE).ok()?,
            kind.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0),
            kind.GetGUID(&MF_MT_SUBTYPE).ok()?,
        )
    };
    let (count, seconds) = ((rate >> 32) as u32, rate as u32);
    let work = [MFVideoFormat_NV12, MFVideoFormat_YUY2, MFVideoFormat_MJPG];
    let work = work.iter().position(|one| *one == format).unwrap_or(3);
    Some(Format {
        width: (size >> 32) as u32,
        height: size as u32,
        rate: (f64::from(count) / f64::from(seconds.max(1))).round() as u32,
        work: work as u8,
    })
}

/// Have it give this one, as NV12.
fn set_format(reader: &IMFSourceReader, native: &IMFMediaType) -> windows_core::Result<()> {
    // SAFETY: plain calls with values that outlive them
    unsafe {
        let ex: IMFSourceReaderEx = reader.cast()?;
        ex.SetNativeMediaType(STREAM, native)?;
        let wanted = foundation::kind()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        wanted.SetUINT64(&MF_MT_FRAME_SIZE, native.GetUINT64(&MF_MT_FRAME_SIZE)?)?;
        if let Ok(rate) = native.GetUINT64(&MF_MT_FRAME_RATE) {
            wanted.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
        }
        reader.SetCurrentMediaType(STREAM, None, &wanted)?;
        // If it has to convert them, it also turns them upright, and would shrink them to fit.
        let is_turned = |kind: &IMFMediaType| match kind.GetUINT32(&MF_MT_VIDEO_ROTATION) {
            Ok(rotation) => rotation % 180 == 90,
            Err(_) => false,
        };
        if is_turned(native) && !is_turned(&reader.GetCurrentMediaType(STREAM)?) {
            let size = native.GetUINT64(&MF_MT_FRAME_SIZE)?;
            wanted.SetUINT64(&MF_MT_FRAME_SIZE, size.rotate_left(32))?;
            reader.SetCurrentMediaType(STREAM, None, &wanted)?;
        }
        Ok(())
    }
}

fn look(reader: &IMFSourceReader) -> windows_core::Result<Look> {
    // SAFETY: plain calls
    let (kind, native) = unsafe {
        let now = MF_SOURCE_READER_CURRENT_TYPE_INDEX.0 as u32;
        (
            reader.GetCurrentMediaType(STREAM)?,
            reader.GetNativeMediaType(STREAM, now)?,
        )
    };
    Ok(Look {
        place: foundation::place(&kind)?,
        colours: colours(&kind, &native)?,
        // SAFETY: a plain call
        turn: match unsafe { kind.GetUINT32(&MF_MT_VIDEO_ROTATION) } {
            // it says how far it was turned the other way
            Ok(90) => Turn::Right,
            Ok(180) => Turn::Half,
            Ok(270) => Turn::Left,
            _ => Turn::None,
        },
    })
}

/// Of what comes out of the reader as `kind`. It makes the range the one that is sent when it has
/// to convert, but only tells which colours it has if it does not.
fn colours(kind: &IMFMediaType, native: &IMFMediaType) -> windows_core::Result<Colours> {
    // SAFETY: plain calls
    let (format, range, matrix) = unsafe {
        let matrix = |kind: &IMFMediaType| kind.GetUINT32(&MF_MT_YUV_MATRIX).ok();
        (
            native.GetGUID(&MF_MT_SUBTYPE)?,
            kind.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok(),
            matrix(kind).or_else(|| matrix(native)),
        )
    };
    // these have small numbers, others four letters
    let is_rgb = format.data1 < 256;
    // USB cameras that say nothing mean the old ones, and so does JPEG
    let is_new = |matrix| ![0, MFVideoTransferMatrix_BT601.0].contains(&(matrix as i32));
    Ok(Colours {
        full: range == Some(MFNominalRange_0_255.0 as u32),
        old: !is_rgb && !matrix.is_some_and(is_new),
    })
}

struct Said {
    status: HRESULT,
    flags: u32,
    sample: Option<Sample>,
}

struct Sample(IMFSample);

// SAFETY: The objects of Media Foundation can be used from any thread, and only one has this.
unsafe impl Send for Sample {}

/// Is called from any thread, once for each picture that was asked for.
#[implement(IMFSourceReaderCallback)]
struct Listener(Sender<Said>);

impl IMFSourceReaderCallback_Impl for Listener_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> windows_core::Result<()> {
        // it may be gone already
        let _ = self.0.send(Said {
            status,
            flags,
            sample: sample.cloned().map(Sample),
        });
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> windows_core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod source;
#[cfg(test)]
mod tests;
