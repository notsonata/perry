//! The camera of this Mac.

use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use camera_stream::{RATE, Size};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject},
};
use objc2_av_foundation::{
    AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureOutput, AVCaptureSession,
    AVCaptureSessionPreset1280x720, AVCaptureSessionPreset1920x1080, AVCaptureSessionPresetHigh,
    AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeVideo,
};
use objc2_core_foundation::CFString;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSDictionary, NSNumber, NSObject, NSObjectProtocol, NSString};

use super::{encoder::Encoder, permission};
use crate::media::{film::Film, system::Control};

/// how often to look whether it has to end, or another size is wanted
const LOOK: Duration = Duration::from_millis(100);
/// how often to look whether there is another camera
const LOOK_AT_DEVICE: Duration = Duration::from_secs(1);
/// how long the camera may take to give a picture
const PATIENCE: Duration = Duration::from_secs(10);

/// The one that is chosen for all programs.
fn camera() -> Result<Retained<AVCaptureDevice>, String> {
    // SAFETY: plain calls
    let chosen = unsafe {
        AVCaptureDevice::systemPreferredCamera().or_else(|| {
            AVMediaTypeVideo.and_then(|kind| AVCaptureDevice::defaultDeviceWithMediaType(kind))
        })
    };
    chosen.ok_or_else(|| "this Mac has none".to_owned())
}

/// Until it has to end, moving along when another camera or size is chosen.
pub fn film(film: &Arc<Film>, control: &Control) -> Result<(), String> {
    permission::CAMERA.check()?;
    // `false`: it has to end
    while autoreleasepool(|_| film_one(film, control))? {}
    Ok(())
}

/// Returns whether it goes on, with another camera or size.
fn film_one(film: &Arc<Film>, control: &Control) -> Result<bool, String> {
    let (device, size) = (camera()?, film.size());
    // SAFETY: a plain call
    let id = unsafe { device.uniqueID() };
    let capture = Capture::start(&device, size, film)?;
    log::info!("filming at {} x {}", size.width, size.height);
    let (mut seen, mut last) = (0, Instant::now());
    let mut look = Instant::now() + LOOK_AT_DEVICE;
    loop {
        if control.stopped_within(LOOK) {
            return Ok(false);
        }
        let now = capture.pictures.load(Relaxed);
        if now != seen {
            if seen == 0 {
                control.works();
            }
            (seen, last) = (now, Instant::now());
        } else if last.elapsed() > PATIENCE {
            return Err("it gives no pictures. Another program may use it".to_owned());
        }
        let is_same = || {
            // SAFETY: plain calls
            autoreleasepool(|_| unsafe {
                device.isConnected() && camera().is_ok_and(|camera| camera.uniqueID() == id)
            })
        };
        let is_other = Instant::now() > look && {
            look = Instant::now() + LOOK_AT_DEVICE;
            !is_same()
        };
        if is_other || film.size() != size {
            log::info!("another camera or size is wanted");
            return Ok(true);
        }
    }
}

/// The camera is on as long as this is there.
struct Capture {
    session: Retained<AVCaptureSession>,
    output: Retained<AVCaptureVideoDataOutput>,
    queue: DispatchRetained<DispatchQueue>,
    /// how many there were
    pictures: Arc<AtomicU64>,
    _receiver: Retained<Receiver>,
}

impl Capture {
    fn start(device: &AVCaptureDevice, size: Size, film: &Arc<Film>) -> Result<Self, String> {
        let rate = film.bits_per_second();
        let encoder = Encoder::new(size, rate, {
            let film = film.clone();
            move |encoded| film.send(size, encoded)
        })?;
        let pictures = Arc::new(AtomicU64::new(0));
        let receiver = Receiver::new(Inside {
            film: film.clone(),
            encoder,
            rate: Cell::new(rate),
            pictures: pictures.clone(),
        });
        let queue = DispatchQueue::new("io.github.notsonata.perry.camera", None);
        // SAFETY: Plain calls. What would raise an exception is asked before: whether the preset,
        // the input and the output fit, and which rates there are. The receiver is kept until no
        // picture comes any more.
        unsafe {
            let input = AVCaptureDeviceInput::deviceInputWithDevice_error(device)
                .map_err(|e| e.localizedDescription().to_string())?;
            let session = AVCaptureSession::new();
            let output = AVCaptureVideoDataOutput::new();
            output.setAlwaysDiscardsLateVideoFrames(true);
            output.setVideoSettings(Some(&settings()));
            session.beginConfiguration();
            let fits = session.canAddInput(&input) && session.canAddOutput(&output);
            if fits {
                session.addInput(&input);
                session.addOutput(&output);
                let wanted = match size.height {
                    ..=720 => AVCaptureSessionPreset1280x720,
                    _ => AVCaptureSessionPreset1920x1080,
                };
                // otherwise the encoder makes them fit
                for preset in [wanted, AVCaptureSessionPresetHigh] {
                    if session.canSetSessionPreset(preset) {
                        session.setSessionPreset(preset);
                        break;
                    }
                }
            }
            session.commitConfiguration();
            if !fits {
                return Err("it cannot be used".to_owned());
            }
            limit_rate(device);
            let delegate = ProtocolObject::from_ref(&*receiver);
            output.setSampleBufferDelegate_queue(Some(delegate), Some(&queue));
            let this = Self {
                session,
                output,
                queue,
                pictures,
                _receiver: receiver,
            };
            this.session.startRunning();
            Ok(this)
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: plain calls
        unsafe {
            self.session.stopRunning();
            self.output.setSampleBufferDelegate_queue(None, None);
        }
        // none is being worked on after this
        self.queue.exec_sync(|| {});
    }
}

fn settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    // SAFETY: a text of the system
    let key: &CFString = unsafe { kCVPixelBufferPixelFormatTypeKey };
    let key: &NSString = key.as_ref();
    let kind = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
    let kind: Retained<AnyObject> = kind.into_super().into_super().into();
    NSDictionary::from_retained_objects(&[key], &[kind])
}

/// More than 30 pictures per second are of no use. It may give fewer when it is dark.
fn limit_rate(device: &AVCaptureDevice) {
    let rate = f64::from(RATE);
    // SAFETY: plain calls; the rate is one of those that are possible
    unsafe {
        let ranges = device.activeFormat().videoSupportedFrameRateRanges();
        let is_possible =
            (ranges.iter()).any(|r| r.minFrameRate() <= rate && rate <= r.maxFrameRate());
        if is_possible && device.lockForConfiguration().is_ok() {
            device.setActiveVideoMinFrameDuration(CMTime::new(1, RATE as i32));
            device.unlockForConfiguration();
        }
    }
}

struct Inside {
    film: Arc<Film>,
    encoder: Encoder,
    /// of the encoder
    rate: Cell<u32>,
    pictures: Arc<AtomicU64>,
}

define_class!(
    // SAFETY: NSObject has no rules for its subclasses, and this has no `Drop`. What is inside
    // is only used on the queue of the camera, and dropped when that is empty.
    #[unsafe(super(NSObject))]
    #[ivars = Inside]
    struct Receiver;

    // SAFETY: there are none for this one
    unsafe impl NSObjectProtocol for Receiver {}

    // SAFETY: the types are those of the protocol
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Receiver {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn output(&self, _: &AVCaptureOutput, sample: &CMSampleBuffer, _: &AVCaptureConnection) {
            self.picture(sample);
        }
    }
);

impl Receiver {
    fn new(inside: Inside) -> Retained<Self> {
        let this = Self::alloc().set_ivars(inside);
        // SAFETY: `init` of NSObject
        unsafe { msg_send![super(this), init] }
    }

    fn picture(&self, sample: &CMSampleBuffer) {
        let inside = self.ivars();
        // SAFETY: a plain call
        let Some(picture) = (unsafe { sample.image_buffer() }) else {
            return;
        };
        inside.pictures.fetch_add(1, Relaxed);
        let Some(take) = inside.film.take() else {
            return;
        };
        let rate = take.bits_per_second;
        if inside.rate.replace(rate) != rate {
            log::info!("the camera gets {} kbit/s", rate / 1000);
            if let Err(e) = inside.encoder.set_rate(rate) {
                log::warn!("{e}");
            }
        }
        if let Err(e) = inside.encoder.encode(&picture, take.whole) {
            log::warn!("{e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Does not turn it on.
    #[test]
    fn the_camera_can_be_found() {
        match camera() {
            // SAFETY: a plain call
            Ok(camera) => println!("{} ranges", unsafe {
                camera.activeFormat().videoSupportedFrameRateRanges().len()
            }),
            Err(e) => println!("{e}"),
        }
        assert_eq!(settings().len(), 1);
    }
}
