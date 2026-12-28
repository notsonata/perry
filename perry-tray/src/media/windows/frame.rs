//! A picture of the camera in the memory of the PC, and what is done to it before it is encoded:
//! turned upright, with the colours that are sent, and cut and scaled to a size.

use camera_stream::Size;

/// more is no camera
const MOST: usize = 1 << 14;

/// NV12 without gaps: a brightness for each pixel, then the two colours for each four of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// both are even
    pub width: usize,
    pub height: usize,
    pub nv12: Vec<u8>,
}

/// where the picture is in a piece of memory
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub width: usize,
    pub height: usize,
    pub left: usize,
    pub top: usize,
    /// From one line to the next. Below zero the last line comes first.
    pub pitch: isize,
    /// lines before those with the colours, which can be more than are shown
    pub lines: usize,
}

/// how the colours of a picture are to be read, if not in the way they are sent (BT.709, 16-235)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colours {
    /// from 0 to 255
    pub full: bool,
    /// BT.601, as in JPEG
    pub old: bool,
}

/// how far a picture has to be turned clockwise until it is upright
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Turn {
    #[default]
    None,
    Right,
    Half,
    Left,
}

impl Frame {
    /// `None` if it is not all there
    pub fn copy(from: &[u8], place: Place) -> Option<Self> {
        let Place {
            left,
            top,
            pitch,
            lines,
            ..
        } = place;
        // four pixels share their colours
        let (width, height) = (place.width & !1, place.height & !1);
        let (left, top) = (left & !1, top & !1);
        let step = pitch.unsigned_abs();
        let all = [width, height, step, lines, left, top];
        if width == 0 || height == 0 || all.iter().any(|n| *n > MOST) {
            return None;
        }
        if left + width > step || top + height > lines {
            return None;
        }
        let mut nv12 = Vec::with_capacity(width * height * 3 / 2);
        for (first, lines, top, height) in [
            (0, lines, top, height),
            (lines * step, lines / 2, top / 2, height / 2),
        ] {
            for line in top..top + height {
                let line = if pitch < 0 { lines - 1 - line } else { line };
                let start = first + line * step + left;
                nv12.extend_from_slice(from.get(start..start + width)?);
            }
        }
        Some(Self {
            width,
            height,
            nv12,
        })
    }

    pub fn turned(self, turn: Turn) -> Self {
        let (width, height) = match turn {
            Turn::None => return self,
            Turn::Half => (self.width, self.height),
            Turn::Right | Turn::Left => (self.height, self.width),
        };
        let mut nv12 = Vec::with_capacity(self.nv12.len());
        let (bright, colours) = self.nv12.split_at(self.width * self.height);
        turn_plane::<1>(bright, (self.width, self.height), turn, &mut nv12);
        let half = (self.width / 2, self.height / 2);
        turn_plane::<2>(colours, half, turn, &mut nv12);
        Self {
            width,
            height,
            nv12,
        }
    }

    /// Make the colours those that are sent.
    pub fn correct(&mut self, colours: Colours) {
        if colours == Colours::default() {
            return;
        }
        let matrix = Matrix::new(colours);
        let (bright, colours) = self.nv12.split_at_mut(self.width * self.height);
        let rows = bright.chunks_exact_mut(self.width * 2);
        for (rows, colours) in rows.zip(colours.chunks_exact_mut(self.width)) {
            let (upper, lower) = rows.split_at_mut(self.width);
            let pixels = upper.as_chunks_mut::<2>().0.iter_mut();
            let pixels = pixels.zip(lower.as_chunks_mut::<2>().0);
            for ((upper, lower), pair) in pixels.zip(colours.as_chunks_mut::<2>().0) {
                let more = matrix.colours(pair);
                for value in upper.iter_mut().chain(lower) {
                    *value = matrix.brightness(*value, more);
                }
            }
        }
    }

    /// The middle of it in this size and shape, without stretching it. `to` has room for just
    /// that.
    pub fn fit(&self, size: Size, to: &mut [u8]) {
        let (width, height) = (size.width as usize, size.height as usize);
        if (self.width, self.height) == (width, height) {
            to.copy_from_slice(&self.nv12);
            return;
        }
        // what is used of it
        let (wide, high) = match self.width * height > width * self.height {
            true => (self.height * width / height, self.height),
            false => (self.width, self.width * height / width),
        };
        let (bright, colours) = self.nv12.split_at(self.width * self.height);
        let (to_bright, to_colours) = to.split_at_mut(width * height);
        let across = Step::all(self.width, wide, width);
        let down = Step::all(self.height, high, height);
        scale::<1>(bright, self.width, &across, &down, to_bright);
        let across = Step::all(self.width / 2, wide / 2, width / 2);
        let down = Step::all(self.height / 2, high / 2, height / 2);
        scale::<2>(colours, self.width, &across, &down, to_colours);
    }
}

/// `N` bytes belong together
fn turn_plane<const N: usize>(
    from: &[u8],
    (width, height): (usize, usize),
    turn: Turn,
    to: &mut Vec<u8>,
) {
    let from = from.as_chunks::<N>().0;
    let mut add = |x: usize, y: usize| to.extend(from[y * width + x]);
    match turn {
        Turn::None => (0..height).for_each(|y| (0..width).for_each(|x| add(x, y))),
        Turn::Half => {
            (0..height).for_each(|y| (0..width).for_each(|x| add(width - 1 - x, height - 1 - y)))
        }
        Turn::Right => (0..width).for_each(|y| (0..height).for_each(|x| add(y, height - 1 - x))),
        Turn::Left => (0..width).for_each(|y| (0..height).for_each(|x| add(width - 1 - y, x))),
    }
}

/// a value between two others
#[derive(Clone, Copy, Debug)]
struct Step {
    first: usize,
    second: usize,
    /// how much of the second one, of 256
    part: u32,
}

impl Step {
    /// `count` values from the `used` ones in the middle of `all`
    fn all(all: usize, used: usize, count: usize) -> Vec<Self> {
        let scale = used as f32 / count as f32;
        let start = (all - used) as f32 / 2.;
        let steps = (0..count).map(|i| {
            let at = start + (i as f32 + 0.5) * scale - 0.5;
            let at = at.clamp(0., (all - 1) as f32);
            let first = at as usize;
            Self {
                first,
                second: (first + 1).min(all - 1),
                part: ((at - first as f32) * 256.) as u32,
            }
        });
        steps.collect()
    }
}

/// `N` bytes belong together
fn scale<const N: usize>(from: &[u8], pitch: usize, across: &[Step], down: &[Step], to: &mut [u8]) {
    for (to, down) in to.chunks_exact_mut(across.len() * N).zip(down) {
        let line = |line: usize| from[line * pitch..][..pitch].as_chunks::<N>().0;
        let (upper, lower) = (line(down.first), line(down.second));
        for (to, step) in to.as_chunks_mut::<N>().0.iter_mut().zip(across) {
            let corners = [
                upper[step.first],
                upper[step.second],
                lower[step.first],
                lower[step.second],
            ];
            for (i, to) in to.iter_mut().enumerate() {
                let [a, b, c, d] = corners.map(|bytes| u32::from(bytes[i]));
                let above = a * (256 - step.part) + b * step.part;
                let below = c * (256 - step.part) + d * step.part;
                *to = ((above * (256 - down.part) + below * down.part + (1 << 15)) >> 16) as u8;
            }
        }
    }
}

/// from other colours to those that are sent, in units of 1/65536
struct Matrix {
    bright: i32,
    /// what black is
    black: i32,
    bright_of: [i32; 2],
    first: [i32; 2],
    second: [i32; 2],
}

const ONE: f32 = 65536.;
const ROUND: i32 = 1 << 15;

impl Matrix {
    fn new(Colours { full, old }: Colours) -> Self {
        // The same red, green and blue, first by BT.601 and then by BT.709. The brightness counts
        // from 0 to 219 there and the colours from -112 to 112.
        let (bright_of, first, second) = match old {
            true => (
                [-0.118_188, -0.212_685],
                [1.018_64, 0.114_618],
                [0.075_049, 1.025_327],
            ),
            false => ([0., 0.], [1., 0.], [0., 1.]),
        };
        let (bright, colour) = match full {
            true => (219. / 255., 224. / 255.),
            false => (1., 1.),
        };
        let fixed = |value: f32| (value * ONE).round() as i32;
        let pair = |values: [f32; 2], scale: f32| values.map(|value| fixed(value * scale));
        Self {
            bright: fixed(bright),
            black: if full { 0 } else { 16 },
            bright_of: pair(bright_of, colour * 219. / 224.),
            first: pair(first, colour),
            second: pair(second, colour),
        }
    }

    /// Returns what they add to the brightness.
    fn colours(&self, pair: &mut [u8; 2]) -> i32 {
        let [a, b] = pair.map(|value| i32::from(value) - 128);
        let sum = |of: [i32; 2]| of[0] * a + of[1] * b;
        let value = |of| (128 + ((sum(of) + ROUND) >> 16)).clamp(0, 255) as u8;
        *pair = [value(self.first), value(self.second)];
        sum(self.bright_of)
    }

    fn brightness(&self, value: u8, more: i32) -> u8 {
        let value = (i32::from(value) - self.black) * self.bright + more;
        (16 + ((value + ROUND) >> 16)).clamp(0, 255) as u8
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// for each corner another brightness and colour: upper left, upper right, lower left, lower
    /// right
    pub const CORNERS: [[u8; 3]; 4] = [
        [60, 90, 160],
        [110, 160, 90],
        [160, 128, 128],
        [210, 110, 140],
    ];

    pub fn corners(width: usize, height: usize) -> Frame {
        let corner = |x: usize, y: usize| CORNERS[x * 2 / width + y * 2 / height * 2];
        let mut nv12 = Vec::new();
        for y in 0..height {
            nv12.extend((0..width).map(|x| corner(x, y)[0]));
        }
        for y in (0..height).step_by(2) {
            let line = (0..width).step_by(2);
            nv12.extend(line.flat_map(|x| [corner(x, y)[1], corner(x, y)[2]]));
        }
        Frame {
            width,
            height,
            nv12,
        }
    }

    /// what is there, given in parts of the width and the height
    pub fn at(nv12: &[u8], (width, height): (usize, usize), x: f32, y: f32) -> [u8; 3] {
        let (x, y) = ((x * width as f32) as usize, (y * height as f32) as usize);
        let colour = width * height + y / 2 * width + x / 2 * 2;
        [nv12[y * width + x], nv12[colour], nv12[colour + 1]]
    }

    pub fn is_close(one: [u8; 3], other: [u8; 3], most: u8) -> bool {
        one.iter().zip(other).all(|(a, b)| a.abs_diff(b) <= most)
    }

    /// the middle of each corner
    pub fn seen(nv12: &[u8], size: (usize, usize)) -> [[u8; 3]; 4] {
        [(0.2, 0.2), (0.8, 0.2), (0.2, 0.8), (0.8, 0.8)].map(|(x, y)| at(nv12, size, x, y))
    }

    #[test]
    fn lines_can_have_gaps_and_come_from_below() {
        let picture = corners(8, 4);
        let place = Place {
            width: 8,
            height: 4,
            left: 2,
            top: 2,
            pitch: 13,
            lines: 8,
        };
        let mut memory = vec![7; 13 * 12];
        let mut below = memory.clone();
        for (i, line) in picture.nv12.chunks(8).enumerate() {
            let (y, last) = if i < 4 { (i + 2, 7) } else { (i - 4 + 9, 19) };
            memory[y * 13 + 2..][..8].copy_from_slice(line);
            below[(last - y) * 13 + 2..][..8].copy_from_slice(line);
        }
        assert_eq!(Frame::copy(&memory, place), Some(picture.clone()));
        let upwards = Place {
            pitch: -13,
            ..place
        };
        assert_eq!(Frame::copy(&below, upwards), Some(picture));

        assert_eq!(Frame::copy(&memory[..130], place), None, "not all there");
        for wrong in [
            Place { pitch: 9, ..place },
            Place { lines: 5, ..place },
            Place { width: 0, ..place },
            Place {
                pitch: isize::MIN,
                ..place
            },
            Place {
                width: usize::MAX,
                ..place
            },
        ] {
            assert_eq!(Frame::copy(&memory, wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn it_can_be_turned() {
        let picture = corners(16, 8);
        let [a, b, c, d] = CORNERS;
        for (turn, expected) in [
            (Turn::None, [a, b, c, d]),
            (Turn::Right, [c, a, d, b]),
            (Turn::Half, [d, c, b, a]),
            (Turn::Left, [b, d, a, c]),
        ] {
            let turned = picture.clone().turned(turn);
            let size = (turned.width, turned.height);
            let is_upright = matches!(turn, Turn::Right | Turn::Left);
            assert_eq!(size, if is_upright { (8, 16) } else { (16, 8) });
            assert_eq!(turned.nv12.len(), picture.nv12.len());
            assert_eq!(seen(&turned.nv12, size), expected, "{turn:?}");
        }
    }

    /// red, green and blue from 0 to 1 as brightness and colours
    fn encode([r, g, b]: [f32; 3], colours: Colours) -> [u8; 3] {
        let (kr, kb) = if colours.old {
            (0.299, 0.114)
        } else {
            (0.2126, 0.0722)
        };
        let y = kr * r + (1. - kr - kb) * g + kb * b;
        let (cb, cr) = ((b - y) / (2. - 2. * kb), (r - y) / (2. - 2. * kr));
        let (black, bright, colour) = match colours.full {
            true => (0., 255., 255.),
            false => (16., 219., 224.),
        };
        let values = [black + y * bright, 128. + cb * colour, 128. + cr * colour];
        values.map(|value| value.round().clamp(0., 255.) as u8)
    }

    #[test]
    fn other_colours_become_those_that_are_sent() {
        for (full, old) in [(false, true), (true, false), (true, true)] {
            let colours = Colours { full, old };
            for colour in [
                [0.; 3],
                [1.; 3],
                [0.5; 3],
                [0.9, 0.2, 0.1],
                [0.1, 0.8, 0.3],
                [0.2, 0.1, 0.9],
            ] {
                let [y, cb, cr] = encode(colour, colours);
                let mut picture = Frame {
                    width: 2,
                    height: 2,
                    nv12: vec![y, y, y, y, cb, cr],
                };
                picture.correct(colours);
                let is = at(&picture.nv12, (2, 2), 0., 0.);
                let expected = encode(colour, Colours::default());
                assert!(is_close(is, expected, 1), "{colours:?} {is:?} {expected:?}");
            }
        }
    }

    #[test]
    fn the_middle_is_cut_and_nothing_is_stretched() {
        let size = Size {
            width: 160,
            height: 90,
        };
        let mut to = vec![0; size.nv12_bytes()];
        // the same shape, 4:3, upright, very wide, and smaller
        for (width, height) in [(320, 180), (160, 120), (120, 160), (640, 90), (80, 46)] {
            let picture = corners(width, height);
            picture.fit(size, &mut to);
            assert_eq!(seen(&to, (160, 90)), CORNERS, "{width} x {height}");
            // where the corners meet is still the middle
            assert_eq!(at(&to, (160, 90), 0.47, 0.44), CORNERS[0]);
            assert_eq!(at(&to, (160, 90), 0.53, 0.56), CORNERS[3]);
        }
        // a circle stays one: a square of 40 in the middle of 4:3
        let mut picture = corners(160, 120);
        picture.nv12.fill(20);
        for y in 40..80 {
            picture.nv12[y * 160 + 60..y * 160 + 100].fill(200);
        }
        picture.fit(size, &mut to);
        let across = (0..160).filter(|x| to[45 * 160 + x] > 110).count();
        let down = (0..90).filter(|y| to[y * 160 + 80] > 110).count();
        assert_eq!((across, down), (40, 40));
    }
}
