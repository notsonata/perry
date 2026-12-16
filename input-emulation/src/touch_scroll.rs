//! Trackpad scrolling on its way to the virtual touchpad (ADR 0003, decision 3).
//!
//! Puts together the even playout (`playout.rs`) and the touch (`touchpad.rs`), and decides
//! what becomes of scrolling that is not played out yet when something else happens. It is
//! always scrolled, never dropped:
//!
//! * at once before a click, a key press and the end of a visit, and before another sender
//!   scrolls: these must find the page where the sender saw it,
//! * by the wheel if the touchpad can no longer be used. What the touchpad took of a step
//!   before an error is not scrolled again.
//!
//! The Windows calls are behind [`Surface`], so this is tested on any platform.

use std::time::{Duration, Instant};

use input_event::{Event, KeyboardEvent, PointerEvent};

use crate::EmulationHandle;
use crate::playout::{Distance, Playout, SCROLL_DELAY, TICK};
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

/// An injection that stopped at an error.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InjectFailure {
    pub(crate) error: InjectError,
    /// how many frames Windows took before it
    pub(crate) accepted: usize,
}

/// Where the scrolling goes.
pub(crate) trait Surface {
    /// Whether a touch can scroll now, and if so, whether the user reversed its direction.
    /// Creates what is needed for that. `touching` is whether a touch is running, which Windows
    /// may ignore silently from now on, for instance when a window that takes no direct input
    /// comes to the front.
    fn ready(&mut self, now: Instant, touching: bool) -> Option<bool>;
    /// Inject the frames in order, up to the first error.
    fn inject(&mut self, frames: &[Frame]) -> Result<(), InjectFailure>;
    /// After an error: contacts may still be down for Windows. Take them away, by destroying the
    /// device; the next `ready` makes a new one.
    fn discard_device(&mut self);
    /// The touchpad does not work: also [`Self::discard_device`], and no touch for a while.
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
            playout: Playout::new(SCROLL_DELAY),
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
        if self
            .surface
            .ready(now, self.planner.is_touching())
            .is_none()
        {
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
        self.playout = Playout::new(SCROLL_DELAY);
        let frames = self.planner.lift();
        self.end(now, &frames);
    }

    /// The same if the touch is that of `handle`.
    pub(crate) fn lift_handle(&mut self, handle: EmulationHandle, now: Instant) {
        if self.owner == Some(handle) {
            self.lift(now);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_touching(&self) -> bool {
        self.planner.is_touching()
    }

    fn deliver(&mut self, now: Instant, step: Distance) {
        let Some(owner) = self.owner.filter(|_| step != [0.; 2]) else {
            return;
        };
        // what the touchpad has not taken yet
        let mut missing = step;
        // the second attempt is for a touch that Windows lost: a new one, once
        for attempt in 0..2 {
            // asked again for every step: it may have been turned off since the last event, or
            // a window that ignores the touch may have come to the front
            let Some(reversed) = self.surface.ready(now, self.planner.is_touching()) else {
                if self.planner.is_touching() {
                    // it is not wanted any more, and its end is not to wait for the idle time
                    let rest = self.playout.flush();
                    missing = [missing[0] + rest[0], missing[1] + rest[1]];
                    self.playout = Playout::new(SCROLL_DELAY);
                    let frames = self.planner.lift();
                    self.end(now, &frames);
                }
                break;
            };
            let frames = self.planner.scroll(now, missing[0], missing[1], reversed);
            let Err(failure) = self.surface.inject(&frames) else {
                return;
            };
            // the frames Windows took have scrolled
            missing = frames
                .get(failure.accepted..)
                .unwrap_or_default()
                .iter()
                .fold([0.; 2], |sum, f| {
                    [sum[0] + f.scrolls[0], sum[1] + f.scrolls[1]]
                });
            self.planner.reset();
            if failure.error == InjectError::TouchLost && attempt == 0 {
                // no contact stays down when the new touch starts
                self.surface.discard_device();
            } else {
                self.surface.give_up(now);
                break;
            }
        }
        let rest = self.playout.flush();
        self.surface
            .wheel(owner, [missing[0] + rest[0], missing[1] + rest[1]]);
    }

    fn end(&mut self, now: Instant, frames: &[Frame]) {
        self.owner = None;
        if frames.is_empty() {
            return;
        }
        if let Err(failure) = self.surface.inject(frames) {
            // a lift that failed may have left contacts down, whichever the error
            match failure.error {
                InjectError::Failed => self.surface.give_up(now),
                InjectError::TouchLost => self.surface.discard_device(),
            }
        }
    }
}

/// How long the answer about the window in front holds if it stays in front, unless a touch
/// is running.
pub(crate) const LOOK_VALID: Duration = Duration::from_secs(1);

/// What was found out about the window in front, `W` being how it is told apart: whether input
/// from Perry does not reach it the usual way. Finding out takes a probe, which the input
/// helper may need up to 50 ms for, so it is not done for every scroll event while it is no.
pub(crate) struct Looked<W> {
    last: Option<(W, Instant, bool)>,
}

impl<W: Copy + PartialEq> Looked<W> {
    pub(crate) const fn new() -> Self {
        Self { last: None }
    }

    /// The answer if it holds for `window` at `now`: for [`LOOK_VALID`], and for as long as the
    /// window stays in front while `touching`. A probe during a touch would only disturb it.
    pub(crate) fn recall(&self, window: W, now: Instant, touching: bool) -> Option<bool> {
        let (seen, at, answer) = self.last?;
        let fresh = now.saturating_duration_since(at) < LOOK_VALID;
        (seen == window && (fresh || touching)).then_some(answer)
    }

    pub(crate) fn remember(&mut self, window: W, now: Instant, answer: bool) {
        self.last = Some((window, now, answer));
    }
}

/// How often one call may wait for Windows: about a millisecond at worst, which is all this can
/// hold up the thread for.
pub(crate) const MAX_PAUSES: u32 = 8;

/// Inject the frames in order. `Err` is how many were accepted before the first error, and the
/// error. `too_soon` is the error that says that a frame has to wait a moment (`pause`) and be
/// sent again, at most [`MAX_PAUSES`] times in all.
pub(crate) fn inject_in_order(
    frames: &[Frame],
    mut send: impl FnMut(&Frame) -> Result<(), u32>,
    too_soon: u32,
    mut pause: impl FnMut(),
) -> Result<(), (usize, u32)> {
    let mut pauses = 0;
    for (accepted, frame) in frames.iter().enumerate() {
        loop {
            match send(frame) {
                Ok(()) => break,
                Err(code) if code == too_soon && pauses < MAX_PAUSES => {
                    pauses += 1;
                    pause();
                }
                Err(code) => return Err((accepted, code)),
            }
        }
    }
    Ok(())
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
        /// errors of the next injections, and how many frames each takes before it (at most
        /// all but the last)
        errors: Vec<(InjectError, usize)>,
        injections: usize,
        lifts: usize,
        given_up: bool,
        /// the device was destroyed, which ends the contacts
        discarded: usize,
        wheel: Vec<(EmulationHandle, Distance)>,
    }

    impl Surface for Fake {
        fn ready(&mut self, _: Instant, _: bool) -> Option<bool> {
            (!self.unusable && !self.given_up).then_some(false)
        }

        fn inject(&mut self, frames: &[Frame]) -> Result<(), InjectFailure> {
            if let Some((error, accepted)) = self.errors.pop() {
                let accepted = accepted.min(frames.len().saturating_sub(1));
                self.windows.feed(&frames[..accepted], false);
                self.lifts += frames[..accepted].iter().filter(|f| !f.touching).count();
                if error == InjectError::TouchLost {
                    self.windows.lose_touch();
                }
                return Err(InjectFailure { error, accepted });
            }
            self.windows.feed(frames, false);
            self.injections += usize::from(!frames.is_empty());
            self.lifts += frames.iter().filter(|f| !f.touching).count();
            Ok(())
        }

        fn discard_device(&mut self) {
            self.discarded += 1;
            self.windows.lose_touch();
        }

        fn give_up(&mut self, _: Instant) {
            self.given_up = true;
            self.discard_device();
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
        s.surface.errors = vec![(InjectError::TouchLost, 0)];
        s.run(now + Duration::from_secs(1));
        assert_close(s.scrolled(), 160.);
        // Windows has no contact of the old touch left when the new one starts: the model
        // would not take the new touch otherwise
        assert_eq!(s.surface.discarded, 1);
        assert!(s.surface.wheel.is_empty() && !s.surface.given_up);
    }

    #[test]
    fn when_the_injection_fails_the_rest_goes_by_the_wheel() {
        for errors in [
            vec![(InjectError::Failed, 0)],
            vec![(InjectError::TouchLost, 0), (InjectError::TouchLost, 0)],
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

    /// A long step is many frames, some of which Windows took before the error: those are not
    /// scrolled again, neither by the new touch nor by the wheel.
    #[test]
    fn what_windows_took_before_an_error_is_not_scrolled_again() {
        for error in [InjectError::Failed, InjectError::TouchLost] {
            // 50,000 pixels are three frames, and the touch has to start again in the middle
            for accepted in 0..12 {
                let (mut s, now) = scroller();
                s.scroll(1, now, 0, [0., 1.]).unwrap();
                s.surface.errors = vec![(error, accepted)];
                s.deliver(now + MS * 20, [0., 50_000.]);
                s.run(now + Duration::from_secs(2));
                let by_wheel: f64 = s.surface.wheel.iter().map(|(_, [x, y])| x + y).sum();
                let total = s.scrolled() + by_wheel;
                assert!(
                    (total - 50_001.).abs() <= 5.,
                    "{error:?} after {accepted} frames: {total}"
                );
                assert_eq!(s.surface.given_up, error == InjectError::Failed);
                assert_eq!(s.surface.discarded, 1);
                assert_eq!(s.next_wake(), None);
            }
        }
    }

    #[test]
    fn a_failed_lift_leaves_no_contact() {
        for (error, given_up) in [(InjectError::Failed, true), (InjectError::TouchLost, false)] {
            let (mut s, start) = scroller();
            let now = s.steady(start, 20);
            // everything is played out, the touch waits for its end
            s.run(now + MS * 100);
            assert!(s.is_touching());
            s.surface.errors = vec![(error, 0)];
            s.run(now + Duration::from_secs(1));
            assert!(!s.is_touching());
            assert_eq!(s.surface.discarded, 1, "{error:?}");
            assert_eq!(s.surface.given_up, given_up);
            assert_close(s.scrolled(), 160.);
            assert!(s.surface.wheel.is_empty());
        }
    }

    /// An elevated window that came to the front: Windows would ignore the frames.
    #[test]
    fn a_touch_that_cannot_go_on_ends_at_once() {
        let (mut s, start) = scroller();
        let now = s.steady(start, 20);
        let before = s.scrolled();
        let frames = s.surface.windows.frames;
        s.surface.unusable = true;
        s.advance(now + TICK);
        assert!(!s.is_touching());
        assert_eq!(s.surface.lifts, 1);
        assert_eq!(s.next_wake(), None);
        // the rest goes by the wheel, and nothing is injected apart from the lift
        let [(1, [_, y])] = s.surface.wheel[..] else {
            panic!("{:?}", s.surface.wheel)
        };
        assert_close(before + y, 160.);
        assert_eq!(s.surface.windows.frames, frames + 2);
        // later events do not start a touch
        assert_eq!(s.scroll(1, now + TICK, 1200, [0., 8.]), Err(Unavailable));
        assert_eq!(s.surface.windows.frames, frames + 2);
        // and when the window is gone again, a new touch starts
        s.surface.unusable = false;
        s.scroll(1, now + MS * 500, 1300, [0., 8.]).unwrap();
        assert!(s.is_touching());
    }

    #[test]
    fn the_answer_about_the_window_in_front_holds() {
        let now = Instant::now();
        let mut looked = Looked::new();
        assert_eq!(looked.recall(1, now, false), None);
        looked.remember(1, now, true);
        assert_eq!(looked.recall(1, now + LOOK_VALID / 2, false), Some(true));
        // another window, or too old
        assert_eq!(looked.recall(2, now, false), None);
        assert_eq!(looked.recall(2, now, true), None);
        assert_eq!(looked.recall(1, now + LOOK_VALID, false), None);
        // during a touch only the window counts
        assert_eq!(looked.recall(1, now + LOOK_VALID * 60, true), Some(true));
        looked.remember(2, now + LOOK_VALID * 60, false);
        assert_eq!(looked.recall(2, now + LOOK_VALID * 61, false), None);
        assert_eq!(looked.recall(1, now + LOOK_VALID * 60, false), None);
    }

    #[test]
    fn frames_that_come_too_soon_wait_a_little_and_only_so_often() {
        const SOON: u32 = 21;
        let frames = [frame(), frame(), frame()];
        // the second frame needs one pause
        let (mut calls, mut pauses) = (0, 0);
        let result = inject_in_order(
            &frames,
            |_| {
                calls += 1;
                if calls == 2 { Err(SOON) } else { Ok(()) }
            },
            SOON,
            || pauses += 1,
        );
        assert_eq!((result, calls, pauses), (Ok(()), 4, 1));
        // always too soon: bounded, and the progress is told
        let (mut calls, mut pauses) = (0, 0);
        let result = inject_in_order(
            &frames,
            |_| {
                calls += 1;
                if calls == 1 { Ok(()) } else { Err(SOON) }
            },
            SOON,
            || pauses += 1,
        );
        assert_eq!(result, Err((1, SOON)));
        assert_eq!(pauses, MAX_PAUSES);
        assert_eq!(calls, 2 + MAX_PAUSES);
        // other errors stop at once
        let result = inject_in_order(&frames, |_| Err(87), SOON, || panic!());
        assert_eq!(result, Err((0, 87)));
    }

    fn frame() -> Frame {
        Frame {
            contacts: [(0, 0); 2],
            touching: true,
            time: 1,
            scrolls: [0.; 2],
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
