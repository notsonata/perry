//! Making injected pointer movement 1:1 on Windows.
//!
//! Windows multiplies the relative movement it is given by the pointer speed of the user
//! (Settings > Mouse, 1 to 20). The sender's movement is already accelerated, so it is
//! divided by that factor here, and the fractions are carried so nothing is lost. The code is
//! platform neutral so it can be tested everywhere; only the reading of the setting is in
//! `windows.rs`.

use std::time::{Duration, Instant};

use crate::scroll::Carry;

/// How often the system setting is read again, so that a change takes effect without a
/// restart, and a movement does not cost two system calls.
pub(crate) const REREAD_INTERVAL: Duration = Duration::from_secs(1);

/// What Windows multiplies movement with at `speed` (`SPI_GETMOUSESPEED`) when "Enhance pointer
/// precision" is off. Measured: speed 7 turns 100 units into 62.5 pixels.
///
/// Speeds 1 to 10 are 1/32, 1/16, 1/8, 2/8 up to 7/8 and 1, speeds 11 to 20 go from 1.25 to
/// 3.5 in steps of a quarter. Anything else is clamped to that range.
pub(crate) fn speed_factor(speed: i32) -> f64 {
    match speed.clamp(1, 20) {
        1 => 1. / 32.,
        2 => 1. / 16.,
        3 => 1. / 8.,
        s @ 4..=9 => f64::from(s - 2) / 8.,
        10 => 1.,
        s => 1. + f64::from(s - 10) * 0.25,
    }
}

/// What the system says about the pointer, `SPI_GETMOUSESPEED` and the third value of
/// `SPI_GETMOUSE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reading {
    pub(crate) speed: i32,
    /// "Enhance pointer precision": Windows accelerates a second time
    pub(crate) enhanced: bool,
}

/// Keeps the last [`Reading`] for [`REREAD_INTERVAL`].
pub(crate) struct Watcher {
    read: fn() -> Option<Reading>,
    last: Option<(Instant, Option<Reading>)>,
    /// the value of `enhanced` that was logged last
    announced: Option<bool>,
}

impl Watcher {
    pub(crate) fn new(read: fn() -> Option<Reading>) -> Self {
        Self {
            read,
            last: None,
            announced: None,
        }
    }

    /// What movement is divided by now: 1 if the setting cannot be read.
    pub(crate) fn factor(&mut self, now: Instant) -> f64 {
        let stale = self
            .last
            .is_none_or(|(at, _)| now.saturating_duration_since(at) >= REREAD_INTERVAL);
        if stale {
            let reading = (self.read)();
            self.last = Some((now, reading));
            self.announce(reading);
        }
        match self.last {
            Some((_, Some(reading))) => speed_factor(reading.speed),
            _ => 1.,
        }
    }

    /// One line per change of "Enhance pointer precision", and one at the start if it is on.
    fn announce(&mut self, reading: Option<Reading>) {
        let Some(Reading { enhanced, .. }) = reading else {
            return;
        };
        if self.announced == Some(enhanced) || (self.announced.is_none() && !enhanced) {
            self.announced = Some(enhanced);
            return;
        }
        self.announced = Some(enhanced);
        if enhanced {
            log::info!(
                "\"Enhance pointer precision\" is on: Windows accelerates the pointer a second \
                 time, so movement from other machines is not 1:1. Turn it off in the mouse \
                 settings for 1:1 movement"
            );
        } else {
            log::info!("\"Enhance pointer precision\" is off");
        }
    }
}

/// Divides movement by the factor and keeps what does not fit into whole units, for each axis.
#[derive(Debug, Default)]
pub(crate) struct Compensator {
    carry: Carry,
}

impl Compensator {
    /// the whole units to inject for `dx`, `dy` of the sender, (0, 0) if there is nothing yet
    pub(crate) fn whole(&mut self, dx: f64, dy: f64, factor: f64) -> (i32, i32) {
        (
            self.carry.exact(0, dx / factor),
            self.carry.exact(1, dy / factor),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_factors_of_all_speeds() {
        let expected = [
            1. / 32.,
            1. / 16.,
            1. / 8.,
            2. / 8.,
            3. / 8.,
            4. / 8.,
            5. / 8.,
            6. / 8.,
            7. / 8.,
            1.,
            1.25,
            1.5,
            1.75,
            2.,
            2.25,
            2.5,
            2.75,
            3.,
            3.25,
            3.5,
        ];
        for (i, factor) in expected.into_iter().enumerate() {
            assert_eq!(speed_factor(i as i32 + 1), factor, "speed {}", i + 1);
        }
        // the measured one
        assert_eq!(speed_factor(7), 0.625);
        // out of range
        assert_eq!(speed_factor(0), speed_factor(1));
        assert_eq!(speed_factor(-5), speed_factor(1));
        assert_eq!(speed_factor(99), speed_factor(20));
    }

    /// What Windows makes of the whole units: it multiplies and keeps its own remainder.
    fn windows_moves(factor: f64, sent: &[i32]) -> i32 {
        let mut rest = 0.;
        let mut moved = 0;
        for &n in sent {
            let total = rest + f64::from(n) * factor;
            let whole = total.trunc();
            rest = total - whole;
            moved += whole as i32;
        }
        moved
    }

    #[test]
    fn compensated_movement_adds_up_to_what_the_sender_moved() {
        for speed in 1..=20 {
            let factor = speed_factor(speed);
            let mut c = Compensator::default();
            let sent: Vec<i32> = (0..1000).map(|_| c.whole(3.7, 0., factor).0).collect();
            let moved = windows_moves(factor, &sent);
            // 1000 * 3.7 = 3700 pixels, up to the remainder that is still on its way
            assert!((moved - 3700).abs() <= 2, "speed {speed}: {moved}");
        }
    }

    #[test]
    fn speed_seven_gives_one_to_one() {
        let mut c = Compensator::default();
        // the user's measurement: 2 x 100 moved 125 pixels, so 200 are needed for 200
        let sent: Vec<i32> = [100., 100.]
            .into_iter()
            .map(|dx| c.whole(dx, 0., 0.625).0)
            .collect();
        assert_eq!(sent, [160, 160]);
        // slow movement is not lost: 1 point per event
        let sent: Vec<(i32, i32)> = (0..8).map(|_| c.whole(1., -1., 0.625)).collect();
        let total = sent.iter().fold((0, 0), |a, s| (a.0 + s.0, a.1 + s.1));
        assert_eq!(total, (12, -12));
    }

    #[test]
    fn nothing_is_sent_for_nothing() {
        let mut c = Compensator::default();
        assert_eq!(c.whole(0., 0., 0.625), (0, 0));
        assert_eq!(c.whole(0., 0., 3.5), (0, 0));
    }

    #[test]
    fn fractions_are_not_truncated() {
        let mut c = Compensator::default();
        // 0.3 at factor 1 is nothing yet, three of them are one
        assert_eq!(c.whole(0.3, 0., 1.), (0, 0));
        assert_eq!(c.whole(0.3, 0., 1.), (0, 0));
        assert_eq!(c.whole(0.3, 0., 1.), (0, 0));
        assert_eq!(c.whole(0.3, 0.9, 1.), (1, 0));
        assert_eq!(c.whole(0., 0.1, 1.), (0, 1));
    }

    fn read_speed_7() -> Option<Reading> {
        Some(Reading {
            speed: 7,
            enhanced: false,
        })
    }

    fn cannot_read() -> Option<Reading> {
        None
    }

    #[test]
    fn an_unreadable_setting_is_factor_one() {
        let mut w = Watcher::new(cannot_read);
        assert_eq!(w.factor(Instant::now()), 1.);
    }

    #[test]
    fn the_setting_is_read_at_most_once_per_interval() {
        use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering::SeqCst};
        static READS: AtomicUsize = AtomicUsize::new(0);
        static SPEED: AtomicI32 = AtomicI32::new(7);
        fn read() -> Option<Reading> {
            READS.fetch_add(1, SeqCst);
            Some(Reading {
                speed: SPEED.load(SeqCst),
                enhanced: false,
            })
        }
        let mut w = Watcher::new(read);
        let start = Instant::now();
        for ms in [0, 10, 500, 999] {
            assert_eq!(w.factor(start + Duration::from_millis(ms)), 0.625);
        }
        assert_eq!(READS.load(SeqCst), 1);
        // a changed setting takes effect after the interval
        SPEED.store(10, SeqCst);
        assert_eq!(w.factor(start + Duration::from_millis(999)), 0.625);
        assert_eq!(w.factor(start + Duration::from_millis(1000)), 1.);
        assert_eq!(READS.load(SeqCst), 2);
    }

    #[test]
    fn a_readable_setting_is_used() {
        let mut w = Watcher::new(read_speed_7);
        assert_eq!(w.factor(Instant::now()), 0.625);
    }

    #[test]
    fn enhanced_precision_is_announced_once_per_change() {
        let mut w = Watcher::new(read_speed_7);
        let on = Some(Reading {
            speed: 7,
            enhanced: true,
        });
        let off = read_speed_7();
        // off at the start: nothing to say
        w.announce(off);
        assert_eq!(w.announced, Some(false));
        w.announce(on);
        assert_eq!(w.announced, Some(true));
        w.announce(on);
        w.announce(off);
        assert_eq!(w.announced, Some(false));
        // a failed read changes nothing
        w.announce(None);
        assert_eq!(w.announced, Some(false));
    }
}
