//! CoreMediaIO, which has the cameras of the Mac: finds a virtual camera and writes pictures into
//! it. Such a camera has two streams, one that programs read from, and one that takes pictures,
//! its sink. Writing needs no permission of the user, unlike reading.

use std::{
    ffi::c_void,
    ptr::{NonNull, null, null_mut},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{
    CMClock, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMSimpleQueue,
    CMVideoFormatDescriptionCreateForImageBuffer, CMVideoFormatDescriptionGetDimensions,
    kCMTimeInvalid,
};
use objc2_core_video::CVPixelBuffer;

use super::{encoder::check, fit::Form, obs, screen::Sink};

/// a device, a stream, or the system
type Object = u32;

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

type Changed = unsafe extern "C-unwind" fn(Object, u32, *const Address, *mut c_void) -> i32;
type Altered = unsafe extern "C-unwind" fn(Object, *mut c_void, *mut c_void);

#[link(name = "CoreMediaIO", kind = "framework")]
extern "C-unwind" {
    fn CMIOObjectGetPropertyDataSize(
        object: Object,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn CMIOObjectGetPropertyData(
        object: Object,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        used: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn CMIOObjectAddPropertyListener(
        object: Object,
        address: *const Address,
        listener: Changed,
        data: *mut c_void,
    ) -> i32;
    fn CMIOObjectRemovePropertyListener(
        object: Object,
        address: *const Address,
        listener: Changed,
        data: *mut c_void,
    ) -> i32;
    fn CMIOStreamCopyBufferQueue(
        stream: Object,
        altered: Option<Altered>,
        data: *mut c_void,
        queue: *mut *mut CMSimpleQueue,
    ) -> i32;
    fn CMIODeviceStartStream(device: Object, stream: Object) -> i32;
    fn CMIODeviceStopStream(device: Object, stream: Object) -> i32;
}

const SYSTEM: Object = 1;

const DEVICES: u32 = u32::from_be_bytes(*b"dev#");
const UID: u32 = u32::from_be_bytes(*b"uid ");
const STREAMS: u32 = u32::from_be_bytes(*b"stm#");
/// in any process, reading or writing
const RUNS: u32 = u32::from_be_bytes(*b"gone");
const DIRECTION: u32 = u32::from_be_bytes(*b"sdir");
const FORMAT: u32 = u32::from_be_bytes(*b"pft ");

/// which of its streams takes pictures; OBS finds it the same way
const SINK: usize = 1;
/// More than that wait only if they are not fetched, and would be late.
const WAITING: i32 = 2;

fn address(selector: u32) -> Address {
    Address {
        selector,
        scope: u32::from_be_bytes(*b"glob"),
        element: 0,
    }
}

/// What can be read as it is. Zero has to be a value of it.
trait Plain: Copy {
    const NONE: Self;
}

impl Plain for u32 {
    const NONE: Self = 0;
}

impl<T> Plain for *mut T {
    const NONE: Self = null_mut();
}

fn get<T: Plain>(object: Object, selector: u32) -> Result<T, String> {
    let mut value = T::NONE;
    let (size, mut used) = (size_of::<T>() as u32, 0);
    let to = (&raw mut value).cast();
    // SAFETY: there is room for as many bytes, and any of them make a value
    let status = unsafe {
        CMIOObjectGetPropertyData(object, &address(selector), 0, null(), size, &mut used, to)
    };
    check("the camera does not answer", status)?;
    match used == size {
        true => Ok(value),
        false => Err("the camera answers something else".to_owned()),
    }
}

fn list(object: Object, selector: u32) -> Result<Vec<Object>, String> {
    const EACH: usize = size_of::<Object>();
    let (address, mut size) = (address(selector), 0);
    // SAFETY: the size is writable
    let status = unsafe { CMIOObjectGetPropertyDataSize(object, &address, 0, null(), &mut size) };
    check("the cameras cannot be listed", status)?;
    let mut objects = vec![0; size as usize / EACH];
    let room = (objects.len() * EACH) as u32;
    let to = objects.as_mut_ptr().cast();
    // SAFETY: there is room for as many bytes
    let status =
        unsafe { CMIOObjectGetPropertyData(object, &address, 0, null(), room, &mut size, to) };
    check("the cameras cannot be listed", status)?;
    objects.truncate(size as usize / EACH);
    Ok(objects)
}

/// a value that belongs to us then
fn copy<T: objc2_core_foundation::Type>(
    object: Object,
    selector: u32,
) -> Result<CFRetained<T>, String> {
    let value = NonNull::new(get::<*mut T>(object, selector)?);
    // SAFETY: whoever asks for an object has to release it, as `CMIOHardwareObject.h` says
    value
        .map(|value| unsafe { CFRetained::from_raw(value) })
        .ok_or_else(|| "the camera answers nothing".to_owned())
}

/// the camera with this ID
pub fn find(id: &str) -> Result<Object, String> {
    let is_it = |device: &Object| {
        copy::<CFString>(*device, UID).is_ok_and(|uid| uid.to_string().eq_ignore_ascii_case(id))
    };
    let found = list(SYSTEM, DEVICES)?.into_iter().find(is_it);
    found.ok_or_else(|| "it is not there".to_owned())
}

/// How often a camera that is written to began or ceased to run. Counted for all of them, so
/// that nothing has to outlive a listener that is called late.
static CHANGES: AtomicU64 = AtomicU64::new(0);

unsafe extern "C-unwind" fn changed(_: Object, _: u32, _: *const Address, _: *mut c_void) -> i32 {
    CHANGES.fetch_add(1, Relaxed);
    0
}

/// Whether one was fetched is not needed.
unsafe extern "C-unwind" fn altered(_: Object, _: *mut c_void, _: *mut c_void) {}

/// a virtual camera, to write into
pub struct Feed {
    device: Object,
    sink: Object,
    /// what the sink takes
    form: Form,
    /// while it is started
    queue: Option<CFRetained<CMSimpleQueue>>,
}

impl Feed {
    pub fn open(id: &str) -> Result<Self, String> {
        let device = find(id)?;
        let streams = list(device, STREAMS)?;
        let sink = *streams.get(SINK).ok_or("it takes no pictures")?;
        log::debug!("direction of the sink: {:?}", get::<u32>(sink, DIRECTION));
        let format = copy::<CMFormatDescription>(sink, FORMAT)?;
        // SAFETY: plain calls; it is the format of a camera, so it has a size
        let (size, pixels) = unsafe {
            let size = CMVideoFormatDescriptionGetDimensions(&format);
            (size, format.media_sub_type())
        };
        let form = Form::new(size.width, size.height, pixels)?;
        // SAFETY: the function is always there, and it uses no data
        let status =
            unsafe { CMIOObjectAddPropertyListener(device, &address(RUNS), changed, null_mut()) };
        check("the camera cannot be watched", status)?;
        Ok(Self {
            device,
            sink,
            form,
            queue: None,
        })
    }

    pub fn form(&self) -> Form {
        self.form
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: as it was added
        unsafe {
            CMIOObjectRemovePropertyListener(self.device, &address(RUNS), changed, null_mut())
        };
    }
}

impl Sink for Feed {
    type Picture = CVPixelBuffer;

    fn runs(&self) -> Result<bool, String> {
        Ok(get::<u32>(self.device, RUNS)? != 0)
    }

    fn changes(&self) -> u64 {
        CHANGES.load(Relaxed)
    }

    fn is_fed_by_another(&self) -> bool {
        obs::is_running()
    }

    fn start(&mut self) -> Result<(), String> {
        let mut queue = null_mut();
        // SAFETY: the queue is writable, and the function is always there
        let status =
            unsafe { CMIOStreamCopyBufferQueue(self.sink, Some(altered), null_mut(), &mut queue) };
        check("the camera takes no pictures", status)?;
        let queue = NonNull::new(queue).ok_or("the camera takes no pictures")?;
        // SAFETY: a copy, which belongs to us
        let queue = unsafe { CFRetained::from_raw(queue) };
        // SAFETY: a plain call
        let status = unsafe { CMIODeviceStartStream(self.device, self.sink) };
        check("the camera takes no pictures", status)?;
        self.queue = Some(queue);
        Ok(())
    }

    fn stop(&mut self) {
        if self.queue.take().is_some() {
            // SAFETY: a plain call. It fails if the camera is gone, and then it has stopped.
            unsafe { CMIODeviceStopStream(self.device, self.sink) };
        }
    }

    fn show(&mut self, picture: &CVPixelBuffer) -> Result<(), String> {
        let Some(queue) = &self.queue else {
            return Ok(());
        };
        // SAFETY: a plain call
        if unsafe { queue.count() } >= WAITING {
            return Ok(());
        }
        let sample = CFRetained::into_raw(sample(picture)?);
        // SAFETY: The queue belongs to a stream, which releases what it fetches. If it does not
        // take the sample, that still belongs to us.
        unsafe {
            if queue.enqueue(sample.cast()) != 0 {
                drop(CFRetained::from_raw(sample));
            }
        }
        Ok(())
    }
}

/// the picture, to be shown now
fn sample(picture: &CVPixelBuffer) -> Result<CFRetained<CMSampleBuffer>, String> {
    let (mut format, mut sample) = (null(), null_mut());
    // SAFETY: what is made is written to variables of ours, and belongs to us
    unsafe {
        let status =
            CMVideoFormatDescriptionCreateForImageBuffer(None, picture, NonNull::from(&mut format));
        check("a picture cannot be described", status)?;
        let format = NonNull::new(format.cast_mut()).ok_or("a picture cannot be described")?;
        let format = CFRetained::from_raw(format);
        let mut timing = CMSampleTimingInfo {
            duration: kCMTimeInvalid,
            presentationTimeStamp: CMClock::host_time_clock().time(),
            decodeTimeStamp: kCMTimeInvalid,
        };
        let status = CMSampleBuffer::create_ready_with_image_buffer(
            None,
            picture,
            &format,
            NonNull::from(&mut timing),
            NonNull::from(&mut sample),
        );
        check("a picture cannot be passed on", status)?;
        let sample = NonNull::new(sample).ok_or("a picture cannot be passed on")?;
        Ok(CFRetained::from_raw(sample))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::macos::{decoder::tests::painted, fit::Fit};

    /// Reads the list only, and opens none of them.
    #[test]
    fn a_camera_that_is_not_there_is_not_found() {
        assert_eq!(find("no such camera"), Err("it is not there".to_owned()));
        assert!(Feed::open("no such camera").is_err());
        get::<u32>(0xFFFF_FFF0, RUNS).unwrap_err();
    }

    #[test]
    fn a_picture_becomes_a_sample() {
        let bgra = u32::from_be_bytes(*b"BGRA");
        let fit = Fit::new(Form::new(1920, 1080, bgra).unwrap()).unwrap();
        let picture = fit.fit(&painted(1280, 720, [120, 128, 128])).unwrap();
        let sample = sample(&picture).unwrap();
        // SAFETY: plain calls
        unsafe {
            assert_eq!(sample.num_samples(), 1);
            assert!(sample.image_buffer().is_some());
            let format = sample.format_description().unwrap();
            assert_eq!(format.media_sub_type(), bgra);
            assert!(sample.presentation_time_stamp().value > 0);
        }
    }
}
