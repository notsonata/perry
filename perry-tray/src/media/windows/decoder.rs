//! Makes pictures of H.264, with what comes with Windows.

use std::{mem::ManuallyDrop, ptr::null_mut, slice};

use camera_stream::{Encoded, RATE, Size};
use windows::Win32::{
    Media::MediaFoundation::{
        CLSID_MSH264DecoderMFT, IMFMediaType, IMFSample, IMFTransform, MF_E_NOTACCEPTING,
        MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
        MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
        MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MFMediaType_Video,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_NV12,
        MFVideoInterlace_Progressive,
    },
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
};
use windows_core::{Error, HRESULT, Result};

use super::foundation;

/// in units of 100 ns
const DURATION: i64 = 10_000_000 / RATE as i64;
const INVALID: HRESULT = HRESULT(0x8007_000D_u32 as i32);

/// where the picture is in what the decoder gives, which may be larger
#[derive(Clone, Copy, Debug)]
struct Place {
    /// from one line to the next
    pitch: usize,
    /// lines before those with the colours
    lines: usize,
    left: usize,
    top: usize,
}

pub struct Decoder {
    transform: IMFTransform,
    size: Size,
    place: Place,
    /// how much room it needs for a picture
    room: u32,
    number: i64,
}

fn both(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

impl Decoder {
    /// COM and Media Foundation have to be started on this thread.
    pub fn new(size: Size) -> Result<Self> {
        // SAFETY: plain calls with values that outlive them
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            // one goes in, one comes out
            transform.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)?;
            let kind = foundation::kind()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            kind.SetUINT64(&MF_MT_FRAME_SIZE, both(size.width, size.height))?;
            kind.SetUINT64(&MF_MT_FRAME_RATE, both(RATE, 1))?;
            let progressive = MFVideoInterlace_Progressive.0 as u32;
            kind.SetUINT32(&MF_MT_INTERLACE_MODE, progressive)?;
            transform.SetInputType(0, &kind, 0)?;
            let (place, room) = choose_output(&transform, size)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                size,
                place,
                room,
                number: 0,
            })
        }
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// Adds the last picture that comes of it to `to` as NV12. Returns whether there is one.
    pub fn decode(&mut self, encoded: &Encoded, to: &mut Vec<u8>) -> Result<bool> {
        let input = self.input(&encoded.bytes)?;
        let before = to.len();
        let mut is_there = false;
        // SAFETY: a plain call
        let mut taken = unsafe { self.transform.ProcessInput(0, &input, 0) };
        if taken.as_ref().is_err_and(|e| e.code() == MF_E_NOTACCEPTING) {
            is_there |= self.output(to, before)?;
            // SAFETY: as above
            taken = unsafe { self.transform.ProcessInput(0, &input, 0) };
        }
        taken?;
        Ok(self.output(to, before)? || is_there)
    }

    fn input(&mut self, bytes: &[u8]) -> Result<IMFSample> {
        let length = u32::try_from(bytes.len()).map_err(|_| Error::from(INVALID))?;
        let buffer = foundation::buffer(length)?;
        let sample = foundation::sample()?;
        let mut start = null_mut();
        // SAFETY: there is room for as many, and it is used while it is locked
        unsafe {
            buffer.Lock(&mut start, None, None)?;
            start.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.number * DURATION)?;
            sample.SetSampleDuration(DURATION)?;
        }
        self.number += 1;
        Ok(sample)
    }

    /// everything that is ready, of which the last one counts
    fn output(&mut self, to: &mut Vec<u8>, before: usize) -> Result<bool> {
        let mut is_there = false;
        // it cannot change that often
        for _ in 0..32 {
            // A new one each time: it does not write to one that it has filled before.
            let shown = foundation::sample()?;
            // SAFETY: a plain call
            unsafe { shown.AddBuffer(&foundation::buffer(self.room)?) }?;
            let mut output = [MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(Some(shown.clone())),
                ..Default::default()
            }];
            let mut status = 0;
            // SAFETY: both are writable, and what is in the first is released once
            let done = unsafe {
                let done = self.transform.ProcessOutput(0, &mut output, &mut status);
                let [output] = &mut output;
                ManuallyDrop::drop(&mut output.pSample);
                ManuallyDrop::drop(&mut output.pEvents);
                done
            };
            match done {
                Ok(()) => {
                    to.truncate(before);
                    self.copy(&shown, to)?;
                    is_there = true;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(is_there),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    (self.place, self.room) = choose_output(&self.transform, self.size)?;
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::from(INVALID))
    }

    fn copy(&self, shown: &IMFSample, to: &mut Vec<u8>) -> Result<()> {
        // SAFETY: it is used while it is locked
        unsafe {
            let buffer = shown.ConvertToContiguousBuffer()?;
            let (mut start, mut length) = (null_mut(), 0);
            buffer.Lock(&mut start, None, Some(&mut length))?;
            let from = slice::from_raw_parts(start.cast_const(), length as usize);
            let copied = crop(from, self.place, self.size, to);
            buffer.Unlock()?;
            copied.ok_or_else(|| Error::from(INVALID))
        }
    }
}

/// `None` if it is not all there
fn crop(from: &[u8], place: Place, size: Size, to: &mut Vec<u8>) -> Option<()> {
    let (width, height) = (size.width as usize, size.height as usize);
    to.reserve(size.nv12_bytes());
    let bright = (0..height).map(|y| place.top + y);
    let colours = (0..height / 2).map(|y| place.lines + place.top / 2 + y);
    for line in bright.chain(colours) {
        let start = line * place.pitch + place.left;
        to.extend_from_slice(from.get(start..start + width)?);
    }
    Some(())
}

/// NV12 of this size, and how much room it needs
fn choose_output(transform: &IMFTransform, size: Size) -> Result<(Place, u32)> {
    // SAFETY: plain calls with values that outlive them
    unsafe {
        let mut kinds = (0..).map(|i| transform.GetOutputAvailableType(0, i));
        let kind = loop {
            // ends with an error after the last one
            let kind = kinds.next().ok_or_else(Error::empty)??;
            if kind.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                break kind;
            }
        };
        transform.SetOutputType(0, &kind, 0)?;
        let place = place(&kind, size)?;
        let bytes = transform.GetOutputStreamInfo(0)?.cbSize;
        let needed = (place.pitch * place.lines * 3 / 2) as u32;
        Ok((place, bytes.max(needed)))
    }
}

fn place(kind: &IMFMediaType, size: Size) -> Result<Place> {
    let mut area = MFVideoArea::default();
    // SAFETY: a plain call
    let whole = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let (width, lines) = ((whole >> 32) as u32, whole as u32);
    // SAFETY: there is room for the area, which is plain data
    let is_part = unsafe {
        let bytes = slice::from_raw_parts_mut((&raw mut area).cast(), size_of::<MFVideoArea>());
        let mut length = 0;
        let got = kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, Some(&mut length));
        got.is_ok() && length as usize == size_of::<MFVideoArea>()
    };
    let (left, top, shown) = match is_part {
        true => {
            let shown = (area.Area.cx as u32, area.Area.cy as u32);
            (area.OffsetX.value, area.OffsetY.value, shown)
        }
        false => (0, 0, (width, lines)),
    };
    // SAFETY: a plain call
    let pitch = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.unwrap_or(width);
    let is_even = left % 2 == 0 && top % 2 == 0;
    if left < 0 || top < 0 || !is_even || shown.0 < size.width || shown.1 < size.height {
        return Err(Error::new(INVALID, "a picture of another size"));
    }
    if pitch > 1 << 14 || lines > 1 << 14 {
        return Err(Error::from(INVALID));
    }
    Ok(Place {
        pitch: pitch as usize,
        lines: lines as usize,
        left: left as usize,
        top: top as usize,
    })
}

#[cfg(test)]
pub mod tests {
    use std::time::Instant;

    use camera_stream::Picture;

    use super::*;
    use crate::media::windows::Com;

    /// Made by the test of the encoder of the Mac: a grey ramp with a bright square that moves by
    /// 8 to the right with each picture.
    pub fn pictures(size: Size) -> Vec<Picture> {
        let mut rest: &[u8] = match size.height {
            720 => include_bytes!("testdata/720.pictures"),
            _ => include_bytes!("testdata/1080.pictures"),
        };
        let mut pictures = Vec::new();
        while let Some((length, after)) = rest.split_first_chunk::<4>() {
            let (picture, after) = after.split_at(u32::from_le_bytes(*length) as usize);
            pictures.push(Picture::decode(picture.to_vec()).unwrap());
            rest = after;
        }
        pictures
    }

    /// whether it is the picture with this number
    pub fn is_picture(nv12: &[u8], size: Size, number: usize) -> bool {
        let (width, height) = (size.width as usize, size.height as usize);
        let is = |x: usize, y: usize, value: u8| nv12[y * width + x].abs_diff(value) < 8;
        let ramp = |x: usize| (40 + x * 100 / width) as u8;
        let left = number * 8;
        nv12.len() == size.nv12_bytes()
            && is(left + 50, 100, 220)
            && is(left + 130, 100, ramp(left + 130))
            && is(width - 10, height - 2, ramp(width - 10))
            && is(10, height - 2, ramp(10))
            && nv12[width * height..].iter().all(|c| c.abs_diff(128) < 8)
    }

    #[test]
    fn each_picture_comes_out_at_once() {
        let _com = Com::start().unwrap();
        let _started = foundation::Started::new().unwrap();
        for size in Size::ALL {
            let mut decoder = Decoder::new(size).unwrap();
            let pictures = pictures(size);
            assert_eq!(pictures.len(), 25);
            let start = Instant::now();
            for (number, picture) in pictures.iter().enumerate() {
                let mut shown = vec![1, 2, 3];
                assert!(
                    decoder.decode(&picture.encoded, &mut shown).unwrap(),
                    "{number}"
                );
                assert_eq!(shown[..3], [1, 2, 3]);
                assert!(is_picture(&shown[3..], size, number), "{number}");
            }
            println!("{size:?}: {:?} for each", start.elapsed() / 25);
            println!("{:?}", decoder.place);
        }
    }

    #[test]
    fn what_is_not_a_picture_does_no_harm() {
        let _com = Com::start().unwrap();
        let _started = foundation::Started::new().unwrap();
        let size = Size::ALL[0];
        let mut decoder = Decoder::new(size).unwrap();
        let mut shown = Vec::new();
        for bytes in [
            vec![],
            vec![7; 5000],
            vec![0; 5000],
            vec![0, 0, 0, 1, 0x65, 1, 2, 3],
        ] {
            let encoded = Encoded { bytes, whole: true };
            println!("{:?}", decoder.decode(&encoded, &mut shown));
        }
        // that of the other size
        for picture in pictures(Size::ALL[1]) {
            shown.clear();
            if let Ok(true) = decoder.decode(&picture.encoded, &mut shown) {
                assert_eq!(shown.len(), size.nv12_bytes());
            }
        }
    }
}
