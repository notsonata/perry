//! What the pointer rests on while it is on the other computer.
//!
//! Perry leaves the pointer behind at the edge, and no program hears of its movements any more.
//! For the program below it, that looks like a pointer that rests on it: links stay
//! highlighted, tooltips stay open. So a window that cannot be seen is put between the two,
//! and the system tells the program that the pointer has left.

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
    fn hide(&mut self);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Hidden,
    /// a button is held, and [`Cover::again`] is on its way
    Waiting,
    /// or it did not work, which is not tried again before the next visit
    Shown,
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

    /// to be followed by [`Cover::update`]
    pub fn again(&mut self) {
        if self.stage == Stage::Waiting {
            self.stage = Stage::Hidden;
        }
    }
}

fn update(stage: &mut Stage, window: &mut impl Place, away: bool) -> bool {
    match (away, *stage) {
        (false, Stage::Hidden) | (true, Stage::Waiting | Stage::Shown) => false,
        (false, _) => {
            window.hide();
            *stage = Stage::Hidden;
            false
        }
        // files that are dragged must not end up on it
        (true, Stage::Hidden) if window.is_held() => {
            *stage = Stage::Waiting;
            true
        }
        (true, Stage::Hidden) => {
            if let Err(e) = window.show() {
                log::warn!("programs here may not notice that the pointer left: {e}");
            }
            *stage = Stage::Shown;
            false
        }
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
    }

    impl Place for Fake {
        fn is_held(&self) -> bool {
            self.held
        }

        fn show(&mut self) -> Result<(), String> {
            self.shows += 1;
            self.visible = !self.fails;
            match self.fails {
                true => Err("no".into()),
                false => Ok(()),
            }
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
    fn waits_until_no_button_is_held() {
        let mut window = Fake {
            held: true,
            ..Default::default()
        };
        let mut stage = Stage::default();
        assert!(update(&mut stage, &mut window, true), "look again");
        // other events in between do not ask for more of that
        assert!(!update(&mut stage, &mut window, true));
        assert!(!window.visible);
        window.held = false;
        stage = Stage::Hidden;
        assert!(!update(&mut stage, &mut window, true));
        assert!(window.visible);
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
        assert!(!update(&mut stage, &mut window, false));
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
