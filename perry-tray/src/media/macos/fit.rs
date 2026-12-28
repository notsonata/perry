//! Makes the pictures of another device fit into the virtual camera, which takes one size and one
//! kind of pixels. What has another shape gets bars, and is never stretched.

use std::ptr::{NonNull, null_mut};

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFType};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferPool, kCVPixelBufferHeightKey,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
};
use objc2_video_toolbox::{
    VTPixelTransferSession, VTSessionSetProperty, kVTPixelTransferPropertyKey_ScalingMode,
    kVTScalingMode_Letterbox,
};

use super::encoder::{check, dictionary_of};

/// more than a camera has
const MOST: i32 = 1 << 13;

/// what a camera takes
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Form {
    pub width: i32,
    pub height: i32,
    /// a code of four letters
    pixels: u32,
}

impl Form {
    pub fn new(width: i32, height: i32, pixels: u32) -> Result<Self, String> {
        let form = Self {
            width,
            height,
            pixels,
        };
        match (1..=MOST).contains(&width) && (1..=MOST).contains(&height) {
            true => Ok(form),
            false => Err(format!("it takes pictures of {width} x {height}")),
        }
    }

    /// pictures of this form that other processes can use, too
    pub fn attributes(self) -> Option<CFRetained<CFDictionary>> {
        let [width, height] = [self.width, self.height].map(CFNumber::new_i32);
        let pixels = CFNumber::new_i64(self.pixels.into());
        let shared = CFDictionary::<CFType, CFType>::empty();
        // SAFETY: texts of the system
        let pairs: [(_, &CFType); 4] = unsafe {
            [
                (kCVPixelBufferWidthKey, &width),
                (kCVPixelBufferHeightKey, &height),
                (kCVPixelBufferPixelFormatTypeKey, &pixels),
                (kCVPixelBufferIOSurfacePropertiesKey, shared.as_ref()),
            ]
        };
        dictionary_of(pairs)
    }
}

pub struct Fit {
    session: CFRetained<VTPixelTransferSession>,
    pool: CFRetained<CVPixelBufferPool>,
}

impl Fit {
    pub fn new(form: Form) -> Result<Self, String> {
        const FAILED: &str = "the Mac cannot scale pictures";
        let (mut session, mut pool) = (null_mut(), null_mut());
        // SAFETY: what is made is written to variables of ours, and belongs to us
        let this = unsafe {
            let status = VTPixelTransferSession::create(None, NonNull::from(&mut session));
            check(FAILED, status)?;
            let session = CFRetained::from_raw(NonNull::new(session).ok_or(FAILED)?);
            let (attributes, to) = (form.attributes(), NonNull::from(&mut pool));
            let status = CVPixelBufferPool::create(None, None, attributes.as_deref(), to);
            check(FAILED, status)?;
            let pool = CFRetained::from_raw(NonNull::new(pool).ok_or(FAILED)?);
            Self { session, pool }
        };
        // SAFETY: a session, and both are texts of the system
        let status = unsafe {
            let (how, bars) = (
                kVTPixelTransferPropertyKey_ScalingMode,
                kVTScalingMode_Letterbox,
            );
            VTSessionSetProperty(&this.session, how, Some(bars.as_ref()))
        };
        // otherwise it would stretch them
        check(FAILED, status)?;
        Ok(this)
    }

    pub fn fit(&self, picture: &CVPixelBuffer) -> Result<CFRetained<CVPixelBuffer>, String> {
        const FAILED: &str = "a picture cannot be scaled";
        let mut fitted = null_mut();
        // SAFETY: what is made is written to a variable of ours, and belongs to us
        unsafe {
            let to = NonNull::from(&mut fitted);
            let status = CVPixelBufferPool::create_pixel_buffer(None, &self.pool, to);
            check(FAILED, status)?;
            let fitted = CFRetained::from_raw(NonNull::new(fitted).ok_or(FAILED)?);
            check(FAILED, self.session.transfer_image(picture, &fitted))?;
            Ok(fitted)
        }
    }
}

impl Drop for Fit {
    fn drop(&mut self) {
        // SAFETY: a plain call
        unsafe { self.session.invalidate() };
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_video::{
        CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
        CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress,
    };

    use super::*;
    use crate::media::macos::decoder::tests::painted;

    const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

    /// blue, green and red of a pixel
    fn pixel(picture: &CVPixelBuffer, x: usize, y: usize) -> [u8; 3] {
        // SAFETY: it is read while it is locked, and the pixel is within the picture
        unsafe {
            assert!(x < CVPixelBufferGetWidth(picture) && y < CVPixelBufferGetHeight(picture));
            CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags::ReadOnly);
            let first = CVPixelBufferGetBaseAddress(picture).cast::<u8>();
            let at = first.add(y * CVPixelBufferGetBytesPerRow(picture) + x * 4);
            let pixel = at.cast::<[u8; 3]>().read();
            CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags::ReadOnly);
            pixel
        }
    }

    fn is(pixel: [u8; 3], wanted: [u8; 3]) -> bool {
        pixel.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) < 12)
    }

    #[test]
    fn a_picture_is_scaled_with_its_colours() {
        let fit = Fit::new(Form::new(1920, 1080, BGRA).unwrap()).unwrap();
        for (width, height) in [(1280, 720), (1920, 1080)] {
            // red, by ITU-R BT.709
            let red = fit.fit(&painted(width, height, [63, 102, 240])).unwrap();
            for (x, y) in [(2, 2), (960, 540), (1917, 1077)] {
                let pixel = pixel(&red, x, y);
                assert!(is(pixel, [0, 0, 255]), "{pixel:?} at {x}, {y}");
            }
        }
    }

    #[test]
    fn another_shape_gets_bars() {
        let grey = [126, 128, 128];
        let fit = Fit::new(Form::new(640, 480, BGRA).unwrap()).unwrap();
        // 640 x 360 in the middle
        let picture = fit.fit(&painted(1280, 720, grey)).unwrap();
        assert!(is(pixel(&picture, 320, 20), [0; 3]));
        assert!(is(pixel(&picture, 320, 460), [0; 3]));
        for (x, y) in [(5, 70), (320, 240), (635, 410)] {
            let pixel = pixel(&picture, x, y);
            assert!(is(pixel, [128; 3]), "{pixel:?} at {x}, {y}");
        }
    }

    #[test]
    fn a_camera_without_a_size_is_refused() {
        for (width, height) in [(0, 0), (-1, 5), (5, 1 << 20)] {
            Form::new(width, height, BGRA).unwrap_err();
        }
    }
}
