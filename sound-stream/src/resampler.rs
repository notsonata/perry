//! Plays a little faster or slower than recorded.

use std::f64::consts::PI;

use crate::FRAMES;

pub type Sample = [f32; 2];
pub type Block = [Sample; FRAMES];

/// recorded frames that count for each one that is played
const TAPS: usize = 32;
/// positions between two frames that the filter is known for
const PHASES: usize = 256;
/// of the highest frequency, so that the filter has room to end
const CUTOFF: f64 = 0.96;

pub struct Resampler {
    /// for each phase, one more than there are
    filter: Vec<[f32; TAPS]>,
    input: [Sample; TAPS + 2 * FRAMES],
    filled: usize,
    /// where the next frame begins to count, in `input`
    at: usize,
    /// how far the next one is behind that, from 0 to 1
    fraction: f64,
}

impl Default for Resampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Resampler {
    pub fn new() -> Self {
        let centre = (TAPS / 2 - 1) as f64;
        let filter = (0..=PHASES).map(|phase| {
            let phase = phase as f64 / PHASES as f64;
            let mut taps = [0.; TAPS];
            for (i, tap) in taps.iter_mut().enumerate() {
                let x = i as f64 - centre - phase;
                let sinc = match PI * CUTOFF * x {
                    0. => 1.,
                    x => x.sin() / x,
                };
                // Blackman
                let w = (x / (TAPS / 2) as f64).clamp(-1., 1.) * PI;
                *tap = CUTOFF * sinc * (0.42 + 0.5 * w.cos() + 0.08 * (2. * w).cos());
            }
            // so that no phase is louder than another
            let sum: f64 = taps.iter().sum();
            taps.map(|tap| (tap / sum) as f32)
        });
        Self {
            filter: filter.collect(),
            input: [[0.; 2]; TAPS + 2 * FRAMES],
            // silence before the first
            filled: TAPS / 2 - 1,
            at: 0,
            fraction: 0.,
        }
    }

    /// frames that were taken and are not yet played
    pub fn buffered(&self) -> f64 {
        self.filled as f64 - (self.at + TAPS / 2 - 1) as f64 - self.fraction
    }

    /// Fill `out`, `step` recorded frames for each one. Asks for more with `next`.
    pub fn play(&mut self, out: &mut [Sample], step: f64, mut next: impl FnMut() -> Block) {
        for out in out {
            while self.at + TAPS > self.filled {
                self.input.copy_within(self.at..self.filled, 0);
                self.filled -= self.at;
                self.at = 0;
                self.input[self.filled..][..FRAMES].copy_from_slice(&next());
                self.filled += FRAMES;
            }
            let phase = self.fraction * PHASES as f64;
            let between = phase.fract() as f32;
            let filters = &self.filter[phase as usize..][..2];
            let mut sum = [0.; 2];
            let taps = filters[0].iter().zip(&filters[1]);
            for (frame, (a, b)) in self.input[self.at..].iter().zip(taps) {
                let tap = a + (b - a) * between;
                sum[0] += frame[0] * tap;
                sum[1] += frame[1] * tap;
            }
            *out = sum;
            self.fraction += step;
            self.at += self.fraction as usize;
            self.fraction = self.fraction.fract();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RATE;

    fn sine(frequency: f64, frame: f64) -> f64 {
        (2. * PI * frequency * frame / f64::from(RATE)).sin()
    }

    /// the largest error, in dB below the full level
    fn error(frequency: f64, step: f64) -> f64 {
        let mut resampler = Resampler::new();
        let mut recorded = 0;
        let mut out = vec![[0.; 2]; 48_000];
        resampler.play(&mut out, step, || {
            let block = std::array::from_fn(|i| {
                let s = sine(frequency, (recorded + i) as f64) as f32;
                [s, -s]
            });
            recorded += FRAMES;
            block
        });
        let mut worst = 0f64;
        for (i, [left, right]) in out.iter().enumerate().skip(100) {
            assert_eq!(*left, -*right);
            let expected = sine(frequency, i as f64 * step);
            worst = worst.max((f64::from(*left) - expected).abs());
        }
        let played = out.len() as f64 * step;
        let left = recorded as f64 - played;
        assert!((resampler.buffered() - left).abs() < 1e-3);
        20. * worst.log10()
    }

    #[test]
    fn it_sounds_the_same() {
        for step in [1., 1.0001, 0.995, 1.005] {
            for (frequency, limit) in [
                (100., -80.),
                (1000., -80.),
                (10_000., -70.),
                (18_000., -50.),
            ] {
                let error = error(frequency, step);
                assert!(error < limit, "{frequency} Hz, {step}: {error:.1} dB");
            }
        }
    }
}
