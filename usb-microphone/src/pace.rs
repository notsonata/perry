//! When the sound goes out. A real device sends one packet per millisecond, however fast it is
//! asked, and that is what makes programs hear it at the right speed.

use std::time::Duration;

/// How late a request may come and still follow the last one without a gap. Real devices have
/// no such patience, but between them and the driver there are no two programs that have to
/// wake up.
const PATIENCE: u64 = 10;

/// Milliseconds are counted by the clock itself, so nothing adds up.
#[derive(Default)]
pub struct Pace {
    /// that after the last one that was asked for
    next: Option<u64>,
}

impl Pace {
    /// In which millisecond a request with that many packets begins, if it is made now.
    pub fn begin(&mut self, now: Duration, packets: usize) -> u64 {
        // this one has begun without it
        let soonest = millis(now) + 1;
        let first = match self.next {
            Some(next) if next + PATIENCE >= soonest => next,
            // at first, and after nobody has asked for a while: what was missed is gone
            _ => soonest,
        };
        self.next = Some(first + packets as u64);
        first
    }

    /// the stream has ended
    pub fn reset(&mut self) {
        self.next = None;
    }
}

fn millis(time: Duration) -> u64 {
    time.as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(millis: u64) -> Duration {
        Duration::from_micros(millis * 1000 + 300)
    }

    #[test]
    fn requests_follow_each_other_without_a_gap() {
        let mut pace = Pace::default();
        // three at once, then one whenever one is complete, somewhat late, for an hour
        let mut waiting: Vec<_> = (0..3).map(|_| pace.begin(at(1000), 10)).collect();
        assert_eq!(waiting, [1001, 1011, 1021]);
        for i in 0..360_000 {
            let complete = waiting.remove(0) + 10;
            waiting.push(pace.begin(at(complete + i % 9), 10));
        }
        assert_eq!(waiting, [3_601_001, 3_601_011, 3_601_021]);
    }

    #[test]
    fn nothing_is_made_up_for_after_a_stall() {
        let mut pace = Pace::default();
        assert_eq!(pace.begin(at(0), 10), 1);
        assert_eq!(pace.begin(at(20), 10), 11, "somewhat late");
        assert_eq!(pace.begin(at(5000), 10), 5001);
        assert_eq!(pace.begin(at(5000), 10), 5011);
        pace.reset();
        assert_eq!(pace.begin(at(5000), 10), 5001);
    }
}
