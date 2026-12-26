//! Windows keeps images as bitmaps ("DIB"). Between the devices, they are PNG.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageFormat, Limits, codecs::bmp::BmpDecoder};

/// in each direction; what comes from another device or program is not trusted
const MAX_SIDE: u32 = 32_768;
/// in bytes, for the image that is made of it
const MAX_MEMORY: u64 = 1 << 30;
/// of a bitmap in a file, which the clipboard leaves out
const FILE_HEADER: usize = 14;

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_MEMORY);
    limits
}

/// where the pixels begin
fn pixels(bitmap: &[u8]) -> Option<usize> {
    const HEADER: usize = 40;
    const BITFIELDS: usize = 3;

    let number = |at: usize| {
        let four = bitmap.get(at..at + 4)?;
        Some(u32::from_le_bytes(four.try_into().ok()?) as usize)
    };
    let header = number(0)?;
    if header < HEADER {
        // from before Windows 3
        return None;
    }
    let bits = usize::from(u16::from_le_bytes(bitmap.get(14..16)?.try_into().ok()?));
    let (masks, compression) = (12, number(16)?);
    // also where there is no need for them
    let colours = match number(32)? {
        0 if bits <= 8 => 1 << bits,
        used => used,
    };
    let start = header.checked_add(colours.checked_mul(4)?)?;
    if compression != BITFIELDS {
        return Some(start);
    }
    if header == HEADER {
        return Some(start + masks);
    }
    // The larger headers have the masks in them. Some programs, and Windows itself, still write
    // them once more after that, which only the size tells.
    let (width, height) = (number(4)?, (number(8)? as i32).unsigned_abs() as usize);
    let row = width.checked_mul(bits)?.div_ceil(32) * 4;
    let all = row.checked_mul(height)?.checked_add(start + masks)?;
    Some(start + if bitmap.len() >= all { masks } else { 0 })
}

/// from a `CF_DIBV5` or `CF_DIB`
pub fn to_png(bitmap: &[u8]) -> Option<Vec<u8>> {
    // as in a file, which says where the pixels are
    let mut file = b"BM".to_vec();
    file.extend([0; 8]);
    let pixels = FILE_HEADER + pixels(bitmap)?;
    file.extend(u32::try_from(pixels).ok()?.to_le_bytes());
    file.extend(bitmap);
    let mut decoder = BmpDecoder::new(Cursor::new(file)).ok()?;
    decoder.set_limits(limits()).ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let DynamicImage::ImageRgba8(image) = &mut image {
        // many programs leave the transparency at 0 and mean the opposite
        if image.pixels().all(|pixel| pixel.0[3] == 0) {
            image.pixels_mut().for_each(|pixel| pixel.0[3] = 255);
        }
    }
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// a `CF_DIBV5`, from which Windows makes the older formats by itself
pub fn from_png(png: &[u8]) -> Option<Vec<u8>> {
    const HEADER: u32 = 124;
    const BITFIELDS: u32 = 3;
    const SRGB: u32 = 0x7352_4742;
    const FOR_IMAGES: u32 = 4;

    let mut reader = image::ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
    reader.limits(limits());
    let image = reader.decode().ok()?.into_rgba8();
    let (width, height) = image.dimensions();
    let pixels = image.as_raw().len();
    let mut bitmap = Vec::with_capacity(HEADER as usize + pixels);
    bitmap.extend(HEADER.to_le_bytes());
    // within `MAX_SIDE`; a positive height says that the last row comes first
    bitmap.extend(width.to_le_bytes());
    bitmap.extend(height.to_le_bytes());
    bitmap.extend(1_u16.to_le_bytes());
    bitmap.extend(32_u16.to_le_bytes());
    bitmap.extend(BITFIELDS.to_le_bytes());
    bitmap.extend(u32::try_from(pixels).ok()?.to_le_bytes());
    // resolution and colours of a palette
    bitmap.extend([0; 16]);
    for mask in [0x00FF_0000_u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
        bitmap.extend(mask.to_le_bytes());
    }
    bitmap.extend(SRGB.to_le_bytes());
    // colours that are only for other colour spaces
    bitmap.extend([0; 48]);
    bitmap.extend(FOR_IMAGES.to_le_bytes());
    bitmap.extend([0; 12]);
    debug_assert_eq!(bitmap.len(), HEADER as usize);
    for row in image.rows().rev() {
        for pixel in row {
            let [red, green, blue, alpha] = pixel.0;
            bitmap.extend([blue, green, red, alpha]);
        }
    }
    Some(bitmap)
}

#[cfg(test)]
pub mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    pub fn png(image: &RgbaImage) -> Vec<u8> {
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        png.into_inner()
    }

    pub fn shown(png: &[u8]) -> RgbaImage {
        let image = image::load_from_memory_with_format(png, ImageFormat::Png);
        image.unwrap().into_rgba8()
    }

    pub fn sample() -> RgbaImage {
        RgbaImage::from_fn(5, 3, |x, y| {
            Rgba([x as u8 * 50, y as u8 * 100, 7, 255 - x as u8])
        })
    }

    #[test]
    fn there_and_back() {
        let image = sample();
        let bitmap = from_png(&png(&image)).unwrap();
        assert_eq!(bitmap.len(), 124 + 5 * 3 * 4);
        // the first pixel of the last row
        assert_eq!(bitmap[124..128], [7, 200, 0, 255]);
        assert_eq!(shown(&to_png(&bitmap).unwrap()), image);
    }

    #[test]
    fn bitmaps_of_other_programs() {
        // 24 bits per pixel, rows filled up to four bytes
        let mut bitmap = vec![40, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 24, 0];
        bitmap.extend([0; 24]);
        bitmap.extend([1, 2, 3, 0, 4, 5, 6, 0]);
        let image = shown(&to_png(&bitmap).unwrap());
        assert_eq!(image.get_pixel(0, 0).0, [6, 5, 4, 255]);
        assert_eq!(image.get_pixel(0, 1).0, [3, 2, 1, 255]);

        // the masks once more after the header that has them already
        let mut bitmap = from_png(&png(&sample())).unwrap();
        let masks = bitmap[40..52].to_vec();
        bitmap.splice(124..124, masks);
        assert_eq!(shown(&to_png(&bitmap).unwrap()), sample());
        // and the older header, which has none
        bitmap.drain(40..124);
        bitmap[0] = 40;
        let image = shown(&to_png(&bitmap).unwrap());
        assert_eq!(image.get_pixel(1, 2).0, [50, 200, 7, 255]);

        // 16 colours
        let mut bitmap = vec![40, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 4, 0];
        bitmap.extend([0; 24]);
        bitmap.extend((0..16).flat_map(|i| [i, 0, 100, 0]));
        bitmap.extend([0x5A, 0, 0, 0]);
        let image = shown(&to_png(&bitmap).unwrap());
        assert_eq!(image.get_pixel(0, 0).0, [100, 0, 5, 255]);
        assert_eq!(image.get_pixel(1, 0).0, [100, 0, 10, 255]);

        // a transparency that is not meant
        let mut nothing = sample();
        nothing.pixels_mut().for_each(|pixel| pixel.0[3] = 0);
        let image = shown(&to_png(&from_png(&png(&nothing)).unwrap()).unwrap());
        assert!(image.pixels().all(|pixel| pixel.0[3] == 255));

        for broken in [&[][..], &[0; 200], &bitmap[..45]] {
            assert!(to_png(broken).is_none());
        }
        assert!(from_png(b"no image").is_none());
    }
}
