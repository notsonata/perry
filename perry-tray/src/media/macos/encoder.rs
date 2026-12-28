//! Makes H.264 of the pictures of the camera, with the hardware of the Mac.
//!
//! One picture goes in and one comes out, without waiting for later ones. A picture only holds
//! what is new since the one before, unless a whole one is asked for.

use std::{
    cell::Cell,
    ptr::{NonNull, null, null_mut},
};

use block2::RcBlock;
use camera_stream::{Encoded, RATE, Size};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};
use objc2_core_media::{
    CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, kCMVideoCodecType_H264,
};
use objc2_core_video::{
    CVImageBuffer, kCVImageBufferColorPrimaries_ITU_R_709_2,
    kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrix_ITU_R_709_2,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ColorPrimaries, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_PixelTransferProperties, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_TransferFunction,
    kVTCompressionPropertyKey_YCbCrMatrix, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTPixelTransferPropertyKey_ScalingMode, kVTProfileLevel_H264_High_AutoLevel,
    kVTScalingMode_Trim, kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
};

use crate::media::film::{Done as OnEncoded, Encode};

type Done = RcBlock<dyn Fn(i32, VTEncodeInfoFlags, *mut CMSampleBuffer)>;

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    /// of the next picture
    number: Cell<i64>,
    done: Done,
}

pub(super) fn check(what: &str, status: i32) -> Result<(), String> {
    match status {
        0 => Ok(()),
        status => Err(format!("{what} ({status})")),
    }
}

fn dictionary(key: &CFString, value: &CFType) -> Option<CFRetained<CFDictionary>> {
    dictionary_of([(key, value)])
}

pub(super) fn dictionary_of<const N: usize>(
    pairs: [(&CFString, &CFType); N],
) -> Option<CFRetained<CFDictionary>> {
    let mut keys = pairs.map(|(key, _)| std::ptr::from_ref(key).cast());
    let mut values = pairs.map(|(_, value)| std::ptr::from_ref(value).cast());
    // SAFETY: it retains all of them, which are objects, and there are `N` of each
    unsafe {
        CFDictionary::new(
            None,
            keys.as_mut_ptr(),
            values.as_mut_ptr(),
            N as isize,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    }
}

impl Encoder {
    /// `done` is called for each picture, on a thread of the system.
    pub fn new(
        size: Size,
        bits_per_second: u32,
        done: impl Fn(Encoded) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let yes: &CFType = CFBoolean::new(true).as_ref();
        // SAFETY: texts of the system
        let fast = unsafe { kVTVideoEncoderSpecification_EnableLowLatencyRateControl };
        let wanted = dictionary(fast, yes);
        let mut session = null_mut();
        // SAFETY: everything outlives the call
        let status = unsafe {
            VTCompressionSession::create(
                None,
                size.width as i32,
                size.height as i32,
                kCMVideoCodecType_H264,
                wanted.as_deref(),
                None,
                None,
                None,
                null_mut(),
                NonNull::from(&mut session),
            )
        };
        check("the Mac cannot encode video", status)?;
        let session = NonNull::new(session).ok_or("the Mac cannot encode video")?;
        let done = move |status, _, sample: *mut CMSampleBuffer| {
            // SAFETY: it is there during the call
            match unsafe { sample.as_ref() } {
                Some(sample) if status == 0 => match encoded(sample) {
                    Some(encoded) => done(encoded),
                    None => log::warn!("the encoder made something else"),
                },
                // it left one out
                None if status == 0 => {}
                _ => log::warn!("a picture could not be encoded ({status})"),
            }
        };
        let this = Self {
            // SAFETY: a new one, which belongs to us
            session: unsafe { CFRetained::from_raw(session) },
            number: Cell::new(0),
            done: RcBlock::new(done),
        };
        let number = |value: u32| CFNumber::new_i64(i64::from(value));
        let no: &CFType = CFBoolean::new(false).as_ref();
        // SAFETY: texts of the system
        let properties: [(_, &CFType); 7] = unsafe {
            [
                (kVTCompressionPropertyKey_RealTime, yes),
                (kVTCompressionPropertyKey_AllowFrameReordering, no),
                (
                    kVTCompressionPropertyKey_ProfileLevel,
                    kVTProfileLevel_H264_High_AutoLevel.as_ref(),
                ),
                (kVTCompressionPropertyKey_ExpectedFrameRate, &number(RATE)),
                (
                    kVTCompressionPropertyKey_ColorPrimaries,
                    kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref(),
                ),
                (
                    kVTCompressionPropertyKey_TransferFunction,
                    kCVImageBufferTransferFunction_ITU_R_709_2.as_ref(),
                ),
                (
                    kVTCompressionPropertyKey_YCbCrMatrix,
                    kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref(),
                ),
            ]
        };
        for (key, value) in properties {
            if let Err(e) = this.set(key, value) {
                log::warn!("the encoder does not take {key}: {e}");
            }
        }
        // a camera may give another shape, of which the middle is used then
        // SAFETY: texts of the system
        let (fit, how, trim) = unsafe {
            (
                kVTCompressionPropertyKey_PixelTransferProperties,
                kVTPixelTransferPropertyKey_ScalingMode,
                kVTScalingMode_Trim,
            )
        };
        if let Some(how) = dictionary(how, trim.as_ref()) {
            if let Err(e) = this.set(fit, how.as_ref()) {
                log::warn!("the encoder does not cut pictures: {e}");
            }
        }
        this.set_rate(bits_per_second)?;
        Ok(this)
    }

    fn set(&self, key: &CFString, value: &CFType) -> Result<(), String> {
        // SAFETY: a session, and both outlive the call
        let status = unsafe { VTSessionSetProperty(&self.session, key, Some(value)) };
        check("it was refused", status)
    }

    pub fn set_rate(&self, bits_per_second: u32) -> Result<(), String> {
        let rate = CFNumber::new_i64(i64::from(bits_per_second));
        // SAFETY: a text of the system
        self.set(unsafe { kVTCompressionPropertyKey_AverageBitRate }, &rate)
            .map_err(|e| format!("the Mac cannot encode video at this rate: {e}"))
    }

    /// `whole`: so that it can be shown without the ones before
    pub fn encode(&self, picture: &CVImageBuffer, whole: bool) -> Result<(), String> {
        let number = self.number.replace(self.number.get() + 1);
        // SAFETY: a text of the system
        let force = unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame };
        let options = whole
            .then(|| dictionary(force, CFBoolean::new(true).as_ref()))
            .flatten();
        // SAFETY: Everything outlives the call, or is kept by the session.
        let status = unsafe {
            self.session.encode_frame_with_output_handler(
                picture,
                CMTime::new(number, RATE as i32),
                kCMTimeInvalid,
                options.as_deref(),
                null_mut(),
                RcBlock::as_ptr(&self.done),
            )
        };
        check("a picture could not be encoded", status)
    }

    /// wait until all pictures are done
    pub fn finish(&self) {
        // SAFETY: a plain call
        unsafe { self.session.complete_frames(kCMTimeInvalid) };
    }
}

impl Encode for Encoder {
    type Picture = CVImageBuffer;

    fn start(size: Size, bits_per_second: u32, done: OnEncoded) -> Result<Self, String> {
        Self::new(size, bits_per_second, done)
    }

    fn set_rate(&mut self, bits_per_second: u32) -> Result<(), String> {
        Self::set_rate(self, bits_per_second)
    }

    fn encode(&mut self, picture: &CVImageBuffer, whole: bool) -> Result<(), String> {
        Self::encode(self, picture, whole)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.finish();
        // SAFETY: a plain call
        unsafe { self.session.invalidate() };
    }
}

const START: [u8; 4] = [0, 0, 0, 1];

fn encoded(sample: &CMSampleBuffer) -> Option<Encoded> {
    let whole = is_whole(sample);
    let mut bytes = Vec::new();
    // SAFETY: plain calls
    let (data, format) = unsafe { (sample.data_buffer()?, sample.format_description()?) };
    if whole {
        // how to read what follows
        for index in 0..2 {
            let (mut set, mut length) = (null(), 0);
            // SAFETY: both are writable, and the set is there as long as the format
            unsafe {
                let status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    &format,
                    index,
                    &mut set,
                    &mut length,
                    null_mut(),
                    null_mut(),
                );
                if status != 0 || set.is_null() {
                    return None;
                }
                bytes.extend(START);
                bytes.extend(std::slice::from_raw_parts(set, length));
            }
        }
    }
    let before = bytes.len();
    // SAFETY: a plain call
    let length = unsafe { data.data_length() };
    bytes.resize(before + length, 0);
    let to = NonNull::from(&mut bytes[before..]).cast();
    // SAFETY: there is room for as many
    if unsafe { data.copy_data_bytes(0, length, to) } != 0 {
        return None;
    }
    // each part comes with its length, which is as long as a start code
    let mut rest = &mut bytes[before..];
    while !rest.is_empty() {
        let (length, part) = rest.split_first_chunk_mut::<4>()?;
        let count = u32::from_be_bytes(*length) as usize;
        *length = START;
        rest = part.get_mut(count..)?;
    }
    Some(Encoded { bytes, whole })
}

fn is_whole(sample: &CMSampleBuffer) -> bool {
    // SAFETY: a list of dictionaries with texts as keys
    let not_whole = unsafe {
        sample.sample_attachments_array(false).and_then(|list| {
            let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
            list.get(0)?.get(kCMSampleAttachmentKey_NotSync)
        })
    };
    let is_so = |value: CFRetained<CFType>| value.downcast_ref().is_some_and(CFBoolean::value);
    !not_whole.is_some_and(is_so)
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc::channel, time::Instant};

    use camera_stream::{HEADER, Picture};
    use objc2_core_video::{
        CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
        CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    };

    use super::*;

    /// a grey ramp with a bright square that moves
    fn picture(size: Size, number: usize) -> CFRetained<CVPixelBuffer> {
        let (width, height) = (size.width as usize, size.height as usize);
        let mut picture = null_mut();
        let kind = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        // SAFETY: the memory is used while it is locked
        unsafe {
            let made =
                CVPixelBufferCreate(None, width, height, kind, None, NonNull::from(&mut picture));
            assert_eq!(made, 0);
            let picture = CFRetained::from_raw(NonNull::new(picture).unwrap());
            CVPixelBufferLockBaseAddress(&picture, CVPixelBufferLockFlags(0));
            for plane in 0..2 {
                let first = CVPixelBufferGetBaseAddressOfPlane(&picture, plane).cast::<u8>();
                let pitch = CVPixelBufferGetBytesPerRowOfPlane(&picture, plane);
                for y in 0..height / (plane + 1) {
                    let line = std::slice::from_raw_parts_mut(first.add(y * pitch), width);
                    for (x, value) in line.iter_mut().enumerate() {
                        let left = number * 8;
                        let is_square = (left..left + 100).contains(&x) && (50..150).contains(&y);
                        *value = match plane {
                            0 if is_square => 220,
                            0 => (40 + x * 100 / width) as u8,
                            _ => 128,
                        };
                    }
                }
            }
            CVPixelBufferUnlockBaseAddress(&picture, CVPixelBufferLockFlags(0));
            picture
        }
    }

    /// the kinds of the parts
    fn parts(bytes: &[u8]) -> Vec<u8> {
        let starts = bytes.windows(5).filter(|five| five[..4] == START);
        starts.map(|five| five[4] & 0x1F).collect()
    }

    #[test]
    fn each_picture_comes_out_at_once_and_whole_ones_when_asked_for() {
        for size in Size::ALL {
            let (sender, done) = channel();
            let encoder = Encoder::new(size, 4_000_000, move |encoded| {
                let _ = sender.send(encoded);
            });
            let encoder = encoder.unwrap();
            let mut all = Vec::new();
            for number in 0..40 {
                let picture = picture(size, number);
                let start = Instant::now();
                encoder.encode(&picture, number == 20).unwrap();
                let encoded = done
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                if number % 10 == 5 {
                    println!(
                        "{size:?}: {} bytes, {:?}",
                        encoded.bytes.len(),
                        start.elapsed()
                    );
                }
                assert_eq!(encoded.whole, number % 20 == 0, "{number}");
                let parts = parts(&encoded.bytes);
                assert_eq!(parts.starts_with(&[7, 8]), encoded.whole, "{parts:?}");
                assert_eq!(parts.contains(&5), encoded.whole, "{parts:?}");
                if number < 25 {
                    let picture = Picture {
                        number: number as u32,
                        size,
                        encoded,
                    };
                    let length = HEADER + picture.encoded.bytes.len();
                    all.extend((length as u32).to_le_bytes());
                    all.extend(picture.header());
                    all.extend(picture.encoded.bytes);
                }
            }
            // another shape
            encoder
                .encode(
                    &picture(
                        Size {
                            width: 640,
                            height: 480,
                        },
                        0,
                    ),
                    false,
                )
                .unwrap();
            done.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            encoder.set_rate(1_000_000).unwrap();
            // for the test of the decoder on Windows, in `media/windows/testdata`
            if let Some(folder) = std::env::var_os("PERRY_TEST_VIDEO") {
                let name = format!("{}.pictures", size.height);
                std::fs::write(std::path::Path::new(&folder).join(name), all).unwrap();
            }
        }
    }
}
