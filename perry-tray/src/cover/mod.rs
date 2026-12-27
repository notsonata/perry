//! What the pointer rests on while it is on the other computer.
//!
//! Perry leaves the pointer behind at the edge, and no program hears of its movements any more.
//! For the program below it, that looks like a pointer that rests on it: links stay
//! highlighted, tooltips stay open. So a window that cannot be seen is put between the two,
//! and the system tells the program that the pointer has left.
//!
//! The taskbar of Windows 11 only believes it when the pointer moves on that window, and not
//! in the first moment. So it is moved a little, and back.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use self::macos::Window;
#[cfg(windows)]
use self::windows::Window;

use std::time::Duration;

/// how soon to look again, see [`Cover::update`]
pub const AGAIN: Duration = Duration::from_millis(100);

/// What the system does. The window takes no focus, and does not follow the pointer.
trait Place {
    /// whether programs see a mouse button held
    fn is_held(&self) -> bool;
    /// put it below the pointer, above everything else
    fn show(&mut self) -> Result<(), String>;
    /// Called [`AGAIN`] after [`Place::show`] and after itself, for as long as it says so.
    fn nudge(&mut self) -> bool;
    fn hide(&mut self);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Hidden,
    /// a button is held, and [`Cover::again`] is on its way
    Waiting,
    /// the pointer is yet to be moved on it, and [`Cover::again`] is on its way
    Shown,
    /// or it did not work, which is not tried again before the next visit
    Done,
}

/// Belongs to the main thread.
#[derive(Default)]
pub struct Cover {
    window: Window,
    stage: Stage,
}

impl Cover {
    /// `away`: the pointer is on the other computer. Says whether to call [`Cover::again`]
    /// after [`AGAIN`].
    pub fn update(&mut self, away: bool) -> bool {
        update(&mut self.stage, &mut self.window, away)
    }

    /// The same, when the time is over. One that is late, from an earlier visit, does no harm.
    pub fn again(&mut self, away: bool) -> bool {
        again(&mut self.stage, &mut self.window, away)
    }
}

fn update(stage: &mut Stage, window: &mut impl Place, away: bool) -> bool {
    match (away, *stage) {
        (false, Stage::Hidden) => false,
        (false, _) => {
            window.hide();
            *stage = Stage::Hidden;
            false
        }
        (true, Stage::Hidden) => {
            // files that are dragged must not end up on it
            *stage = if window.is_held() {
                Stage::Waiting
            } else if let Err(e) = window.show() {
                log::warn!("programs here may not notice that the pointer left: {e}");
                Stage::Done
            } else {
                Stage::Shown
            };
            *stage != Stage::Done
        }
        (true, _) => false,
    }
}

fn again(stage: &mut Stage, window: &mut impl Place, away: bool) -> bool {
    match (away, *stage) {
        (true, Stage::Shown) => {
            let more = window.nudge();
            if !more {
                *stage = Stage::Done;
            }
            more
        }
        (true, Stage::Waiting) => {
            *stage = Stage::Hidden;
            update(stage, window, away)
        }
        _ => update(stage, window, away),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        held: bool,
        fails: bool,
        visible: bool,
        shows: usize,
        nudges: usize,
    }

    impl Place for Fake {
        fn is_held(&self) -> bool {
            self.held
        }

        fn show(&mut self) -> Result<(), String> {
            self.shows += 1;
            self.nudges = 0;
            self.visible = !self.fails;
            match self.fails {
                true => Err("no".into()),
                false => Ok(()),
            }
        }

        fn nudge(&mut self) -> bool {
            assert!(self.visible);
            self.nudges += 1;
            self.nudges < 2
        }

        fn hide(&mut self) {
            self.visible = false;
        }
    }

    #[test]
    fn is_there_only_while_the_pointer_is_away() {
        let (mut stage, mut window) = (Stage::default(), Fake::default());
        assert!(!update(&mut stage, &mut window, false));
        assert!(!window.visible);
        assert!(update(&mut stage, &mut window, true), "to be nudged");
        for _ in 0..3 {
            assert!(!update(&mut stage, &mut window, true));
            assert!(window.visible);
        }
        assert_eq!(window.shows, 1, "it stays where it is");
        update(&mut stage, &mut window, false);
        assert!(!window.visible);
        update(&mut stage, &mut window, true);
        assert!(window.visible, "also the next time");
    }

    #[test]
    fn the_pointer_is_moved_only_after_a_while() {
        let (mut stage, mut window) = (Stage::default(), Fake::default());
        assert!(update(&mut stage, &mut window, true));
        assert_eq!(window.nudges, 0);
        assert!(again(&mut stage, &mut window, true));
        // other events do not count
        assert!(!update(&mut stage, &mut window, true));
        assert_eq!(window.nudges, 1);
        assert!(!again(&mut stage, &mut window, true));
        assert!(!again(&mut stage, &mut window, true));
        assert_eq!(window.nudges, 2);
    }

    #[test]
    fn the_pointer_is_not_moved_once_it_is_back() {
        let (mut stage, mut window) = (Stage::default(), Fake::default());
        assert!(update(&mut stage, &mut window, true));
        update(&mut stage, &mut window, false);
        assert!(!again(&mut stage, &mut window, false));
        assert_eq!(window.nudges, 0);
    }

    #[test]
    fn waits_until_no_button_is_held() {
        let mut window = Fake {
            held: true,
            ..Default::default()
        };
        let mut stage = Stage::default();
        assert!(update(&mut stage, &mut window, true), "look again");
        // other events in between do not ask for more of that
        assert!(!update(&mut stage, &mut window, true));
        assert!(again(&mut stage, &mut window, true), "still held");
        assert!(!window.visible);
        window.held = false;
        assert!(again(&mut stage, &mut window, true), "to be nudged");
        assert!(window.visible);
        assert_eq!(window.nudges, 0);
    }

    #[test]
    fn does_not_come_when_the_pointer_is_back_before() {
        let mut window = Fake {
            held: true,
            ..Default::default()
        };
        let mut stage = Stage::default();
        assert!(update(&mut stage, &mut window, true));
        assert!(!update(&mut stage, &mut window, false));
        window.held = false;
        assert!(!again(&mut stage, &mut window, false));
        assert_eq!(window.shows, 0);
    }

    #[test]
    fn a_failure_is_not_repeated_during_a_visit() {
        let mut window = Fake {
            fails: true,
            ..Default::default()
        };
        let mut stage = Stage::default();
        for _ in 0..3 {
            assert!(!update(&mut stage, &mut window, true));
        }
        assert_eq!(window.shows, 1);
        window.fails = false;
        update(&mut stage, &mut window, false);
        update(&mut stage, &mut window, true);
        assert!(window.visible);
    }
}
