//! Shows the camera of another device in the virtual camera, while a program here uses that.
//!
//! The camera of the other device is on for as long as this says that a program does, so it must
//! not say so for longer. The system only tells whether anybody uses the virtual camera, which
//! includes Perry when it writes into it. So:
//!
//! - Nothing is written until a program uses it, and while there are no pictures. What the system
//!   says is about programs only then. Programs see the still picture of the virtual camera.
//! - While pictures are written, this stops every few seconds and starts again at once. If that is
//!   all there was, the camera ceases to run in between, and the system reports the change.
//!   Whether it does so on this Mac is tried out beforehand, while nobody uses the camera.
//! - Where it does not, writing pauses until it is certain, which programs may see as a flicker.
//! - What was found out is kept for the next time. Only if a program was there before all of
//!   this, nothing is known, and a slow system looks just like that program. Then writing pauses
//!   for longer, but ever more rarely.
//! - What another program writes looks just the same, so nothing is shown while OBS runs.

use std::{
    sync::{Mutex, atomic::Ordering::Relaxed, mpsc::RecvTimeoutError},
    time::{Duration, Instant},
};

use camera_stream::{Picture, Size};
use objc2::rc::autoreleasepool;

use super::{cmio::Feed, decoder::Decoding, fit::Fit, obs};
use crate::media::system::{Control, Show};

/// how often to look whether a program uses it, and whether this has to end
const LOOK: Duration = Duration::from_millis(100);
/// the same while an answer is waited for
const LOOK_CLOSELY: Duration = Duration::from_millis(10);
/// how often to find out whether a program still uses it
const ASK: Duration = Duration::from_secs(4);
/// how long the system may take to say that nobody does, unless it is known to be slower
const ANSWER: Duration = Duration::from_millis(300);
/// While it is not known how slow the system is, as a program was always there, it gets as long
/// as [`START`] after this time, and then after twice the time before. Programs may see that as
/// a short stop.
const ASK_PATIENTLY: Duration = Duration::from_secs(60);
/// but at least so often, as the other camera is on until then if nobody uses it any more
const ASK_PATIENTLY_AT_LEAST: Duration = Duration::from_secs(600);
/// how long it may take to start
const START: Duration = Duration::from_secs(2);
/// without a new picture for so long, the last one is not shown any more
const STILL: Duration = Duration::from_secs(2);
/// without pictures for so long, the decoder is not kept
const IDLE: Duration = Duration::from_secs(3);
/// how often to look whether another program writes into it
const LOOK_AT_OTHERS: Duration = Duration::from_secs(2);

/// where a virtual camera takes its pictures
pub trait Sink {
    type Picture: ?Sized;

    /// Whether any program uses the camera, or it is started here. An error if it is gone.
    fn runs(&self) -> Result<bool, String>;
    /// how often that has changed, as the system reports it
    fn changes(&self) -> u64;
    /// whether another program may write into it
    fn is_fed_by_another(&self) -> bool;
    fn start(&mut self) -> Result<(), String>;
    /// if it is started
    fn stop(&mut self);
    /// Leaves it out if there are others waiting. Never waits itself.
    fn show(&mut self, picture: &Self::Picture) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    /// The sink is off, and so is everything else.
    Unused,
    /// nobody uses it, and the sink is started to try out what the system reports
    Starting(Instant),
    /// it was stopped and started again
    Trying(Instant),
    /// The sink is on as long as there are pictures.
    Used,
    /// The sink is off, and soon it is clear whether a program uses it. For how long it is
    /// waited for.
    Asking(Instant, Duration),
}

/// what was found out about the system
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Known {
    /// it reports each change, so that a short stop is enough
    is_prompt: bool,
    /// How long it is waited for an answer: at least [`ANSWER`], and longer where the system has
    /// taken longer. `None`: it has not yet said that nobody uses the camera.
    answer: Option<Duration>,
}

/// for the next time, as a program may be there first then
static KNOWN: Mutex<Known> = Mutex::new(Known {
    is_prompt: false,
    answer: None,
});

/// finds out whether a program uses the virtual camera
struct Viewers {
    state: State,
    /// what was found out last
    is_used: bool,
    is_on: bool,
    known: Known,
    /// whether it was tried out since a program used it
    was_tried: bool,
    ask_patiently: Instant,
    /// how long after that again
    ask_patiently_after: Duration,
    /// [`Sink::changes`] before the sink was started, or stopped for a moment
    changes: u64,
    /// when to ask next
    ask: Instant,
    /// of the last picture
    shown: Instant,
    look_at_others: Instant,
}

impl Viewers {
    fn new(now: Instant, known: Known) -> Self {
        Self {
            state: State::Unused,
            is_used: false,
            is_on: false,
            known,
            was_tried: false,
            ask_patiently: now + ASK_PATIENTLY,
            ask_patiently_after: ASK_PATIENTLY,
            changes: 0,
            ask: now,
            shown: now,
            look_at_others: now,
        }
    }

    fn start(&mut self, sink: &mut impl Sink) -> Result<(), String> {
        self.changes = sink.changes();
        self.is_on = true;
        sink.start()
    }

    /// So short that it is not seen. The system reports it if nobody else uses the camera.
    fn restart(&mut self, sink: &mut impl Sink) -> Result<(), String> {
        let before = sink.changes();
        self.stop(sink);
        self.start(sink)?;
        self.changes = before;
        Ok(())
    }

    fn stop(&mut self, sink: &mut impl Sink) {
        self.is_on = false;
        sink.stop();
    }

    fn ask(&mut self, now: Instant, sink: &mut impl Sink) {
        self.stop(sink);
        let patience = match self.known.answer {
            // Nobody has used it before it was tried out. It must not turn on the other camera
            // only because the system is slow.
            _ if !self.is_used => START,
            Some(answer) => answer,
            None if now >= self.ask_patiently => {
                let twice = self.ask_patiently_after * 2;
                self.ask_patiently_after = twice.min(ASK_PATIENTLY_AT_LEAST);
                self.ask_patiently = now + self.ask_patiently_after;
                START
            }
            None => ANSWER,
        };
        self.state = State::Asking(now, patience);
    }

    fn others(&mut self, now: Instant, sink: &impl Sink) -> Result<(), String> {
        self.look_at_others = now + LOOK_AT_OTHERS;
        match sink.is_fed_by_another() {
            true => Err("OBS is open and may use it itself. Quit OBS first".to_owned()),
            false => Ok(()),
        }
    }

    /// Returns whether a program uses it. To be called often.
    fn look(&mut self, now: Instant, sink: &mut impl Sink) -> Result<bool, String> {
        let runs = sink.runs()?;
        if now >= self.look_at_others {
            self.others(now, sink)?;
        }
        match self.state {
            State::Unused if runs => {
                self.others(now, sink)?;
                (self.state, self.is_used) = (State::Used, true);
                self.ask_patiently_after = ASK_PATIENTLY;
                self.ask_patiently = now + ASK_PATIENTLY;
            }
            State::Unused if !self.known.is_prompt && !self.was_tried => {
                self.was_tried = true;
                self.start(sink)?;
                self.state = State::Starting(now);
            }
            State::Unused => {}
            State::Starting(since) if now - since < ANSWER => {}
            State::Starting(_) if runs => {
                self.restart(sink)?;
                self.state = State::Trying(now);
            }
            State::Starting(since) if now - since < START => {}
            State::Starting(_) => return Err("it takes no pictures".to_owned()),
            State::Trying(since) if now - since < ANSWER => {}
            State::Trying(_) => {
                // off, and on again
                self.known.is_prompt = sink.changes() - self.changes >= 2;
                log::debug!("short stops are reported: {}", self.known.is_prompt);
                self.ask(now, sink);
            }
            State::Used if !self.is_on => {
                // no picture was shown, so nothing has to be tried out again
                if !runs {
                    (self.state, self.is_used) = (State::Unused, false);
                }
            }
            State::Used => {
                let is_still = now - self.shown >= STILL;
                let has_changed = !runs || sink.changes() != self.changes;
                if is_still || has_changed || (now >= self.ask && !self.known.is_prompt) {
                    self.ask(now, sink);
                } else if now >= self.ask {
                    self.ask = now + ASK;
                    self.restart(sink)?;
                }
            }
            State::Asking(since, _) if !runs => {
                let took = now - since;
                log::debug!("the virtual camera was off after {took:?}");
                let answer = self.known.answer.unwrap_or(ANSWER);
                self.known.answer = Some(answer.max(took * 2).min(START));
                self.is_unused();
            }
            State::Asking(since, patience) if now - since < patience => {}
            State::Asking(..) => (self.state, self.is_used) = (State::Used, true),
        }
        Ok(self.is_used)
    }

    fn is_unused(&mut self) {
        (self.state, self.is_used, self.was_tried) = (State::Unused, false, !self.is_used);
    }

    /// Show it, if a program uses it now.
    fn show<S: Sink>(
        &mut self,
        now: Instant,
        sink: &mut S,
        picture: &S::Picture,
    ) -> Result<(), String> {
        if self.state != State::Used {
            return Ok(());
        }
        if !self.is_on {
            self.ask = now + ASK;
            self.start(sink)?;
        }
        self.shown = now;
        sink.show(picture)
    }

    /// how long to wait before looking again, if no picture comes
    fn pause(&self) -> Duration {
        match self.state {
            State::Unused | State::Used => LOOK,
            _ => LOOK_CLOSELY,
        }
    }
}

/// Tells each change, and at the end that nobody uses it, however it ends.
struct Told<'a> {
    show: &'a Show,
    last: Option<Size>,
}

impl Told<'_> {
    fn tell(&mut self, size: Option<Size>) {
        if self.last != size {
            self.last = size;
            (self.show.viewed)(size);
        }
    }
}

impl Drop for Told<'_> {
    fn drop(&mut self) {
        self.tell(None);
    }
}

/// what to ask the other device for, so that nothing is lost
fn wanted(height: i32) -> Size {
    let enough = |size: &Size| size.height as i32 >= height;
    Size::ALL.into_iter().find(enough).unwrap_or(Size::ALL[1])
}

/// Until it has to end. The camera is one that is there already, so there is nothing to undo.
pub fn show(show: &Show, control: &Control) -> Result<(), String> {
    let mut feed = Feed::open(obs::CAMERA)?;
    let form = feed.form();
    let fit = Fit::new(form)?;
    log::info!("the virtual camera takes {form:?}");
    let mut decoding = Decoding::default();
    let decode = |picture: Option<&Picture>| match picture {
        Some(picture) => autoreleasepool(|_| fit.fit(&*decoding.picture(picture)?)).map(Some),
        None => {
            decoding = Decoding::default();
            Ok(None)
        }
    };
    let mut known = *KNOWN.lock().unwrap();
    let size = wanted(form.height);
    let result = pass_on(show, &mut feed, size, &mut known, decode, control);
    // it may be another version of the extension next time
    *KNOWN.lock().unwrap() = if result.is_ok() {
        known
    } else {
        Known::default()
    };
    result
}

/// `decode` is given `None` when there were no pictures for a while.
fn pass_on<S: Sink, P: AsRef<S::Picture>>(
    show: &Show,
    sink: &mut S,
    size: Size,
    known: &mut Known,
    mut decode: impl FnMut(Option<&Picture>) -> Result<Option<P>, String>,
    control: &Control,
) -> Result<(), String> {
    let mut viewers = Viewers::new(Instant::now(), *known);
    let mut told = Told { show, last: None };
    let mut last = Some(Instant::now());
    // before it is said that it works
    viewers.look(Instant::now(), sink)?;
    control.works();
    while !control.stopped_within(Duration::ZERO) {
        let picture = match show.pictures.recv_timeout(viewers.pause()) {
            Ok(picture) => Some(picture),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let now = Instant::now();
        let is_used = viewers.look(now, sink)?;
        *known = viewers.known;
        told.tell(is_used.then_some(size));
        if let Some(picture) = picture {
            last = Some(now);
            // also if it is not shown, for the sake of those that follow
            match decode(Some(&picture)) {
                Ok(Some(picture)) => viewers.show(now, sink, picture.as_ref())?,
                Ok(None) => {}
                Err(e) => {
                    log::debug!("a picture of the camera cannot be shown: {e}");
                    show.broken.store(true, Relaxed);
                }
            }
        } else if last.is_some_and(|last| now - last > IDLE) {
            last = None;
            decode(None)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex, MutexGuard,
        atomic::AtomicBool,
        mpsc::{Receiver, SyncSender, sync_channel},
    };

    use camera_stream::Encoded;

    use super::*;
    use crate::media::system::run;

    /// a virtual camera, as the system has it
    #[derive(Default)]
    struct Inside {
        /// programs that use it
        programs: usize,
        is_on: bool,
        runs: bool,
        changes: u64,
        /// changes that nobody else ends are not reported
        is_silent: bool,
        /// after how many looks it is said that it does not run any more
        slowness: u32,
        /// how many are left
        slow: u32,
        is_gone: bool,
        has_obs: bool,
        starts: u32,
        shown: Vec<u32>,
    }

    impl Inside {
        fn update(&mut self) {
            let runs = self.programs > 0 || self.is_on;
            if runs != self.runs {
                self.runs = runs;
                self.changes += u64::from(!self.is_silent);
            }
        }
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Inside>>);

    impl Fake {
        fn inside(&self) -> MutexGuard<'_, Inside> {
            self.0.lock().unwrap()
        }

        fn programs(&self, count: usize) {
            let mut inside = self.inside();
            inside.programs = count;
            inside.update();
        }

        fn is_on(&self) -> bool {
            self.inside().is_on
        }
    }

    impl Sink for Fake {
        type Picture = Number;

        fn runs(&self) -> Result<bool, String> {
            let mut inside = self.inside();
            match inside.slow {
                0 => {}
                1 => {
                    inside.slow = 0;
                    inside.update();
                }
                _ => inside.slow -= 1,
            }
            match inside.is_gone {
                true => Err("gone".to_owned()),
                false => Ok(inside.runs),
            }
        }

        fn changes(&self) -> u64 {
            self.inside().changes
        }

        fn is_fed_by_another(&self) -> bool {
            self.inside().has_obs
        }

        fn start(&mut self) -> Result<(), String> {
            let mut inside = self.inside();
            assert!(!inside.is_on);
            inside.is_on = true;
            inside.slow = 0;
            inside.starts += 1;
            inside.update();
            Ok(())
        }

        fn stop(&mut self) {
            let mut inside = self.inside();
            inside.is_on = false;
            inside.slow = inside.slowness;
            if inside.slow == 0 {
                inside.update();
            }
        }

        fn show(&mut self, picture: &Number) -> Result<(), String> {
            let mut inside = self.inside();
            assert!(inside.is_on);
            inside.shown.push(picture.0);
            Ok(())
        }
    }

    struct Number(u32);

    impl AsRef<Number> for Number {
        fn as_ref(&self) -> &Number {
            self
        }
    }

    /// time that passes in steps of 10 ms
    struct Time {
        now: Instant,
        fake: Fake,
        viewers: Viewers,
        /// a picture every 30 ms
        has_pictures: bool,
        steps: u32,
        /// for how long in a row the sink was off at most, while pictures came
        pause: Duration,
        /// how often it was off for longer than a short question takes
        long_pauses: u32,
    }

    impl Time {
        fn new(change: impl FnOnce(&mut Inside)) -> Self {
            let fake = Fake::default();
            change(&mut fake.inside());
            let now = Instant::now();
            Self {
                now,
                fake,
                viewers: Viewers::new(now, Known::default()),
                has_pictures: false,
                steps: 0,
                pause: Duration::ZERO,
                long_pauses: 0,
            }
        }

        fn step(&mut self) -> Result<bool, String> {
            self.now += Duration::from_millis(10);
            self.steps += 1;
            let is_used = self.viewers.look(self.now, &mut self.fake)?;
            if self.has_pictures && self.steps.is_multiple_of(3) {
                let number = Number(self.steps);
                self.viewers.show(self.now, &mut self.fake, &number)?;
            }
            Ok(is_used)
        }

        /// Returns after how long it was said that it is so, within this time.
        fn until(&mut self, is_used: bool, at_most: Duration) -> Duration {
            let start = self.now;
            while self.step().unwrap() != is_used {
                assert!(self.now - start < at_most, "not after {at_most:?}");
            }
            self.now - start
        }

        /// asserts that it stays so
        fn stays(&mut self, is_used: bool, time: Duration) {
            let end = self.now + time;
            let mut off = Duration::ZERO;
            while self.now < end {
                assert_eq!(self.step().unwrap(), is_used);
                off = match self.fake.is_on() {
                    true => Duration::ZERO,
                    false => off + Duration::from_millis(10),
                };
                self.pause = self.pause.max(off);
                let just_long = ANSWER + LOOK + Duration::from_millis(10);
                self.long_pauses += u32::from(off == just_long);
            }
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn it_is_only_viewed_while_a_program_uses_it() {
        let mut time = Time::new(|_| {});
        // the sink is started to try it out, which must not count
        time.stays(false, 60 * SECOND);
        assert!(time.viewers.known.is_prompt && !time.fake.is_on());
        assert_eq!(time.fake.inside().starts, 2);
        for _ in 0..3 {
            time.fake.programs(1);
            assert!(time.until(true, SECOND) <= LOOK);
            // the still picture of the virtual camera until there are others
            assert!(!time.fake.is_on());
            time.has_pictures = true;
            time.stays(true, SECOND);
            assert!(time.fake.is_on());
            time.pause = Duration::ZERO;
            time.fake.programs(2);
            time.stays(true, 60 * SECOND);
            time.fake.programs(1);
            time.stays(true, 60 * SECOND);
            // the pictures never pause for it
            assert_eq!(time.pause, Duration::ZERO);
            time.fake.programs(0);
            time.until(false, 5 * SECOND);
            assert!(!time.fake.is_on());
            // they still come for a moment
            time.stays(false, SECOND);
            time.has_pictures = false;
            time.stays(false, 20 * SECOND);
        }
    }

    #[test]
    fn it_also_ends_where_changes_are_not_reported() {
        let mut time = Time::new(|inside| inside.is_silent = true);
        time.stays(false, 10 * SECOND);
        assert!(!time.viewers.known.is_prompt);
        time.has_pictures = true;
        time.fake.programs(1);
        time.until(true, SECOND);
        time.stays(true, SECOND);
        time.pause = Duration::ZERO;
        time.stays(true, 60 * SECOND);
        // which is what it costs
        assert!(time.pause > Duration::ZERO && time.pause < ANSWER + LOOK);
        time.fake.programs(0);
        time.until(false, 5 * SECOND);
        time.stays(false, 60 * SECOND);
    }

    #[test]
    fn a_program_that_was_there_first_is_seen() {
        let mut time = Time::new(|_| {});
        time.fake.programs(1);
        time.has_pictures = true;
        assert!(time.until(true, SECOND) <= LOOK);
        time.stays(true, 30 * SECOND);
        time.fake.programs(0);
        time.until(false, 5 * SECOND);
        // and one that comes while it is tried out
        time.step().unwrap();
        time.step().unwrap();
        assert!(matches!(time.viewers.state, State::Starting(_)));
        time.fake.programs(1);
        time.until(true, START + SECOND);
        time.stays(true, 30 * SECOND);
        time.fake.programs(0);
        time.until(false, 5 * SECOND);
    }

    #[test]
    fn a_slow_system_does_not_turn_on_the_other_camera() {
        let mut time = Time::new(|inside| inside.slowness = 50);
        time.has_pictures = true;
        time.stays(false, 60 * SECOND);
        for _ in 0..2 {
            time.fake.programs(1);
            time.until(true, SECOND);
            time.stays(true, 30 * SECOND);
            time.fake.programs(0);
            time.until(false, 6 * SECOND);
            time.stays(false, 60 * SECOND);
        }
    }

    /// It was there before Perry, so nothing could be tried out.
    #[test]
    fn a_slow_system_does_not_keep_the_other_camera_on() {
        for slowness in [0, 20, 40, 50, 100, 150] {
            for used in [1, 31, 33, 65, 200] {
                let mut time = Time::new(|inside| inside.slowness = slowness);
                time.fake.programs(1);
                time.has_pictures = true;
                time.until(true, SECOND);
                time.stays(true, used * SECOND);
                time.fake.programs(0);
                time.until(false, (used * SECOND).max(ASK_PATIENTLY) * 2 + 6 * SECOND);
                time.stays(false, 60 * SECOND);
                // now it is known
                time.fake.programs(1);
                time.until(true, SECOND);
                time.stays(true, 31 * SECOND);
                time.fake.programs(0);
                time.until(false, 8 * SECOND);
            }
        }
    }

    /// A program that was there first looks like a slow system, however fast that is.
    #[test]
    fn a_program_that_was_there_first_is_rarely_interrupted() {
        for slowness in [0, 50] {
            let mut time = Time::new(|inside| inside.slowness = slowness);
            time.fake.programs(1);
            time.has_pictures = true;
            time.until(true, SECOND);
            // the picture starts
            time.stays(true, SECOND);
            time.long_pauses = 0;
            time.stays(true, 3600 * SECOND);
            assert!((3..=9).contains(&time.long_pauses), "{}", time.long_pauses);
            // the other camera is not on for much longer than that
            time.fake.programs(0);
            time.until(false, ASK_PATIENTLY_AT_LEAST + 6 * SECOND);
            time.stays(false, 60 * SECOND);
            // the next time a program is there first, it is known
            time.viewers = Viewers::new(time.now, time.viewers.known);
            time.fake.programs(1);
            time.until(true, SECOND);
            time.stays(true, SECOND);
            (time.long_pauses, time.pause) = (0, Duration::ZERO);
            time.stays(true, 3600 * SECOND);
            if slowness == 0 {
                assert_eq!(time.pause, Duration::ZERO);
            }
            time.fake.programs(0);
            time.until(false, 8 * SECOND);
        }
    }

    #[test]
    fn a_system_that_is_far_too_slow_is_not_tried_out_again_and_again() {
        let mut time = Time::new(|inside| inside.slowness = 250);
        let mut times = 0;
        let mut was_used = false;
        for _ in 0..6000 {
            // no picture comes before it is over
            let is_used = time.step().unwrap();
            times += u32::from(is_used && !was_used);
            was_used = is_used;
        }
        assert!(times <= 1, "{times}");
        assert!(!was_used);
    }

    #[test]
    fn the_last_picture_does_not_stay() {
        let mut time = Time::new(|_| {});
        time.stays(false, 5 * SECOND);
        time.fake.programs(1);
        time.has_pictures = true;
        time.stays(false, Duration::ZERO);
        time.until(true, SECOND);
        time.stays(true, 10 * SECOND);
        time.has_pictures = false;
        time.stays(true, STILL + LOOK);
        assert!(!time.fake.is_on());
        // it goes on when they come again
        time.stays(true, 30 * SECOND);
        let before = time.fake.inside().shown.len();
        time.has_pictures = true;
        time.stays(true, SECOND);
        assert!(time.fake.is_on() && time.fake.inside().shown.len() > before + 20);
        // without pictures the end is seen at once
        time.has_pictures = false;
        time.stays(true, STILL + LOOK);
        time.fake.programs(0);
        assert!(time.until(false, SECOND) <= LOOK);
    }

    #[test]
    fn nothing_is_shown_while_obs_may_write_into_it() {
        let mut time = Time::new(|inside| inside.has_obs = true);
        time.fake.programs(1);
        assert!(time.step().unwrap_err().contains("OBS"));
        // it is opened later, and starts its camera at once
        let mut time = Time::new(|_| {});
        time.stays(false, 5 * SECOND);
        time.fake.inside().has_obs = true;
        time.fake.programs(1);
        time.step().unwrap_err();
        assert!(!time.viewers.is_used);
    }

    #[test]
    fn a_camera_that_does_not_start_is_an_error() {
        let mut time = Time::new(|_| {});
        time.step().unwrap();
        // it only said that it would
        time.fake.inside().runs = false;
        let error = (0..1000).find_map(|_| time.step().err());
        assert_eq!(error.as_deref(), Some("it takes no pictures"));
    }

    #[test]
    fn the_other_device_is_asked_for_enough() {
        let [small, large] = Size::ALL;
        for (height, size) in [(480, small), (720, small), (1080, large), (2160, large)] {
            assert_eq!(wanted(height), size);
        }
    }

    fn picture(number: u32, bytes: &[u8]) -> Picture {
        Picture {
            number,
            size: Size::ALL[0],
            encoded: Encoded {
                bytes: bytes.to_vec(),
                whole: true,
            },
        }
    }

    struct Parts {
        pictures: SyncSender<Picture>,
        broken: Arc<AtomicBool>,
        viewed: Receiver<Option<Size>>,
        show: Show,
    }

    fn parts() -> Parts {
        let (pictures, receiver) = sync_channel(8);
        let (sender, viewed) = sync_channel(100);
        let broken = Arc::<AtomicBool>::default();
        let show = Show {
            pictures: receiver,
            broken: broken.clone(),
            viewed: Arc::new(move |size| sender.send(size).unwrap()),
        };
        Parts {
            pictures,
            broken,
            viewed,
            show,
        }
    }

    /// an empty one is broken
    fn decode(picture: Option<&Picture>) -> Result<Option<Number>, String> {
        match picture {
            Some(picture) if picture.encoded.bytes.is_empty() => Err("broken".to_owned()),
            picture => Ok(picture.map(|picture| Number(picture.number))),
        }
    }

    #[test]
    fn pictures_go_through_and_it_comes_back() {
        let Parts {
            pictures,
            broken,
            viewed,
            show,
        } = parts();
        let fake = Fake::default();
        fake.programs(1);
        let (sender, troubles) = sync_channel(100);
        let trouble = Box::new(move |e| sender.send(e).unwrap());
        let mut sink = fake.clone();
        let running = run("test", trouble, move |control| {
            let mut known = Known::default();
            pass_on(&show, &mut sink, Size::ALL[1], &mut known, decode, control)
        });
        let next = || viewed.recv_timeout(8 * SECOND).unwrap();
        assert_eq!(troubles.recv_timeout(SECOND), Ok(None));
        assert_eq!(next(), Some(Size::ALL[1]));
        for (number, bytes) in [(1, &[1][..]), (2, &[]), (3, &[1])] {
            pictures.send(picture(number, bytes)).unwrap();
        }
        let start = Instant::now();
        while fake.inside().shown.len() < 2 {
            assert!(start.elapsed() < SECOND);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fake.inside().shown, [1, 3]);
        assert!(broken.load(Relaxed));
        // the extension is turned off, and on again
        fake.inside().is_gone = true;
        assert_eq!(next(), None);
        assert_eq!(troubles.recv_timeout(SECOND), Ok(Some("gone".to_owned())));
        fake.inside().is_on = false;
        fake.inside().is_gone = false;
        assert_eq!(troubles.recv_timeout(5 * SECOND), Ok(None));
        assert_eq!(next(), Some(Size::ALL[1]));
        running.end(SECOND);
        assert_eq!(next(), None);
    }
}
