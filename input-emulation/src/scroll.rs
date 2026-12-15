//! Scroll amounts are fractional, but backends and the discrete wheel event take whole units.

/// Trackpads report distance in points, Windows takes wheel units: 120 are one notch, which
/// browsers turn into 100 pixels at the default setting of 3 lines. So a point on the sender
/// becomes about a pixel here.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WHEEL_UNITS_PER_POINT: f64 = 120. / 100.;

/// Turns a stream of fractional amounts into whole ones without losing the rest, which matters
/// for slow scrolling: there every event is worth a unit or less.
#[derive(Debug, Default)]
pub(crate) struct Carry {
    /// by axis id
    rest: [f64; 2],
}

impl Carry {
    pub(crate) fn whole(&mut self, axis: u8, amount: f64) -> i32 {
        let Some(rest) = self.rest.get_mut(usize::from(axis)) else {
            return amount as i32;
        };
        if !amount.is_finite() {
            return 0;
        }
        // what is left from the other direction must not eat into this one
        if *rest * amount < 0. {
            *rest = 0.;
        }
        let total = *rest + amount;
        *rest = total.fract();
        total as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_scrolling_adds_up() {
        let mut carry = Carry::default();
        let steps: Vec<i32> = (0..8).map(|_| carry.whole(0, 0.25)).collect();
        assert_eq!(steps, [0, 0, 0, 1, 0, 0, 0, 1]);
        let total: i32 = (0..100).map(|_| carry.whole(0, -1.25)).sum();
        assert_eq!(total, -125);
    }

    #[test]
    fn axes_and_directions_are_separate() {
        let mut carry = Carry::default();
        assert_eq!(carry.whole(0, 0.75), 0);
        assert_eq!(carry.whole(1, 0.75), 0);
        // turning around starts from zero
        assert_eq!(carry.whole(0, -0.5), 0);
        assert_eq!(carry.whole(0, -0.5), -1);
        assert_eq!(carry.whole(1, 0.75), 1);
    }

    #[test]
    fn odd_input_does_no_harm() {
        let mut carry = Carry::default();
        assert_eq!(carry.whole(0, f64::NAN), 0);
        assert_eq!(carry.whole(0, f64::INFINITY), 0);
        assert_eq!(carry.whole(0, 1e300), i32::MAX);
        assert_eq!(carry.whole(0, 2.), 2);
        assert_eq!(carry.whole(7, 2.9), 2);
    }
}
