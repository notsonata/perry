//! Trackpad scrolling on its way to the virtual touchpad (ADR 0003, decision 3).
//!
//! Puts together the even playout (`playout.rs`) and the touch (`touchpad.rs`), and decides
//! what becomes of scrolling that is not played out yet when something else happens. It is
//! always scrolled, never dropped:
//!
//! * at once before a click, a key press and the end of a visit, and before another sender
//!   scrolls: these must find the page where the sender saw it,
//! * by the wheel if the touchpad can no longer be used.
//!
//! The Windows calls are behind [`Surface`], so this is tested on any platform.

use std::time::Instant;

use input_event::{Event, KeyboardEvent, PointerEvent};

use crate::EmulationHandle;
use crate::playout::{Distance, Playout, TICK};
use crate::touchpad::{Frame, Planner};

/// the step has to go by the wheel
#[derive(Debug, PartialEq)]
pub(crate) struct Unavailable;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InjectError {
    /// the touch is gone, but a new one can be started
    TouchLost,
    Failed,
}

/// Where the scrolling goes.
pub(crate) trait Surface {
    /// Whether a touch can scroll now, and if so, whether the user reversed its direction.
    /// Creates what is needed for that.
    fn ready(&mut self, now: Instant) -> Option<bool>;
    /// Inject the frames in order, up to the first error.
    fn inject(&mut self, frames: &[Frame]) -> Result<(), InjectError>;
    /// The touchpad does not work. Contacts may still be down for Windows: take them away.
    fn give_up(&mut self, now: Instant);
    /// scroll with wheel events instead
    fn wheel(&mut self, handle: EmulationHandle, distance: Distance);
}

/// when [`TouchScroll::advance`] has to be called next
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Wake {
    /// scrolling is played out, be precise
    Tick(Instant),
    /// the touch ends then, unless something is scrolled before
    End(Instant),
}

/// Whether this has to wait for the scrolling before it. A click lands on what is under the
/// pointer and a key press goes on from what is in view. Movement of the pointer does not wait,
/// and neither does it end the playout.
pub(crate) fn follows_scrolling(event: &Event) -> bool {
    match event {
        Event::Pointer(PointerEvent::Button { .. }) => true,
        Event::Pointer(_) => false,
        Event::Keyboard(KeyboardEvent::Key { state, .. }) => *state != 0,
        // also sent when a visit ends
        Event::Keyboard(KeyboardEvent::Modifiers { .. }) => true,
    }
}

pub(crate) struct TouchScroll<S> {
    pub(crate) surface: S,
    planner: Planner,
    playout: Playout,
    /// the handle (peer session) whose scrolling this is
    owner: Option<EmulationHandle>,
    next_tick: Option<Instant>,
}

impl<S: Surface> TouchScroll<S> {
    pub(crate) fn new(surface: S) -> Self {
        Self {
            surface,
            planner: Planner::default(),
            playout: Playout::default(),
            owner: None,
            next_tick: None,
        }
    }

    /// `handle` scrolled by `distance` (positive is right and down) at `time` on its own clock
    /// (0: unknown).
    pub(crate) fn scroll(
        &mut self,
        handle: EmulationHandle,
        now: Instant,
        time: u32,
        distance: Distance,
    ) -> Result<(), Unavailable> {
        if self.owner.is_some_and(|owner| owner != handle) {
            self.lift(now);
        }
        if self.surface.ready(now).is_none() {
            self.lift(now);
            return Err(Unavailable);
        }
        self.owner = Some(handle);
        let was_idle = self.playout.is_idle();
        let step = self.playout.push(now, time, distance);
        if was_idle {
            self.next_tick = Some(now + TICK);
        }
        self.deliver(now, step);
        Ok(())
    }

    /// Do what is due at `now`, see [`Self::next_wake`].
    pub(crate) fn advance(&mut self, now: Instant) {
        if self.playout.is_idle() {
            if let Some(frames) = self.planner.finish_if_idle(now) {
                self.end(now, &frames);
            }
            return;
        }
        match self.next_tick {
            Some(at) if now < at => return,
            // keeps the rhythm if a tick is a little late
            Some(at) if now < at + TICK => self.next_tick = Some(at + TICK),
            _ => self.next_tick = Some(now + TICK),
        }
        let step = self.playout.advance(now);
        self.deliver(now, step);
    }

    /// `None` if nothing is to be done until the next scrolling
    pub(crate) fn next_wake(&self) -> Option<Wake> {
        if !self.playout.is_idle() {
            return self.next_tick.map(Wake::Tick);
        }
        self.planner.deadline().map(Wake::End)
    }

    /// Scroll what is not played out yet, now.
    pub(crate) fn flush(&mut self, now: Instant) {
        let rest = self.playout.flush();
        self.deliver(now, rest);
    }

    /// Scroll the rest and end the touch, before something else scrolls or the session ends.
    pub(crate) fn lift(&mut self, now: Instant) {
        self.flush(now);
        self.playout = Playout::default();
        let frames = self.planner.lift();
        self.end(now, &frames);
    }

    /// The same if the touch is that of `handle`.
    pub(crate) fn lift_handle(&mut self, handle: EmulationHandle, now: Instant) {
        if self.owner == Some(handle) {
            self.lift(now);
        }
    }

    pub(crate) fn is_touching(&self) -> bool {
        self.planner.is_touching()
    }

    fn deliver(&mut self, now: Instant, step: Distance) {
        let Some(owner) = self.owner.filter(|_| step != [0.; 2]) else {
            return;
        };
        // asked again for every step: it may have been turned off since the last event
        if let Some(reversed) = self.surface.ready(now) {
            // the second attempt is for a touch that Windows lost: a new one, once
            for attempt in 0..2 {
                let frames = self.planner.scroll(now, step[0], step[1], reversed);
                let Err(error) = self.surface.inject(&frames) else {
                    return;
                };
                self.planner.reset();
                if error != InjectError::TouchLost || attempt == 1 {
                    self.surface.give_up(now);
                    break;
                }
            }
        }
        let rest = self.playout.flush();
        self.surface
            .wheel(owner, [step[0] + rest[0], step[1] + rest[1]]);
    }

    fn end(&mut self, now: Instant, frames: &[Frame]) {
        self.owner = None;
        if !frames.is_empty() && self.surface.inject(frames) == Err(InjectError::Failed) {
            self.surface.give_up(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playout::tests::measured_link;
    use crate::touchpad::IDLE_END;
    use crate::touchpad::tests::Windows;
    use input_event::BTN_LEFT;
    use std::time::Duration;

    const MS: Duration = Duration::from_millis(1);

    #[derive(Default)]
    struct Fake {
        unusable: bool,
        windows: Windows,
        /// errors of the next injections
        errors: Vec<InjectError>,
        injections: usize,
        lifts: usize,
        given_up: bool,
        wheel: Vec<(EmulationHandle, Distance)>,
    }

    impl Surface for Fake {
        fn ready(&mut self, _: Instant) -> Option<bool> {
            (!self.unusable && !self.given_up).then_some(false)
        }

        fn inject(&mut self, frames: &[Frame]) -> Result<(), InjectError> {
            if let Some(error) = self.errors.pop() {
                self.windows.lose_touch();
                return Err(error);
            }
            self.windows.feed(frames, false);
            self.injections += usize::from(!frames.is_empty());
            self.lifts += frames.iter().filter(|f| !f.touching).count();
            Ok(())
        }

        fn give_up(&mut self, _: Instant) {
            self.given_up = true;
        }

        fn wheel(&mut self, handle: EmulationHandle, distance: Distance) {
            self.wheel.push((handle, distance));
        }
    }

    type Scroller = TouchScroll<Fake>;

    fn scroller() -> (Scroller, Instant) {
        (TouchScroll::new(Fake::default()), Instant::now())
    }

    impl Scroller {
        /// the task of the backend, until `end`
        fn run(&mut self, end: Instant) {
            while let Some(Wake::Tick(at) | Wake::End(at)) = self.next_wake() {
                if at > end {
                    return;
                }
                self.advance(at);
            }
        }

        /// 8 pixels down every 8 ms; returns when the last event came
        fn steady(&mut self, start: Instant, events: u32) -> Instant {
            for i in 0..events {
                let now = start + MS * 8 * i;
                self.run(now);
                self.scroll(1, now, 1000 + 8 * i, [0., 8.]).unwrap();
            }
            start + MS * 8 * (events - 1)
        }

        fn scrolled(&self) -> f64 {
            self.surface.windows.scrolled[1]
        }
    }

    #[track_caller]
    fn assert_close(value: f64, wanted: f64) {
        assert!((value - wanted).abs() <= 2.5, "{value} instead of {wanted}");
    }

    #[test]
    fn the_first_movement_starts_the_touch_at_once() {
        let (mut s, now) = scroller();
        s.scroll(1, now, 5, [0., 2.]).unwrap();
        // down, the jump, and a first part of the step
        assert_eq!(s.surface.windows.frames, 3);
        assert_eq!(s.next_wake(), Some(Wake::Tick(now + TICK)));
    }

    #[test]
    fn a_single_step_is_done_soon_and_the_touch_ends_after_the_idle_time() {
        for time in [0, 5] {
            let (mut s, now) = scroller();
            s.scroll(1, now, time, [0., 10.]).unwrap();
            s.run(now + MS * 60);
            let Some(Wake::End(end)) = s.next_wake() else {
                panic!("still scrolling after 60 ms")
            };
            assert_close(s.scrolled(), 10.);
            assert!((now + IDLE_END..=now + IDLE_END + MS * 60).contains(&end));
            s.advance(end - MS);
            assert!(s.is_touching());
            s.advance(end);
            assert!(!s.is_touching());
            assert_eq!(s.surface.lifts, 1);
            // nothing to wake up for
            assert_eq!(s.next_wake(), None);
        }
    }

    #[test]
    fn a_click_finds_the_page_where_it_belongs() {
        let (mut s, start) = scroller();
        let now = s.steady(start, 50);
        assert!(s.scrolled() < 400. - 100. / 8., "{}", s.scrolled());
        s.flush(now);
        assert_close(s.scrolled(), 400.);
        // the touch goes on, and so does the scrolling, evenly
        assert!(s.is_touching());
        s.flush(now);
        for i in 1..=50 {
            let now = now + MS * 8 * i;
            let before = s.scrolled();
            s.run(now);
            s.scroll(1, now, 1392 + 8 * i, [0., 8.]).unwrap();
            assert!(s.scrolled() - before < 17., "{i}");
        }
        s.run(now + Duration::from_secs(2));
        assert_close(s.scrolled(), 800.);
        assert_eq!(s.surface.lifts, 1);
    }

    #[test]
    fn what_waits_for_the_scrolling() {
        let key = |state| {
            Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key: 30,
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
        for event in [key(1), button(1), button(0), modifiers] {
            assert!(follows_scrolling(&event), "{event:?}");
        }
        let motion = Event::Pointer(PointerEvent::Motion {
            time: 0,
            dx: 1.,
            dy: 1.,
        });
        assert!(!follows_scrolling(&key(0)));
        assert!(!follows_scrolling(&motion));
    }

    #[test]
    fn lifting_scrolls_the_rest_first() {
        let (mut s, start) = scroller();
        let now = s.steady(start, 20);
        s.lift_handle(2, now);
        assert!(s.is_touching(), "not the touch of 2");
        s.lift_handle(1, now);
        assert_close(s.scrolled(), 160.);
        assert_eq!(s.surface.lifts, 1);
        assert_eq!(s.next_wake(), None);
        assert!(s.surface.wheel.is_empty());
        s.lift(now);
        assert_eq!(s.surface.lifts, 1);
    }

    #[test]
    fn each_sender_has_its_own_touch() {
        let (mut s, start) = scroller();
        let now = s.steady(start, 20);
        // its clock has nothing to do with the other one's
        s.scroll(2, now, 4_000_000_000, [0., -50.]).unwrap();
        assert_eq!(s.surface.lifts, 1);
        // the 160 of the first one are done, plus the start of the new touch
        assert!((140. ..163.).contains(&s.scrolled()), "{}", s.scrolled());
        s.lift_handle(1, now);
        assert!(s.is_touching());
        s.run(now + Duration::from_secs(1));
        assert_close(s.scrolled(), 110.);
        assert_eq!(s.surface.lifts, 2);
    }

    #[test]
    fn without_the_touchpad_the_rest_goes_by_the_wheel() {
        // noticed by the next tick, the next event and the end of the visit
        for case in 0..3 {
            let (mut s, start) = scroller();
            let now = s.steady(start, 20);
            let before = s.scrolled();
            s.surface.unusable = true;
            match case {
                0 => s.run(now + TICK),
                1 => assert_eq!(s.scroll(1, now, 1160, [0., 8.]), Err(Unavailable)),
                _ => s.lift_handle(1, now),
            }
            let [(1, [x, y])] = s.surface.wheel[..] else {
                panic!("{:?}", s.surface.wheel)
            };
            assert_eq!(x, 0.);
            assert_close(before + y, 160.);
            s.run(now + Duration::from_secs(1));
            assert_eq!(s.surface.wheel.len(), 1);
            assert!(!s.is_touching());
            assert_eq!(s.next_wake(), None);
        }
    }

    #[test]
    fn a_lost_touch_is_replaced() {
        let (mut s, start) = scroller();
        let now = s.steady(start, 20);
        s.surface.errors = vec![InjectError::TouchLost];
        s.run(now + Duration::from_secs(1));
        assert_close(s.scrolled(), 160.);
        assert!(s.surface.wheel.is_empty() && !s.surface.given_up);
    }

    #[test]
    fn when_the_injection_fails_the_rest_goes_by_the_wheel() {
        for errors in [
            vec![InjectError::Failed],
            vec![InjectError::TouchLost, InjectError::TouchLost],
        ] {
            let (mut s, start) = scroller();
            let now = s.steady(start, 20);
            let before = s.scrolled();
            s.surface.errors = errors;
            s.run(now + Duration::from_secs(1));
            assert!(s.surface.given_up);
            let [(1, [_, y])] = s.surface.wheel[..] else {
                panic!("{:?}", s.surface.wheel)
            };
            assert_close(before + y, 160.);
            assert_eq!(s.next_wake(), None);
            assert_eq!(s.scroll(1, now, 2000, [0., 1.]), Err(Unavailable));
        }
    }

    /// The small steps go through the same model of Windows as the planner's own tests.
    #[test]
    fn the_distance_on_windows_is_right_over_a_bad_link() {
        for speed in [60., 400., 1000., 4000., 12_000.] {
            // swings, so that it also turns around
            let arrivals = measured_link(3, 8000., |t| speed * (t / 700.).sin() + speed / 4.);
            let wanted: f64 = arrivals.iter().map(|a| a.distance).sum();
            for timed in [true, false] {
                let (mut s, start) = scroller();
                for a in &arrivals {
                    let now = start + Duration::from_secs_f64(a.at / 1000.);
                    s.run(now);
                    let time = if timed { a.time } else { 0 };
                    s.scroll(1, now, time, [0., a.distance]).unwrap();
                }
                s.run(start + Duration::from_secs(20));
                assert_eq!(s.next_wake(), None);
                let allowed = 4. + arrivals.iter().map(|a| a.distance.abs()).sum::<f64>() * 0.002;
                let scrolled = s.scrolled();
                assert!(
                    (scrolled - wanted).abs() <= allowed,
                    "{speed}: {scrolled} instead of {wanted}"
                );
            }
        }
    }
}
