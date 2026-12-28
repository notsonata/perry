//! The camera of this Mac.

use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, PoisonError,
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

use perry_tray::control::CamerasHere;

use super::{encoder::Encoder, obs, permission};
use crate::media::{
    film::{Audience, Encoders},
    system::{Control, WatchCameras},
};

/// how often to look whether it has to end, or another size is wanted
const LOOK: Duration = Duration::from_millis(100);
/// how often to look whether there is another camera
const LOOK_AT_DEVICE: Duration = Duration::from_secs(1);
/// how often to look whether there is one at all
const LOOK_AT_CAMERAS: Duration = Duration::from_secs(2);
/// how long the camera may take to give a picture
const PATIENCE: Duration = Duration::from_secs(10);

/// what is known of a camera without turning it on
#[derive(Debug, PartialEq)]
struct Kind {
    id: String,
    /// how it is connected, as a code of four letters
    transport: [u8; 4],
}

impl Kind {
    fn of(device: &AVCaptureDevice) -> Self {
        // SAFETY: plain calls
        unsafe {
            Self {
                id: device.uniqueID().to_string(),
                transport: device.transportType().to_be_bytes(),
            }
        }
    }

    /// Those of programs either say that they are virtual, or do not say how they are connected.
    /// Sharing one could film in a loop: what another device films, or this one's own picture.
    fn is_real(&self) -> bool {
        !matches!(&self.transport, b"virt" | [0, 0, 0, 0]) && !obs::is_its_camera(&self.id)
    }
}

/// the first one that is no virtual camera
fn first_real<T>(mut cameras: impl Iterator<Item = T>, kind: impl Fn(&T) -> Kind) -> Option<T> {
    cameras.find(|camera| kind(camera).is_real())
}

/// The one that is chosen for all programs, or another one if that is a virtual one.
fn camera() -> Result<Retained<AVCaptureDevice>, String> {
    // SAFETY: plain calls
    let preferred = unsafe { AVCaptureDevice::systemPreferredCamera() }.into_iter();
    let others = [default, any].into_iter().flat_map(|find| find());
    first_real(preferred.chain(others), |camera| Kind::of(camera))
        .ok_or_else(|| "this Mac has none".to_owned())
}

fn default() -> Vec<Retained<AVCaptureDevice>> {
    // SAFETY: plain calls
    let found = unsafe {
        AVMediaTypeVideo.and_then(|kind| AVCaptureDevice::defaultDeviceWithMediaType(kind))
    };
    found.into_iter().collect()
}

/// The replacement has to be told every kind of camera there is, so that it misses new ones.
#[allow(deprecated)]
fn any() -> Vec<Retained<AVCaptureDevice>> {
    // SAFETY: plain calls
    let all = unsafe { AVMediaTypeVideo.map(|kind| AVCaptureDevice::devicesWithMediaType(kind)) };
    all.map(|all| all.to_vec()).unwrap_or_default()
}

/// Tell whether there is one, and what programs here can choose.
pub fn watch(report: &WatchCameras, control: &Control) {
    let mut last = None;
    let mut obs = obs::Looking::default();
    loop {
        let here = autoreleasepool(|_| CamerasHere {
            is_there: camera().is_ok(),
            virtual_camera: obs.look(),
        });
        if last.replace(here) != Some(here) {
            report(here);
        }
        if control.stopped_within(LOOK_AT_CAMERAS) {
            return;
        }
    }
}

/// Until it has to end, moving along when another camera or size is chosen.
pub fn film(audience: &Arc<Audience>, control: &Control) -> Result<(), String> {
    permission::CAMERA.check()?;
    // `false`: it has to end
    while autoreleasepool(|_| film_one(audience, control))? {}
    Ok(())
}

/// Returns whether it goes on, with another camera or size.
fn film_one(audience: &Arc<Audience>, control: &Control) -> Result<bool, String> {
    let (device, size) = (camera()?, audience.size());
    // SAFETY: a plain call
    let id = unsafe { device.uniqueID() };
    let capture = Capture::start(&device, size, audience)?;
    log::info!("filming at {} x {}", size.width, size.height);
    let (mut seen, mut last) = (0, Instant::now());
    let mut look = Instant::now() + LOOK_AT_DEVICE;
    loop {
        if control.stopped_within(LOOK) {
            return Ok(false);
        }
        let problem = capture.problem.lock();
        if let Some(problem) = problem.unwrap_or_else(PoisonError::into_inner).take() {
            return Err(problem);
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
        if is_other || audience.size() != size {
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
    /// why they cannot be encoded
    problem: Arc<Mutex<Option<String>>>,
    _receiver: Retained<Receiver>,
}

impl Capture {
    fn start(
        device: &AVCaptureDevice,
        size: Size,
        audience: &Arc<Audience>,
    ) -> Result<Self, String> {
        let pictures = Arc::new(AtomicU64::new(0));
        let problem = Arc::<Mutex<_>>::default();
        let receiver = Receiver::new(Inside {
            encoders: RefCell::new(Encoders::new(audience.clone())),
            problem: problem.clone(),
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
                problem,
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
    encoders: RefCell<Encoders<Encoder>>,
    problem: Arc<Mutex<Option<String>>>,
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
        // one after the other, so nobody else has it
        if let Err(e) = inside.encoders.borrow_mut().encode(&picture) {
            *inside
                .problem
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(e);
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

    #[test]
    fn a_virtual_camera_is_never_shared() {
        let kind = |id: &str, transport: &[u8; 4]| Kind {
            id: id.to_owned(),
            transport: *transport,
        };
        let chosen = |cameras: &[Kind]| {
            first_real(cameras.iter(), |camera| kind(&camera.id, &camera.transport))
                .map(|camera| camera.id.clone())
        };
        let obs = kind("7626645E-4425-469E-9D8B-97E0FA59AC75", b"virt");
        let obs_as_usb = kind("7626645e-4425-469e-9d8b-97e0fa59ac75", b"usb ");
        let other = kind("another program", b"virt");
        let silent = kind("it does not say", &[0; 4]);
        let built_in = kind("built in", b"bltn");
        let usb = kind("usb", b"usb ");
        let phone = kind("phone", b"ccwi");
        assert_eq!(chosen(&[]), None);
        assert_eq!(chosen(&[obs, obs_as_usb, other, silent]), None);
        let other = kind("another program", b"virt");
        // the preferred one comes first
        assert_eq!(chosen(&[other, usb, built_in]).as_deref(), Some("usb"));
        assert_eq!(chosen(&[phone]).as_deref(), Some("phone"));
    }
}
