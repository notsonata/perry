//! Makes pictures of H.264, with the hardware of the Mac if it can.
//!
//! The bytes come from another device. So they are taken apart here first: only what a picture
//! needs goes on to the system, and only if it has the size that was announced.

use std::{
    ptr::{NonNull, null, null_mut},
    sync::{Arc, Mutex, PoisonError},
};

use block2::RcBlock;
use camera_stream::{MOST_BYTES, Picture, RATE, Size};
use objc2_core_foundation::{CFBoolean, CFRetained};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets, CMVideoFormatDescriptionGetDimensions,
    kCMBlockBufferAssureMemoryNowFlag, kCMTimeInvalid,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionSession, VTSessionSetProperty,
    kVTDecompressionPropertyKey_RealTime,
};

use super::{encoder::check, fit::Form};

/// more than encoders make of one picture
const MOST_PARTS: usize = 256;
const MOST_SETS: usize = 8;

/// the kinds of the parts, by ITU-T H.264, table 7-1
const SLICE: u8 = 1;
const WHOLE_SLICE: u8 = 5;
const ADDITION: u8 = 6;
const SEQUENCE: u8 = 7;
const PICTURE: u8 = 8;
const DELIMITER: u8 = 9;
const FILLER: u8 = 12;

/// what a picture consists of
#[derive(Debug, Default, PartialEq)]
struct Parts<'a> {
    /// how to read it: the one for all pictures, then those for each
    sets: Vec<&'a [u8]>,
    slices: Vec<&'a [u8]>,
    /// it can be shown without the ones before
    is_whole: bool,
}

/// `None` if there is no further start code: where it begins and ends
fn start_code(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
    let at = from
        + bytes[from..]
            .windows(3)
            .position(|three| three == [0, 0, 1])?;
    Some((at, at + 3))
}

/// what is between the start codes
fn split(bytes: &[u8]) -> Result<Vec<&[u8]>, String> {
    let broken = || "it is no H.264".to_owned();
    if bytes.len() > MOST_BYTES {
        return Err("it is too large".to_owned());
    }
    let (first, mut from) = start_code(bytes, 0).ok_or_else(broken)?;
    if bytes[..first].iter().any(|byte| *byte != 0) {
        return Err(broken());
    }
    let mut parts = Vec::new();
    loop {
        let next = start_code(bytes, from);
        let part = &bytes[from..next.map_or(bytes.len(), |(start, _)| start)];
        // Zeros may follow a part, and belong to the start code after it. None ends with one.
        let end = part.iter().rposition(|byte| *byte != 0);
        // one byte says what it is
        let end = end.filter(|end| *end > 0).ok_or_else(broken)?;
        if parts.len() == MOST_PARTS {
            return Err("it has too many parts".to_owned());
        }
        parts.push(&part[..=end]);
        match next {
            Some((_, after)) => from = after,
            None => return Ok(parts),
        }
    }
}

impl<'a> Parts<'a> {
    fn of(bytes: &'a [u8]) -> Result<Self, String> {
        let mut this = Self::default();
        let mut sequences = Vec::new();
        for part in split(bytes)? {
            match part[0] & 0x1F {
                // this bit is never set
                _ if part[0] & 0x80 != 0 => return Err("it is no H.264".to_owned()),
                kind @ (SLICE | WHOLE_SLICE) => {
                    let is_whole = kind == WHOLE_SLICE;
                    if !this.slices.is_empty() && this.is_whole != is_whole {
                        return Err("it is only whole in part".to_owned());
                    }
                    this.is_whole = is_whole;
                    this.slices.push(part);
                }
                SEQUENCE => sequences.push(part),
                PICTURE => this.sets.push(part),
                // not needed to show it
                ADDITION | DELIMITER | FILLER => {}
                kind => return Err(format!("it has a part of the kind {kind}")),
            }
        }
        if this.slices.is_empty() {
            return Err("there is no picture in it".to_owned());
        }
        let count = this.sets.len();
        match (sequences.len(), count) {
            (0, 0) => {}
            (1, 1..MOST_SETS) => this.sets.insert(0, sequences[0]),
            _ => return Err("it does not say how to read it".to_owned()),
        }
        Ok(this)
    }
}

/// in the callback of the decoder, on whatever thread that is
struct Shown(CFRetained<CVPixelBuffer>);

// SAFETY: a picture is counted and used on any thread, and nobody writes into this one
unsafe impl Send for Shown {}

struct Decoder {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    sets: Vec<Vec<u8>>,
    size: Size,
    /// of the next picture
    number: i64,
}

fn format(sets: &[&[u8]], size: Size) -> Result<CFRetained<CMFormatDescription>, String> {
    const FAILED: &str = "it cannot be read";
    let mut starts: Vec<_> = sets.iter().map(|set| NonNull::from(*set).cast()).collect();
    let mut lengths: Vec<_> = sets.iter().map(|set| set.len()).collect();
    let (Some(first), Some(length)) = (starts.first_mut(), lengths.first_mut()) else {
        return Err(FAILED.to_owned());
    };
    let mut format = null();
    // SAFETY: both lists have as many entries, and each set as many bytes; what is made belongs to
    // us
    let format = unsafe {
        let status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
            None,
            sets.len(),
            NonNull::from(first),
            NonNull::from(length),
            4,
            NonNull::from(&mut format),
        );
        check(FAILED, status)?;
        CFRetained::from_raw(NonNull::new(format.cast_mut()).ok_or(FAILED)?)
    };
    // SAFETY: it is one of a video
    let is = unsafe { CMVideoFormatDescriptionGetDimensions(&format) };
    if (is.width, is.height) != (size.width as i32, size.height as i32) {
        return Err(format!("it has {} x {} pixels", is.width, is.height));
    }
    Ok(format)
}

impl Decoder {
    fn new(sets: &[&[u8]], size: Size) -> Result<Self, String> {
        const FAILED: &str = "the Mac cannot decode video";
        let format = format(sets, size)?;
        let nv12 = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        let form = Form::new(size.width as i32, size.height as i32, nv12)?;
        let mut session = null_mut();
        // SAFETY: everything outlives the call, and what is made belongs to us
        let session = unsafe {
            let status = VTDecompressionSession::create(
                None,
                &format,
                None,
                form.attributes().as_deref(),
                null(),
                NonNull::from(&mut session),
            );
            check(FAILED, status)?;
            CFRetained::from_raw(NonNull::new(session).ok_or(FAILED)?)
        };
        let this = Self {
            session,
            format,
            sets: sets.iter().map(|set| set.to_vec()).collect(),
            size,
            number: 0,
        };
        let yes = CFBoolean::new(true);
        // SAFETY: a session, and a text of the system
        let status = unsafe {
            let key = kVTDecompressionPropertyKey_RealTime;
            VTSessionSetProperty(&this.session, key, Some(yes.as_ref()))
        };
        if status != 0 {
            log::warn!("the decoder does not hurry ({status})");
        }
        Ok(this)
    }

    /// what the decoder is given: each part after its length
    fn sample(&mut self, slices: &[&[u8]]) -> Result<CFRetained<CMSampleBuffer>, String> {
        const FAILED: &str = "it cannot be passed to the decoder";
        let mut bytes = Vec::with_capacity(slices.iter().map(|slice| slice.len() + 4).sum());
        for slice in slices {
            let length = u32::try_from(slice.len()).map_err(|_| FAILED)?;
            bytes.extend(length.to_be_bytes());
            bytes.extend(*slice);
        }
        let mut timing = CMSampleTimingInfo {
            // SAFETY: both are values of the system
            duration: unsafe { kCMTimeInvalid },
            // SAFETY: a plain call
            presentationTimeStamp: unsafe { CMTime::new(self.number, RATE as i32) },
            // SAFETY: as above
            decodeTimeStamp: unsafe { kCMTimeInvalid },
        };
        self.number += 1;
        let (mut block, mut sample) = (null_mut(), null_mut());
        let length = bytes.len();
        // SAFETY: The block gets memory of its own with room for the bytes, which are copied. All
        // that is made is written to variables of ours, and belongs to us.
        unsafe {
            let status = CMBlockBuffer::create_with_memory_block(
                None,
                null_mut(),
                length,
                None,
                null(),
                0,
                length,
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut block),
            );
            check(FAILED, status)?;
            let block = CFRetained::from_raw(NonNull::new(block).ok_or(FAILED)?);
            let from = NonNull::from(&mut bytes[..]).cast();
            let status = CMBlockBuffer::replace_data_bytes(from, &block, 0, length);
            check(FAILED, status)?;
            let status = CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(&self.format),
                1,
                1,
                &raw mut timing,
                1,
                &length,
                NonNull::from(&mut sample),
            );
            check(FAILED, status)?;
            Ok(CFRetained::from_raw(NonNull::new(sample).ok_or(FAILED)?))
        }
    }

    fn decode(&mut self, slices: &[&[u8]]) -> Result<CFRetained<CVPixelBuffer>, String> {
        const FAILED: &str = "it cannot be decoded";
        let sample = self.sample(slices)?;
        let shown = Arc::new(Mutex::new(Err(FAILED.to_owned())));
        let to = shown.clone();
        let done = RcBlock::new(
            move |status, _: VTDecodeInfoFlags, picture: *mut CVImageBuffer, _, _| {
                // SAFETY: it is there during the call, and is kept
                let picture =
                    NonNull::new(picture).map(|p| Shown(unsafe { CFRetained::retain(p) }));
                let picture = check(FAILED, status).and_then(|()| picture.ok_or(FAILED.to_owned()));
                *to.lock().unwrap_or_else(PoisonError::into_inner) = picture;
            },
        );
        // SAFETY: everything outlives the call, which returns when the picture is done
        let status = unsafe {
            self.session.decode_frame_with_output_handler(
                &sample,
                VTDecodeFrameFlags(0),
                null_mut(),
                RcBlock::as_ptr(&done),
            )
        };
        check(FAILED, status)?;
        let mut shown = shown.lock().unwrap_or_else(PoisonError::into_inner);
        let Shown(picture) = std::mem::replace(&mut *shown, Err(String::new()))?;
        let is = (
            CVPixelBufferGetWidth(&picture),
            CVPixelBufferGetHeight(&picture),
        );
        if is != (self.size.width as usize, self.size.height as usize) {
            return Err(format!("it became {} x {} pixels", is.0, is.1));
        }
        Ok(picture)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: plain calls
        unsafe {
            self.session.wait_for_asynchronous_frames();
            self.session.invalidate();
        }
    }
}

/// a decoder while there is something to decode
#[derive(Default)]
pub struct Decoding(Option<Decoder>);

impl Decoding {
    /// After an error only a whole picture helps.
    pub fn picture(&mut self, picture: &Picture) -> Result<CFRetained<CVPixelBuffer>, String> {
        let shown = self.decode(picture);
        if shown.is_err() {
            self.0 = None;
        }
        shown
    }

    fn decode(&mut self, picture: &Picture) -> Result<CFRetained<CVPixelBuffer>, String> {
        let parts = Parts::of(&picture.encoded.bytes)?;
        let is_same = |decoder: &Decoder| {
            decoder.size == picture.size && (parts.sets.is_empty() || decoder.sets == parts.sets)
        };
        let decoder = match &mut self.0 {
            Some(decoder) if is_same(decoder) => decoder,
            _ if !parts.is_whole => return Err("those before are not known".to_owned()),
            decoder => decoder.insert(Decoder::new(&parts.sets, picture.size)?),
        };
        decoder.decode(&parts.slices)
    }
}

#[cfg(test)]
pub mod tests {
    use std::{
        sync::mpsc::channel,
        time::{Duration, Instant},
    };

    use camera_stream::Encoded;
    use objc2_core_video::{
        CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
        CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress,
    };

    use super::*;
    use crate::media::macos::encoder::Encoder;

    /// calls `line` with each line of NV12: which plane, which line, and its bytes
    fn lines(picture: &CVPixelBuffer, mut line: impl FnMut(usize, usize, &mut [u8])) {
        // SAFETY: the memory is used while it is locked, within its lines
        unsafe {
            CVPixelBufferLockBaseAddress(picture, CVPixelBufferLockFlags(0));
            let (width, height) = (
                CVPixelBufferGetWidth(picture),
                CVPixelBufferGetHeight(picture),
            );
            for plane in 0..2 {
                let first = CVPixelBufferGetBaseAddressOfPlane(picture, plane).cast::<u8>();
                let pitch = CVPixelBufferGetBytesPerRowOfPlane(picture, plane);
                for y in 0..height / (plane + 1) {
                    let bytes = std::slice::from_raw_parts_mut(first.add(y * pitch), width);
                    line(plane, y, bytes);
                }
            }
            CVPixelBufferUnlockBaseAddress(picture, CVPixelBufferLockFlags(0));
        }
    }

    /// one colour: brightness, blue and red
    pub fn painted(width: usize, height: usize, colour: [u8; 3]) -> CFRetained<CVPixelBuffer> {
        let mut picture = null_mut();
        let kind = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        // SAFETY: what is made belongs to us
        let picture = unsafe {
            let to = NonNull::from(&mut picture);
            assert_eq!(CVPixelBufferCreate(None, width, height, kind, None, to), 0);
            CFRetained::from_raw(NonNull::new(picture).unwrap())
        };
        lines(&picture, |plane, _, bytes| {
            for (x, byte) in bytes.iter_mut().enumerate() {
                *byte = colour[plane * (1 + x % 2)];
            }
        });
        picture
    }

    fn is_painted(picture: &CVPixelBuffer, size: Size, colour: [u8; 3]) -> bool {
        let is = (
            CVPixelBufferGetWidth(picture),
            CVPixelBufferGetHeight(picture),
        );
        let mut is_same = is == (size.width as usize, size.height as usize);
        lines(picture, |plane, _, bytes| {
            let near = |(x, byte): (usize, &u8)| byte.abs_diff(colour[plane * (1 + x % 2)]) < 6;
            is_same &= bytes.iter().enumerate().all(near);
        });
        is_same
    }

    /// what comes out of the encoder for these colours; the first is whole, and those in `whole`
    fn film(size: Size, colours: &[[u8; 3]], whole: &[usize]) -> Vec<Picture> {
        let (sender, done) = channel();
        let encoder = Encoder::new(size, 4_000_000, move |encoded| {
            let _ = sender.send(encoded);
        });
        let encoder = encoder.unwrap();
        let encode = |(number, colour): (usize, &[u8; 3])| {
            let picture = painted(size.width as usize, size.height as usize, *colour);
            encoder.encode(&picture, whole.contains(&number)).unwrap();
            Picture {
                number: number as u32,
                size,
                encoded: done.recv_timeout(Duration::from_secs(5)).unwrap(),
            }
        };
        colours.iter().enumerate().map(encode).collect()
    }

    const COLOURS: [[u8; 3]; 6] = [
        [40, 128, 128],
        [200, 128, 128],
        [63, 102, 240],
        [173, 42, 26],
        [32, 240, 118],
        [120, 90, 160],
    ];

    #[test]
    fn what_was_encoded_comes_out_again() {
        let mut decoding = Decoding::default();
        // also after one of the other size, and back
        for size in [Size::ALL[0], Size::ALL[1], Size::ALL[0]] {
            let film = film(size, &COLOURS, &[]);
            assert!(film[0].encoded.whole && !film[1].encoded.whole);
            for (picture, colour) in film.iter().zip(COLOURS) {
                let start = Instant::now();
                let shown = decoding.picture(picture).unwrap();
                println!("{size:?}: {:?}", start.elapsed());
                assert!(is_painted(&shown, size, colour), "{size:?} {colour:?}");
            }
        }
    }

    #[test]
    fn a_whole_picture_helps_after_a_lost_one() {
        let size = Size::ALL[0];
        let film = film(size, &COLOURS, &[4]);
        let mut decoding = Decoding::default();
        // it cannot begin in the middle
        decoding.picture(&film[1]).err().unwrap();
        decoding.picture(&film[0]).unwrap();
        let mut broken = film[1].clone();
        broken.encoded.bytes.truncate(4);
        decoding.picture(&broken).err().unwrap();
        decoding.picture(&film[2]).err().unwrap();
        decoding.picture(&film[3]).err().unwrap();
        for number in [4, 5] {
            let shown = decoding.picture(&film[number]).unwrap();
            assert!(is_painted(&shown, size, COLOURS[number]), "{number}");
        }
    }

    #[test]
    fn a_picture_of_another_size_than_announced_is_refused() {
        let [small, large] = Size::ALL;
        let mut picture = film(small, &COLOURS[..1], &[]).remove(0);
        picture.size = large;
        let error = Decoding::default().picture(&picture).err().unwrap();
        assert_eq!(error, "it has 1280 x 720 pixels");
    }

    /// the same each time
    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 as usize
        }
    }

    #[test]
    fn what_is_not_a_picture_is_an_error() {
        let size = Size::ALL[0];
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let mut random = |length| (0..length).map(|_| dice.next() as u8).collect::<Vec<u8>>();
        let after = |start: &[u8], rest: Vec<u8>| [start, &rest].concat();
        for bytes in [
            vec![],
            vec![0; 5000],
            vec![7; 5000],
            random(5000),
            vec![0, 0, 1],
            vec![0, 0, 0, 1, 0x65],
            vec![0, 0, 0, 1, 0x65, 1, 2, 3],
            // sets that are none
            after(&[0, 0, 1, 0x67], random(40)),
            [
                after(&[0, 0, 1, 0x67], random(40)),
                after(&[0, 0, 1, 0x68], random(9)),
                after(&[0, 0, 1, 0x65], random(900)),
            ]
            .concat(),
            [0, 0, 1, 0x65, 1].repeat(MOST_PARTS + 1),
            vec![0; MOST_BYTES + 1],
        ] {
            let length = bytes.len();
            let encoded = Encoded { bytes, whole: true };
            let picture = Picture {
                number: 0,
                size,
                encoded,
            };
            let shown = Decoding::default().picture(&picture);
            assert!(shown.is_err(), "{length} bytes");
        }
    }

    /// Whatever arrives, there is a picture of the right size or an error.
    #[test]
    fn damaged_pictures_do_no_harm() {
        let size = Size::ALL[0];
        let film = film(size, &COLOURS, &[]);
        let mut dice = Dice(0xD1B5_4A32_D192_ED03);
        let mut errors = 0;
        for round in 0..300 {
            let mut decoding = Decoding::default();
            for (number, picture) in film.iter().take(3).enumerate() {
                let mut picture = picture.clone();
                let bytes = &mut picture.encoded.bytes;
                match round % 3 {
                    0 if number == 1 => bytes.truncate(dice.next() % bytes.len()),
                    1 => {
                        let at = dice.next() % bytes.len();
                        bytes[at] = dice.next() as u8;
                    }
                    2 if number == 0 => {
                        // in how to read it
                        let at = 4 + dice.next() % 40;
                        bytes[at] ^= 1 << (dice.next() % 8);
                    }
                    _ => {}
                }
                match decoding.picture(&picture) {
                    Ok(shown) => {
                        assert_eq!(CVPixelBufferGetWidth(&shown), 1280);
                        assert_eq!(CVPixelBufferGetHeight(&shown), 720);
                    }
                    Err(_) => errors += 1,
                }
            }
        }
        println!("{errors} errors");
        assert!(errors > 50);
    }

    #[test]
    fn only_what_a_picture_needs_goes_on() {
        let bytes = [
            &[0, 0, 0, 1, 9, 16][..],
            &[0, 0, 0, 1, 0x67, 1, 2, 0, 0],
            &[0, 0, 1, 0x68, 3],
            &[0, 0, 0, 1, 6, 5, 5],
            &[0, 0, 1, 0x65, 4, 0, 3],
            &[0, 0, 1, 0x65, 5, 0, 0, 0],
        ]
        .concat();
        let parts = Parts::of(&bytes).unwrap();
        assert!(parts.is_whole);
        assert_eq!(parts.sets, [&[0x67, 1, 2][..], &[0x68, 3]]);
        assert_eq!(parts.slices, [&[0x65, 4, 0, 3][..], &[0x65, 5]]);
        for wrong in [
            // the forbidden bit, a kind that is not used, two of a kind, one of two missing, both
            // kinds of slices, something before the first
            &[0, 0, 1, 0xE5, 4][..],
            &[0, 0, 1, 0x62, 4],
            &[
                0, 0, 1, 0x67, 4, 0, 0, 1, 0x67, 4, 0, 0, 1, 0x68, 4, 0, 0, 1, 0x65, 4,
            ],
            &[0, 0, 1, 0x67, 4, 0, 0, 1, 0x65, 4],
            &[0, 0, 1, 0x65, 4, 0, 0, 1, 0x61, 4],
            &[5, 0, 0, 1, 0x65, 4],
            &[0, 0, 1, 0, 0, 1, 0x65, 4],
        ] {
            assert!(Parts::of(wrong).is_err(), "{wrong:?}");
        }
    }
}
