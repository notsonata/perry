use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use crate::Size;

const KIND: u8 = 0x01;
const WHOLE: u8 = 0x01;
pub const HEADER: usize = 12;
/// More than any picture has. Whoever sends more is not Perry.
pub const MOST_BYTES: usize = 4 * 1024 * 1024;

/// a picture as H.264, each part after a start code (Annex B)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    /// it can be shown without the ones before
    pub whole: bool,
}

/// on its way to the other device
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub number: u32,
    pub size: Size,
    pub encoded: Encoded,
}

impl Picture {
    /// what comes before the H.264
    pub fn header(&self) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        bytes[0] = KIND;
        bytes[1] = if self.encoded.whole { WHOLE } else { 0 };
        bytes[2..4].copy_from_slice(&(self.size.width as u16).to_le_bytes());
        bytes[4..6].copy_from_slice(&(self.size.height as u16).to_le_bytes());
        bytes[8..12].copy_from_slice(&self.number.to_le_bytes());
        bytes
    }

    /// `None` if it is something else
    pub fn decode(mut bytes: Vec<u8>) -> Option<Self> {
        let [KIND, flags, w0, w1, h0, h1, _, _, n0, n1, n2, n3] = *bytes.first_chunk::<HEADER>()?
        else {
            return None;
        };
        let width = u16::from_le_bytes([w0, w1]);
        let height = u16::from_le_bytes([h0, h1]);
        let size = Size::find(width.into(), height.into())?;
        bytes.drain(..HEADER);
        Some(Self {
            number: u32::from_le_bytes([n0, n1, n2, n3]),
            size,
            encoded: Encoded {
                bytes,
                whole: flags & WHOLE != 0,
            },
        })
    }
}

/// How long to wait for a picture when later ones are there. None gets lost while the devices are
/// connected, so it is only late.
const PATIENCE: Duration = Duration::from_secs(1);
/// how long a whole picture takes at most, before it is asked for again
const AGAIN: Duration = Duration::from_secs(1);
/// more than are ever under way
const EARLY: usize = 16;

/// Puts the pictures into order. Each comes in a stream of its own, so that a late one does not
/// hold up the others, but it can only be shown after the one before.
#[derive(Debug, Default)]
pub struct Order {
    /// `None`: a whole one is needed
    next: Option<u32>,
    early: BTreeMap<u32, Picture>,
    /// since when one is missing
    missing: Option<Instant>,
    asked: Option<Instant>,
}

impl Order {
    /// Returns what can be shown now.
    pub fn push(&mut self, picture: Picture, now: Instant) -> Vec<Picture> {
        let number = picture.number;
        if self.next.is_some_and(|next| number < next) {
            return Vec::new();
        }
        if picture.encoded.whole {
            // those before it are not needed any more
            self.early.retain(|early, _| *early > number);
            self.next = Some(number);
            self.asked = None;
        }
        self.early.insert(number, picture);
        let mut ready = Vec::new();
        while let Some(picture) = self.next.and_then(|next| self.early.remove(&next)) {
            self.next = Some(picture.number.wrapping_add(1));
            ready.push(picture);
        }
        if self.next.is_none() {
            // none of them can be shown
            self.early.clear();
        }
        if self.early.len() > EARLY {
            self.broken();
        }
        self.missing = match self.early.is_empty() {
            true => None,
            false if ready.is_empty() => self.missing.or(Some(now)),
            false => Some(now),
        };
        ready
    }

    /// One cannot be shown, or was lost for good.
    pub fn broken(&mut self) {
        self.next = None;
        self.early.clear();
        self.missing = None;
    }

    /// whether to ask for a whole picture now
    pub fn asks(&mut self, now: Instant) -> bool {
        if self.missing.is_some_and(|since| now - since >= PATIENCE) {
            self.broken();
        }
        let is_due = self.asked.is_none_or(|asked| now - asked >= AGAIN);
        let asks = self.next.is_none() && is_due;
        if asks {
            self.asked = Some(now);
        }
        asks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(number: u32, whole: bool) -> Picture {
        Picture {
            number,
            size: Size::ALL[0],
            encoded: Encoded {
                bytes: vec![0, 0, 0, 1, number as u8],
                whole,
            },
        }
    }

    #[test]
    fn the_bytes_are_as_described() {
        let mut picture = picture(0x0102_0304, true);
        let mut bytes = picture.header().to_vec();
        assert_eq!(bytes, [1, 1, 0, 5, 0xD0, 2, 0, 0, 4, 3, 2, 1]);
        bytes.extend(&picture.encoded.bytes);
        assert_eq!(Picture::decode(bytes.clone()).as_ref(), Some(&picture));
        picture.encoded.whole = false;
        bytes[1] = 0;
        assert_eq!(Picture::decode(bytes.clone()), Some(picture));
        assert_eq!(Picture::decode(bytes[..11].to_vec()), None);
        for wrong in [0, 2, 4] {
            let mut bytes = bytes.clone();
            bytes[wrong] += 1;
            assert_eq!(Picture::decode(bytes), None, "byte {wrong}");
        }
    }

    fn numbers(ready: &[Picture]) -> Vec<u32> {
        ready.iter().map(|picture| picture.number).collect()
    }

    #[test]
    fn pictures_are_put_into_order() {
        let (mut order, now) = (Order::default(), Instant::now());
        let mut push = |number, whole| numbers(&order.push(picture(number, whole), now));
        assert_eq!(push(6, false), [0; 0], "nothing to build on");
        assert_eq!(push(7, true), [7]);
        assert_eq!(push(9, false), [0; 0]);
        assert_eq!(push(10, false), [0; 0]);
        assert_eq!(push(8, false), [8, 9, 10]);
        assert_eq!(push(8, false), [0; 0], "twice");
        assert_eq!(push(12, false), [0; 0]);
        assert_eq!(push(13, true), [13], "the ones before do not matter now");
        assert_eq!(push(11, false), [0; 0]);
        assert_eq!(push(14, false), [14]);
        assert!(!order.asks(now + Duration::from_secs(9)));
    }

    #[test]
    fn a_whole_one_is_asked_for_when_one_is_missing_for_long() {
        let (mut order, now) = (Order::default(), Instant::now());
        let after = |ms| now + Duration::from_millis(ms);
        assert!(order.asks(now), "at the start");
        assert!(!order.asks(after(999)));
        assert!(order.asks(after(1000)), "again");
        order.push(picture(1, true), after(1100));
        assert!(!order.asks(after(5000)));
        order.push(picture(3, false), after(5000));
        order.push(picture(4, false), after(5900));
        assert!(!order.asks(after(5999)));
        assert!(order.asks(after(6000)));
        assert_eq!(order.push(picture(5, false), after(6010)), []);
        let ready = order.push(picture(6, true), after(6100));
        assert_eq!(numbers(&ready), [6]);
        order.broken();
        assert!(
            order.asks(after(6200)),
            "at once, as the last request was met"
        );
    }
}
