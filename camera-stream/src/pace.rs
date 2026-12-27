use std::time::{Duration, Instant};

use crate::Size;

/// so many can be under way before the next ones are left out
const UNDER_WAY: usize = 4;
/// how long it has to go well before more is tried
const WELL: Duration = Duration::from_secs(5);
/// how long to wait after a change before there is another one downwards
const SETTLE: Duration = Duration::from_millis(500);
const LEAST: u32 = 700_000;

/// How much the network takes. If it does not keep up, pictures are left out before they are
/// encoded, so that the ones that are sent do not come late, and each of them gets smaller.
#[derive(Debug)]
pub struct Pace {
    under_way: usize,
    bits: u32,
    most: u32,
    /// the last change, or the last picture that was left out
    changed: Instant,
}

fn most(size: Size) -> u32 {
    match size.height {
        ..=720 => 5_000_000,
        _ => 9_000_000,
    }
}

impl Pace {
    pub fn new(size: Size, now: Instant) -> Self {
        let most = most(size);
        Self {
            under_way: 0,
            bits: most,
            most,
            changed: now,
        }
    }

    pub fn set_size(&mut self, size: Size) {
        self.most = most(size);
        self.bits = self.most;
    }

    /// how many bits each second may have
    pub fn bits(&self) -> u32 {
        self.bits
    }

    /// Whether the next picture is to be sent, which then has to be counted with [`Self::sent`].
    pub fn takes(&mut self, now: Instant) -> bool {
        if self.under_way >= UNDER_WAY {
            if now - self.changed >= SETTLE {
                self.bits = (self.bits / 10 * 7).max(LEAST);
                self.changed = now;
            }
            return false;
        }
        if now - self.changed >= WELL && self.bits < self.most {
            self.bits = (self.bits / 10 * 12).min(self.most);
            self.changed = now;
        }
        true
    }

    pub fn sent(&mut self) {
        self.under_way += 1;
    }

    /// it is there, or will never be
    pub fn done(&mut self) {
        self.under_way = self.under_way.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_left_out_while_the_network_does_not_keep_up() {
        let now = Instant::now();
        let after = |ms| now + Duration::from_millis(ms);
        let mut pace = Pace::new(Size::ALL[0], now);
        for _ in 0..UNDER_WAY {
            assert!(pace.takes(after(1000)));
            pace.sent();
        }
        assert_eq!(pace.bits(), 5_000_000);
        assert!(!pace.takes(after(1033)));
        assert_eq!(pace.bits(), 3_500_000);
        assert!(!pace.takes(after(1066)));
        assert_eq!(pace.bits(), 3_500_000, "it needs time to have an effect");
        assert!(!pace.takes(after(1600)));
        assert_eq!(pace.bits(), 2_450_000);
        pace.done();
        assert!(pace.takes(after(1700)));
        assert!(pace.takes(after(6599)));
        assert_eq!(pace.bits(), 2_450_000);
        assert!(pace.takes(after(6600)));
        assert_eq!(pace.bits(), 2_940_000);
        for second in 0..60 {
            assert!(pace.takes(after(7000 + second * 1000)));
        }
        assert_eq!(pace.bits(), 5_000_000);
        pace.sent();
        for second in 100..200 {
            assert!(!pace.takes(after(second * 1000)));
        }
        assert_eq!(pace.bits(), LEAST);
    }
}
