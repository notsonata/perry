//! Scroll amounts are fractional, but backends and the discrete wheel event take whole units.

/// Trackpads report distance in points, Windows takes wheel units: 120 are one notch, which
/// browsers turn into 100 pixels at the default setting of 3 lines. So a point on the sender
/// becomes about a pixel here.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WHEEL_UNITS_PER_POINT: f64 = 120. / 100.;

/// More than the rounding errors of the many small steps of a long drag, and far less than a
/// visible distance.
const ROUNDING: f64 = 1e-6;

/// Turns a stream of fractional amounts into whole ones without losing the rest, which matters
/// for slow scrolling: there every event is worth a unit or less.
#[derive(Debug, Default)]
pub(crate) struct Carry {
    /// by axis id
    rest: [f64; 2],
}

impl Carry {
    /// For scrolling: what is left from one direction must not eat into the other, or the
    /// first step after turning around would be lost.
    pub(crate) fn whole(&mut self, axis: u8, amount: f64) -> i32 {
        if let Some(rest) = self.rest.get_mut(usize::from(axis)) {
            if *rest * amount < 0. {
                *rest = 0.;
            }
        }
        self.exact(axis, amount)
    }

    /// For positions: nothing is ever dropped, so moving back and forth ends where it began.
    pub(crate) fn exact(&mut self, axis: u8, amount: f64) -> i32 {
        let Some(rest) = self.rest.get_mut(usize::from(axis)) else {
            return amount as i32;
        };
        if !amount.is_finite() {
            return 0;
        }
        let total = *rest + amount;
        // 5 * 1.2 adds up to a little less than 6
        let whole = (total + ROUNDING.copysign(total)).trunc();
        *rest = total - whole;
        whole as i32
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
    fn rounding_errors_do_not_hold_back_a_unit() {
        for sign in [1., -1.] {
            let mut carry = Carry::default();
            let total: i32 = (0..5)
                .map(|_| carry.whole(0, sign * WHEEL_UNITS_PER_POINT))
                .sum();
            assert_eq!(total, 6 * sign as i32);
            // and nothing is left that would be sent twice
            assert_eq!(carry.whole(0, sign * 0.5), 0);
        }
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
    fn positions_do_not_drift() {
        let mut carry = Carry::default();
        let total: i32 = (0..1000)
            .map(|i| carry.exact(0, if i % 2 == 0 { 1.6 } else { -1.6 }))
            .sum();
        assert_eq!(total, 0);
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
