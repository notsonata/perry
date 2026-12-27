//! Between the virtual camera and Perry, over a named pipe of the PC.
//!
//! The virtual camera connects while a program uses it, and says which size that program has
//! chosen. Then it gets pictures until either side closes the pipe. Integers are in little
//! endian:
//!
//! ```text
//! virtual camera: magic u32, version u32, width u32, height u32
//! Perry:          any number of: magic u32, width u32, height u32, the picture as NV12
//! ```
//!
//! Perry has the pipe, so the virtual camera only ever reads pictures of the size it asked for,
//! and nothing that is said here is trusted with more than that.

use crate::Size;

pub const PIPE: &str = r"\\.\pipe\perry-camera";
/// the class of the virtual camera
pub const CLASS: u128 = 0x01e10d67_13d3_4709_9209_8f19d148efab;
/// Of the virtual camera, which is installed separately, and of what is said here. Has to be
/// raised with every change of the crate `perry-camera`.
pub const VERSION: u32 = 1;

const ASK: u32 = u32::from_le_bytes(*b"PCa?");
const PICTURE: u32 = u32::from_le_bytes(*b"PCa!");

pub const REQUEST_BYTES: usize = 16;
pub const HEADER_BYTES: usize = 12;

/// what the virtual camera asks for
pub fn request(size: Size) -> [u8; REQUEST_BYTES] {
    let mut bytes = [0; REQUEST_BYTES];
    put(&mut bytes, [ASK, VERSION, size.width, size.height]);
    bytes
}

/// `None` if it is something else, or of another version
pub fn parse_request(bytes: &[u8; REQUEST_BYTES]) -> Option<Size> {
    match get(bytes) {
        [ASK, VERSION, width, height] => Size::find(width, height),
        _ => None,
    }
}

/// what comes before a picture
pub fn header(size: Size) -> [u8; HEADER_BYTES] {
    let mut bytes = [0; HEADER_BYTES];
    put(&mut bytes, [PICTURE, size.width, size.height]);
    bytes
}

fn put<const N: usize>(bytes: &mut [u8], values: [u32; N]) {
    for (bytes, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
}

fn get<const N: usize>(bytes: &[u8]) -> [u32; N] {
    let mut values = [0; N];
    for (value, bytes) in values.iter_mut().zip(bytes.as_chunks().0) {
        *value = u32::from_le_bytes(*bytes);
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_are_as_described() {
        let size = Size::ALL[0];
        let bytes = request(size);
        assert_eq!(&bytes[..4], b"PCa?");
        assert_eq!(bytes[4..], [1, 0, 0, 0, 0, 5, 0, 0, 0xD0, 2, 0, 0]);
        assert_eq!(parse_request(&bytes), Some(size));
        assert_eq!(&header(size)[..4], b"PCa!");
        assert_eq!(header(size)[4..], bytes[8..]);
    }

    #[test]
    fn only_known_sizes_of_this_version_are_taken() {
        let bytes = request(Size::ALL[1]);
        assert_eq!(parse_request(&bytes), Some(Size::ALL[1]));
        for at in 0..REQUEST_BYTES {
            let mut other = bytes;
            other[at] ^= 0x40;
            assert_eq!(parse_request(&other), None, "byte {at}");
        }
    }

    #[test]
    fn a_picture_has_a_byte_and_a_half_per_pixel() {
        assert_eq!(Size::ALL[0].nv12_bytes(), 1_382_400);
        assert_eq!(Size::ALL[1].nv12_bytes(), 3_110_400);
    }
}
