//! What is shown while there is no picture from the other device.

use camera_stream::Size;

/// how bright each pixel of the platypus is
const PLATYPUS: &[u8] = include_bytes!("platypus.gray");
const WIDTH: usize = 240;
const HEIGHT: usize = 132;

const BACKGROUND: u8 = 36;
const FIGURE: u8 = 120;
const NO_COLOUR: u8 = 128;

/// the platypus in the middle, as NV12
#[cfg_attr(not(windows), allow(dead_code))]
pub fn picture(size: Size) -> Vec<u8> {
    let (width, height) = (size.width as usize, size.height as usize);
    let mut picture = vec![BACKGROUND; width * height];
    picture.resize(size.nv12_bytes(), NO_COLOUR);
    let left = width.saturating_sub(WIDTH) / 2;
    let top = height.saturating_sub(HEIGHT) / 2;
    let lines = picture.chunks_exact_mut(width).skip(top);
    for (line, figure) in lines.zip(PLATYPUS.as_chunks::<WIDTH>().0) {
        for (pixel, figure) in line.iter_mut().skip(left).zip(figure) {
            let more = u16::from(FIGURE - BACKGROUND) * u16::from(*figure) / 255;
            *pixel = BACKGROUND + more as u8;
        }
    }
    picture
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_platypus_is_in_the_middle() {
        assert_eq!(PLATYPUS.len(), WIDTH * HEIGHT);
        for size in Size::ALL {
            let picture = picture(size);
            assert_eq!(picture.len(), size.nv12_bytes());
            let (width, height) = (size.width as usize, size.height as usize);
            let (pixels, colours) = picture.split_at(width * height);
            assert_eq!(pixels[0], BACKGROUND);
            assert_eq!(pixels[(height / 2) * width + width / 2], FIGURE);
            let brightest = pixels.iter().max();
            assert_eq!(brightest, Some(&FIGURE));
            assert!(colours.iter().all(|colour| *colour == NO_COLOUR));
        }
    }
}
