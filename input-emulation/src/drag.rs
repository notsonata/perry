//! Movement on Windows, with what is dragged moved twice as often (ADR 0003, decision 2).
//!
//! While a button is held macOS reports movement only every 16.7 ms, so about one frame in
//! eleven shows a dragged window where it was. Where the sender asks for it, half of such a
//! movement is moved at once and the other half [`HALF`] later. The second half is never
//! dropped: it is moved at once before whatever has to find the pointer where the sender had it
//! ([`follows_movement`]), before the next movement, at the end of a visit, and when another
//! sender drags. Movement that comes faster than every [`FAST`] is not split.
//!
//! If Windows refuses a step, the rest of the drag is moved as it arrives: there is nothing to
//! smooth, and each attempt may have to wait for the input helper.
//!
//! The Windows calls are behind [`Mover`], so this is tested on any platform.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use input_event::rhythm::{Rhythm, Summary};
use input_event::{Event, PointerEvent};

use crate::EmulationHandle;
use crate::held_input::Outcome;
use crate::playout::Distance;

/// how long the second half waits
const HALF: Duration = Duration::from_millis(8);
/// movement that comes sooner than this after the last one is not split
const FAST: Duration = Duration::from_millis(12);

/// Moves the pointer.
pub(crate) trait Mover {
    /// `None` if the distance was only kept, as it does not make up a whole unit yet
    fn move_by(
        &mut self,
        handle: EmulationHandle,
        now: Instant,
        distance: Distance,
    ) -> Option<Outcome>;
    /// Movement goes through the input helper, which may take long for each step.
    fn is_diverted(&self) -> bool;
}

/// Whether the movement before this has to be done first: everything except more movement. Also
/// the release of a key, as Shift and others change what a drag does.
pub(crate) fn follows_movement(event: &Event) -> bool {
    !matches!(event, Event::Pointer(PointerEvent::Motion { .. }))
}

/// the second half of a movement
struct Rest {
    due: Instant,
    distance: Distance,
}

pub(crate) struct Drag<M> {
    pub(crate) mover: M,
    /// the handles (peer sessions) whose drags are to be split
    smooth: HashSet<EmulationHandle>,
    /// the handle whose drag this is
    owner: Option<EmulationHandle>,
    rest: Option<Rest>,
    /// when the owner's last movement came
    last: Option<Instant>,
    /// a step of this drag was refused, or took the way through the input helper
    refused: bool,
    /// of the injected steps, only kept for the debug log
    steps: Rhythm,
}

impl<M: Mover> Drag<M> {
    pub(crate) fn new(mover: M) -> Self {
        Self {
            mover,
            smooth: HashSet::new(),
            owner: None,
            rest: None,
            last: None,
            refused: false,
            steps: Rhythm::default(),
        }
    }

    /// Whether the drags of `handle` are split from now on.
    pub(crate) fn set_smooth(&mut self, handle: EmulationHandle, smooth: bool, now: Instant) {
        if smooth {
            self.smooth.insert(handle);
        } else {
            self.smooth.remove(&handle);
            self.end_handle(handle, now);
        }
    }

    /// `handle` moved by `distance`. `held` is whether it holds a mouse button.
    pub(crate) fn motion(
        &mut self,
        handle: EmulationHandle,
        now: Instant,
        distance: Distance,
        held: bool,
    ) {
        // there is only one pointer: what came before this, also from another sender
        self.settle(now);
        if !held || !self.smooth.contains(&handle) {
            self.mover.move_by(handle, now, distance);
            return;
        }
        if self.owner != Some(handle) {
            self.end(now);
            self.owner = Some(handle);
        }
        let fast = self
            .last
            .replace(now)
            .is_some_and(|last| now.saturating_duration_since(last) < FAST);
        if fast || self.refused || self.mover.is_diverted() {
            self.step(now, distance);
            return;
        }
        let half = distance.map(|d| d / 2.);
        let other = [0, 1].map(|i| distance[i] - half[i]);
        let has_moved = self.step(now, half);
        // half a pixel is none, and then the whole one must not wait
        if self.refused || !has_moved {
            self.step(now, other);
            return;
        }
        self.rest = Some(Rest {
            due: now + HALF,
            distance: other,
        });
    }

    /// Do what is due at `now`, see [`Self::next_wake`].
    pub(crate) fn advance(&mut self, now: Instant) {
        if self.rest.as_ref().is_some_and(|rest| now >= rest.due) {
            self.settle(now);
        }
    }

    /// When [`Self::advance`] has to be called next. `None` if nothing is left to be moved.
    pub(crate) fn next_wake(&self) -> Option<Instant> {
        self.rest.as_ref().map(|rest| rest.due)
    }

    /// Move what is not moved yet, now. Afterwards a drag starts anew or goes on.
    pub(crate) fn flush(&mut self, now: Instant) {
        self.settle(now);
        self.refused = false;
        self.steps.interrupt();
    }

    /// Move the rest and forget whose drag it was.
    pub(crate) fn end(&mut self, now: Instant) {
        self.flush(now);
        self.owner = None;
        self.last = None;
        log_steps(self.steps.finish());
    }

    /// The same if the drag is that of `handle`.
    pub(crate) fn end_handle(&mut self, handle: EmulationHandle, now: Instant) {
        if self.owner == Some(handle) {
            self.end(now);
        }
    }

    /// The session of `handle` is over.
    pub(crate) fn forget(&mut self, handle: EmulationHandle, now: Instant) {
        self.end_handle(handle, now);
        self.smooth.remove(&handle);
    }

    fn settle(&mut self, now: Instant) {
        if let Some(rest) = self.rest.take() {
            self.step(now, rest.distance);
        }
    }

    /// Move `step` of the drag, and note whether the rest of it is better moved as it arrives.
    /// Returns whether that was enough for the pointer to move.
    fn step(&mut self, now: Instant, step: Distance) -> bool {
        let Some(owner) = self.owner.filter(|_| step != [0.; 2]) else {
            return false;
        };
        let Some(outcome) = self.mover.move_by(owner, now, step) else {
            return false;
        };
        self.refused |= outcome == Outcome::Refused || self.mover.is_diverted();
        if outcome == Outcome::Sent && log::log_enabled!(log::Level::Debug) {
            log_steps(self.steps.note(now, true));
        }
        true
    }
}

fn log_steps(summary: Option<Summary>) {
    if let Some(summary) = summary {
        log::debug!("movement of drags injected: {summary}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playout::tests::{Arrival, Random, drag_link};
    use crate::pointer_speed::Compensator;
    use input_event::{BTN_LEFT, KeyboardEvent};
    use std::collections::HashMap;

    const MS: Duration = Duration::from_millis(1);
    /// how often macOS reports a drag
    const DRAGGED: Duration = Duration::from_micros(16_667);
    /// the pointer speed of the user's PC
    const FACTOR: f64 = 0.625;

    #[derive(Default)]
    struct Fake {
        carry: HashMap<EmulationHandle, Compensator>,
        refuses: bool,
        diverted: bool,
        attempts: usize,
        /// whole units injected, and when
        moved: Vec<(Instant, EmulationHandle, (i32, i32))>,
    }

    impl Mover for Fake {
        fn move_by(
            &mut self,
            handle: EmulationHandle,
            now: Instant,
            [dx, dy]: Distance,
        ) -> Option<Outcome> {
            let units = self.carry.entry(handle).or_default().whole(dx, dy, FACTOR);
            if units == (0, 0) {
                return None;
            }
            self.attempts += 1;
            if self.refuses {
                return Some(Outcome::Refused);
            }
            self.moved.push((now, handle, units));
            Some(Outcome::Sent)
        }

        fn is_diverted(&self) -> bool {
            self.diverted
        }
    }

    impl Drag<Fake> {
        /// the task of the backend, until `end`
        fn run(&mut self, end: Instant) {
            while let Some(at) = self.next_wake().filter(|at| *at <= end) {
                self.advance(at);
            }
        }

        /// 5 pixels (8 units) to the right in each event of a drag, returns when the last came
        fn steady(&mut self, handle: EmulationHandle, start: Instant, events: u32) -> Instant {
            for i in 0..events {
                let now = start + DRAGGED * i;
                self.run(now);
                self.motion(handle, now, [5., 0.], true);
            }
            start + DRAGGED * (events - 1)
        }

        fn units(&self, of: EmulationHandle) -> i32 {
            let steps = self.mover.moved.iter().filter(|m| m.1 == of);
            steps.map(|m| m.2.0).sum()
        }

        /// what was injected to the right, and when in ms since `start`
        fn steps_since(&self, start: Instant) -> Vec<(f64, i32)> {
            let ms = |at: Instant| at.duration_since(start).as_secs_f64() * 1000.;
            (self.mover.moved.iter())
                .map(|&(at, _, (dx, _))| (ms(at), dx))
                .collect()
        }
    }

    /// senders 1 and 2 have the switch on
    fn drag() -> (Drag<Fake>, Instant) {
        let (mut d, now) = (Drag::new(Fake::default()), Instant::now());
        d.set_smooth(1, true, now);
        d.set_smooth(2, true, now);
        (d, now)
    }

    #[test]
    fn without_a_button_movement_is_immediate() {
        let (mut d, start) = drag();
        for i in 0..20 {
            let now = start + DRAGGED * i;
            d.motion(1, now, [5., -5.], false);
            assert_eq!(d.mover.moved.last(), Some(&(now, 1, (8, -8))));
            assert_eq!(d.next_wake(), None);
        }
        assert_eq!(d.mover.moved.len(), 20);
    }

    #[test]
    fn half_is_moved_at_once_and_half_a_moment_later() {
        let (mut d, start) = drag();
        d.motion(1, start, [20., -10.], true);
        assert_eq!(d.mover.moved, [(start, 1, (16, -8))]);
        assert_eq!(d.next_wake(), Some(start + HALF));
        // not before it is due
        d.advance(start + MS * 7);
        assert_eq!(d.mover.moved.len(), 1);
        d.advance(start + HALF);
        assert_eq!(d.mover.moved[1], (start + HALF, 1, (16, -8)));
        assert_eq!(d.next_wake(), None);
    }

    #[test]
    fn movement_too_small_to_split_is_immediate() {
        let (mut d, now) = drag();
        // 1.6 units: the half alone would move nothing
        d.motion(1, now, [1., 0.], true);
        assert_eq!(d.mover.moved, [(now, 1, (1, 0))]);
        assert_eq!(d.next_wake(), None);
    }

    #[test]
    fn a_drag_ends_where_the_sender_let_go() {
        let (mut d, start) = drag();
        d.motion(1, start, [20., 0.], true);
        // the release comes before the second half is due
        d.flush(start + MS);
        assert_eq!(d.units(1), 32);
        assert_eq!(d.next_wake(), None);
        // nothing follows, and movement is immediate again
        d.advance(start + HALF);
        d.motion(1, start + MS * 9, [5., 0.], false);
        assert_eq!(d.units(1), 40);
        assert_eq!(d.mover.moved.len(), 3);
    }

    #[test]
    fn the_next_movement_does_not_overtake_the_second_half() {
        let (mut d, start) = drag();
        d.motion(1, start, [20., 0.], true);
        // late: the task has not run
        d.motion(1, start + MS * 14, [10., 0.], true);
        let steps = d.steps_since(start);
        assert_eq!(steps, [(0., 16), (14., 16), (14., 8)]);
        assert_eq!(d.next_wake(), Some(start + MS * 14 + HALF));
    }

    #[test]
    fn fast_movement_is_not_split() {
        let (mut d, start) = drag();
        d.motion(1, start, [20., 0.], true);
        // sooner than every 12 ms: all of it, after what is left
        for (i, at) in [4, 12, 20].into_iter().enumerate() {
            d.motion(1, start + MS * at, [5., 0.], true);
            assert_eq!(d.units(1), 32 + 8 * (i as i32 + 1));
            assert_eq!(d.next_wake(), None);
        }
        // and split again after a longer pause
        d.motion(1, start + MS * 32, [5., 0.], true);
        assert_eq!(d.units(1), 60);
        assert!(d.next_wake().is_some());
    }

    #[test]
    fn a_click_has_nothing_to_wait_for() {
        let (mut d, now) = drag();
        d.flush(now);
        d.flush(now + MS * 50);
        assert_eq!(d.mover.attempts, 0);
        assert_eq!(d.next_wake(), None);
    }

    #[test]
    fn it_ends_by_itself_when_the_hand_rests() {
        let (mut d, start) = drag();
        let last = d.steady(1, start, 20);
        assert_eq!(d.units(1), 156);
        d.run(last + MS * 60);
        assert_eq!(d.units(1), 160);
        assert_eq!(d.next_wake(), None);
        // and goes on after the pause
        let last = d.steady(1, last + MS * 500, 20);
        d.run(last + MS * 60);
        assert_eq!(d.units(1), 320);
    }

    #[test]
    fn what_has_to_wait_for_the_movement() {
        let key = |state| {
            Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key: 1,
                state,
            })
        };
        let button = |state| {
            Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_LEFT,
                state,
            })
        };
        let modifiers = Event::Keyboard(KeyboardEvent::Modifiers {
            depressed: 0,
            latched: 0,
            locked: 0,
            group: 0,
        });
        let scroll = Event::Pointer(PointerEvent::Axis {
            time: 0,
            axis: 0,
            value: 1.,
        });
        let wheel = Event::Pointer(PointerEvent::AxisDiscrete120 { axis: 0, value: 1 });
        for event in [key(1), button(1), button(0), modifiers, scroll, wheel] {
            assert!(follows_movement(&event), "{event:?}");
        }
        let motion = Event::Pointer(PointerEvent::Motion {
            time: 0,
            dx: 1.,
            dy: 1.,
        });
        // a drag may be held straight with it
        assert!(follows_movement(&key(0)));
        assert!(!follows_movement(&motion));
    }

    #[test]
    fn senders_do_not_mix() {
        let (mut d, start) = drag();
        let now = d.steady(1, start, 20);
        assert_eq!(d.units(1), 156);
        // the other one only moves, and there is one pointer: what came before is done first
        d.motion(2, now, [5., 0.], false);
        assert_eq!((d.units(1), d.units(2)), (160, 8));
        assert_eq!(d.mover.moved.last().unwrap().1, 2);
        // it goes without having dragged: the drag goes on
        d.end_handle(2, now);
        d.motion(1, now + DRAGGED, [50., 0.], true);
        assert_eq!(d.units(1), 200);
        // it drags as well: the first one's movement is done before
        d.motion(2, now + DRAGGED, [50., 0.], true);
        assert_eq!((d.units(1), d.units(2)), (240, 48));
        // the end of the visit
        d.end_handle(1, now + DRAGGED);
        assert!(d.next_wake().is_some());
        d.forget(2, now + DRAGGED);
        assert_eq!(d.units(2), 88);
        assert_eq!(d.next_wake(), None);
    }

    #[test]
    fn a_button_that_went_to_another_handle_ends_the_drag() {
        let (mut d, start) = drag();
        let now = d.steady(1, start, 20);
        d.motion(1, now + MS, [5., 0.], false);
        assert_eq!(d.units(1), 168);
        assert_eq!(d.next_wake(), None);
    }

    #[test]
    fn only_senders_with_the_switch_on_are_split() {
        let (mut d, start) = drag();
        d.motion(3, start, [20., 0.], true);
        assert_eq!((d.units(3), d.next_wake()), (32, None));
        // switched off during a drag: the rest is moved, and no more is split
        d.motion(1, start + MS * 20, [20., 0.], true);
        d.set_smooth(1, false, start + MS * 21);
        assert_eq!((d.units(1), d.next_wake()), (32, None));
        d.motion(1, start + MS * 40, [20., 0.], true);
        assert_eq!((d.units(1), d.next_wake()), (64, None));
        // and on again
        d.set_smooth(1, true, start + MS * 50);
        d.motion(1, start + MS * 60, [20., 0.], true);
        assert_eq!(d.units(1), 80);
        // the session ends
        d.forget(1, start + MS * 61);
        d.motion(1, start + MS * 80, [20., 0.], true);
        assert_eq!((d.units(1), d.next_wake()), (128, None));
    }

    /// Against the edge of the screen and back: the way there is held back by the edge, the way
    /// back is not, so they are not to be added up.
    #[test]
    fn a_turn_is_not_cancelled_out() {
        // the second one sooner than the other half is due, and later than that
        for at in [4, 17] {
            let (mut d, start) = drag();
            d.motion(1, start, [20., 0.], true);
            d.motion(1, start + MS * at, [-20., 0.], true);
            d.flush(start + MS * (at + 1));
            let steps: Vec<i32> = d.mover.moved.iter().map(|m| m.2.0).collect();
            let split = if at < 12 { vec![-32] } else { vec![-16, -16] };
            assert_eq!(steps, [vec![16, 16], split].concat());
        }
    }

    /// In an elevated window each step may take long.
    #[test]
    fn nothing_is_split_through_the_input_helper() {
        let (mut d, start) = drag();
        let now = d.steady(1, start, 20);
        d.mover.diverted = true;
        d.run(now + HALF);
        assert_eq!(d.units(1), 160);
        assert_eq!(d.next_wake(), None);
        d.motion(1, now + DRAGGED, [5., 0.], true);
        assert_eq!((d.units(1), d.next_wake()), (168, None));
        // nor does a new drag start with it
        d.flush(now + MS * 30);
        d.motion(1, now + MS * 40, [5., 0.], true);
        assert_eq!((d.units(1), d.next_wake()), (176, None));
    }

    #[test]
    fn refused_movement_is_tried_once_per_event() {
        let (mut d, start) = drag();
        let now = d.steady(1, start, 20);
        d.mover.refuses = true;
        d.mover.attempts = 0;
        d.run(now + MS * 100);
        assert_eq!(d.mover.attempts, 1);
        for i in 0..50 {
            d.motion(1, now + DRAGGED * (6 + i), [5., 0.], true);
        }
        assert_eq!(d.mover.attempts, 51);
        assert_eq!(d.next_wake(), None);
        // accepted again: immediate until the next drag
        d.mover.refuses = false;
        let before = d.units(1);
        d.motion(1, now + DRAGGED * 60, [5., 0.], true);
        assert_eq!(d.units(1), before + 8);
        d.flush(now + DRAGGED * 61);
        d.motion(1, now + DRAGGED * 62, [50., 0.], true);
        assert!(d.next_wake().is_some());
        // refused from the first half on: the other is tried at once
        d.flush(now + DRAGGED * 63);
        d.mover.refuses = true;
        d.mover.attempts = 0;
        d.motion(1, now + DRAGGED * 64, [5., 0.], true);
        assert_eq!((d.mover.attempts, d.next_wake()), (2, None));
    }

    /// Without any disturbance, rounding to whole units must not make drags jerky.
    #[test]
    fn steady_drags_are_moved_in_even_steps() {
        for speed in [125., 310., 1000., 4000.] {
            let (mut d, start) = drag();
            let per_event = speed * DRAGGED.as_secs_f64();
            for i in 0..600 {
                let now = start + DRAGGED * i;
                d.run(now);
                d.motion(1, now, [per_event, 0.], true);
            }
            d.run(start + DRAGGED * 700);
            let steps = d.steps_since(start);
            // each step is half of the average rounded up or down, every 8 or 8.7 ms
            let half = per_event / 2. / FACTOR;
            for &(_, units) in &steps {
                assert!((f64::from(units) - half).abs() < 1., "{speed}: {units}");
            }
            for pair in steps.windows(2) {
                let gap = pair[1].0 - pair[0].0;
                assert!((7.9..8.8).contains(&gap), "{speed}: {gap} ms");
            }
            let total: i32 = steps.iter().map(|s| s.1).sum();
            assert!((f64::from(total) * FACTOR - per_event * 600.).abs() < 1.);
        }
    }

    /// a frame of a 59.94 Hz screen, in ms
    const FRAME: f64 = 1000. / 59.94;

    /// What a drag shows: the share of frames without movement, the average time in ms between
    /// the arrival of a pixel and moving it, the distance in units, and the longest such time.
    /// Fractions of a unit that are carried over count in the average, also when not split.
    fn shown(arrivals: &[Arrival], smooth: bool, phase: f64) -> (f64, f64, i32, f64) {
        let (mut d, start) = drag();
        d.set_smooth(1, smooth, start);
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.);
        for a in arrivals {
            d.run(at(a.at));
            d.motion(1, at(a.at), [a.distance, 0.], true);
        }
        let last = arrivals.last().unwrap().at;
        d.run(at(last + 100.));
        let steps = d.steps_since(start);
        let (from, to) = (500., last - 100.);
        let count = ((to - from) / FRAME) as usize;
        let mut moved = vec![false; count];
        for &(at, _) in &steps {
            let frame = ((at - from - phase) / FRAME).floor();
            if frame >= 0. && (frame as usize) < count {
                moved[frame as usize] = true;
            }
        }
        let still = moved.iter().filter(|moved| !**moved).count() as f64 / count as f64;
        // unit for unit: when it was injected, less when it arrived
        let (mut wanted, mut late, mut longest) = (0., 0., 0f64);
        let mut arrivals = arrivals.iter();
        let mut arrival = arrivals.next().unwrap();
        let mut done = 0.;
        for &(at, units) in &steps {
            let mut left = f64::from(units) * FACTOR;
            while left > 1e-9 {
                let part = left.min(wanted + arrival.distance - done);
                let waited = at - arrival.at;
                late += part * waited;
                // up to the fraction of a unit that is carried over
                if part > FACTOR {
                    longest = longest.max(waited);
                }
                (left, done) = (left - part, done + part);
                if done >= wanted + arrival.distance - 1e-9 {
                    wanted += arrival.distance;
                    let Some(next) = arrivals.next() else { break };
                    arrival = next;
                }
            }
        }
        let total: i32 = steps.iter().map(|s| s.1).sum();
        (still, late / done, total, longest)
    }

    /// Movement every 16.7 ms with the usual small delays, and the gaps of the link as it was
    /// measured. `cargo test -p input-emulation frames -- --nocapture` prints the numbers.
    #[test]
    fn split_drags_leave_fewer_frames_without_movement() {
        type Link = fn(u64) -> Vec<Arrival>;
        // every 16.7 ms, up to 4 ms late, and about one gap a second
        let quiet: Link = |seed| {
            let mut random = Random::new(seed);
            let (mut sent, mut away, mut last) = (100., 0., 0f64);
            let mut arrivals = vec![];
            for _ in 0..600 {
                sent += 1000. / 60.;
                if random.next() < 1. / 60. {
                    away = sent + 20. + 40. * random.next();
                }
                last = (sent + 4. * random.next()).max(away).max(last + 0.3);
                arrivals.push(Arrival {
                    at: last,
                    time: sent as u32,
                    distance: 500. / 60.,
                });
            }
            arrivals
        };
        let bad: Link = |seed| drag_link(seed, 10_000., |_| 500.);
        for (name, link) in [("quiet link", quiet), ("measured link", bad)] {
            let n = 40;
            let mut sums = [[0f64; 2]; 2];
            let mut longest = 0f64;
            for seed in 1..=n {
                let arrivals = link(seed);
                let phase = FRAME * Random::new(seed + 100).next();
                let [before, after] = [false, true].map(|on| shown(&arrivals, on, phase));
                // to the unit
                assert_eq!(before.2, after.2);
                for (sum, run) in sums.iter_mut().zip([before, after]) {
                    sum[0] += run.0 / n as f64;
                    sum[1] += run.1 / n as f64;
                }
                longest = longest.max(after.3);
            }
            let [before, after] = sums;
            println!(
                "{name}: frames without movement {:.1}% -> {:.1}%, extra delay {:.1} ms on \
                 average, {longest:.1} ms at most",
                before[0] * 100.,
                after[0] * 100.,
                after[1] - before[1],
            );
            // what is left are the gaps
            assert!(after[0] < before[0] * 0.65, "{name}: {sums:?}");
            assert!(after[1] - before[1] < 4.1, "{name}: {sums:?}");
            assert!(longest < 8.01, "{name}: {longest}");
        }
    }
}
