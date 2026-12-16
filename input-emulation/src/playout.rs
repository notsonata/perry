//! Plays trackpad scrolling, and movement while dragging, out at an even pace (ADR 0003).
//!
//! They leave the sender every 8 to 17 ms but arrive bunched: nothing for a while, then several
//! steps at once. Here the distance is laid out along the sender's clock and followed
//! a delay behind it, in small steps on every [`TICK`]. Whatever arrives within the
//! delay does not show.
//!
//! * The delay counts from the fastest way the events took lately, so the steps that were held
//!   up in the network wait less here.
//! * Between two events the distance is interpolated, also across a lost frame.
//! * When less than [`LANDING`] is left, the pace drops gradually instead of stopping dead.
//!   This bridges gaps a little longer than the delay, and ends softly.
//! * Having fallen behind, after a longer gap, it catches up evenly within [`CATCH_UP`].
//! * The first step starts to move at once, spread over the time until the delay is reached.
//! * Without times from the sender (older versions), what is left is spread evenly over
//!   the delay with each event.
//!
//! The steps always add up to exactly the distance that was put in, and the path is followed in
//! order, so changes of direction stay where they are. No clock is read here.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::touchpad::IDLE_END;

/// time between two steps
pub(crate) const TICK: Duration = Duration::from_millis(8);

/// How far behind the sender scrolling is played out, in ms (all times below are).
pub(crate) const SCROLL_DELAY: f64 = 36.;
/// Movement while dragging is closer, because the hand steers by what it sees.
pub(crate) const DRAG_DELAY: f64 = 28.;
/// time to catch up in after a gap that was longer than the delay
const CATCH_UP: f64 = 50.;
/// with less than this left, the pace drops in proportion
const LANDING: f64 = 14.;
/// what is too short to be worth another step
const REST: f64 = 2.;
/// Having got ahead (after [`Playout::flush`]), the pace drops to this at most.
const SLOWEST: f64 = 0.5;
/// The fastest way is forgotten at this rate (10 ms per second), in case it got longer.
const LATENCY_RISE: f64 = 0.01;
/// A sender's clock that went back by more than this was started again.
const CLOCK_RESTART: i32 = -1000;

/// x and y, in pixels of the sender
pub(crate) type Distance = [f64; 2];

/// the distance since the start at a time of the sender
#[derive(Clone, Copy, Default)]
struct Point {
    at: f64,
    total: Distance,
}

/// The sender's time, and how it relates to the time here.
struct Clock {
    /// `false` if the sender gives no times
    timed: bool,
    /// the time here that counts as 0
    base: Instant,
    /// the last time the sender gave, as it came and since the first one
    time: u32,
    at: f64,
    /// shortest time from the sender to here lately, plus the unknown difference of the clocks
    latency: f64,
    heard: Instant,
}

impl Clock {
    fn local(&self, now: Instant) -> f64 {
        millis(self.base, now)
    }
}

/// The playout of one sender.
pub(crate) struct Playout {
    delay: f64,
    clock: Option<Clock>,
    /// what is to come, oldest first
    points: VecDeque<Point>,
    /// the last point that was passed
    passed: Point,
    /// where the playout is, in the sender's time
    position: f64,
    stepped: Option<Instant>,
    /// how much faster than the sender it goes, to catch up
    hurry: f64,
    /// everything that was put in, and everything that was taken out
    total: Distance,
    released: Distance,
}

impl Playout {
    pub(crate) fn new(delay: f64) -> Self {
        Self {
            delay,
            clock: None,
            points: VecDeque::new(),
            passed: Point::default(),
            position: 0.,
            stepped: None,
            hurry: 0.,
            total: [0.; 2],
            released: [0.; 2],
        }
    }

    /// A step of `distance` at `time` on the sender's clock (0: unknown) has arrived. Returns
    /// what is to be done of it now; the rest comes from [`Self::advance`].
    pub(crate) fn push(&mut self, now: Instant, time: u32, distance: Distance) -> Distance {
        if !distance.iter().all(|d| d.is_finite()) {
            return [0.; 2];
        }
        let was_idle = self.is_idle();
        let mut before = [0.; 2];
        if self.clock.as_ref().is_some_and(|clock| {
            let paused = was_idle && now.saturating_duration_since(clock.heard) >= IDLE_END;
            let restarted = clock.timed && time.wrapping_sub(clock.time) as i32 <= CLOCK_RESTART;
            paused || restarted || clock.timed != (time != 0)
        }) {
            before = self.flush();
            *self = Self::new(self.delay);
        }
        let starting = self.is_idle();
        let first = self.clock.is_none();
        let clock = self.clock.get_or_insert(Clock {
            timed: time != 0,
            base: now,
            time,
            at: 0.,
            latency: 0.,
            heard: now,
        });
        // events never overtake each other, and at worst a step back is none
        clock.at += f64::from((time.wrapping_sub(clock.time) as i32).max(0));
        clock.time = time;
        let risen = clock.latency + millis(clock.heard, now) * LATENCY_RISE;
        clock.latency = risen.min(clock.local(now) - clock.at);
        clock.heard = now;

        for (total, d) in self.total.iter_mut().zip(distance) {
            *total += d;
        }
        let total = self.total;
        if !clock.timed {
            self.points.clear();
            self.start_here();
            let at = self.position + self.delay;
            self.points.push_back(Point { at, total });
        } else {
            let at = clock.at;
            if starting {
                let earliest = at - self.delay - CATCH_UP;
                self.position = if first {
                    earliest
                } else {
                    self.position.max(earliest)
                };
                self.start_here();
            }
            match self.points.back_mut() {
                // vertical and horizontal scrolling of one event
                Some(last) if last.at >= at => last.total = total,
                _ => self.points.push_back(Point { at, total }),
            }
        }
        if !starting {
            return before;
        }
        // moves at once, as if the last tick had been just in time
        let tick_ago = now.checked_sub(TICK).unwrap_or(now);
        self.stepped = Some(self.stepped.map_or(tick_ago, |at| at.max(tick_ago)));
        let step = self.advance(now);
        [before[0] + step[0], before[1] + step[1]]
    }

    /// What is to be done for the time since the last call.
    pub(crate) fn advance(&mut self, now: Instant) -> Distance {
        sum(&self.advance_path(now))
    }

    /// The same, with every change of direction as a step of its own. Where something can hold
    /// the pointer back, 20 pixels there and back again are not the same as none.
    pub(crate) fn advance_path(&mut self, now: Instant) -> Vec<Distance> {
        let dt = self.stepped.map_or(0., |at| millis(at, now));
        self.stepped = Some(now);
        let (Some(last), Some(clock)) = (self.points.back(), &self.clock) else {
            return vec![];
        };
        let left = last.at - self.position;
        let mut step = dt;
        if clock.timed {
            let target = clock.local(now) - clock.latency - self.delay;
            let behind = target - (self.position + dt);
            let hurry = behind / CATCH_UP;
            if behind > 0. {
                // at a constant pace until it has caught up
                self.hurry = self.hurry.max(hurry);
                step = (dt * (1. + self.hurry)).min(dt + behind);
            } else {
                self.hurry = 0.;
                step = dt * (1. + hurry).max(SLOWEST);
            }
            if left < LANDING {
                step = step.min(left * (dt / LANDING).min(1.));
            }
            if left - step < REST && dt > 0. {
                step = left;
            }
        }
        self.position += step;
        let mut way = vec![];
        while let Some(point) = self.points.front().filter(|p| p.at <= self.position) {
            self.passed = *point;
            way.push(point.total);
            self.points.pop_front();
        }
        let reached = match self.points.front() {
            Some(next) => {
                let from = self.passed;
                let part = (self.position - from.at) / (next.at - from.at);
                [0, 1].map(|i| from.total[i] + (next.total[i] - from.total[i]) * part)
            }
            None => {
                self.position = self.passed.at;
                self.total
            }
        };
        way.push(reached);
        self.release(way)
    }

    /// Everything that is left, to be done now. The next event continues from here.
    pub(crate) fn flush(&mut self) -> Distance {
        sum(&self.flush_path())
    }

    /// The same with the changes of direction, see [`Self::advance_path`].
    pub(crate) fn flush_path(&mut self) -> Vec<Distance> {
        if let Some(last) = self.points.back() {
            self.position = last.at;
        }
        let mut way: Vec<_> = self.points.drain(..).map(|p| p.total).collect();
        way.push(self.total);
        self.hurry = 0.;
        self.release(way)
    }

    /// Whether `distance` goes back on what is left. Without times from the sender, what is
    /// left has no steps of its own, and the two would cancel each other out.
    pub(crate) fn turns_back(&self, distance: Distance) -> bool {
        [0, 1]
            .iter()
            .any(|&i| (self.total[i] - self.released[i]) * distance[i] < 0.)
    }

    /// whether nothing is left to be done
    pub(crate) fn is_idle(&self) -> bool {
        self.points.is_empty()
    }

    /// the way to the next point starts at the current position
    fn start_here(&mut self) {
        self.passed = Point {
            at: self.position,
            total: self.released,
        };
    }

    /// The steps along these totals, as few as there are directions.
    fn release(&mut self, way: Vec<Distance>) -> Vec<Distance> {
        let mut steps: Vec<Distance> = vec![];
        for reached in way {
            let step = [0, 1].map(|i| reached[i] - self.released[i]);
            self.released = reached;
            match steps.last_mut() {
                Some(last) if [0, 1].iter().all(|&i| last[i] * step[i] >= 0.) => {
                    *last = [last[0] + step[0], last[1] + step[1]];
                }
                _ => steps.push(step),
            }
        }
        steps
    }
}

fn sum(steps: &[Distance]) -> Distance {
    (steps.iter()).fold([0.; 2], |sum, step| [sum[0] + step[0], sum[1] + step[1]])
}

fn millis(from: Instant, to: Instant) -> f64 {
    to.saturating_duration_since(from).as_secs_f64() * 1000.
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// one event: when it happened and when it arrived (in ms), and the distance since
    /// the last one that arrived
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct Arrival {
        pub(crate) at: f64,
        pub(crate) time: u32,
        pub(crate) distance: f64,
    }

    /// xorshift, from 0 to 1
    pub(crate) struct Random(u64);

    impl Random {
        pub(crate) fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
        }

        pub(crate) fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }

        fn between(&mut self, from: f64, to: f64) -> f64 {
            from + (to - from) * self.next()
        }
    }

    /// The link as it was measured: events every 8 to 17 ms, now and then 20 and more. The
    /// radio is often away for a moment, what was sent meanwhile arrives together, and every
    /// 512 ms it is away for longer and loses frames. The distance of a lost frame comes with
    /// the next one.
    pub(crate) fn measured_link(seed: u64, ms: f64, speed: impl Fn(f64) -> f64) -> Vec<Arrival> {
        link(seed, ms, speed, |random| match random.next() {
            r if r < 0.4 => random.between(8., 16.),
            r if r < 0.94 => random.between(16., 17.5),
            _ => random.between(17.5, 24.),
        })
    }

    /// The same link with movement, which the Mac captures every 8 ms.
    pub(crate) fn movement_link(seed: u64, ms: f64, speed: impl Fn(f64) -> f64) -> Vec<Arrival> {
        link(seed, ms, speed, |random| random.between(7.5, 8.5))
    }

    fn link(
        seed: u64,
        ms: f64,
        speed: impl Fn(f64) -> f64,
        pause: impl Fn(&mut Random) -> f64,
    ) -> Vec<Arrival> {
        let mut random = Random::new(seed);
        let mut arrivals: Vec<Arrival> = vec![];
        let (mut now, mut away_until, mut lost) = (100., 0., 0.);
        let mut burst = 300.;
        while now < 100. + ms {
            let pause = pause(&mut random);
            now += pause;
            lost += speed(now - 100.) * pause / 1000.;
            if now >= burst {
                burst += 512.;
                away_until = now + random.between(20., 66.);
            } else if now > away_until && random.next() < 0.07 {
                away_until = now + random.between(8., 28.);
            }
            let in_burst = burst - now > 442. && now < away_until;
            if in_burst && random.next() < 0.6 {
                continue;
            }
            let way = 3. + random.between(0., 2.);
            let mut at = (now + way).max(away_until + random.between(0., 1.5));
            if let Some(last) = arrivals.last() {
                at = at.max(last.at + 0.3);
            }
            arrivals.push(Arrival {
                at,
                time: now as u32,
                distance: std::mem::take(&mut lost),
            });
        }
        arrivals
    }

    /// What was scrolled when, as (ms, pixels). Ticks are up to 1 ms late, but noted at the
    /// time they were meant for.
    pub(crate) fn play(arrivals: &[Arrival], timed: bool, delay: f64) -> Vec<(f64, f64)> {
        let start = Instant::now();
        let at = |ms: f64| start + Duration::from_secs_f64(ms / 1000.);
        let mut random = Random::new(7);
        let mut playout = Playout::new(delay);
        let mut steps = vec![];
        let mut tick = f64::INFINITY;
        let mut arrivals = arrivals.iter().peekable();
        loop {
            let next = arrivals.peek().map_or(f64::INFINITY, |a| a.at);
            if next <= tick {
                let Some(a) = arrivals.next() else {
                    return steps;
                };
                let time = if timed { a.time } else { 0 };
                let was_idle = playout.is_idle();
                let [x, y] = playout.push(at(a.at), time, [0., a.distance]);
                assert_eq!(x, 0.);
                steps.push((a.at, y));
                if was_idle {
                    tick = a.at + 8.;
                }
            } else {
                let late = random.next();
                steps.push((tick, playout.advance(at(tick + late))[1]));
                tick += 8.;
            }
            if playout.is_idle() {
                tick = f64::INFINITY;
            }
        }
    }

    #[derive(Debug)]
    pub(crate) struct Evenness {
        /// the most that was scrolled within 8 ms, relative to the average
        largest: f64,
        /// the longest time in ms in which less than a tenth of the average was scrolled
        standstill: f64,
        /// standard deviation of what was scrolled per 8 ms, relative to the average
        deviation: f64,
        /// average time in ms between the arrival of a pixel and scrolling it
        delay: f64,
        /// from the last arrival to the last step
        end: f64,
    }

    pub(crate) fn evenness(arrivals: &[Arrival], steps: &[(f64, f64)]) -> Evenness {
        let total: f64 = arrivals.iter().map(|a| a.distance).sum();
        let first = arrivals[0].at + 100.;
        let last = arrivals.last().unwrap().at - 30.;
        let count = ((last - first) / 8.) as usize;
        let mut bins = vec![0.; count];
        for &(at, step) in steps {
            if at >= first && ((at - first) / 8.) < count as f64 {
                bins[((at - first) / 8.) as usize] += step;
            }
        }
        let average = bins.iter().sum::<f64>() / count as f64;
        let variance = bins.iter().map(|b| (b - average).powi(2)).sum::<f64>() / count as f64;
        // a stand-still ends when a tenth of 8 ms worth of distance has come together
        let (mut still, mut since, mut sum) = (0f64, first, 0.);
        for &(at, step) in steps.iter().filter(|(at, _)| (first..last).contains(at)) {
            sum += step;
            if sum >= average / 10. {
                still = still.max(at - since);
                (since, sum) = (at, 0.);
            }
        }
        let shown: f64 = steps.iter().map(|(at, step)| at * step).sum();
        let arrived: f64 = arrivals.iter().map(|a| a.at * a.distance).sum();
        Evenness {
            largest: bins.iter().copied().fold(0., f64::max) / average,
            standstill: still,
            deviation: variance.sqrt() / average,
            delay: (shown - arrived) / total,
            end: steps.last().unwrap().0 - arrivals.last().unwrap().at,
        }
    }

    fn as_they_arrive(arrivals: &[Arrival]) -> Vec<(f64, f64)> {
        arrivals.iter().map(|a| (a.at, a.distance)).collect()
    }

    fn percentile(values: &mut [f64], p: f64) -> f64 {
        values.sort_by(f64::total_cmp);
        values[((values.len() - 1) as f64 * p) as usize]
    }

    fn run(arrivals: &[Arrival], delay: f64) -> [Evenness; 3] {
        [
            as_they_arrive(arrivals),
            play(arrivals, true, delay),
            play(arrivals, false, delay),
        ]
        .map(|steps| evenness(arrivals, &steps))
    }

    /// Steady scrolling over the link as it was measured. `cargo test -p input-emulation
    /// --no-default-features evenly -- --nocapture` prints the numbers.
    #[test]
    fn a_bad_link_is_played_out_evenly() {
        let mut gaps = vec![];
        let mut sums = [[0.; 5]; 3];
        let n = 20;
        for seed in 1..=n {
            let arrivals = measured_link(seed, 10_000., |_| 1000.);
            gaps.extend(arrivals.windows(2).map(|w| w[1].at - w[0].at));
            for (sum, e) in sums.iter_mut().zip(run(&arrivals, SCROLL_DELAY)) {
                sum[0] = f64::max(sum[0], e.largest);
                sum[1] = f64::max(sum[1], e.standstill);
                sum[2] += e.deviation / n as f64;
                sum[3] += e.delay / n as f64;
                sum[4] = f64::max(sum[4], e.end);
            }
        }
        let p = [0.05, 0.5, 0.95, 0.99].map(|p| percentile(&mut gaps, p));
        println!("gaps p5/50/95/99 {p:.1?} max {:.0}", gaps.last().unwrap());
        for (name, s) in ["before", "timed", "untimed"].iter().zip(sums) {
            println!("{name}: largest, still, deviation, delay, end {s:.2?}");
        }
        // the link is as bad as the real one
        for (p, (least, most)) in p
            .iter()
            .zip([(0.5, 2.), (14., 18.), (30., 36.), (60., 72.)])
        {
            assert!((least..most).contains(p), "{p}");
        }
        let [before, timed, untimed] = sums;
        assert!(before[0] > 8. && before[2] > 1.);
        for (s, largest, deviation) in [(timed, 2.5, 0.25), (untimed, 3., 0.3)] {
            assert!(s[0] < largest && s[2] < deviation, "{s:?}");
            assert!(s[1] < before[1] - 30., "{s:?}");
            assert!(s[3] < 30. && s[4] < 60., "{s:?}");
        }
    }

    /// The same for dragging, with the events of the scrolling measurement and with those of
    /// movement. The delay is the longest that stays within 25 ms on average for both.
    #[test]
    fn dragging_is_even_and_follows_closely() {
        type Link = fn(u64, f64, fn(f64) -> f64) -> Vec<Arrival>;
        let links: [(&str, Link); 2] = [("8 ms", movement_link), ("as measured", measured_link)];
        for (link_name, link) in links {
            let mut gaps = vec![];
            let mut sums = [[0f64; 5]; 3];
            let n = 20;
            for seed in 1..=n {
                let arrivals = link(seed, 10_000., |_| 1000.);
                gaps.extend(arrivals.windows(2).map(|w| w[1].at - w[0].at));
                for (sum, e) in sums.iter_mut().zip(run(&arrivals, DRAG_DELAY)) {
                    sum[0] = sum[0].max(e.largest);
                    sum[1] = sum[1].max(e.standstill);
                    sum[2] += e.deviation / n as f64;
                    sum[3] += e.delay / n as f64;
                    sum[4] = sum[4].max(e.end);
                }
            }
            let p = [0.05, 0.5, 0.95, 0.99, 1.].map(|p| percentile(&mut gaps, p));
            println!("events {link_name}: gaps p5/50/95/99/max {p:.0?}");
            for (name, s) in ["before", "timed", "untimed"].iter().zip(sums) {
                println!("{name}: largest, still, deviation, delay, end {s:.2?}");
            }
            let [before, timed, untimed] = sums;
            assert!(timed[0] < 2.6 && timed[2] < 0.3, "{timed:?}");
            assert!(untimed[0] < 3.6 && untimed[2] < 0.4, "{untimed:?}");
            for s in [timed, untimed] {
                assert!(s[0] < before[0] / 3. && s[1] < before[1] - 25., "{s:?}");
                assert!(s[3] < 25. && s[4] < 50., "{s:?}");
            }
        }
    }

    /// Events every 12 ms, 12 pixels each. Nothing arrives for `gap` ms, then everything that
    /// was held up comes at once. With `lost`, only the last of these events does.
    fn with_gap(gap: f64, lost: bool) -> Vec<Arrival> {
        let from = 12. * 40. + 5.;
        let mut arrivals: Vec<Arrival> = vec![];
        let mut held = 0.;
        for i in 1..100 {
            let sent = 12. * f64::from(i);
            let at = if sent > from - 5. && sent + 5. < from + gap {
                from + gap
            } else {
                sent + 5.
            };
            held += 12.;
            if lost && at > sent + 5. {
                continue;
            }
            arrivals.push(Arrival {
                at,
                time: sent as u32,
                distance: std::mem::take(&mut held),
            });
        }
        arrivals
    }

    #[test]
    fn gaps_up_to_40_ms_do_not_show() {
        for gap in [13., 20., 30., 36., 40.] {
            for lost in [false, true] {
                let arrivals = with_gap(gap, lost);
                let [_, timed, untimed] = run(&arrivals, SCROLL_DELAY);
                // 1 is the pace of the sender: never twice as fast, never without movement
                assert!(timed.largest < 1.5, "{gap}: {timed:?}");
                assert!(timed.standstill < 20., "{gap}: {timed:?}");
                assert!(untimed.largest < 2.2, "{gap}: {untimed:?}");
                assert!(untimed.standstill < 20., "{gap}: {untimed:?}");
            }
        }
    }

    #[test]
    fn longer_gaps_are_caught_up_with_evenly() {
        for gap in [60., 100., 140., 300.] {
            for lost in [false, true] {
                let arrivals = with_gap(gap, lost);
                let steps = play(&arrivals, true, SCROLL_DELAY);
                let resumed = 485. + gap;
                let behind = |at: f64| {
                    let sum = |list: &[(f64, f64)]| -> f64 {
                        list.iter().filter(|s| s.0 <= at).map(|s| s.1).sum()
                    };
                    sum(&as_they_arrive(&arrivals)) - sum(&steps)
                };
                // what came together is spread over some 50 ms ...
                let backlog = behind(resumed - 1.) + gap;
                let largest = steps
                    .iter()
                    .filter(|s| s.0 >= resumed)
                    .fold(0f64, |max, s| max.max(s.1));
                assert!(largest < backlog * 0.25 + 4., "{gap}: {largest}");
                // ... and then it is as close behind as ever
                assert!(
                    behind(resumed + 66.) < 52.,
                    "{gap}: {}",
                    behind(resumed + 66.)
                );
            }
        }
    }

    #[test]
    fn nothing_is_lost_or_invented() {
        for seed in 0..50 {
            let mut random = Random::new(seed);
            let start = Instant::now();
            let mut now = start;
            let mut playout = Playout::new(SCROLL_DELAY);
            let (mut pushed, mut time) = ([0f64; 2], u32::MAX - 3000);
            let mut scrolled = [0f64; 2];
            for i in 0..3000 {
                let step = if random.next() < 0.5 {
                    // multiples of 1/8, so that the sums are exact
                    let d = [(); 2].map(|_| (random.between(-400., 400.)).round() / 8.);
                    let odd = random.next();
                    let t = match odd {
                        o if o < 0.02 => 0,
                        o if o < 0.04 => time.wrapping_sub(500),
                        o if o < 0.06 => random.between(1., 4e9) as u32,
                        _ => time,
                    };
                    pushed = [pushed[0] + d[0], pushed[1] + d[1]];
                    playout.push(now, t, d)
                } else if random.next() < 0.05 {
                    let step = playout.flush();
                    assert!(playout.is_idle());
                    step
                } else {
                    playout.advance(now)
                };
                scrolled = [scrolled[0] + step[0], scrolled[1] + step[1]];
                let longest = if i % 100 == 0 { 400. } else { 20. };
                let pause = random.between(0., longest);
                now += Duration::from_secs_f64(pause / 1000.);
                time = time.wrapping_add(pause as u32);
            }
            let rest = playout.flush();
            for i in 0..2 {
                let sum = scrolled[i] + rest[i];
                assert!(
                    (sum - pushed[i]).abs() < 1e-6,
                    "{seed}: {sum} {}",
                    pushed[i]
                );
            }
        }
    }

    #[test]
    fn it_always_comes_to_an_end() {
        for (time, until) in [(0, 40), (9, 60)] {
            let start = Instant::now();
            let mut playout = Playout::new(SCROLL_DELAY);
            let mut sum = playout.push(start, time, [3., 10.]);
            assert!(sum[1] > 0., "moves at once");
            let mut now = start;
            while !playout.is_idle() {
                now += TICK;
                let step = playout.advance(now);
                assert!(step[1] > 0. && step[1] < 4.);
                sum = [sum[0] + step[0], sum[1] + step[1]];
            }
            assert!(now <= start + Duration::from_millis(until));
            assert!((sum[0] - 3.).abs() < 1e-9 && (sum[1] - 10.).abs() < 1e-9);
            assert_eq!(playout.advance(now + TICK), [0.; 2]);
        }
    }

    #[test]
    fn turning_around_is_not_smeared() {
        // down by 160, then up by 160
        let arrivals: Vec<Arrival> = (0..40)
            .map(|i| Arrival {
                at: 5. + 8. * f64::from(i),
                time: 100 + 8 * i,
                distance: if i < 20 { 8. } else { -8. },
            })
            .collect();
        let steps = play(&arrivals, true, SCROLL_DELAY);
        let mut position = 0.;
        let mut highest = (0., 0f64);
        for &(at, step) in &steps {
            position += step;
            if position > highest.1 {
                highest = (at, position);
            }
        }
        // the turning point is reached, as late as everything else, and only once
        assert!(highest.1 > 155., "{highest:?}");
        assert!((arrivals[19].at..arrivals[19].at + 45.).contains(&highest.0));
        assert!(position.abs() < 1e-9);
        let moved: Vec<f64> = steps.iter().map(|s| s.1).filter(|&s| s != 0.).collect();
        let turns = moved.windows(2).filter(|w| w[0] * w[1] < 0.).count();
        assert_eq!(turns, 1);
    }

    #[test]
    fn vertical_and_horizontal_scrolling_of_one_event_go_together() {
        let start = Instant::now();
        let mut playout = Playout::new(SCROLL_DELAY);
        let mut sum = [0.; 2];
        let mut add = |step: Distance| sum = [sum[0] + step[0], sum[1] + step[1]];
        for i in 0..30 {
            let now = start + TICK * i;
            add(playout.advance(now));
            add(playout.push(now, 50 + 8 * i, [0., 8.]));
            add(playout.push(now, 50 + 8 * i, [4., 0.]));
        }
        let step = playout.advance(start + TICK * 30);
        assert!((step[1] - 2. * step[0]).abs() < 1e-9, "{step:?}");
        add(step);
        add(playout.flush());
        assert_eq!(sum, [120., 240.]);
    }

    #[test]
    fn the_first_event_may_be_late() {
        // its 60 ms count as normal until the next ones show that they are not
        let mut arrivals = with_gap(13., false);
        arrivals[0].at = 65.;
        for a in &mut arrivals {
            a.at = a.at.max(65.);
        }
        let steps = play(&arrivals, true, SCROLL_DELAY);
        assert!(steps.iter().all(|s| s.1 < 30.), "{steps:?}");
        assert!(evenness(&arrivals, &steps).delay < 36.);
    }

    #[test]
    fn odd_input_does_no_harm() {
        let now = Instant::now();
        let mut playout = Playout::new(SCROLL_DELAY);
        assert_eq!(playout.advance(now), [0.; 2]);
        assert_eq!(playout.flush(), [0.; 2]);
        for distance in [[f64::NAN, 1.], [0., f64::INFINITY]] {
            assert_eq!(playout.push(now, 1, distance), [0.; 2]);
            assert!(playout.is_idle());
        }
        // time here goes back, or nothing passes
        playout.push(now + TICK, 1, [0., 1.]);
        for _ in 0..3 {
            assert!(playout.advance(now).iter().all(|s| s.is_finite()));
            assert!(playout.push(now, 1, [0., 1.])[1].is_finite());
        }
    }
}
