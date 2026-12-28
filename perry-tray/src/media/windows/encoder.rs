//! Makes H.264 of the pictures of the camera, with the graphics card or else with what comes with
//! Windows.
//!
//! One picture goes in and one comes out, without waiting for later ones. A picture only holds
//! what is new since the one before, unless a whole one is asked for.
//!
//! Each encoder works on a thread of its own, so that a slow one does not hold up the camera or
//! the other devices. If the graphics card fails, also later, Windows itself goes on.

use std::{
    mem::ManuallyDrop,
    ptr::null_mut,
    slice,
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{Receiver, Sender, SyncSender, TrySendError, channel, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use camera_stream::{Encoded, RATE, Size};
use windows::Win32::{
    Foundation::E_UNEXPECTED, Media::MediaFoundation::*, System::Variant::VARIANT,
};
use windows_core::{Error, GUID, IUnknownImpl, Interface, Ref, Result, implement};

use super::{
    Com, failed,
    foundation::{self, both},
    frame::Frame,
    sequence::with_colours,
};
use crate::media::film::{Done, Encode};

/// how long an encoder may take to begin
const BEGIN: Duration = Duration::from_secs(5);
/// how long it may take for a picture
const PATIENCE: Duration = Duration::from_millis(400);
/// So many pictures may be late, one after the other, before it counts as broken.
const LATE: u32 = 5;
/// pictures that may wait for it
const WAITING: usize = 2;
/// So many may be left out, one after the other, before it counts as broken.
const LEFT_OUT: u32 = 3 * RATE;
/// Pictures from one whole one to the next, if none is asked for: five minutes. Without a limit,
/// what comes with Windows does not follow the bit rate at all.
const WHOLE_AFTER: u32 = 5 * 60 * RATE;
/// in units of 100 ns
const DURATION: i64 = 10_000_000 / RATE as i64;

type Outcome<T> = std::result::Result<T, String>;

pub struct Encoder {
    jobs: SyncSender<Job>,
    bits_per_second: u32,
    /// one after the other
    left_out: u32,
    /// empty once this is dropped, so that nothing comes after that
    done: Arc<Mutex<Option<Done>>>,
    /// why it has ended
    problem: Arc<Mutex<Option<String>>>,
}

struct Job {
    picture: Arc<Frame>,
    whole: bool,
    bits_per_second: u32,
}

/// what may be used
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Means {
    Any,
    /// what comes with Windows
    #[cfg(test)]
    Software,
}

fn lock<T>(what: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Encoder {
    fn new(size: Size, bits_per_second: u32, means: Means, done: Done) -> Outcome<Self> {
        let (jobs, receiver) = sync_channel(WAITING);
        let (ready, is_ready) = channel();
        let done = Arc::new(Mutex::new(Some(done)));
        let problem = Arc::<Mutex<_>>::default();
        let thread = thread::Builder::new().name("encoding".into());
        let thread = thread.spawn({
            let (done, problem) = (done.clone(), problem.clone());
            move || {
                let ended = work(size, bits_per_second, means, &receiver, &ready, &done);
                if let Err(e) = ended {
                    *lock(&problem) = Some(e.clone());
                    // if it has not even begun
                    let _ = ready.send(Err(e));
                }
            }
        });
        thread.map_err(|e| format!("cannot start a thread: {e}"))?;
        // from now on it ends by itself if this does
        is_ready
            .recv_timeout(BEGIN)
            .unwrap_or_else(|_| Err("the encoder does not begin".to_owned()))?;
        Ok(Self {
            jobs,
            bits_per_second,
            left_out: 0,
            done,
            problem,
        })
    }
}

impl Encode for Encoder {
    type Picture = Arc<Frame>;

    fn start(size: Size, bits_per_second: u32, done: Done) -> Outcome<Self> {
        Self::new(size, bits_per_second, Means::Any, done)
    }

    fn set_rate(&mut self, bits_per_second: u32) -> Outcome<()> {
        // it is told with the next picture
        self.bits_per_second = bits_per_second;
        Ok(())
    }

    fn encode(&mut self, picture: &Arc<Frame>, whole: bool) -> Outcome<()> {
        let job = Job {
            picture: picture.clone(),
            whole,
            bits_per_second: self.bits_per_second,
        };
        match self.jobs.try_send(job) {
            Ok(()) => self.left_out = 0,
            Err(TrySendError::Full(_)) => {
                self.left_out += 1;
                if self.left_out > LEFT_OUT {
                    return Err("the encoder has stopped".to_owned());
                }
            }
            Err(TrySendError::Disconnected(_)) => {
                let problem = lock(&self.problem).clone();
                return Err(problem.unwrap_or_else(|| "the encoder has ended".to_owned()));
            }
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // the thread ends as soon as it sees that there are no more pictures
        lock(&self.done).take();
    }
}

/// until there are no more pictures
fn work(
    size: Size,
    bits_per_second: u32,
    means: Means,
    jobs: &Receiver<Job>,
    ready: &Sender<Outcome<()>>,
    done: &Mutex<Option<Done>>,
) -> Outcome<()> {
    let _com = Com::start()?;
    let _started = foundation::Started::new().map_err(|e| failed("cannot encode video", &e))?;
    let mut either = Either::new(size, bits_per_second, means)?;
    let _ = ready.send(Ok(()));
    let mut nv12 = vec![0; size.nv12_bytes()];
    for job in jobs {
        job.picture.fit(size, &mut nv12);
        drop(job.picture);
        either.encode(&nv12, job.whole, job.bits_per_second, &mut |encoded| {
            if let Some(done) = &*lock(done) {
                done(encoded);
            }
        })?;
    }
    Ok(())
}

/// the graphics card, or else Windows
struct Either {
    size: Size,
    transform: Transform,
}

impl Either {
    fn new(size: Size, bits_per_second: u32, means: Means) -> Outcome<Self> {
        let hardware = (means == Means::Any).then(|| Transform::hardware(size, bits_per_second));
        let transform = match hardware.flatten() {
            Some(transform) => transform,
            None => Transform::software(size, bits_per_second)?,
        };
        log::info!("encoding with {}", transform.name);
        Ok(Self { size, transform })
    }

    fn encode(
        &mut self,
        nv12: &[u8],
        whole: bool,
        bits_per_second: u32,
        done: &mut dyn FnMut(Encoded),
    ) -> Outcome<()> {
        let encoded = self.transform.encode(nv12, whole, bits_per_second, done);
        let problem = match encoded {
            Ok(()) => return Ok(()),
            Err(e) => failed("a picture could not be encoded", &e),
        };
        if !self.transform.is_hardware {
            return Err(problem);
        }
        log::warn!("{}: {problem}", self.transform.name);
        self.transform = Transform::software(self.size, bits_per_second)?;
        log::info!("encoding with {}", self.transform.name);
        // the first one of an encoder is a whole one
        (self.transform)
            .encode(nv12, true, bits_per_second, done)
            .map_err(|e| failed("a picture could not be encoded", &e))
    }
}

/// an encoder of Media Foundation
struct Transform {
    name: String,
    is_hardware: bool,
    transform: IMFTransform,
    settings: ICodecAPI,
    /// `None`: it does all its work when it is called
    events: Option<Events>,
    bits_per_second: u32,
    /// of the next picture
    number: i64,
    /// how many pictures it wants to have
    wants: u32,
    /// pictures that are in there
    under_way: u32,
    /// pictures that were late, one after the other
    late: u32,
    parts: Parts,
}

impl Drop for Transform {
    fn drop(&mut self) {
        // SAFETY: plain calls. It is not used after that, and lets go of `Listener`.
        unsafe {
            let _ = (self.transform).ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(ends) = self.transform.cast::<IMFShutdown>() {
                let _ = ends.Shutdown();
            }
        }
    }
}

impl Transform {
    /// The first one that can be used. There can be several graphics cards.
    fn hardware(size: Size, bits_per_second: u32) -> Option<Self> {
        let all = foundation::encoders(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER);
        let all = all.unwrap_or_else(|e| {
            log::warn!("cannot look for encoders: {e}");
            Vec::new()
        });
        all.iter().find_map(|one| {
            let name = name(one).unwrap_or_else(|| "the graphics card".to_owned());
            Self::new(one, name.clone(), true, size, bits_per_second)
                .inspect_err(|e| log::warn!("{name} cannot be used: {e}"))
                .ok()
        })
    }

    fn software(size: Size, bits_per_second: u32) -> Outcome<Self> {
        let what = "Windows cannot encode video";
        let all = foundation::encoders(MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER);
        let all = all.map_err(|e| failed(what, &e))?;
        let first = all.first().ok_or(what)?;
        let name = name(first).unwrap_or_else(|| "Windows".to_owned());
        Self::new(first, name, false, size, bits_per_second).map_err(|e| failed(what, &e))
    }

    fn new(
        which: &IMFActivate,
        name: String,
        is_hardware: bool,
        size: Size,
        bits_per_second: u32,
    ) -> Result<Self> {
        // SAFETY: plain calls with values that outlive them
        unsafe {
            let transform: IMFTransform = which.ActivateObject()?;
            let mut events = None;
            if let Ok(attributes) = transform.GetAttributes() {
                if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    events = Some(Events::new(&transform)?);
                }
                // one goes in, one comes out
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let mut this = Self {
                name,
                is_hardware,
                settings: transform.cast()?,
                transform,
                events,
                bits_per_second,
                number: 0,
                wants: 0,
                under_way: 0,
                late: 0,
                parts: Parts::default(),
            };
            this.set_up(size)?;
            let transform = &this.transform;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(this)
        }
    }

    fn set_up(&mut self, size: Size) -> Result<()> {
        let rate = VARIANT::from(self.bits_per_second);
        let number = |value: i32| VARIANT::from(value as u32);
        // Not all of them know all of these. What matters is seen from what comes out.
        for (what, value) in [
            (
                &CODECAPI_AVEncCommonRateControlMode,
                number(eAVEncCommonRateControlMode_CBR.0),
            ),
            (&CODECAPI_AVEncCommonMeanBitRate, rate),
            (&CODECAPI_AVLowLatencyMode, VARIANT::from(true)),
            (&CODECAPI_AVEncMPVDefaultBPictureCount, number(0)),
            (&CODECAPI_AVEncMPVGOPSize, VARIANT::from(WHOLE_AFTER)),
        ] {
            if let Err(e) = self.set(what, &value) {
                log::debug!("{} does not take {what:?}: {e}", self.name);
            }
        }
        // SAFETY: plain calls with values that outlive them
        unsafe {
            // what comes out has to be known first
            let to = kind(size, &MFVideoFormat_H264)?;
            to.SetUINT32(&MF_MT_AVG_BITRATE, self.bits_per_second)?;
            to.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            self.transform.SetOutputType(0, &to, 0)?;
            let from = kind(size, &MFVideoFormat_NV12)?;
            from.SetUINT32(&MF_MT_DEFAULT_STRIDE, size.width)?;
            self.transform.SetInputType(0, &from, 0)
        }
    }

    fn set(&self, what: &GUID, value: &VARIANT) -> Result<()> {
        // SAFETY: both outlive the call
        unsafe { self.settings.SetValue(what, value) }
    }

    fn encode(
        &mut self,
        nv12: &[u8],
        whole: bool,
        bits_per_second: u32,
        done: &mut dyn FnMut(Encoded),
    ) -> Result<()> {
        if self.bits_per_second != bits_per_second {
            let rate = VARIANT::from(bits_per_second);
            self.set(&CODECAPI_AVEncCommonMeanBitRate, &rate)?;
            self.bits_per_second = bits_per_second;
        }
        let input = self.input(nv12)?;
        self.wait_until(done, |this| this.wants > 0)?;
        if self.events.is_some() && self.wants == 0 {
            return Err(Error::new(MF_E_NOTACCEPTING, "it takes no picture"));
        }
        if whole {
            self.set(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1_u32))?;
        }
        // SAFETY: a plain call
        unsafe { self.transform.ProcessInput(0, &input, 0) }?;
        self.wants = self.wants.saturating_sub(1);
        self.under_way += 1;
        if self.events.is_none() {
            while self.output(done)? {}
        }
        self.wait_until(done, |this| this.under_way == 0)?;
        if self.under_way == 0 {
            self.late = 0;
            return Ok(());
        }
        // it may have left it out
        self.under_way = 0;
        self.late += 1;
        match self.late {
            ..LATE => Ok(()),
            _ => Err(Error::new(E_UNEXPECTED, "nothing comes out of it")),
        }
    }

    /// Passes on what comes meanwhile, but not for longer than [`PATIENCE`].
    fn wait_until(
        &mut self,
        done: &mut dyn FnMut(Encoded),
        is_so: impl Fn(&Self) -> bool,
    ) -> Result<()> {
        let end = Instant::now() + PATIENCE;
        while !is_so(self) {
            let Some(events) = &self.events else {
                return Ok(());
            };
            let left = end.saturating_duration_since(Instant::now());
            let Ok(event) = events.0.recv_timeout(left) else {
                return Ok(());
            };
            let event = event?;
            if event == METransformNeedInput {
                self.wants += 1;
            } else if event == METransformHaveOutput {
                self.output(done)?;
            }
        }
        Ok(())
    }

    fn input(&mut self, nv12: &[u8]) -> Result<IMFSample> {
        let buffer = foundation::buffer(nv12.len() as u32)?;
        let sample = foundation::sample()?;
        let mut start = null_mut();
        // SAFETY: there is room for as many, and it is used while it is locked
        unsafe {
            buffer.Lock(&mut start, None, None)?;
            start.copy_from_nonoverlapping(nv12.as_ptr(), nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(nv12.len() as u32)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.number * DURATION)?;
            sample.SetSampleDuration(DURATION)?;
        }
        self.number += 1;
        Ok(sample)
    }

    /// Passes on a picture if there is one. Returns whether there may be another one.
    fn output(&mut self, done: &mut dyn FnMut(Encoded)) -> Result<bool> {
        // SAFETY: a plain call
        let info = unsafe { self.transform.GetOutputStreamInfo(0) }?;
        let own = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
        let sample = match info.dwFlags & own as u32 {
            0 => {
                let sample = foundation::sample()?;
                let buffer = foundation::buffer(info.cbSize.max(1 << 16))?;
                // SAFETY: a plain call
                unsafe { sample.AddBuffer(&buffer) }?;
                Some(sample)
            }
            _ => None,
        };
        let mut output = [MFT_OUTPUT_DATA_BUFFER {
            pSample: ManuallyDrop::new(sample),
            ..Default::default()
        }];
        let mut status = 0;
        // SAFETY: both are writable, and what is in the first is taken once
        let (made, sample) = unsafe {
            let made = self.transform.ProcessOutput(0, &mut output, &mut status);
            let [output] = &mut output;
            ManuallyDrop::drop(&mut output.pEvents);
            (made, ManuallyDrop::take(&mut output.pSample))
        };
        match made {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // SAFETY: plain calls
                unsafe {
                    let kind = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &kind, 0)?;
                }
                return Ok(true);
            }
            Err(e) => return Err(e),
        }
        self.under_way = self.under_way.saturating_sub(1);
        let Some(sample) = sample else {
            return Ok(true);
        };
        let encoded = self.parts.picture(&bytes(&sample)?);
        let encoded = encoded.or_else(|| {
            // it may tell how to read them elsewhere
            let sets = self.sets()?;
            self.parts.picture(&sets);
            self.parts.picture(&bytes(&sample).ok()?)
        });
        match encoded {
            Some(encoded) => done(encoded),
            None => log::warn!("the encoder made something else"),
        }
        Ok(true)
    }

    fn sets(&self) -> Option<Vec<u8>> {
        // SAFETY: there is room for as many
        unsafe {
            let kind = self.transform.GetOutputCurrentType(0).ok()?;
            let length = kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
            let mut sets = vec![0; length as usize];
            kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut sets, None)
                .ok()?;
            Some(sets)
        }
    }
}

fn name(of: &IMFActivate) -> Option<String> {
    foundation::text(of, &MFT_FRIENDLY_NAME_Attribute)
}

fn bytes(of: &IMFSample) -> Result<Vec<u8>> {
    // SAFETY: it is used while it is locked
    unsafe {
        let buffer = of.ConvertToContiguousBuffer()?;
        let (mut start, mut length) = (null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut length))?;
        let bytes = slice::from_raw_parts(start.cast_const(), length as usize).to_vec();
        buffer.Unlock()?;
        Ok(bytes)
    }
}

/// pictures of this size with the colours of BT.709
fn kind(size: Size, format: &GUID) -> Result<IMFMediaType> {
    // SAFETY: plain calls with values that outlive them
    unsafe {
        let kind = foundation::kind()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, format)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, both(size.width, size.height))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, both(RATE, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, both(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(kind)
    }
}

/// what an encoder says that works by itself
struct Events(Receiver<Result<MF_EVENT_TYPE>>);

impl Events {
    fn new(of: &IMFTransform) -> Result<Self> {
        let (to, events) = channel();
        let from: IMFMediaEventGenerator = of.cast()?;
        let listener: IMFAsyncCallback = Listener {
            from: from.clone(),
            to,
        }
        .into();
        // SAFETY: it keeps the listener as long as it needs it
        unsafe { from.BeginGetEvent(&listener, None) }?;
        Ok(Self(events))
    }
}

/// Is called from any thread, for one event after the other, until the encoder is shut down.
#[implement(IMFAsyncCallback)]
struct Listener {
    from: IMFMediaEventGenerator,
    to: Sender<Result<MF_EVENT_TYPE>>,
}

impl IMFAsyncCallback_Impl for Listener_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> Result<()> {
        Err(Error::from(windows::Win32::Foundation::E_NOTIMPL))
    }

    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> Result<()> {
        // SAFETY: plain calls
        let event = unsafe {
            self.from.EndGetEvent(result.as_ref()).and_then(|event| {
                event.GetStatus()?.ok()?;
                Ok(MF_EVENT_TYPE(event.GetType()? as i32))
            })
        };
        let is_over = event.is_err();
        if self.to.send(event).is_err() || is_over {
            return Ok(());
        }
        let again: IMFAsyncCallback = self.to_object().to_interface();
        // SAFETY: as at first
        unsafe { self.from.BeginGetEvent(&again, None) }
    }
}

const START: [u8; 4] = [0, 0, 0, 1];
/// the kinds of parts that matter
const SLICE: u8 = 1;
const WHOLE: u8 = 5;
const SEQUENCE: u8 = 7;
const PICTURE: u8 = 8;

/// Brings what encoders make into the same form: how to read it in front of each whole picture
/// and only there, and nothing that is not needed to show it.
#[derive(Default)]
struct Parts {
    sequence: Vec<u8>,
    picture: Vec<u8>,
}

impl Parts {
    /// `None` if there is no picture, or it cannot be read yet.
    fn picture(&mut self, bytes: &[u8]) -> Option<Encoded> {
        let mut slices = Vec::new();
        let (mut whole, mut is_new) = (false, false);
        for part in parts(bytes) {
            match part[0] & 0x1F {
                SEQUENCE => match with_colours(part) {
                    Some(part) => is_new |= keep(&mut self.sequence, &part),
                    None => is_new |= keep(&mut self.sequence, part),
                },
                PICTURE => is_new |= keep(&mut self.picture, part),
                kind @ (SLICE | WHOLE) => {
                    whole |= kind == WHOLE;
                    slices.extend(START);
                    slices.extend(part);
                }
                _ => {}
            }
        }
        if slices.is_empty() || self.sequence.is_empty() || self.picture.is_empty() {
            return None;
        }
        let mut bytes = Vec::with_capacity(slices.len() + 128);
        if whole || is_new {
            for set in [&self.sequence, &self.picture] {
                bytes.extend(START);
                bytes.extend(set);
            }
        }
        bytes.extend(slices);
        Some(Encoded { bytes, whole })
    }
}

/// Returns whether it is another one.
fn keep(set: &mut Vec<u8>, part: &[u8]) -> bool {
    let is_new = set != part;
    if is_new {
        *set = part.to_vec();
    }
    is_new
}

/// what is between the start codes, which have three or four bytes
fn parts(bytes: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(three) = bytes.get(at..at + 3) {
        if three == [0, 0, 1] {
            starts.push(at);
            at += 3;
        } else {
            at += 1;
        }
    }
    let ends = starts.iter().skip(1).copied().chain([bytes.len()]);
    let parts = starts.iter().zip(ends).map(|(start, end)| {
        let part = &bytes[start + 3..end];
        // a part never ends with zeros
        let zeros = part.iter().rev().take_while(|byte| **byte == 0).count();
        &part[..part.len() - zeros]
    });
    parts.filter(|part| !part.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::windows::{
        decoder::Decoder,
        frame::tests::{CORNERS, corners, is_close, seen},
        sequence::tests::colours,
    };

    const SECONDS: Duration = Duration::from_secs(5);

    fn kinds(bytes: &[u8]) -> Vec<u8> {
        parts(bytes).iter().map(|part| part[0] & 0x1F).collect()
    }

    /// Whether Windows can do this at all, which some editions cannot.
    fn is_possible() -> bool {
        let is_there = foundation::Started::new().is_ok();
        if !is_there {
            println!("not tested: Media Foundation is missing");
        }
        is_there
    }

    /// Pictures of other sizes go in, and each comes out of the decoder at once.
    fn round_trip(size: Size, means: Means) {
        if !is_possible() {
            return;
        }
        let _com = Com::start().unwrap();
        let _started = foundation::Started::new().unwrap();
        let (sender, encoded) = channel();
        let done: Done = Box::new(move |encoded| {
            let _ = sender.send(encoded);
        });
        let start = Instant::now();
        let mut encoder = Encoder::new(size, 4_000_000, means, done).unwrap();
        println!("{size:?} {means:?}: there after {:?}", start.elapsed());
        let mut decoder = Decoder::new(size).unwrap();
        // the same size, smaller or larger, 4:3 and upright
        for (at, (width, height)) in [
            (size.width, size.height),
            (1600, 900),
            (640, 480),
            (720, 1280),
        ]
        .into_iter()
        .enumerate()
        {
            let picture = corners(width as usize, height as usize);
            // so that it shows when an earlier one comes out
            let other = picture
                .clone()
                .turned(crate::media::windows::frame::Turn::Half);
            let mut upside_down = CORNERS;
            upside_down.reverse();
            let pictures = [(Arc::new(picture), CORNERS), (Arc::new(other), upside_down)];
            for number in 0..4 {
                let (picture, expected) = &pictures[number % 2];
                let is_asked = at == 1 && number == 2;
                let start = Instant::now();
                encoder.encode(picture, is_asked).unwrap();
                let encoded = encoded.recv_timeout(SECONDS).unwrap();
                let time = start.elapsed();
                assert_eq!(encoded.whole, is_asked || (at, number) == (0, 0));
                let kinds = kinds(&encoded.bytes);
                let slice = if encoded.whole { WHOLE } else { SLICE };
                let slices = match encoded.whole {
                    true => kinds.strip_prefix(&[SEQUENCE, PICTURE]).unwrap(),
                    false => &kinds,
                };
                assert!(slices.iter().all(|kind| *kind == slice), "{kinds:?}");
                assert!(encoded.bytes.starts_with(&START));
                if encoded.whole {
                    let sequence = parts(&encoded.bytes)[0];
                    assert_eq!(sequence[1], 100, "High");
                    assert_eq!(colours(sequence), Some((false, [1; 3])));
                }
                let mut shown = Vec::new();
                assert!(decoder.decode(&encoded, &mut shown).unwrap());
                assert_eq!(shown.len(), size.nv12_bytes());
                let seen = seen(&shown, (size.width as usize, size.height as usize));
                let is_same = seen.iter().zip(expected).all(|(a, b)| is_close(*a, *b, 6));
                assert!(is_same, "{width} x {height}, {number}: {seen:?}");
                if number == 3 {
                    let bytes = encoded.bytes.len();
                    println!(
                        "of {width} x {height}: {bytes} bytes, scaled and encoded in {time:?}"
                    );
                }
            }
        }
        drop(encoder);
        assert!(
            encoded.recv_timeout(SECONDS).is_err(),
            "nothing comes after that"
        );
    }

    #[test]
    fn small_pictures_go_there_and_back() {
        round_trip(Size::ALL[0], Means::Any);
    }

    #[test]
    fn large_pictures_go_there_and_back() {
        round_trip(Size::ALL[1], Means::Any);
    }

    #[test]
    fn small_pictures_go_there_and_back_without_a_graphics_card() {
        round_trip(Size::ALL[0], Means::Software);
    }

    #[test]
    fn large_pictures_go_there_and_back_without_a_graphics_card() {
        round_trip(Size::ALL[1], Means::Software);
    }

    /// Something with fine and coarse parts and a little noise, which moves. Again and again after
    /// a while.
    fn moving(size: Size) -> Vec<Vec<u8>> {
        let mut random = 1_u32;
        let mut random = move || {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            random >> 16
        };
        let (width, height) = (size.width as usize, size.height as usize);
        let wide = width + 256;
        let mut scene = vec![60; wide * height];
        for (part, most) in [(64, 60), (16, 30), (4, 24)] {
            let line = wide / part + 1;
            let parts: Vec<_> = (0..line * (height / part + 1))
                .map(|_| random() % most)
                .collect();
            for (i, value) in scene.iter_mut().enumerate() {
                *value += parts[i / wide / part * line + i % wide / part];
            }
        }
        let noise: Vec<_> = (0..65_537).map(|_| random() % 4).collect();
        let picture = |number: usize| {
            let mut nv12 = vec![128; size.nv12_bytes()];
            for (i, value) in nv12[..width * height].iter_mut().enumerate() {
                let there = i / width * wide + i % width + number * 5;
                *value = (scene[there] + noise[(i + number * 7919) % noise.len()]) as u8;
            }
            nv12
        };
        (0..45).map(picture).collect()
    }

    fn follows_the_rate(means: Means) {
        if !is_possible() {
            return;
        }
        let _com = Com::start().unwrap();
        let _started = foundation::Started::new().unwrap();
        let size = Size::ALL[0];
        let pictures = moving(size);
        let mut either = Either::new(size, 5_000_000, means).unwrap();
        let mut measure = |rate: u32| {
            let (mut bytes, mut slowest, mut time) = (0, Duration::ZERO, Duration::ZERO);
            for number in 0..90 {
                let mut count = 0;
                let nv12 = &pictures[number % pictures.len()];
                let start = Instant::now();
                either
                    .encode(nv12, false, rate, &mut |encoded| {
                        count += 1;
                        // it needs a while to settle
                        bytes += if number < 30 { 0 } else { encoded.bytes.len() };
                    })
                    .unwrap();
                assert_eq!(count, 1, "one in, one out");
                if number > 0 {
                    slowest = slowest.max(start.elapsed());
                    time += start.elapsed();
                }
            }
            let bits = bytes as u32 * 8 / 60 * RATE;
            let name = &either.transform.name;
            println!(
                "{name}: {bits} bit/s of {rate}, {:?} each, at most {slowest:?}",
                time / 89
            );
            bits
        };
        let rates = [5_000_000, 1_500_000, 4_000_000].map(&mut measure);
        for (is, wanted) in rates.iter().zip([5_000_000, 1_500_000, 4_000_000]) {
            let close = wanted / 2..wanted * 3 / 2;
            assert!(close.contains(is), "{rates:?}");
        }
        assert_eq!(either.transform.late, 0);
    }

    #[test]
    fn the_rate_can_change() {
        follows_the_rate(Means::Any);
    }

    #[test]
    fn the_rate_can_change_without_a_graphics_card() {
        follows_the_rate(Means::Software);
    }

    #[test]
    fn windows_goes_on_when_the_graphics_card_fails() {
        if !is_possible() {
            return;
        }
        let _com = Com::start().unwrap();
        let _started = foundation::Started::new().unwrap();
        let size = Size::ALL[0];
        let mut either = Either::new(size, 5_000_000, Means::Any).unwrap();
        if !either.transform.is_hardware {
            return println!("not tested: there is no such graphics card");
        }
        let picture = corners(1280, 720).nv12;
        let mut all = Vec::new();
        let mut encode = |either: &mut Either| {
            let done = &mut |encoded: Encoded| all.push(encoded.whole);
            either.encode(&picture, false, 5_000_000, done).unwrap();
        };
        encode(&mut either);
        encode(&mut either);
        // SAFETY: a plain call. It cannot be used after that.
        unsafe {
            let ends: IMFShutdown = either.transform.transform.cast().unwrap();
            ends.Shutdown().unwrap();
        }
        encode(&mut either);
        assert!(!either.transform.is_hardware);
        encode(&mut either);
        assert_eq!(
            all,
            [true, false, true, false],
            "it begins with a whole one"
        );
    }

    #[test]
    fn all_encoders_give_the_same_form() {
        let mut parts = Parts::default();
        assert_eq!(parts.picture(&[0, 0, 1, 0x65, 9]), None, "how is not known");
        // short and long start codes, a mark, a note, and zeros at the end
        let whole = [
            0, 0, 0, 1, 9, 16, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 6, 5, 0, 0, 1,
            0x65, 9, 9, 0, 0, 0,
        ];
        let expected = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9,
        ];
        let encoded = parts.picture(&whole).unwrap();
        assert_eq!(
            (encoded.bytes.as_slice(), encoded.whole),
            (&expected[..], true)
        );
        let encoded = parts.picture(&[0, 0, 1, 0x41, 7]).unwrap();
        assert_eq!(
            (encoded.bytes, encoded.whole),
            (vec![0, 0, 0, 1, 0x41, 7], false)
        );
        // how to read it comes with each whole one, also if the encoder says it only once
        let encoded = parts.picture(&[0, 0, 1, 0x65, 9, 9]).unwrap();
        assert_eq!(encoded.bytes, expected);
        assert_eq!(parts.picture(&[]), None);
        assert_eq!(parts.picture(&[0, 0, 1]), None);
    }
}
