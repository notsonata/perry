//! Says in H.264 which colours are meant. What comes with Windows leaves that out, and then each
//! decoder guesses.

/// Adds that the colours are those of BT.709 from 16 to 235 to a sequence parameter set, if it
/// says nothing about them. `None` if there is nothing to add, or it is not understood.
pub fn with_colours(set: &[u8]) -> Option<Vec<u8>> {
    let bytes = unescaped(set);
    let mut read = Bits {
        bytes: &bytes,
        at: 0,
    };
    let before = to_colours(&mut read)?;
    if before == Before::Colours && read.bit()? {
        // It says something, at least the range, so nothing is changed.
        return None;
    }
    let from = read.at;
    let mut write = Writer::default();
    read.at = 0;
    // without the bit that says that nothing follows
    for _ in 0..from - 1 {
        write.bit(read.bit()?);
    }
    read.at = from;
    if before == Before::Nothing {
        // there is more, but neither a shape of the pixels nor an edge
        write.bits(0b100, 3);
    }
    // there are colours: of no special kind, from 16 to 235, and which ones: BT.709
    write.bits(0b11_0101, 6);
    for _ in 0..3 {
        write.bits(1, 8);
    }
    if before == Before::Nothing {
        // nothing about what follows: where the colours are, time, buffers (twice), fields, limits
        write.bits(0, 6);
    }
    // the last one that is set is not part of it
    let end = bytes.len() * 8 - 1 - bytes.last()?.trailing_zeros() as usize;
    while read.at < end {
        write.bit(read.bit()?);
    }
    write.bit(true);
    Some(escaped(&write.bytes))
}

#[derive(Debug, PartialEq, Eq)]
enum Before {
    /// the bit whether there are colours comes next
    Colours,
    /// the last bit was that there is nothing of that kind at all
    Nothing,
}

/// Reads up to where the colours are (ITU-T H.264, 7.3.2.1.1 and E.1.1).
fn to_colours(read: &mut Bits) -> Option<Before> {
    // the kind of part
    read.skip(8)?;
    let profile = read.bits(8)?;
    read.skip(16)?;
    read.number()?;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128].contains(&profile) {
        // the kind of colours, of which this is the usual one
        if read.number()? != 1 {
            return None;
        }
        read.number()?;
        read.number()?;
        read.skip(1)?;
        // own tables
        if read.bit()? {
            return None;
        }
    }
    read.number()?;
    match read.number()? {
        0 => {
            read.number()?;
        }
        2 => {}
        _ => return None,
    }
    read.number()?;
    read.skip(1)?;
    // width and height
    read.number()?;
    read.number()?;
    // fields
    if !read.bit()? {
        read.skip(1)?;
    }
    read.skip(1)?;
    // what is not shown at the edges
    if read.bit()? {
        for _ in 0..4 {
            read.number()?;
        }
    }
    if !read.bit()? {
        return Some(Before::Nothing);
    }
    // the shape of the pixels
    if read.bit()? && read.bits(8)? == 255 {
        read.skip(32)?;
    }
    if read.bit()? {
        read.skip(1)?;
    }
    Some(Before::Colours)
}

struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<bool> {
        let byte = self.bytes.get(self.at / 8)?;
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(bit == 1)
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | u32::from(self.bit()?)))
    }

    fn skip(&mut self, count: u32) -> Option<()> {
        self.bits(count).map(|_| ())
    }

    /// as many zeros as bits follow after the first one that is set
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.bit()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.bits(zeros)?)
    }
}

#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    count: usize,
}

impl Writer {
    fn bit(&mut self, bit: bool) {
        if self.count.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if let Some(last) = self.bytes.last_mut() {
            *last |= u8::from(bit) << (7 - self.count % 8);
        }
        self.count += 1;
    }

    fn bits(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            self.bit(value >> i & 1 == 1);
        }
    }
}

/// without the threes that keep it from looking like a start code
fn unescaped(bytes: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(bytes.len());
    let mut zeros = 0;
    for &byte in bytes {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        plain.push(byte);
    }
    plain
}

fn escaped(plain: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(plain.len() + 4);
    let mut zeros = 0;
    for &byte in plain {
        if zeros >= 2 && byte <= 3 {
            bytes.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        bytes.push(byte);
    }
    bytes
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// what it says about the colours: whether they go from 0 to 255, and the three kinds
    pub fn colours(set: &[u8]) -> Option<(bool, [u32; 3])> {
        let bytes = unescaped(set);
        let mut read = Bits {
            bytes: &bytes,
            at: 0,
        };
        if to_colours(&mut read)? == Before::Nothing || !read.bit()? {
            return None;
        }
        read.skip(3)?;
        let full = read.bit()?;
        if !read.bit()? {
            return None;
        }
        Some((full, [read.bits(8)?, read.bits(8)?, read.bits(8)?]))
    }

    /// by what comes with Windows, for 1280 x 720 and 1920 x 1080
    const WINDOWS: [&[u8]; 2] = [
        &[
            0x67, 0x64, 0x00, 0x1f, 0xac, 0x2b, 0x40, 0x28, 0x02, 0xdd, 0x80, 0x88, 0x00, 0x00,
            0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x01, 0xe0, 0x6d, 0x04, 0x42, 0x35,
        ],
        &[
            0x67, 0x64, 0x00, 0x28, 0xac, 0x2b, 0x40, 0x3c, 0x01, 0x13, 0xf2, 0xe0, 0x22, 0x00,
            0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x78, 0x1b, 0x41, 0x10, 0x8d, 0x40,
        ],
    ];
    /// by a graphics card, for 1280 x 720
    const CARD: &[u8] = &[
        0x67, 0x64, 0x00, 0x1f, 0xac, 0x2b, 0x40, 0x28, 0x02, 0xdd, 0x80, 0xb5, 0x01, 0x01, 0x01,
        0x40, 0x00, 0x00, 0xfa, 0x00, 0x00, 0x3a, 0x98, 0x03, 0xc7, 0x0a, 0xa8,
    ];
    const SENT: Option<(bool, [u32; 3])> = Some((false, [1, 1, 1]));

    #[test]
    fn the_colours_are_added_where_they_are_missing() {
        assert_eq!(colours(CARD), SENT);
        assert_eq!(with_colours(CARD), None);
        for set in WINDOWS {
            assert_eq!(colours(set), None);
            let added = with_colours(set).unwrap();
            assert_eq!(colours(&added), SENT);
            assert_eq!(with_colours(&added), None, "only once");
            // all else is still there, with 29 bits more
            let (before, after) = (unescaped(set), unescaped(&added));
            let bits = |bytes: &[u8]| {
                let count = bytes.len() * 8 - bytes.last().unwrap().trailing_zeros() as usize;
                let mut read = Bits { bytes, at: 0 };
                let bits: Vec<_> = (0..count).map(|_| read.bit().unwrap()).collect();
                bits
            };
            let (before, after) = (bits(&before), bits(&after));
            assert_eq!(after.len(), before.len() + 29);
            let same = before.iter().rev().zip(after.iter().rev());
            assert!(same.take_while(|(a, b)| a == b).count() >= 60);
            assert!(added.windows(3).all(|three| three > [0, 0, 2].as_slice()));
        }
    }

    #[test]
    fn a_set_without_any_such_part_gets_one() {
        // baseline, one number for each of the rest, 16 x 16 pixels
        let mut set = Writer::default();
        for byte in [0x67, 66, 0, 31] {
            set.bits(byte, 8);
        }
        // numbers of zero, then: no gaps, 1 x 1, frames, direct, no edges, nothing more, end
        set.bits(0b1_1111_0111_1001, 13);
        let added = with_colours(&set.bytes).unwrap();
        assert_eq!(colours(&added), SENT);
        assert_eq!(with_colours(&added), None);
    }

    #[test]
    fn anything_can_be_given_to_it() {
        assert_eq!(with_colours(&[]), None);
        let mut random = 7_u32;
        for length in 0..2000 {
            let bytes = (0..length % 40).map(|_| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (random >> 24) as u8
            });
            with_colours(&bytes.collect::<Vec<_>>());
            let mut cut = WINDOWS[length % 2].to_vec();
            cut.truncate(length % 30);
            with_colours(&cut);
        }
    }
}
