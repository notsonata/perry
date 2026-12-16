//! Movement on Windows, played out evenly while a mouse button is held (ADR 0003, decision 2).
//!
//! Movement arrives bunched. Nobody minds for the bare pointer, which is moved at once, but a
//! dragged window or a growing selection visibly jumps. So while the sender holds a button, its
//! movement goes through the playout (`playout.rs`). What is not played out yet is never
//! dropped: it is moved at once before whatever has to find the pointer where the sender had it
//! ([`follows_movement`]), at the end of a visit, and when another sender drags.
//!
//! If Windows refuses a step, the rest of the drag is moved as it arrives: there is nothing to
//! smooth, and each attempt may have to wait for the input helper.
//!
//! The Windows calls are behind [`Mover`], so this is tested on any platform.

use std::time::Instant;

use input_event::rhythm::{Rhythm, Summary};
use input_event::{Event, PointerEvent};

use crate::EmulationHandle;
use crate::held_input::Outcome;
use crate::playout::{DRAG_DELAY, Distance, Playout, TICK};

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

pub(crate) struct Drag<M> {
    pub(crate) mover: M,
    playout: Playout,
    /// the handle (peer session) whose drag this is
    owner: Option<EmulationHandle>,
    next_tick: Option<Instant>,
    /// a step of this drag was refused, or took the way through the input helper
    refused: bool,
    /// of the injected steps, only kept for the debug log
    steps: Rhythm,
}

impl<M: Mover> Drag<M> {
    pub(crate) fn new(mover: M) -> Self {
        Self {
            mover,
            playout: Playout::new(DRAG_DELAY),
            owner: None,
            next_tick: None,
            refused: false,
            steps: Rhythm::default(),
        }
    }

    /// `handle` moved by `distance` at `time` on its own clock (0: unknown). `held` is whether
    /// it holds a mouse button.
    pub(crate) fn motion(
        &mut self,
        handle: EmulationHandle,
        now: Instant,
        time: u32,
        distance: Distance,
        held: bool,
    ) {
        if !held {
            // there is only one pointer: what came before this, also from another sender, or
            // if the button was taken over by another handle
            if !self.playout.is_idle() {
                self.flush(now);
            }
            self.mover.move_by(handle, now, distance);
            return;
        }
        if self.owner != Some(handle) {
            self.end(now);
            self.owner = Some(handle);
        }
        if self.refused || (self.playout.is_idle() && self.mover.is_diverted()) {
            self.step(now, distance);
            return;
        }
        if time == 0 && self.playout.turns_back(distance) {
            let rest = self.playout.flush_path();
            self.deliver(now, rest);
        }
        let was_idle = self.playout.is_idle();
        let step = self.playout.push(now, time, distance);
        if was_idle {
            self.next_tick = Some(now + TICK);
        }
        self.deliver(now, vec![step]);
    }

    /// Do what is due at `now`, see [`Self::next_wake`].
    pub(crate) fn advance(&mut self, now: Instant) {
        if self.playout.is_idle() {
            return;
        }
        match self.next_tick {
            Some(at) if now < at => return,
            // keeps the rhythm if a tick is a little late
            Some(at) if now < at + TICK => self.next_tick = Some(at + TICK),
            _ => self.next_tick = Some(now + TICK),
        }
        let steps = self.playout.advance_path(now);
        self.deliver(now, steps);
    }

    /// When [`Self::advance`] has to be called next. `None` if nothing is left to be moved.
    pub(crate) fn next_wake(&self) -> Option<Instant> {
        self.next_tick.filter(|_| !self.playout.is_idle())
    }

    /// Move what is not played out yet, now. Afterwards a drag starts anew or goes on.
    pub(crate) fn flush(&mut self, now: Instant) {
        let rest = self.playout.flush_path();
        self.deliver(now, rest);
        self.refused = false;
        self.steps.interrupt();
    }

    /// Move the rest and forget the sender.
    pub(crate) fn end(&mut self, now: Instant) {
        self.flush(now);
        self.playout = Playout::new(DRAG_DELAY);
        self.owner = None;
        log_steps(self.steps.finish());
    }

    /// The same if the drag is that of `handle`.
    pub(crate) fn end_handle(&mut self, handle: EmulationHandle, now: Instant) {
        if self.owner == Some(handle) {
            self.end(now);
        }
    }

    fn deliver(&mut self, now: Instant, steps: Vec<Distance>) {
        let mut refused = false;
        for step in steps {
            refused |= self.step(now, step) == Some(Outcome::Refused);
        }
        if !refused && !self.mover.is_diverted() {
            return;
        }
        self.refused = true;
        for step in self.playout.flush_path() {
            self.step(now, step);
        }
    }

    fn step(&mut self, now: Instant, step: Distance) -> Option<Outcome> {
        let owner = self.owner.filter(|_| step != [0.; 2])?;
        let outcome = self.mover.move_by(owner, now, step)?;
        if outcome == Outcome::Sent && log::log_enabled!(log::Level::Debug) {
            log_steps(self.steps.note(now, true));
        }
        Some(outcome)
    }
}

fn log_steps(summary: Option<Summary>) {
    if let Some(summary) = summary {
        log::debug!("movement played out: {summary}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playout::tests::{Arrival, movement_link};
    use crate::pointer_speed::Compensator;
    use input_event::{BTN_LEFT, KeyboardEvent};
    use std::collections::HashMap;
    use std::time::Duration;

    const MS: Duration = Duration::from_millis(1);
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

        /// 5 pixels (8 units) to the right every 8 ms, returns when the last event came
        fn steady(&mut self, handle: EmulationHandle, start: Instant, events: u32) -> Instant {
            for i in 0..events {
                let now = start + MS * 8 * i;
                self.run(now);
                self.motion(handle, now, 1000 + 8 * i, [5., 0.], true);
            }
            start + MS * 8 * (events - 1)
        }

        fn units(&self, of: EmulationHandle) -> i32 {
            let steps = self.mover.moved.iter().filter(|m| m.1 == of);
            steps.map(|m| m.2.0).sum()
        }
    }

    fn drag() -> (Drag<Fake>, Instant) {
        (Drag::new(Fake::default()), Instant::now())
    }

    #[test]
    fn without_a_button_movement_is_immediate() {
        let (mut d, start) = drag();
        for i in 0..20 {
            let now = start + MS * i;
            d.motion(1, now, 5 + i, [5., -5.], false);
            assert_eq!(d.mover.moved.last(), Some(&(now, 1, (8, -8))));
            assert_eq!(d.next_wake(), None);
        }
        assert_eq!(d.mover.moved.len(), 20);
    }

    #[test]
    fn a_drag_starts_at_once_and_ends_where_the_sender_let_go() {
        for time in [0, 1000] {
            let (mut d, start) = drag();
            d.motion(1, start, time, [20., 0.], true);
            // a first part of it, not a jump
            assert!((1..12).contains(&d.units(1)), "{}", d.units(1));
            assert_eq!(d.next_wake(), Some(start + TICK));
            d.flush(start + MS);
            assert_eq!(d.units(1), 32);
            assert_eq!(d.next_wake(), None);
            // nothing follows, and movement is immediate again
            d.advance(start + MS * 8);
            d.motion(1, start + MS * 9, time, [5., 0.], false);
            assert_eq!(d.units(1), 40);
            assert_eq!(d.mover.moved.len(), 3);
        }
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
        assert!(d.units(1) < 160);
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
        assert!(d.units(1) < 160);
        // the other one only moves, and there is one pointer: what came before is done first
        d.motion(2, now, 4_000_000_000, [5., 0.], false);
        assert_eq!((d.units(1), d.units(2)), (160, 8));
        assert_eq!(d.mover.moved.last().unwrap().1, 2);
        // it goes without having dragged: the drag goes on
        d.end_handle(2, now);
        d.motion(1, now, 2000, [50., 0.], true);
        assert!(d.next_wake().is_some());
        // it drags as well: the first one's movement is done before
        d.motion(2, now, 4_000_000_000, [50., 0.], true);
        assert_eq!(d.units(1), 240);
        assert!(d.units(2) < 60);
        // the end of the visit
        d.end_handle(1, now);
        assert!(d.next_wake().is_some());
        d.end_handle(2, now);
        assert_eq!(d.units(2), 88);
        assert_eq!(d.next_wake(), None);
    }

    #[test]
    fn a_button_that_went_to_another_handle_ends_the_drag() {
        let (mut d, start) = drag();
        let now = d.steady(1, start, 20);
        d.motion(1, now, 2000, [5., 0.], false);
        assert_eq!(d.units(1), 168);
        assert_eq!(d.next_wake(), None);
    }

    /// Against the edge of the screen and back within the delay: the first half is held back by
    /// the edge, the second is not.
    #[test]
    fn a_turn_is_not_cancelled_out() {
        // with and without times from the sender
        for timed in [1, 0] {
            let (mut d, start) = drag();
            d.motion(1, start, 1000 * timed, [1., 0.], true);
            for (i, dx) in [(1, 20.), (2, 20.), (3, -24.), (4, -16.)] {
                d.motion(1, start + MS * i, (1000 + 8 * i) * timed, [dx, 0.], true);
            }
            d.flush(start + MS * 5);
            assert_eq!(d.units(1), 2);
            let back = d.mover.moved.iter().map(|m| m.2.0).filter(|&dx| dx < 0);
            // up to the fraction that is kept
            let back: i32 = back.sum();
            assert!((back + 64).abs() <= 1, "{back}");
        }
    }

    /// In an elevated window each step may take long.
    #[test]
    fn nothing_is_played_out_through_the_input_helper() {
        let (mut d, start) = drag();
        let now = d.steady(1, start, 20);
        d.mover.diverted = true;
        d.run(now + MS * 10);
        assert_eq!(d.units(1), 160);
        assert_eq!(d.next_wake(), None);
        d.motion(1, now + MS * 20, 2000, [5., 0.], true);
        assert_eq!((d.units(1), d.next_wake()), (168, None));
        // nor does a new drag start with it
        d.flush(now + MS * 30);
        d.motion(1, now + MS * 40, 2020, [5., 0.], true);
        assert_eq!((d.units(1), d.next_wake()), (176, None));
    }

    #[test]
    fn refused_movement_is_tried_once_per_event() {
        let (mut d, start) = drag();
        let now = d.steady(1, start, 20);
        d.mover.refuses = true;
        d.mover.attempts = 0;
        d.run(now + MS * 100);
        // the step, and the rest at once
        assert_eq!(d.mover.attempts, 2);
        assert_eq!(d.next_wake(), None);
        for i in 0..50 {
            d.motion(1, now + MS * (100 + i), 2000 + i, [5., 0.], true);
        }
        assert_eq!(d.mover.attempts, 52);
        assert_eq!(d.next_wake(), None);
        // accepted again: immediate until the next drag
        d.mover.refuses = false;
        let before = d.units(1);
        d.motion(1, now + MS * 160, 2060, [5., 0.], true);
        assert_eq!(d.units(1), before + 8);
        d.flush(now + MS * 170);
        d.motion(1, now + MS * 180, 2080, [50., 0.], true);
        assert!(d.next_wake().is_some());
    }

    /// The pixels that Windows makes of the units, as (ms, pixels): it keeps its own remainder.
    fn pixels(moved: &[(Instant, EmulationHandle, (i32, i32))], start: Instant) -> Vec<(f64, i32)> {
        let mut rest = 0.;
        let pixel = |&(at, _, (dx, _)): &(Instant, EmulationHandle, (i32, i32))| {
            let total: f64 = rest + f64::from(dx) * FACTOR;
            rest = total - total.trunc();
            let ms = at.duration_since(start).as_secs_f64() * 1000.;
            (ms, total.trunc() as i32)
        };
        moved.iter().map(pixel).collect()
    }

    fn play(arrivals: &[Arrival], held: bool, timed: bool) -> (Drag<Fake>, Vec<(f64, i32)>) {
        let (mut d, start) = drag();
        for a in arrivals {
            let now = start + Duration::from_secs_f64(a.at / 1000.);
            d.run(now);
            let time = if timed { a.time } else { 0 };
            d.motion(1, now, time, [a.distance, 0.], held);
        }
        let last = start + Duration::from_secs_f64(arrivals.last().unwrap().at / 1000.);
        d.flush(last);
        let pixels = pixels(&d.mover.moved, start);
        (d, pixels)
    }

    /// What Windows shows of a drag over a bad link, in whole pixels, for slow and fast drags.
    /// `cargo test -p input-emulation --no-default-features drags -- --nocapture` prints it.
    #[test]
    fn drags_over_a_bad_link_are_even_in_whole_pixels() {
        for speed in [30., 100., 300., 1000., 4000.] {
            let (mut largest, mut still) = ([0; 3], [0f64; 3]);
            for seed in 1..=10 {
                let arrivals = movement_link(seed, 10_000., |_| speed);
                let mut totals = [0; 3];
                for (i, (held, timed)) in [(false, true), (true, true), (true, false)]
                    .into_iter()
                    .enumerate()
                {
                    let (d, pixels) = play(&arrivals, held, timed);
                    totals[i] = d.units(1);
                    let steady: Vec<_> = pixels
                        .iter()
                        .filter(|(at, step)| (250. ..10_000.).contains(at) && *step != 0)
                        .collect();
                    largest[i] = steady.iter().fold(largest[i], |max, p| max.max(p.1));
                    let gaps = steady.windows(2).map(|w| w[1].0 - w[0].0);
                    still[i] = gaps.fold(still[i], f64::max);
                }
                // to the unit, and right
                assert_eq!(totals, [totals[0]; 3]);
                let wanted: f64 = arrivals.iter().map(|a| a.distance).sum();
                assert!((f64::from(totals[0]) * FACTOR - wanted).abs() < 1.);
            }
            println!(
                "{speed} px/s, {:.1} px per 8 ms: largest step {largest:?} px, \
                 longest stand-still {still:.0?} ms (before, timed, untimed)",
                speed * 0.008
            );
            let average = speed * 0.008;
            assert!(f64::from(largest[1]) <= (average * 2.5).max(1.).ceil() + 1.);
            assert!(largest[1] < largest[0] || largest[0] <= 2);
            assert!(still[1] <= still[0]);
        }
    }

    /// Without any disturbance, rounding to whole pixels must not make slow drags jerky.
    #[test]
    fn slow_drags_step_as_evenly_as_whole_pixels_allow() {
        for speed in [20., 60., 90., 125., 200., 310.] {
            let arrivals: Vec<Arrival> = (0..1250)
                .map(|i| Arrival {
                    at: 5. + 8. * f64::from(i),
                    time: 100 + 8 * i,
                    distance: speed * 0.008,
                })
                .collect();
            let (d, _) = play(&arrivals, true, true);
            let start = d.mover.moved[0].0;
            let steady = d.mover.moved.iter().filter(|m| {
                let at = m.0.duration_since(start);
                at > MS * 250 && at < MS * 9900
            });
            let steady: Vec<_> = steady.collect();
            let per_step = speed * 0.008 / FACTOR;
            // each step is the average rounded up or down, and so is the number of ticks between
            for step in &steady {
                let units = f64::from(step.2.0);
                assert!((units - per_step).abs() < 1., "{speed}: {units}");
            }
            let wanted = (8. / per_step).max(8.);
            for pair in steady.windows(2) {
                let gap = pair[1].0.duration_since(pair[0].0).as_secs_f64() * 1000.;
                assert!((gap - wanted).abs() < 8.1, "{speed}: {gap} ms");
            }
        }
    }
}
