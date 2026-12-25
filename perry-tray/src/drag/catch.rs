//! Taking over a drag that the user holds: our own window is shown under the pointer, the
//! system is made to notice it by small movements, and once the drag is over it, the button is
//! released there. Pure, and the same for both systems.

use std::time::{Duration, Instant};

/// how often [`Catch::tick`] is to be called
pub const TICK: Duration = Duration::from_millis(5);
/// Until the drag has to be over our window. The service would wait for 2 s, but if it takes
/// longer than this, it does not work at all, and the pointer should not go on trembling.
const ENTER: Duration = Duration::from_millis(480);
/// The system has to hear that the window takes the files before the button is released.
const SETTLE: Duration = Duration::from_millis(8);
/// from the release to the drop
const DROP: Duration = Duration::from_millis(300);
/// After the drop, how long the program that the drag comes from may take to write files that
/// are not on the disk yet. The user still holds the button, or has given up.
pub const RECEIVE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Entering,
    Inside(Instant),
    /// it was over our window and has left it
    Left,
    Released(Instant),
}

/// what to do now
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Nothing,
    /// move the pointer a little
    Nudge,
    /// release the button over our window
    Release,
    /// hide the window; nothing more is done
    GiveUp,
}

pub struct Catch {
    since: Instant,
    step: Step,
}

impl Catch {
    /// our window has just been shown
    pub fn new(now: Instant) -> Self {
        Self {
            since: now,
            step: Step::Entering,
        }
    }

    /// `held`: the button is down; `over`: the pointer is over our window
    pub fn tick(&mut self, held: bool, over: bool, now: Instant) -> Act {
        match self.step {
            Step::Released(at) if now.duration_since(at) > DROP => Act::GiveUp,
            Step::Released(_) => Act::Nothing,
            // the user has let go, which ended the drag wherever it was
            _ if !held => Act::GiveUp,
            _ if now.duration_since(self.since) > ENTER => Act::GiveUp,
            Step::Entering => Act::Nudge,
            Step::Left => Act::GiveUp,
            // Never released over anything else: that would move the user's files.
            Step::Inside(_) if !over => Act::GiveUp,
            Step::Inside(at) if now.duration_since(at) < SETTLE => Act::Nothing,
            Step::Inside(_) => {
                self.step = Step::Released(now);
                Act::Release
            }
        }
    }

    /// The drag is over our window, which takes it.
    pub fn entered(&mut self, now: Instant) {
        if self.step == Step::Entering {
            self.step = Step::Inside(now);
        }
    }

    /// The drag has left our window, or was not dropped in it: nothing is released any more.
    /// Returns whether to give up at once.
    pub fn exited(&mut self) -> bool {
        if let Step::Inside(_) = self.step {
            self.step = Step::Left;
        }
        self.step == Step::Left
    }

    /// Whether the window may go at once when the drag is not wanted any more.
    pub fn may_hide(&self) -> bool {
        !self.is_released()
    }

    /// whether a drop is the one that was made here, and not the user's own
    pub fn is_released(&self) -> bool {
        matches!(self.step, Step::Released(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn the_button_is_released_once_and_only_inside() {
        let start = Instant::now();
        let mut catch = Catch::new(start);
        assert_eq!(catch.tick(true, true, start), Act::Nudge);
        assert_eq!(catch.tick(true, true, start + ms(5)), Act::Nudge);
        catch.entered(start + ms(6));
        assert_eq!(catch.tick(true, true, start + ms(10)), Act::Nothing);
        assert!(!catch.is_released());
        assert_eq!(catch.tick(true, true, start + ms(15)), Act::Release);
        assert!(catch.is_released());
        // the button is up now, and the drop is waited for
        assert_eq!(catch.tick(false, true, start + ms(20)), Act::Nothing);
        assert_eq!(catch.tick(false, true, start + ms(400)), Act::GiveUp);
    }

    #[test]
    fn it_is_left_alone_if_anything_else_happens() {
        let start = Instant::now();
        // never noticed
        let mut catch = Catch::new(start);
        assert_eq!(catch.tick(true, true, start + ms(490)), Act::GiveUp);
        // the user lets go
        let mut catch = Catch::new(start);
        assert_eq!(catch.tick(false, true, start + ms(5)), Act::GiveUp);
        // the user moves on
        let mut catch = Catch::new(start);
        assert!(!catch.exited());
        catch.entered(start);
        assert!(catch.exited());
        assert_eq!(catch.tick(true, false, start + ms(20)), Act::GiveUp);
        // noticed too late
        let mut catch = Catch::new(start);
        catch.entered(start + ms(478));
        assert_eq!(catch.tick(true, true, start + ms(490)), Act::GiveUp);
    }

    #[test]
    fn nothing_is_released_after_the_drag_has_left() {
        let start = Instant::now();
        // the pointer may still be within the frame: another window can be above ours
        let mut catch = Catch::new(start);
        catch.entered(start);
        assert!(catch.exited());
        assert_eq!(catch.tick(true, true, start + ms(20)), Act::GiveUp);
        assert!(!catch.is_released());
    }

    #[test]
    fn the_window_stays_for_a_release_that_is_on_its_way() {
        let start = Instant::now();
        let mut catch = Catch::new(start);
        assert!(catch.may_hide());
        catch.entered(start);
        assert!(catch.may_hide());
        assert_eq!(catch.tick(true, true, start + ms(20)), Act::Release);
        // hidden now, the release would reach whatever is below
        assert!(!catch.may_hide());
        assert!(!catch.exited());
        assert_eq!(catch.tick(false, true, start + ms(400)), Act::GiveUp);
        assert!(catch.is_released());
        let mut catch = Catch::new(start);
        catch.entered(start + ms(478));
        assert_eq!(catch.tick(true, true, start + ms(490)), Act::GiveUp);
    }
}
