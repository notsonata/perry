//! Trackpad scrolling as a precision touchpad on Windows (ADR 0003, decision 3).
//!
//! Windows 11 can inject a synthetic precision touchpad. Two virtual fingers follow the scroll
//! distance of the sender, so the page moves with the fingers instead of trailing the small
//! wheel events by about 100 ms. This module is the pure part: it turns scroll steps in pixels
//! into the frames of the two contacts, and it knows nothing about Windows calls. Only the
//! reading of the settings and the injection are in `windows_touchpad.rs`, so everything here
//! is unit tested on any platform against a small model of how Windows reads the frames.
//!
//! What it relies on was measured on the PC (build 26300), see the decision:
//!
//! * Windows takes the speed from the timestamps of the frames, not from real time. A step of
//!   `mm` millimetres in `dt` seconds scrolls `3.78 * mm * (1 + v / 50)` pixels with `v = mm /
//!   dt` in mm/s, and `18.9 * mm` from 200 mm/s. Perry pretends a steady 40 mm/s, which is 6.803
//!   pixels per mm, so a point on the sender is a pixel. A step that would take more than 100 ms
//!   is sent as 100 ms and the distance follows from the formula.
//! * The first 2.7 mm of a touch are swallowed. They are used up by one jump after the touch
//!   down, so scrolling starts at once.
//! * The touch ends after [`IDLE_END`] without steps: a motionless frame with a late timestamp
//!   (so no inertia is left over), then the lift.
//! * Contacts must never leave the device or the page jumps. The device is 10 m wide, and a
//!   touch that gets near the edge is ended and started again in the middle.

use std::time::{Duration, Instant};

/// the device is this many 1/100 mm wide and high (10 m)
pub(crate) const DEVICE_SIZE: u32 = 1_000_000;
const CENTRE: f64 = (DEVICE_SIZE / 2) as f64;
/// distance between the two contacts, in 1/100 mm
const CONTACT_GAP: i32 = 2_000;

/// A contact is never moved further than this from the centre, so there is room for the
/// biggest frame (see [`MAX_CHUNK_PIXELS`]) before the edge of the device.
const SAFE_HALF: f64 = 400_000.;

/// The jump after the touch down per axis, in 1/100 mm. Both axes are used (the length of the
/// jump is 2.83 mm, more than the 2.7 mm that are swallowed), so one touch can scroll in either
/// direction and on both axes. Measured: 125 pixels wanted, 125 to 126 scrolled, vertical and
/// horizontal alike.
const JUMP_PER_AXIS: f64 = 200.;
const JUMP_TIME: u32 = 200;
/// the time of the touch down
const START_TIME: u32 = 1;
/// the motionless frame before the lift and the lift itself, in ms after the frame before
const SETTLE_TIME: u32 = 200;
const LIFT_TIME: u32 = 8;

/// How long after the last step the touch is ended.
pub(crate) const IDLE_END: Duration = Duration::from_millis(150);

/// pixels of one mm at 40 mm/s, which Perry pretends to scroll with
const PIXELS_PER_MM: f64 = 6.803;
const PRETEND_SPEED: f64 = 40.;
/// longest time between two frames that Windows takes as it is
const MAX_FRAME_MS: f64 = 100.;
/// Windows: pixels per mm at a speed `v` is `SLOW * (1 + v / 50)` ...
const SLOW_PIXELS_PER_MM: f64 = 3.78;
/// ... up to this speed in mm/s, and `FAST` above
const KNEE_SPEED: f64 = 200.;
const FAST_PIXELS_PER_MM: f64 = 18.9;

/// A step is split into frames that are not bigger than this, so that one frame is at most
/// about 106,000 units (1.06 m) wide, whatever arrives.
const MAX_CHUNK_PIXELS: f64 = 20_000.;
/// What one call is limited to per axis; more than any real step by far.
const MAX_CALL_PIXELS: f64 = 100_000.;

/// One frame of the two contacts, in the form it is injected.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Frame {
    /// x and y of both contacts in 1/100 mm, always inside the device
    pub(crate) contacts: [(i32, i32); 2],
    /// the fingers are on the surface (otherwise this frame is the lift)
    pub(crate) touching: bool,
    /// the timestamp in ms, which is what Windows takes the speed from
    pub(crate) time: u32,
    /// the pixels (right, down) that Windows scrolls with this frame: only the frames of a step
    /// have them, not the touch down, the jump and the lift. What is left if the injection
    /// stops before this frame.
    pub(crate) scrolls: [f64; 2],
}

struct Touch {
    /// the middle between the contacts, exact; only the rounded value is injected, so
    /// rounding errors do not add up
    pos: [f64; 2],
    time: u32,
    last_input: Instant,
}

/// Plans the frames of the touch. At most one touch exists at a time.
#[derive(Default)]
pub(crate) struct Planner {
    touch: Option<Touch>,
    /// Pixels that were too few for a frame of at least 1 ms, added to the next step.
    pending: [f64; 2],
    /// the rounding rest of the timestamp steps in ms, so the average speed is right
    rest_ms: f64,
    /// the direction of the jump of a new touch, per axis (-1 or 1; 0 is "not seen yet")
    jump_sign: [f64; 2],
}

impl Planner {
    /// Plan the frames for one scroll step. `dx` and `dy` are pixels: positive `dy` scrolls the
    /// page down, positive `dx` to the right. `reversed` mirrors the direction of the contacts
    /// (Windows' "scroll direction" of touchpads, where the page follows the fingers the other
    /// way). Returns the frames in order, starting with a new touch if there is none.
    pub(crate) fn scroll(&mut self, now: Instant, dx: f64, dy: f64, reversed: bool) -> Vec<Frame> {
        let mut out = Vec::new();
        let (dx, dy) = (limit(dx), limit(dy));
        let length = dx.hypot(dy);
        if length == 0. {
            return out;
        }
        let chunks = (length / MAX_CHUNK_PIXELS).ceil().max(1.);
        for _ in 0..chunks as u32 {
            self.step(now, dx / chunks, dy / chunks, reversed, &mut out);
        }
        if let Some(touch) = &mut self.touch {
            touch.last_input = now;
        }
        out
    }

    fn step(&mut self, now: Instant, dx: f64, dy: f64, reversed: bool, out: &mut Vec<Frame>) {
        let (px, py) = (dx + self.pending[0], dy + self.pending[1]);
        let pixels = px.hypot(py);
        if pixels == 0. {
            self.pending = [0.; 2];
            return;
        }
        // the time this step takes at the speed Perry pretends
        let wanted_ms = pixels / PIXELS_PER_MM / PRETEND_SPEED * 1000. + self.rest_ms;
        let rounded = wanted_ms.round();
        if rounded < 1. {
            // less than a frame is worth: keep it for the next step
            self.pending = [px, py];
            return;
        }
        self.pending = [0.; 2];
        let (ms, rest) = if rounded > MAX_FRAME_MS {
            (MAX_FRAME_MS, 0.)
        } else {
            (rounded, wanted_ms - rounded)
        };
        self.rest_ms = rest;
        // the distance that makes Windows scroll exactly `pixels` in `ms`
        let units = millimetres_for(pixels, ms / 1000.) * 100.;
        // scrolling down moves the contacts up, scrolling right moves them left
        let direction = if reversed { 1. } else { -1. };
        let motion = [
            direction * px / pixels * units,
            direction * py / pixels * units,
        ];

        if self.touch.as_ref().is_some_and(|t| !fits(t.pos, motion)) {
            self.end_touch(out);
        }
        if self.touch.is_none() {
            self.start_touch(now, motion, out);
        }
        let Some(touch) = &mut self.touch else {
            return;
        };
        touch.pos[0] += motion[0];
        touch.pos[1] += motion[1];
        touch.time = touch.time.saturating_add(ms as u32);
        out.push(Frame {
            scrolls: [px, py],
            ..frame(true, touch.pos, touch.time)
        });
    }

    /// Touch down in the middle and the jump that uses up the swallowed distance.
    fn start_touch(&mut self, now: Instant, motion: [f64; 2], out: &mut Vec<Frame>) {
        for (sign, m) in self.jump_sign.iter_mut().zip(motion) {
            if m != 0. {
                *sign = m.signum();
            } else {
                // Not used so far. The jump is a little longer than what is swallowed, so the
                // sides take turns, or many short scrolls would drift to one of them.
                *sign = if *sign < 0. { 1. } else { -1. };
            }
        }
        let mut pos = [CENTRE; 2];
        out.push(frame(true, pos, START_TIME));
        pos[0] += self.jump_sign[0] * JUMP_PER_AXIS;
        pos[1] += self.jump_sign[1] * JUMP_PER_AXIS;
        let time = START_TIME + JUMP_TIME;
        out.push(frame(true, pos, time));
        self.rest_ms = 0.;
        self.touch = Some(Touch {
            pos,
            time,
            last_input: now,
        });
    }

    /// A motionless frame with a late timestamp (so Windows has no inertia to continue with),
    /// then the lift.
    fn end_touch(&mut self, out: &mut Vec<Frame>) {
        if let Some(touch) = self.touch.take() {
            let time = touch.time.saturating_add(SETTLE_TIME);
            out.push(frame(true, touch.pos, time));
            out.push(frame(false, touch.pos, time.saturating_add(LIFT_TIME)));
        }
        self.pending = [0.; 2];
        self.rest_ms = 0.;
    }

    /// The frames that end the touch now, none if there is no touch.
    pub(crate) fn lift(&mut self) -> Vec<Frame> {
        let mut out = Vec::new();
        self.end_touch(&mut out);
        out
    }

    /// When the touch ends if no step comes before, none if there is no touch.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.touch.as_ref().map(|t| t.last_input + IDLE_END)
    }

    /// The frames that end the touch if it has been idle for [`IDLE_END`] at `now`.
    pub(crate) fn finish_if_idle(&mut self, now: Instant) -> Option<Vec<Frame>> {
        let deadline = self.deadline()?;
        (now >= deadline).then(|| self.lift())
    }

    /// Forget the touch without frames: Windows lost it (or was never told).
    pub(crate) fn reset(&mut self) {
        self.touch = None;
        self.pending = [0.; 2];
        self.rest_ms = 0.;
    }

    pub(crate) fn is_touching(&self) -> bool {
        self.touch.is_some()
    }
}

/// no NaN or infinity, and not more than a call is meant for
fn limit(pixels: f64) -> f64 {
    if pixels.is_finite() {
        pixels.clamp(-MAX_CALL_PIXELS, MAX_CALL_PIXELS)
    } else {
        0.
    }
}

/// would `pos` moved by `motion` still be in the area that is far enough from the edge
fn fits(pos: [f64; 2], motion: [f64; 2]) -> bool {
    (0..2).all(|i| (pos[i] + motion[i] - CENTRE).abs() <= SAFE_HALF)
}

/// The distance in mm that Windows scrolls `pixels` for when it takes `seconds`:
/// `pixels = 3.78 * mm * (1 + v / 50)` with `v = mm / seconds`, up to 200 mm/s, and
/// `18.9 * mm` above.
fn millimetres_for(pixels: f64, seconds: f64) -> f64 {
    let knee = FAST_PIXELS_PER_MM * KNEE_SPEED * seconds;
    if pixels >= knee {
        return pixels / FAST_PIXELS_PER_MM;
    }
    // a * mm^2 + 3.78 * mm - pixels = 0
    let a = SLOW_PIXELS_PER_MM / (50. * seconds);
    (-SLOW_PIXELS_PER_MM + (SLOW_PIXELS_PER_MM.powi(2) + 4. * a * pixels).sqrt()) / (2. * a)
}

fn frame(touching: bool, pos: [f64; 2], time: u32) -> Frame {
    let at =
        |centre: f64, offset: i32| (centre.round() as i32 + offset).clamp(0, DEVICE_SIZE as i32);
    let (x, y) = (pos[0], pos[1]);
    Frame {
        contacts: [
            (at(x, -CONTACT_GAP / 2), at(y, 0)),
            (at(x, CONTACT_GAP / 2), at(y, 0)),
        ],
        touching,
        time,
        scrolls: [0.; 2],
    }
}

/// What Windows says about the touchpad settings of the user (Settings > Bluetooth & devices >
/// Touchpad), as far as scrolling is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    /// "Scroll and zoom": two fingers pan
    pub(crate) pan_enabled: bool,
    /// the page follows the fingers the other way ("Scrolling direction")
    pub(crate) reversed: bool,
}

impl Default for Settings {
    /// what is assumed if the settings cannot be read
    fn default() -> Self {
        Self {
            pan_enabled: true,
            reversed: false,
        }
    }
}

/// bits of the 32-bit field at offset 16 of `TOUCHPAD_PARAMETERS_V1`, which holds the user
/// settings: `allowActiveWhenMousePresent` is bit 0, `panEnabled` bit 7,
/// `scrollDirectionReversed` bit 9
const PAN_ENABLED_BIT: u32 = 1 << 7;
const REVERSED_BIT: u32 = 1 << 9;

impl Settings {
    pub(crate) fn from_bits(bits: u32) -> Self {
        Self {
            pan_enabled: bits & PAN_ENABLED_BIT != 0,
            reversed: bits & REVERSED_BIT != 0,
        }
    }
}

/// how often the settings are read again: not for every step, and a change in the settings
/// takes effect within a few seconds
pub(crate) const REREAD_INTERVAL: Duration = Duration::from_secs(3);

/// Keeps the last [`Settings`] for [`REREAD_INTERVAL`].
pub(crate) struct SettingsWatcher {
    read: fn() -> Option<Settings>,
    last: Option<(Instant, Settings)>,
}

impl SettingsWatcher {
    pub(crate) fn new(read: fn() -> Option<Settings>) -> Self {
        Self { read, last: None }
    }

    /// the settings now; the defaults if they cannot be read
    pub(crate) fn get(&mut self, now: Instant) -> Settings {
        let stale = self
            .last
            .is_none_or(|(at, _)| now.saturating_duration_since(at) >= REREAD_INTERVAL);
        if stale {
            let settings = (self.read)().unwrap_or_default();
            if self.last.is_some_and(|(_, last)| last != settings) {
                log::debug!("touchpad settings changed: {settings:?}");
            }
            self.last = Some((now, settings));
        }
        self.last.map(|(_, settings)| settings).unwrap_or_default()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What Windows makes of the frames, built from the measurements: the first 2.7 mm of
    /// a touch are swallowed, the rest scrolls `3.78 * (1 + v / 50)` pixels per mm with `v` of
    /// the frame, from 200 mm/s `18.9`. Scrolling down moves the contacts up.
    #[derive(Default)]
    pub(crate) struct Windows {
        last: Option<Frame>,
        swallow: f64,
        /// pixels scrolled down and to the right
        pub(crate) scrolled: [f64; 2],
        pub(crate) frames: usize,
    }

    const SWALLOWED_MM: f64 = 2.7;

    impl Windows {
        /// the touch is gone without a lift
        pub(crate) fn lose_touch(&mut self) {
            self.last = None;
        }

        pub(crate) fn feed(&mut self, frames: &[Frame], reversed: bool) {
            for &frame in frames {
                self.frame(frame, reversed);
            }
        }

        fn frame(&mut self, frame: Frame, reversed: bool) {
            self.frames += 1;
            // both contacts are always at the same height and a fixed distance apart
            let [(ax, ay), (bx, by)] = frame.contacts;
            assert_eq!((bx - ax, by - ay), (CONTACT_GAP, 0), "{frame:?}");
            for (x, y) in frame.contacts {
                for v in [x, y] {
                    assert!((0..=DEVICE_SIZE as i32).contains(&v), "outside: {frame:?}");
                }
            }
            let Some(last) = self.last else {
                // touch down
                assert!(frame.touching);
                assert_eq!(frame.time, START_TIME);
                self.swallow = SWALLOWED_MM;
                self.last = Some(frame);
                return;
            };
            if !frame.touching {
                self.last = None;
                return;
            }
            assert!(frame.time > last.time, "time must advance: {frame:?}");
            let seconds = f64::from(frame.time - last.time) / 1000.;
            let d = [
                f64::from(frame.contacts[0].0 - last.contacts[0].0) / 100.,
                f64::from(frame.contacts[0].1 - last.contacts[0].1) / 100.,
            ];
            self.last = Some(frame);
            let length = d[0].hypot(d[1]);
            if length == 0. {
                return;
            }
            let used = length.min(self.swallow);
            self.swallow -= used;
            let mm = length - used;
            let v = length / seconds;
            let per_mm = if v >= KNEE_SPEED {
                FAST_PIXELS_PER_MM
            } else {
                SLOW_PIXELS_PER_MM * (1. + v / 50.)
            };
            let pixels = mm * per_mm;
            let direction = if reversed { 1. } else { -1. };
            for (scrolled, d) in self.scrolled.iter_mut().zip(d) {
                *scrolled += direction * d / length * pixels;
            }
        }
    }

    fn start() -> Instant {
        Instant::now()
    }

    /// Feeds the steps, 8 ms apart, and ends the touch. Returns what Windows scrolled.
    fn run(steps: &[(f64, f64)], reversed: bool) -> ([f64; 2], usize) {
        let mut planner = Planner::default();
        let mut windows = Windows::default();
        let mut now = start();
        for &(dx, dy) in steps {
            windows.feed(&planner.scroll(now, dx, dy, reversed), reversed);
            now += Duration::from_millis(8);
        }
        windows.feed(&planner.lift(), reversed);
        assert!(!planner.is_touching());
        (windows.scrolled, windows.frames)
    }

    #[track_caller]
    fn assert_close(scrolled: f64, wanted: f64) {
        // about 2%, and what the start of a touch leaves over (about a pixel) for short ones
        let allowed = wanted.abs() * 0.02 + 2.;
        assert!(
            (scrolled - wanted).abs() <= allowed,
            "wanted {wanted}, Windows scrolled {scrolled}"
        );
    }

    #[test]
    fn the_start_of_a_touch() {
        let mut planner = Planner::default();
        let frames = planner.scroll(start(), 0., 10., false);
        // down in the middle, the jump, then the step
        assert_eq!(frames.len(), 3);
        let centre = (DEVICE_SIZE / 2) as i32;
        assert_eq!(
            frames[0],
            Frame {
                contacts: [(centre - 1000, centre), (centre + 1000, centre)],
                touching: true,
                time: 1,
                scrolls: [0.; 2],
            }
        );
        // only the step itself scrolls
        assert_eq!(frames[2].scrolls, [0., 10.]);
        assert!(frames[..2].iter().all(|f| f.scrolls == [0.; 2]));
        // scrolling down: the contacts go up (smaller y), on both axes in the same sense
        assert_eq!(frames[1].time, 201);
        assert_eq!(frames[1].contacts[0], (centre - 1000 - 200, centre - 200));
        assert_eq!(frames[1].contacts[1], (centre + 1000 - 200, centre - 200));
        assert!(frames.iter().all(|f| f.touching));
        // 10 pixels are 1.47 mm, which take 37 ms at 40 mm/s
        assert_eq!(frames[2].time, 201 + 37);
        assert!(frames[2].contacts[0].1 < frames[1].contacts[0].1);
        assert_eq!(frames[2].contacts[0].0, frames[1].contacts[0].0);
    }

    #[test]
    fn directions() {
        let move_of = |dx, dy, reversed| {
            let mut planner = Planner::default();
            let frames = planner.scroll(start(), dx, dy, reversed);
            let [.., a, b] = frames[..] else {
                panic!("{frames:?}")
            };
            (
                b.contacts[0].0 - a.contacts[0].0,
                b.contacts[0].1 - a.contacts[0].1,
            )
        };
        // down: up, right: left
        let (x, y) = move_of(0., 10., false);
        assert_eq!((x, y < 0), (0, true));
        let (x, y) = move_of(0., -10., false);
        assert_eq!((x, y > 0), (0, true));
        let (x, y) = move_of(10., 0., false);
        assert_eq!((x < 0, y), (true, 0));
        let (x, y) = move_of(-10., 0., false);
        assert_eq!((x > 0, y), (true, 0));
        // mirrored when the user reversed the direction of the touchpad
        let (x, y) = move_of(0., 10., true);
        assert_eq!((x, y > 0), (0, true));
        let (x, y) = move_of(10., 0., true);
        assert_eq!((x > 0, y), (true, 0));
        // diagonal
        let (x, y) = move_of(10., 10., false);
        assert!(x < 0 && y < 0 && (x - y).abs() <= 1);
    }

    #[test]
    fn the_jump_follows_the_direction_of_the_step() {
        let jump_of = |dx, dy| {
            let mut planner = Planner::default();
            let frames = planner.scroll(start(), dx, dy, false);
            (
                frames[1].contacts[0].0 - frames[0].contacts[0].0,
                frames[1].contacts[0].1 - frames[0].contacts[0].1,
            )
        };
        assert_eq!(jump_of(0., 5.), (-200, -200));
        assert_eq!(jump_of(0., -5.), (-200, 200));
        assert_eq!(jump_of(5., 0.), (-200, -200));
        assert_eq!(jump_of(-5., 0.), (200, -200));
        assert_eq!(jump_of(-5., -5.), (200, 200));
    }

    #[test]
    fn slow_scrolling_scrolls_what_was_asked() {
        // 3000 events of half a pixel
        let steps = vec![(0., 0.5); 3000];
        let ([x, y], _) = run(&steps, false);
        assert_close(y, 1500.);
        assert!(x.abs() < 2., "{x}");
        // and of a tenth, which is less than a millisecond each
        let steps = vec![(0., 0.1); 5000];
        let ([_, y], _) = run(&steps, false);
        assert_close(y, 500.);
    }

    #[test]
    fn typical_trackpad_steps() {
        for step in [1., 2.3, 7., 20.] {
            let steps = vec![(0., step); 400];
            let ([_, y], _) = run(&steps, false);
            assert_close(y, 400. * step);
        }
    }

    #[test]
    fn fast_scrolling_scrolls_what_was_asked() {
        // steps that take more than 100 ms at 40 mm/s: the speed is made up by the distance
        for step in [28., 60., 150., 400., 1500., 8000.] {
            let steps = vec![(0., step); 40];
            let ([_, y], _) = run(&steps, false);
            assert_close(y, 40. * step);
        }
    }

    #[test]
    fn the_formula_is_inverted_exactly() {
        for seconds in [0.001, 0.004, 0.037, 0.1] {
            for pixels in [0.1, 1., 10., 27., 100., 378., 379., 5000., 1e5] {
                let mm = millimetres_for(pixels, seconds);
                let v = mm / seconds;
                let back = if v >= KNEE_SPEED {
                    FAST_PIXELS_PER_MM * mm
                } else {
                    SLOW_PIXELS_PER_MM * mm * (1. + v / 50.)
                };
                assert!(
                    (back - pixels).abs() <= pixels * 1e-9,
                    "{pixels} px in {seconds} s: {back}"
                );
            }
        }
    }

    #[test]
    fn a_step_over_100_ms_is_sent_as_100_ms() {
        let mut planner = Planner::default();
        let frames = planner.scroll(start(), 0., 1000., false);
        let [.., a, b] = frames[..] else {
            panic!("{frames:?}")
        };
        assert_eq!(b.time - a.time, 100);
        // 1000 px at 100 ms is above 200 mm/s: 18.9 px per mm
        let mm = f64::from(a.contacts[0].1 - b.contacts[0].1) / 100.;
        assert!((mm - 1000. / 18.9).abs() < 0.02, "{mm}");
    }

    #[test]
    fn mixed_speeds() {
        let mut steps = Vec::new();
        let mut wanted = 0.;
        for i in 0..600 {
            let step = match i % 40 {
                0..=9 => 0.4,
                10..=19 => 3.,
                20..=24 => 90.,
                25..=29 => 12.,
                30..=37 => 1.,
                _ => 250.,
            };
            steps.push((0., step));
            wanted += step;
        }
        let ([_, y], _) = run(&steps, false);
        assert_close(y, wanted);
    }

    #[test]
    fn reversing_and_both_axes() {
        let mut steps = Vec::new();
        for i in 0..300 {
            steps.push((0., if (i / 25) % 2 == 0 { 5. } else { -5. }));
        }
        let ([x, y], _) = run(&steps, false);
        // 12 swings of 25 steps: back where it started
        assert!(y.abs() <= 2., "{y}");
        assert!(x.abs() <= 2., "{x}");

        // a long scroll down, then up by a little less
        let mut steps = vec![(0., 8.); 500];
        steps.extend(vec![(0., -8.); 350]);
        let ([_, y], _) = run(&steps, false);
        assert_close(y, 150. * 8.);

        // horizontal and vertical in the same touch
        let mut steps = vec![(6., 0.); 100];
        steps.extend(vec![(0., 6.); 100]);
        steps.extend(vec![(-6., 6.); 100]);
        steps.extend(vec![(-6., -3.); 100]);
        let ([x, y], _) = run(&steps, false);
        assert_close(x, 600. - 600. - 600.);
        assert_close(y, 600. + 600. - 300.);
    }

    #[test]
    fn a_reversed_touchpad_still_scrolls_what_was_asked() {
        let steps = vec![(2., 5.); 300];
        let ([x, y], _) = run(&steps, true);
        assert_close(x, 600.);
        assert_close(y, 1500.);
    }

    #[test]
    fn very_long_scrolls_start_again_in_the_middle_and_lose_nothing() {
        // 400,000 pixels are 59 m of fingers on a device of 10 m
        let steps = vec![(0., 100.); 4000];
        let ([_, y], frames) = run(&steps, false);
        assert_close(y, 400_000.);
        // it took several touches
        assert!(frames > 4000 + 10, "{frames}");
        // and the same sideways and backwards
        let steps = vec![(-50., 0.); 4000];
        let ([x, _], _) = run(&steps, false);
        assert_close(x, -200_000.);
        let steps = vec![(0., -1000.); 400];
        let ([_, y], _) = run(&steps, true);
        assert_close(y, -400_000.);
    }

    #[test]
    fn the_frames_say_what_they_scroll() {
        let mut planner = Planner::default();
        let (mut asked, mut planned) = ([0.; 2], [0.; 2]);
        // small, long and chunked steps, also over the edge, in both directions
        for (dx, dy) in [
            (0., 0.1),
            (3., -2.),
            (0., 50_000.),
            (-30_000., 0.),
            (0.2, 0.),
            (7., 9.),
        ] {
            for f in planner.scroll(start(), dx, dy, false) {
                planned[0] += f.scrolls[0];
                planned[1] += f.scrolls[1];
            }
            asked[0] += dx;
            asked[1] += dy;
        }
        // what is not in a frame yet is kept for the next step
        for i in 0..2 {
            assert!((asked[i] - planner.pending[i] - planned[i]).abs() < 1e-6);
        }
    }

    #[test]
    fn near_the_edge_the_touch_is_ended_and_started_in_the_middle() {
        let mut planner = Planner::default();
        let now = start();
        let mut all = Vec::new();
        // 8000 px steps are about 1,000 units each: far more than the room, soon
        for _ in 0..1000 {
            let frames = planner.scroll(now, 0., 8000., false);
            if frames.len() > 3 {
                all = frames;
                break;
            }
        }
        // ... motionless frame +200, lift +8, down at time 1 in the middle, the jump, the step
        let [motionless, lift, down, jump, step] = all[..] else {
            panic!("{all:?}")
        };
        assert!(motionless.touching && !lift.touching && down.touching);
        assert_eq!(motionless.contacts, lift.contacts);
        assert_eq!(lift.time, motionless.time + LIFT_TIME);
        assert_eq!(down.time, 1);
        assert_eq!(jump.time, 201);
        let centre = (DEVICE_SIZE / 2) as i32;
        assert_eq!(down.contacts[0], (centre - 1000, centre));
        assert!(step.time > jump.time);
        assert!(planner.is_touching());
    }

    #[test]
    fn the_touch_ends_after_150_ms_without_steps() {
        let mut planner = Planner::default();
        let t0 = start();
        assert!(planner.deadline().is_none());
        assert!(planner.finish_if_idle(t0).is_none());
        let frames = planner.scroll(t0, 0., 10., false);
        let last = *frames.last().unwrap();
        assert_eq!(planner.deadline(), Some(t0 + IDLE_END));
        // a step keeps it alive
        let t1 = t0 + Duration::from_millis(100);
        planner.scroll(t1, 0., 10., false);
        assert_eq!(planner.deadline(), Some(t1 + IDLE_END));
        assert!(
            planner
                .finish_if_idle(t1 + Duration::from_millis(149))
                .is_none()
        );
        let end = planner
            .finish_if_idle(t1 + Duration::from_millis(150))
            .unwrap();
        let [motionless, lift] = end[..] else {
            panic!("{end:?}")
        };
        assert!(motionless.touching && !lift.touching);
        assert_eq!(motionless.contacts, lift.contacts);
        assert_eq!(lift.time, motionless.time + 8);
        assert!(motionless.time >= last.time + 200);
        assert!(!planner.is_touching());
        assert!(planner.deadline().is_none());
        assert!(planner.lift().is_empty());
        // the next step is a new touch
        let frames = planner.scroll(t1 + Duration::from_secs(1), 0., 10., false);
        assert_eq!(frames[0].time, 1);
    }

    #[test]
    fn lifting_now_leaves_no_inertia_and_forgets_the_touch() {
        let mut planner = Planner::default();
        planner.scroll(start(), 0., 10., false);
        let end = planner.lift();
        assert_eq!(end.len(), 2);
        assert!(!planner.is_touching());
        planner.scroll(start(), 0., 10., false);
        planner.reset();
        assert!(!planner.is_touching());
        assert!(planner.lift().is_empty());
    }

    #[test]
    fn timestamps_only_go_forward_inside_a_touch() {
        let mut planner = Planner::default();
        let mut now = start();
        let mut last = 0;
        for i in 0..3000 {
            for f in planner.scroll(now, if i % 7 == 0 { 3. } else { 0. }, 17., false) {
                if f.time != 1 {
                    assert!(f.time > last, "{f:?} after {last}");
                }
                last = f.time;
            }
            now += Duration::from_millis(8);
        }
    }

    #[test]
    fn the_time_steps_do_not_drift() {
        // 1 pixel is 3.675 ms at 40 mm/s; with the rest carried 300 of them are 1102.5 ms
        let mut planner = Planner::default();
        let frames: Vec<Frame> = (0..300)
            .flat_map(|_| planner.scroll(start(), 0., 1., false))
            .collect();
        let start = frames[1].time;
        let end = frames.last().unwrap().time;
        assert!((end - start).abs_diff(1102) <= 1, "{}", end - start);
    }

    #[test]
    fn odd_input_does_no_harm() {
        let mut planner = Planner::default();
        let now = start();
        for (dx, dy) in [
            (f64::NAN, 0.),
            (0., f64::INFINITY),
            (f64::NEG_INFINITY, f64::NAN),
            (0., 0.),
            (0., -0.),
        ] {
            assert!(planner.scroll(now, dx, dy, false).is_empty());
            assert!(!planner.is_touching());
        }
        // huge amounts stay inside the device, and are limited to what a call is for
        for reversed in [false, true] {
            for (dx, dy) in [
                (1e300, 0.),
                (0., -1e300),
                (f64::MAX, f64::MAX),
                (-1e12, 1e12),
                (f64::MIN_POSITIVE, 0.),
                (1e-300, -1e-300),
            ] {
                let mut planner = Planner::default();
                let mut windows = Windows::default();
                windows.feed(&planner.scroll(now, dx, dy, reversed), reversed);
                windows.feed(&planner.lift(), reversed);
                let limit = MAX_CALL_PIXELS * 1.02 + 2.;
                assert!(windows.scrolled.iter().all(|s| s.abs() <= limit));
            }
        }
    }

    #[test]
    fn contacts_never_leave_the_device() {
        // a simple generator, so the test needs no dependency and is repeatable
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut planner = Planner::default();
        let mut windows = Windows::default();
        let mut now = start();
        for i in 0..20_000 {
            let scale = match i % 5 {
                0 => 0.5,
                1 => 20.,
                2 => 300.,
                3 => 20_000.,
                _ => 1e7,
            };
            let step = |r: f64| (r - 0.5) * scale;
            let (dx, dy) = (step(random()), step(random()));
            let reversed = i % 3 == 0;
            // the model checks every frame against the device
            windows.feed(&planner.scroll(now, dx, dy, reversed), reversed);
            now += Duration::from_millis(1 + (random() * 300.) as u64);
            if let Some(end) = planner.finish_if_idle(now) {
                windows.feed(&end, reversed);
            }
        }
    }

    #[test]
    fn settings_come_from_the_bits() {
        assert_eq!(
            Settings::from_bits(0),
            Settings {
                pan_enabled: false,
                reversed: false
            }
        );
        assert_eq!(
            Settings::from_bits(1 << 7),
            Settings {
                pan_enabled: true,
                reversed: false
            }
        );
        assert_eq!(
            Settings::from_bits(1 << 9 | 1 << 7 | 1 << 0),
            Settings {
                pan_enabled: true,
                reversed: true
            }
        );
        // other settings change nothing
        assert_eq!(
            Settings::from_bits(!(1 << 7 | 1 << 9)),
            Settings::from_bits(0)
        );
        assert_eq!(
            Settings::default(),
            Settings {
                pan_enabled: true,
                reversed: false
            }
        );
    }

    #[test]
    fn unreadable_settings_are_the_defaults() {
        fn cannot_read() -> Option<Settings> {
            None
        }
        let mut w = SettingsWatcher::new(cannot_read);
        assert_eq!(w.get(Instant::now()), Settings::default());
    }

    #[test]
    fn the_settings_are_read_at_most_once_per_interval() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        static READS: AtomicUsize = AtomicUsize::new(0);
        static PAN: AtomicBool = AtomicBool::new(true);
        fn read() -> Option<Settings> {
            READS.fetch_add(1, SeqCst);
            Some(Settings {
                pan_enabled: PAN.load(SeqCst),
                reversed: true,
            })
        }
        let mut w = SettingsWatcher::new(read);
        let t0 = Instant::now();
        for ms in [0, 10, 1000, 2999] {
            let s = w.get(t0 + Duration::from_millis(ms));
            assert!(s.pan_enabled && s.reversed);
        }
        assert_eq!(READS.load(SeqCst), 1);
        // a change takes effect after the interval
        PAN.store(false, SeqCst);
        assert!(w.get(t0 + Duration::from_millis(2999)).pan_enabled);
        assert!(!w.get(t0 + Duration::from_millis(3000)).pan_enabled);
        assert_eq!(READS.load(SeqCst), 2);
    }
}
