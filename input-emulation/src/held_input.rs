//! Platform-neutral bookkeeping for the Windows emulation backend.
//!
//! `SendInput` can refuse an event (returns 0): UIPI blocks injection while an elevated
//! window has focus, and the secure desktop (UAC prompt, lock screen) blocks it too.
//! The backend must not retry in a loop (that froze the whole daemon, including the key
//! releases that would end the problem), but it also must not forget a refused *release*:
//! if the key was pressed before the elevated window took focus, Windows still considers
//! it down and it stays stuck.
//!
//! [`Injector`] therefore does a single bounded attempt per event, remembers which inputs
//! it pressed and which releases were refused, retries those releases before the next
//! input and on [`Injector::release_all`], and reports a refusal episode once instead of
//! once per event. It talks to the OS through a sink function so the logic is unit tested
//! on any platform.

use std::collections::HashSet;

/// What the OS did with one event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    /// accepted by the OS
    Sent,
    /// `SendInput` returned 0
    Refused,
    /// nothing to send (unmapped key or button)
    Unmapped,
}

// variants are only constructed by the Windows backend (and the tests)
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Motion { dx: i32, dy: i32 },
    Scroll { axis: u8, value: i32 },
    Key { key: u32, down: bool },
    Button { button: u32, down: bool },
}

/// An input the OS currently considers pressed because of us.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Held {
    Key(u32),
    Button(u32),
}

impl Held {
    fn release(self) -> Action {
        match self {
            Held::Key(key) => Action::Key { key, down: false },
            Held::Button(button) => Action::Button {
                button,
                down: false,
            },
        }
    }
}

/// Tracks a stretch of consecutive refusals so it is logged once, not per event.
#[derive(Default)]
struct RefusalEpisode {
    active: bool,
}

impl RefusalEpisode {
    /// returns `true` for the first refusal of an episode
    fn refused(&mut self) -> bool {
        !std::mem::replace(&mut self.active, true)
    }

    /// returns `true` if this ends an episode
    fn accepted(&mut self) -> bool {
        std::mem::replace(&mut self.active, false)
    }
}

pub(crate) struct Injector<S: Fn(Action) -> Outcome> {
    sink: S,
    /// keys and buttons pressed and not yet released
    down: HashSet<Held>,
    /// subset of `down` whose release was refused, oldest first
    pending: Vec<Held>,
    episode: RefusalEpisode,
}

impl<S: Fn(Action) -> Outcome> Injector<S> {
    pub(crate) fn new(sink: S) -> Self {
        Self {
            sink,
            down: HashSet::new(),
            pending: Vec::new(),
            episode: RefusalEpisode::default(),
        }
    }

    /// Submit one event with a single attempt. Never loops.
    pub(crate) fn submit(&mut self, action: Action) -> Outcome {
        // a release the OS refused earlier goes first, once input is accepted again
        self.retry_pending();
        let outcome = (self.sink)(action);
        self.record(action, outcome);
        outcome
    }

    /// Re-send a held key for auto-repeat. Returns whether repeating should continue:
    /// `false` if the key is no longer held or the OS refused (a refusal must stop the
    /// repeat task rather than make it spin).
    pub(crate) fn repeat_key(&mut self, key: u32) -> bool {
        if !self.down.contains(&Held::Key(key)) {
            return false;
        }
        let action = Action::Key { key, down: true };
        let outcome = (self.sink)(action);
        self.record(action, outcome);
        outcome == Outcome::Sent
    }

    /// Release everything still held, retrying refused releases. Used on destroy and
    /// terminate. Returns how many inputs could not be released.
    pub(crate) fn release_all(&mut self) -> usize {
        let mut held: Vec<Held> = self.down.iter().copied().collect();
        // deterministic order: refused releases first (oldest first), then the rest
        held.sort_by_key(|h| {
            self.pending
                .iter()
                .position(|p| p == h)
                .unwrap_or(usize::MAX)
        });
        for h in held {
            let action = h.release();
            let outcome = (self.sink)(action);
            self.record(action, outcome);
        }
        let stuck = self.down.len();
        if stuck > 0 {
            log::warn!("{stuck} key(s)/button(s) could not be released and may be stuck");
        }
        stuck
    }

    #[cfg(test)]
    fn is_down(&self, key: u32) -> bool {
        self.down.contains(&Held::Key(key))
    }

    fn retry_pending(&mut self) {
        while let Some(&h) = self.pending.first() {
            let action = h.release();
            let outcome = (self.sink)(action);
            self.record(action, outcome);
            if outcome == Outcome::Refused {
                // still blocked: do not spend one syscall per pending input
                return;
            }
            if self.pending.first() == Some(&h) {
                // unmapped release can never succeed, forget it
                self.pending.remove(0);
                self.down.remove(&h);
            }
        }
    }

    fn record(&mut self, action: Action, outcome: Outcome) {
        match outcome {
            Outcome::Sent => {
                if self.episode.accepted() {
                    log::info!("input injection accepted again");
                }
            }
            Outcome::Refused => {
                if self.episode.refused() {
                    log::warn!(
                        "SendInput refused an event (an elevated window or the secure desktop \
                         has focus?); dropping input until it is accepted again"
                    );
                }
            }
            Outcome::Unmapped => return,
        }
        let (held, down) = match action {
            Action::Key { key, down } => (Held::Key(key), down),
            Action::Button { button, down } => (Held::Button(button), down),
            Action::Motion { .. } | Action::Scroll { .. } => return,
        };
        match (down, outcome) {
            (true, Outcome::Sent) => {
                self.down.insert(held);
                self.pending.retain(|p| *p != held);
            }
            // a refused press never reached the OS, nothing to remember
            (true, _) => {}
            (false, Outcome::Sent) => {
                self.down.remove(&held);
                self.pending.retain(|p| *p != held);
            }
            (false, _) => {
                // remember so the release is retried; a refused release of something we
                // never pressed (the key was already down locally) is still retried
                // harmlessly, a key-up for a key that is up does nothing
                self.down.insert(held);
                if !self.pending.contains(&held) {
                    self.pending.push(held);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// sink that refuses everything while `blocked` is set and logs what reached the OS
    struct Os {
        blocked: Cell<bool>,
        sent: RefCell<Vec<Action>>,
        calls: Cell<usize>,
    }

    fn setup() -> (Rc<Os>, Injector<impl Fn(Action) -> Outcome>) {
        let os = Rc::new(Os {
            blocked: Cell::new(false),
            sent: RefCell::new(vec![]),
            calls: Cell::new(0),
        });
        let os2 = Rc::clone(&os);
        let inj = Injector::new(move |a| {
            os2.calls.set(os2.calls.get() + 1);
            if os2.blocked.get() {
                Outcome::Refused
            } else {
                os2.sent.borrow_mut().push(a);
                Outcome::Sent
            }
        });
        (os, inj)
    }

    const A: u32 = 30;
    const B: u32 = 48;
    const LEFT: u32 = 0x110;

    fn key(key: u32, down: bool) -> Action {
        Action::Key { key, down }
    }

    #[test]
    fn refused_release_is_retried_before_the_next_input() {
        let (os, mut inj) = setup();
        assert_eq!(inj.submit(key(A, true)), Outcome::Sent);
        os.blocked.set(true);
        assert_eq!(inj.submit(key(A, false)), Outcome::Refused);
        assert!(inj.is_down(A), "refused release must stay remembered");

        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        inj.submit(Action::Motion { dx: 1, dy: 1 });
        assert_eq!(
            *os.sent.borrow(),
            vec![key(A, false), Action::Motion { dx: 1, dy: 1 }],
            "pending release goes out first"
        );
        assert!(!inj.is_down(A));
    }

    #[test]
    fn refused_button_release_is_retried_too() {
        let (os, mut inj) = setup();
        inj.submit(Action::Button {
            button: LEFT,
            down: true,
        });
        os.blocked.set(true);
        inj.submit(Action::Button {
            button: LEFT,
            down: false,
        });
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        inj.submit(key(B, true));
        assert_eq!(
            os.sent.borrow()[0],
            Action::Button {
                button: LEFT,
                down: false
            }
        );
    }

    #[test]
    fn release_all_retries_refused_and_releases_the_rest() {
        let (os, mut inj) = setup();
        inj.submit(key(A, true));
        inj.submit(key(B, true));
        os.blocked.set(true);
        inj.submit(key(A, false));
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        assert_eq!(inj.release_all(), 0);
        let sent = os.sent.borrow();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], key(A, false), "refused release first");
        assert!(sent.contains(&key(B, false)));
    }

    #[test]
    fn release_all_reports_what_stays_stuck_while_blocked() {
        let (os, mut inj) = setup();
        inj.submit(key(A, true));
        os.blocked.set(true);
        assert_eq!(inj.release_all(), 1);
        // and a later attempt still works
        os.blocked.set(false);
        assert_eq!(inj.release_all(), 0);
    }

    #[test]
    fn refused_press_is_not_remembered_as_held() {
        let (os, mut inj) = setup();
        os.blocked.set(true);
        assert_eq!(inj.submit(key(A, true)), Outcome::Refused);
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        assert_eq!(inj.release_all(), 0);
        assert!(os.sent.borrow().is_empty(), "nothing was pressed");
    }

    #[test]
    fn blocked_input_is_one_attempt_per_event_and_pending_costs_one_call() {
        let (os, mut inj) = setup();
        inj.submit(key(A, true));
        inj.submit(key(B, true));
        os.blocked.set(true);
        inj.submit(key(A, false));
        inj.submit(key(B, false));
        os.calls.set(0);
        for _ in 0..100 {
            inj.submit(Action::Motion { dx: 1, dy: 0 });
        }
        // 1 retry (stops at first refusal) + 1 for the motion itself, per event
        assert_eq!(os.calls.get(), 200);
    }

    #[test]
    fn refusal_episode_logs_once_and_resets_after_success() {
        let mut e = RefusalEpisode::default();
        assert!(e.refused());
        assert!(!e.refused());
        assert!(!e.refused());
        assert!(e.accepted());
        assert!(!e.accepted());
        assert!(e.refused(), "a new episode logs again");
    }

    #[test]
    fn repeat_stops_when_refused_or_released() {
        let (os, mut inj) = setup();
        assert!(!inj.repeat_key(A), "not held");
        inj.submit(key(A, true));
        assert!(inj.repeat_key(A));
        os.blocked.set(true);
        assert!(!inj.repeat_key(A), "refusal stops the repeat task");
        assert!(inj.is_down(A), "repeat refusal does not forget the key");
        os.blocked.set(false);
        inj.submit(key(A, false));
        assert!(!inj.repeat_key(A));
    }

    #[test]
    fn unmapped_input_is_ignored() {
        let mut inj = Injector::new(|_| Outcome::Unmapped);
        assert_eq!(inj.submit(key(9999, true)), Outcome::Unmapped);
        assert_eq!(inj.release_all(), 0);
    }

    #[test]
    fn duplicate_refused_releases_are_queued_once() {
        let (os, mut inj) = setup();
        inj.submit(key(A, true));
        os.blocked.set(true);
        inj.submit(key(A, false));
        inj.submit(key(A, false));
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        inj.submit(Action::Motion { dx: 0, dy: 0 });
        let ups = os
            .sent
            .borrow()
            .iter()
            .filter(|a| **a == key(A, false))
            .count();
        assert_eq!(ups, 1);
    }
}
