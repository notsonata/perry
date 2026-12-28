//! What was played last, until it is recorded.

use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
    fence,
};

/// left and right
pub type Frame = [f32; 2];

/// Frames it has room for: a third of a second, which is more than the largest buffer of Core Audio
/// (4096) needs on both sides. It has to be a power of two.
const LENGTH: usize = 16_384;

/// Each frame remembers the time it is for. So one that nobody has played, or that is an old one,
/// is known, and is silent. The threads that play and record never wait for each other.
pub struct Ring([Slot; LENGTH]);

struct Slot {
    /// the time plus one; 0 as long as there is nothing
    time: AtomicU64,
    /// the bits of both samples
    frame: AtomicU64,
}

impl Ring {
    pub const fn new() -> Self {
        const {
            assert!(LENGTH.is_power_of_two());
        }
        Self(
            [const {
                Slot {
                    time: AtomicU64::new(0),
                    frame: AtomicU64::new(0),
                }
            }; LENGTH],
        )
    }

    /// Where the frame for this time is, and how that time is written there. There is none before
    /// the clock started.
    fn slot(&self, time: i64) -> Option<(&Slot, u64)> {
        let time = u64::try_from(time).ok()?;
        let slot = self.0.get(time as usize & (LENGTH - 1))?;
        Some((slot, time.wrapping_add(1)))
    }

    /// `at`: the time of the first one
    pub fn play(&self, at: i64, frames: &[Frame]) {
        let mut time = at;
        for [left, right] in frames {
            if let Some((slot, tag)) = self.slot(time) {
                let bits = u64::from(left.to_bits()) << 32 | u64::from(right.to_bits());
                // whoever reads it meanwhile finds nothing, instead of the new frame for an old time
                slot.time.store(0, Relaxed);
                fence(Release);
                slot.frame.store(bits, Relaxed);
                slot.time.store(tag, Release);
            }
            time = time.wrapping_add(1);
        }
    }

    pub fn record(&self, at: i64, frames: &mut [Frame]) {
        let mut time = at;
        for frame in frames {
            *frame = self.frame(time).unwrap_or_default();
            time = time.wrapping_add(1);
        }
    }

    fn frame(&self, time: i64) -> Option<Frame> {
        let (slot, tag) = self.slot(time)?;
        if slot.time.load(Acquire) != tag {
            return None;
        }
        let bits = slot.frame.load(Relaxed);
        fence(Acquire);
        let is_same = slot.time.load(Relaxed) == tag;
        is_same.then(|| {
            [
                f32::from_bits((bits >> 32) as u32),
                f32::from_bits(bits as u32),
            ]
        })
    }
}

/// Core Audio counts frames with floating point numbers.
pub fn time(sample_time: f64) -> i64 {
    sample_time.round() as i64
}

#[cfg(test)]
mod tests {
    use std::{sync::atomic::AtomicBool, thread};

    use super::*;

    static SILENCE: Frame = [0.; 2];

    fn frames(from: i64, count: i64) -> Vec<Frame> {
        (from..from + count)
            .map(|t| [t as f32, -t as f32])
            .collect()
    }

    fn recorded(ring: &Ring, at: i64, count: usize) -> Vec<Frame> {
        let mut out = vec![[7.; 2]; count];
        ring.record(at, &mut out);
        out
    }

    #[test]
    fn only_what_was_played_for_that_time_comes_out() {
        let ring = Box::new(Ring::new());
        assert_eq!(recorded(&ring, 0, 4), [SILENCE; 4]);
        ring.play(1000, &frames(1000, 500));
        assert_eq!(recorded(&ring, 1000, 500), frames(1000, 500));
        // it can be read again, by another program
        assert_eq!(recorded(&ring, 1100, 10), frames(1100, 10));
        assert_eq!(recorded(&ring, 998, 3), [SILENCE, SILENCE, [1000., -1000.]]);
        assert_eq!(recorded(&ring, 1499, 2), [[1499., -1499.], SILENCE]);
        // the same places, a round later and a round before
        let round = LENGTH as i64;
        assert_eq!(recorded(&ring, 1000 + round, 500), [SILENCE; 500]);
        ring.play(1000 + round, &frames(1000 + round, 500));
        assert_eq!(recorded(&ring, 1000, 500), [SILENCE; 500]);
    }

    #[test]
    fn strange_times_are_silent() {
        let ring = Box::new(Ring::new());
        for at in [-3, i64::MIN, i64::MAX] {
            ring.play(at, &[[1.; 2]; 2]);
        }
        assert_eq!(recorded(&ring, -3, 5), [SILENCE; 5]);
        assert_eq!(recorded(&ring, i64::MIN, 2), [SILENCE; 2]);
        for (time_, whole) in [
            (12.999_999, 13),
            (-0.4, 0),
            (f64::NAN, 0),
            (1e300, i64::MAX),
        ] {
            assert_eq!(time(time_), whole);
        }
    }

    /// a round behind each other, so that they are always at the same places
    #[test]
    fn a_frame_that_is_replaced_meanwhile_is_not_taken_for_the_old_one() {
        let ring = Box::new(Ring::new());
        let ended = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                for round in 0..300 {
                    let from = round * LENGTH as i64;
                    ring.play(from, &frames(from, LENGTH as i64));
                }
                ended.store(true, Relaxed);
            });
            while !ended.load(Relaxed) {
                for round in 0..300 {
                    let at = round * LENGTH as i64 + 77;
                    let [frame] = recorded(&ring, at, 1)[..] else {
                        unreachable!()
                    };
                    assert!(frame == SILENCE || frame == [at as f32, -at as f32]);
                }
            }
        });
    }
}
