//! The clock of both devices. There is no hardware, so it is that of the Mac.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// frames in a second
pub const RATE: u32 = 48_000;
/// Frames between two of the times that Core Audio is told, which may not be fewer than 10923. This
/// many are a whole number of ticks on every Mac.
pub const PERIOD: u32 = 12_288;

/// Goes on for as long as the plug-in is loaded, also while nobody uses it. So nothing has to be
/// set back when the devices are started, and no moment comes twice.
pub struct Clock {
    /// ticks at frame 0; 0 as long as nobody asked
    start: AtomicU64,
    ticks_per_period: AtomicU64,
}

#[repr(C)]
struct Timebase {
    numerator: u32,
    denominator: u32,
}

unsafe extern "C" {
    safe fn mach_absolute_time() -> u64;
    safe fn mach_timebase_info(info: &mut Timebase) -> i32;
}

impl Clock {
    pub const fn new() -> Self {
        Self {
            start: AtomicU64::new(0),
            ticks_per_period: AtomicU64::new(0),
        }
    }

    /// the last frame that is a multiple of the period, and when it was
    pub fn now(&self) -> (u64, u64) {
        self.at(mach_absolute_time())
    }

    fn at(&self, now: u64) -> (u64, u64) {
        let ticks = match self.ticks_per_period.load(Relaxed) {
            0 => {
                let ticks = ticks_per_period();
                self.ticks_per_period.store(ticks, Relaxed);
                ticks
            }
            ticks => ticks,
        };
        let first = self.start.compare_exchange(0, now, Relaxed, Relaxed);
        let start = first.map_or_else(|start| start, |_| now);
        let periods = now.saturating_sub(start).checked_div(ticks).unwrap_or(0);
        let host = start.saturating_add(periods.saturating_mul(ticks));
        (periods.saturating_mul(PERIOD.into()), host)
    }
}

fn ticks_per_period() -> u64 {
    let mut base = Timebase {
        numerator: 1,
        denominator: 1,
    };
    mach_timebase_info(&mut base);
    ticks(base.numerator, base.denominator)
}

/// a tick has `numerator / denominator` nanoseconds
fn ticks(numerator: u32, denominator: u32) -> u64 {
    let nanoseconds = u128::from(PERIOD) * 1_000_000_000 * u128::from(denominator);
    let ticks = nanoseconds.checked_div(u128::from(numerator) * u128::from(RATE));
    ticks
        .and_then(|ticks| u64::try_from(ticks).ok())
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_is_a_whole_number_of_ticks() {
        // Apple silicon, then Intel
        assert_eq!(ticks(125, 3), 6_144_000);
        assert_eq!(ticks(1, 1), 256_000_000);
        // nonsense does not divide by zero
        assert_eq!(ticks(0, 0), 1);
    }

    #[test]
    fn it_goes_on_evenly() {
        let clock = Clock::new();
        let ticks = ticks_per_period();
        assert_eq!(clock.at(1000), (0, 1000));
        assert_eq!(clock.at(999 + ticks), (0, 1000));
        assert_eq!(clock.at(1000 + ticks), (12_288, 1000 + ticks));
        let far = 1000 + 1_000_000 * ticks;
        assert_eq!(clock.at(far + 5), (12_288_000_000, far));
        // before it began
        assert_eq!(clock.at(3), (0, 1000));
    }
}
