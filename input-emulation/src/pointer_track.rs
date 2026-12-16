//! Where the pointer is and what a button is doing, for backends that can only post absolute
//! positions (macOS).
//!
//! Posted events take a moment to reach the pointer: until then the system still reports the old
//! position, and movement added to that would be lost. [`Pointer`] therefore goes on from what it
//! posted last, for as long as the system's position is one that was posted lately. If it is
//! anywhere else, something else moved the pointer (the user, an app, a display change), and the
//! system is right. The code is platform neutral so it can be tested everywhere.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::scroll::Carry;

pub(crate) type Point = (f64, f64);

/// How long a posted position may take to arrive. After that it counts as lost, e.g. because
/// another program dropped the event.
const LONGEST_LAG: Duration = Duration::from_millis(250);

/// The system may round what was posted, so closer than this is the same position.
const ROUNDING: f64 = 1.;

/// A second press within this time ...
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);
/// ... and distance continues a double click: a hand is never quite still.
const DOUBLE_CLICK_DISTANCE: f64 = 4.;

/// The system's part.
pub(crate) trait Screen {
    /// where the pointer is now, as far as the system knows
    fn pointer(&self) -> Option<Point>;
    /// `from` moved by `dx`, `dy`, but not off the screen
    fn moved(&self, from: Point, dx: f64, dy: f64) -> Point;
}

fn near(a: Point, b: Point, distance: f64) -> bool {
    (a.0 - b.0).abs() < distance && (a.1 - b.1).abs() < distance
}

/// What to post for a movement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Step {
    pub(crate) to: Point,
    /// The movement in whole units. Also counts what the edge of the screen held back.
    pub(crate) delta: (i32, i32),
}

#[derive(Debug, Default)]
pub(crate) struct Pointer {
    /// The last position the system was seen at, then those posted since, oldest first, and when
    /// each was seen or posted.
    trail: VecDeque<(Point, Instant)>,
    /// fractions of the movement that did not fit into whole units
    carry: Carry,
}

impl Pointer {
    /// Where the pointer is once everything posted has arrived.
    pub(crate) fn locate(&mut self, screen: &impl Screen, now: Instant) -> Option<Point> {
        let last = self.trail.back().map(|&(at, _)| at);
        let Some(seen) = screen.pointer() else {
            return last;
        };
        // the oldest one that fits, because all after it may still arrive
        let reached = (self.trail.iter()).position(|&(at, _)| near(at, seen, ROUNDING));
        if let Some(reached) = reached {
            self.trail.drain(..reached);
            let overdue = self
                .trail
                .get(1)
                .is_some_and(|&(_, posted)| now.saturating_duration_since(posted) >= LONGEST_LAG);
            if !overdue {
                return last;
            }
        }
        // a pointer at rest keeps the fractions that the system may have rounded off
        let at = last
            .filter(|&last| near(last, seen, ROUNDING))
            .unwrap_or(seen);
        self.trail.clear();
        self.trail.push_back((at, now));
        Some(at)
    }

    /// Move by `dx`, `dy`. The result has to be posted.
    pub(crate) fn step(
        &mut self,
        screen: &impl Screen,
        now: Instant,
        dx: f64,
        dy: f64,
    ) -> Option<Step> {
        let from = self.locate(screen, now)?;
        let to = screen.moved(from, dx, dy);
        self.trail.push_back((to, now));
        let delta = (self.carry.exact(0, dx), self.carry.exact(1, dy));
        Some(Step { to, delta })
    }
}

/// A button that is down, and which click of a series it is (2 for a double click).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) button: u32,
    pub(crate) clicks: i64,
}

/// The buttons that are down, and the counting of clicks.
#[derive(Debug, Default)]
pub(crate) struct Buttons {
    /// in the order they were pressed
    held: Vec<Held>,
    /// the last press, unless something came in between
    last: Option<(Held, Point, Instant)>,
}

impl Buttons {
    /// Returns which click of a series this is.
    pub(crate) fn press(&mut self, button: u32, at: Point, now: Instant) -> i64 {
        let clicks = match self.last {
            Some((last, place, time))
                if last.button == button
                    && now.saturating_duration_since(time) < DOUBLE_CLICK_INTERVAL
                    && near(place, at, DOUBLE_CLICK_DISTANCE) =>
            {
                last.clicks + 1
            }
            _ => 1,
        };
        let held = Held { button, clicks };
        self.held.retain(|h| h.button != button);
        self.held.push(held);
        self.last = Some((held, at, now));
        clicks
    }

    /// The pointer is at `at` now. A drag is no click, also if it ends where it began.
    pub(crate) fn moved(&mut self, at: Point) {
        if (self.last).is_some_and(|(_, place, _)| !near(place, at, DOUBLE_CLICK_DISTANCE)) {
            self.last = None;
        }
    }

    /// Returns the number its press had, also after a drag.
    pub(crate) fn release(&mut self, button: u32) -> i64 {
        let index = self.held.iter().position(|h| h.button == button);
        index.map_or(1, |i| self.held.remove(i).clicks)
    }

    /// The button that movement drags with: the one that has been down the longest.
    pub(crate) fn dragging(&self) -> Option<Held> {
        self.held.first().copied()
    }

    /// The next press starts a new series.
    pub(crate) fn end_series(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const LEFT: u32 = 0x110;
    const RIGHT: u32 = 0x111;

    /// a screen of 1000 x 500 whose pointer only moves when the test says so
    struct Fake(Cell<Option<Point>>);

    impl Fake {
        fn at(x: f64, y: f64) -> Self {
            Self(Cell::new(Some((x, y))))
        }
        fn set(&self, p: Point) {
            self.0.set(Some(p));
        }
    }

    impl Screen for Fake {
        fn pointer(&self) -> Option<Point> {
            self.0.get()
        }
        fn moved(&self, (x, y): Point, dx: f64, dy: f64) -> Point {
            ((x + dx).clamp(0., 999.), (y + dy).clamp(0., 499.))
        }
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn movement_in_quick_succession_adds_up() {
        let (screen, start) = (Fake::at(100., 100.), Instant::now());
        let mut p = Pointer::default();
        // the system has not caught up with any of them
        for i in 1..=5 {
            let step = p.step(&screen, start, 10., -2.).unwrap();
            let i = f64::from(i);
            assert_eq!(step.to, (100. + 10. * i, 100. - 2. * i));
        }
        // a click lands where the movement ends, not where the system still is
        assert_eq!(p.locate(&screen, start), Some((150., 90.)));
    }

    #[test]
    fn nothing_is_lost_however_far_the_system_is_behind() {
        for behind in 0..20 {
            let (screen, start) = (Fake::at(0., 0.), Instant::now());
            let mut p = Pointer::default();
            let mut posted = vec![(0., 0.)];
            for i in 0..200 {
                let now = start + ms(i);
                let step = p.step(&screen, now, 3.5, 1.25).unwrap();
                posted.push(step.to);
                screen.set(posted[posted.len().saturating_sub(1 + behind)]);
            }
            assert_eq!(posted.last(), Some(&(700., 250.)), "{behind} behind");
        }
    }

    #[test]
    fn going_back_and_forth_over_the_same_place_loses_nothing() {
        let (screen, start) = (Fake::at(500., 100.), Instant::now());
        let mut p = Pointer::default();
        let mut posted = vec![(500., 100.)];
        for i in 0..100u64 {
            let dx = if i % 2 == 0 { 20. } else { -19. };
            let step = p.step(&screen, start + ms(i), dx, 0.).unwrap();
            posted.push(step.to);
            screen.set(posted[posted.len().saturating_sub(6)]);
        }
        assert_eq!(posted.last(), Some(&(550., 100.)));
    }

    #[test]
    fn someone_else_moving_the_pointer_wins_at_once() {
        let (screen, start) = (Fake::at(100., 100.), Instant::now());
        let mut p = Pointer::default();
        p.step(&screen, start, 10., 0.);
        p.step(&screen, start, 10., 0.);
        screen.set((400., 300.));
        let step = p.step(&screen, start + ms(1), 5., 0.).unwrap();
        assert_eq!(step.to, (405., 300.));
        // what was still under way arrives after all: the system is right again
        screen.set((120., 100.));
        let step = p.step(&screen, start + ms(2), 5., 0.).unwrap();
        assert_eq!(step.to, (125., 100.));
    }

    #[test]
    fn posted_movement_that_never_arrives_is_given_up() {
        let (screen, start) = (Fake::at(100., 100.), Instant::now());
        let mut p = Pointer::default();
        for i in 0..25 {
            p.step(&screen, start + ms(i * 10), 10., 0.);
        }
        assert_eq!(p.locate(&screen, start + ms(249)), Some((350., 100.)));
        assert_eq!(p.locate(&screen, start + ms(250)), Some((100., 100.)));
    }

    #[test]
    fn a_pause_before_a_movement_does_not_make_it_late() {
        let (screen, start) = (Fake::at(100., 100.), Instant::now());
        let mut p = Pointer::default();
        p.locate(&screen, start);
        let later = start + ms(5000);
        p.step(&screen, later, 10., 0.);
        let step = p.step(&screen, later + ms(1), 10., 0.).unwrap();
        assert_eq!(step.to, (120., 100.));
    }

    #[test]
    fn slow_movement_survives_a_system_that_rounds() {
        let (screen, start) = (Fake::at(100., 100.), Instant::now());
        let mut p = Pointer::default();
        let mut at = (0., 0.);
        // with pauses, so that it is always the position at rest that is kept
        for i in 0..40 {
            at = p.step(&screen, start + ms(i * 400), 0.25, 0.).unwrap().to;
            screen.set((at.0.trunc(), at.1));
        }
        assert_eq!(at, (110., 100.));
    }

    #[test]
    fn deltas_are_whole_and_keep_the_fractions() {
        let (screen, now) = (Fake::at(100., 100.), Instant::now());
        let mut p = Pointer::default();
        let deltas: Vec<_> = (0..4)
            .map(|_| p.step(&screen, now, 1.75, -0.5).unwrap().delta)
            .collect();
        assert_eq!(deltas, [(1, 0), (2, -1), (2, 0), (2, -1)]);
    }

    #[test]
    fn pushing_against_the_edge_does_not_pile_up() {
        let (screen, now) = (Fake::at(990., 100.), Instant::now());
        let mut p = Pointer::default();
        for _ in 0..3 {
            let step = p.step(&screen, now, 50., 0.).unwrap();
            assert_eq!((step.to, step.delta), ((999., 100.), (50, 0)));
        }
        let step = p.step(&screen, now, -9., 0.).unwrap();
        assert_eq!(step.to, (990., 100.));
    }

    #[test]
    fn an_unreadable_pointer_is_where_it_was_posted() {
        let (screen, now) = (Fake::at(100., 100.), Instant::now());
        screen.0.set(None);
        let mut p = Pointer::default();
        assert_eq!(p.step(&screen, now, 1., 1.), None);
        screen.set((100., 100.));
        p.step(&screen, now, 1., 1.);
        screen.0.set(None);
        assert_eq!(p.locate(&screen, now), Some((101., 101.)));
    }

    #[test]
    fn a_drag_keeps_the_click_it_started_with() {
        let now = Instant::now();
        let mut b = Buttons::default();
        assert_eq!(b.dragging(), None);
        assert_eq!(b.press(LEFT, (10., 10.), now), 1);
        assert_eq!(b.release(LEFT), 1);
        // double click and drag, selects by word; the hand moved a little in between
        assert_eq!(b.press(LEFT, (11., 12.), now + ms(200)), 2);
        let held = Held {
            button: LEFT,
            clicks: 2,
        };
        assert_eq!(b.dragging(), Some(held));
        assert_eq!(b.release(LEFT), 2);
        assert_eq!(b.dragging(), None);
    }

    #[test]
    fn a_click_after_a_drag_is_no_double_click() {
        let now = Instant::now();
        let mut buttons = Buttons::default();
        assert_eq!(buttons.press(LEFT, (100., 100.), now), 1);
        buttons.moved((102., 100.));
        buttons.moved((130., 100.));
        buttons.moved((100., 100.));
        assert_eq!(buttons.release(LEFT), 1);
        assert_eq!(buttons.press(LEFT, (100., 100.), now), 1);
    }

    #[test]
    fn a_series_ends_with_time_distance_another_button_or_scrolling() {
        let (now, at) = (Instant::now(), (10., 10.));
        let first = || {
            let mut b = Buttons::default();
            b.press(LEFT, at, now);
            b.release(LEFT);
            b
        };
        assert_eq!(first().press(LEFT, at, now + ms(499)), 2);
        assert_eq!(first().press(LEFT, at, now + ms(500)), 1);
        assert_eq!(first().press(LEFT, (14., 10.), now), 1);
        assert_eq!(first().press(RIGHT, at, now), 1);
        let mut scrolled = first();
        scrolled.end_series();
        assert_eq!(scrolled.press(LEFT, at, now), 1);
    }

    #[test]
    fn the_button_pressed_first_drags() {
        let (now, at) = (Instant::now(), (10., 10.));
        let mut b = Buttons::default();
        b.press(RIGHT, at, now);
        b.press(LEFT, at, now);
        assert_eq!(b.dragging().unwrap().button, RIGHT);
        b.release(RIGHT);
        assert_eq!(b.dragging().unwrap().button, LEFT);
        // a release without a press
        assert_eq!(b.release(RIGHT), 1);
    }
}
