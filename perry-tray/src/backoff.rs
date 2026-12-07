//! Exponential backoff for reconnecting and restarting.

use std::time::Duration;

#[derive(Debug)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max,
            next: initial,
        }
    }

    /// the delay to wait now; the following one is twice as long, up to `max`
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = delay.saturating_mul(2).min(self.max);
        delay
    }

    /// like [`Self::next_delay`] for something that ran for `uptime` before
    /// failing: a run of at least `stable` starts over
    pub fn delay_after_run(&mut self, uptime: Duration, stable: Duration) -> Duration {
        if uptime >= stable {
            self.reset();
        }
        self.next_delay()
    }

    pub fn reset(&mut self) {
        self.next = self.initial;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn doubles_up_to_the_maximum() {
        let mut backoff = Backoff::new(secs(1), secs(10));
        let delays: Vec<u64> = (0..6).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 10, 10]);
        backoff.reset();
        assert_eq!(backoff.next_delay(), secs(1));
    }

    #[test]
    fn resets_after_a_stable_run() {
        let mut backoff = Backoff::new(secs(1), secs(30));
        let stable = secs(60);
        assert_eq!(backoff.delay_after_run(secs(0), stable), secs(1));
        assert_eq!(backoff.delay_after_run(secs(59), stable), secs(2));
        assert_eq!(backoff.delay_after_run(secs(5), stable), secs(4));
        assert_eq!(backoff.delay_after_run(secs(60), stable), secs(1));
        assert_eq!(backoff.delay_after_run(secs(1), stable), secs(2));
    }
}
