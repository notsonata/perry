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
//!
//! Windows has one global input state, but the daemon serves several handles (peer
//! sessions). Every held input remembers the handle that pressed it, so cleaning up one
//! handle never releases what another one holds. Refused releases are also retried on a
//! timer ([`retry_pending_releases`]), because nothing else may send input for a while
//! (control went back to the sender).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use crate::EmulationHandle;

/// how often refused releases are retried while any is pending
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const RETRY_INTERVAL: Duration = Duration::from_millis(250);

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
    /// keys and buttons pressed and not yet released, and the handle that pressed them
    down: HashMap<Held, EmulationHandle>,
    /// subset of `down` whose release was refused, oldest first
    pending: Vec<Held>,
    episode: RefusalEpisode,
}

impl<S: Fn(Action) -> Outcome> Injector<S> {
    pub(crate) fn new(sink: S) -> Self {
        Self {
            sink,
            down: HashMap::new(),
            pending: Vec::new(),
            episode: RefusalEpisode::default(),
        }
    }

    /// Submit one event on behalf of `handle` with a single attempt. Never loops.
    pub(crate) fn submit(&mut self, handle: EmulationHandle, action: Action) -> Outcome {
        // a release the OS refused earlier goes first, once input is accepted again
        self.retry_pending();
        let outcome = (self.sink)(action);
        self.record(handle, action, outcome);
        outcome
    }

    /// Re-send a held key for auto-repeat. Returns whether repeating should continue:
    /// `false` if the key is no longer held or the OS refused (a refusal must stop the
    /// repeat task rather than make it spin).
    pub(crate) fn repeat_key(&mut self, key: u32) -> bool {
        let Some(&handle) = self.down.get(&Held::Key(key)) else {
            return false;
        };
        let action = Action::Key { key, down: true };
        let outcome = (self.sink)(action);
        self.record(handle, action, outcome);
        outcome == Outcome::Sent
    }

    /// Release everything `handle` still holds (refused releases first, oldest first),
    /// leaving what other handles hold alone. Used on destroy. Returns how many of its
    /// inputs could not be released; those stay pending.
    pub(crate) fn release_handle(&mut self, handle: EmulationHandle) -> usize {
        self.release_where(|owner| owner == handle)
    }

    /// Release everything still held by any handle. Used on terminate. Returns how many
    /// inputs could not be released.
    pub(crate) fn release_all(&mut self) -> usize {
        self.release_where(|_| true)
    }

    fn release_where(&mut self, select: impl Fn(EmulationHandle) -> bool) -> usize {
        let mut held: Vec<(Held, EmulationHandle)> = self
            .down
            .iter()
            .filter(|(_, &owner)| select(owner))
            .map(|(&h, &owner)| (h, owner))
            .collect();
        // deterministic order: refused releases first (oldest first), then the rest
        held.sort_by_key(|(h, _)| {
            self.pending
                .iter()
                .position(|p| p == h)
                .unwrap_or(usize::MAX)
        });
        for (h, owner) in held {
            let action = h.release();
            let outcome = (self.sink)(action);
            self.record(owner, action, outcome);
        }
        let stuck = self.down.values().filter(|&&owner| select(owner)).count();
        if stuck > 0 {
            log::warn!("{stuck} key(s)/button(s) could not be released and may be stuck");
        }
        stuck
    }

    /// Is any of these keys (evdev codes) down because of us, whichever handle pressed it?
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn any_key_held(&self, keys: &[u32]) -> bool {
        keys.iter()
            .any(|&key| self.down.contains_key(&Held::Key(key)))
    }

    /// Does `handle` hold a mouse button? Not if only its release was refused so far.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn holds_button(&self, handle: EmulationHandle) -> bool {
        self.down.iter().any(|(held, &owner)| {
            matches!(held, Held::Button(_)) && owner == handle && !self.pending.contains(held)
        })
    }

    /// is a release the OS refused still waiting to be retried
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Retry the releases the OS refused, oldest first, stopping at the first refusal
    /// (one syscall while still blocked).
    pub(crate) fn retry_pending(&mut self) {
        while let Some(&h) = self.pending.first() {
            let owner = self.down.get(&h).copied().unwrap_or_default();
            let action = h.release();
            let outcome = (self.sink)(action);
            self.record(owner, action, outcome);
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

    #[cfg(test)]
    fn is_down(&self, key: u32) -> bool {
        self.down.contains_key(&Held::Key(key))
    }

    fn record(&mut self, handle: EmulationHandle, action: Action, outcome: Outcome) {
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
                self.down.insert(held, handle);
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
                self.down.entry(held).or_insert(handle);
                if !self.pending.contains(&held) {
                    self.pending.push(held);
                }
            }
        }
    }
}

/// Retry refused releases every `interval` until none is pending. Meant to run as a
/// task for as long as something is pending, also after the handle that pressed the
/// input is gone. The lock is never held across an `await`.
pub(crate) async fn retry_pending_releases<S: Fn(Action) -> Outcome>(
    injector: &Mutex<Injector<S>>,
    interval: Duration,
) {
    loop {
        tokio::time::sleep(interval).await;
        let mut injector = injector.lock().unwrap_or_else(|e| e.into_inner());
        injector.retry_pending();
        if !injector.has_pending() {
            return;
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

    const H: EmulationHandle = 0;
    const A: u32 = 30;
    const B: u32 = 48;
    const LEFT: u32 = 0x110;

    fn key(key: u32, down: bool) -> Action {
        Action::Key { key, down }
    }

    #[test]
    fn held_keys_are_found_whoever_pressed_them() {
        let (_os, mut inj) = setup();
        assert!(!inj.any_key_held(&[A, B]));
        inj.submit(H, key(B, true));
        inj.submit(
            7,
            Action::Button {
                button: LEFT,
                down: true,
            },
        );
        assert!(inj.any_key_held(&[A, B]));
        assert!(!inj.any_key_held(&[A]));
        // buttons are not keys
        assert!(!inj.any_key_held(&[LEFT]));
        inj.submit(H, key(B, false));
        assert!(!inj.any_key_held(&[A, B]));
    }

    #[test]
    fn a_button_is_held_until_its_release_whether_accepted_or_not() {
        let (os, mut inj) = setup();
        let left = |down| Action::Button { button: LEFT, down };
        inj.submit(1, key(A, true));
        assert!(!inj.holds_button(1), "a key is not a button");
        inj.submit(1, left(true));
        assert!(inj.holds_button(1) && !inj.holds_button(2));
        inj.submit(1, left(false));
        assert!(!inj.holds_button(1));
        // the release is refused: the sender has let go all the same
        inj.submit(1, left(true));
        os.blocked.set(true);
        inj.submit(1, left(false));
        assert!(!inj.holds_button(1));
        // a press that Windows did not take starts no drag
        inj.submit(2, left(true));
        assert!(!inj.holds_button(2));
    }

    #[test]
    fn refused_release_is_retried_before_the_next_input() {
        let (os, mut inj) = setup();
        assert_eq!(inj.submit(H, key(A, true)), Outcome::Sent);
        os.blocked.set(true);
        assert_eq!(inj.submit(H, key(A, false)), Outcome::Refused);
        assert!(inj.is_down(A), "refused release must stay remembered");

        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        inj.submit(H, Action::Motion { dx: 1, dy: 1 });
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
        inj.submit(
            H,
            Action::Button {
                button: LEFT,
                down: true,
            },
        );
        os.blocked.set(true);
        inj.submit(
            H,
            Action::Button {
                button: LEFT,
                down: false,
            },
        );
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        inj.submit(H, key(B, true));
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
        inj.submit(H, key(A, true));
        inj.submit(H, key(B, true));
        os.blocked.set(true);
        inj.submit(H, key(A, false));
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
        inj.submit(H, key(A, true));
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
        assert_eq!(inj.submit(H, key(A, true)), Outcome::Refused);
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        assert_eq!(inj.release_all(), 0);
        assert!(os.sent.borrow().is_empty(), "nothing was pressed");
    }

    #[test]
    fn blocked_input_is_one_attempt_per_event_and_pending_costs_one_call() {
        let (os, mut inj) = setup();
        inj.submit(H, key(A, true));
        inj.submit(H, key(B, true));
        os.blocked.set(true);
        inj.submit(H, key(A, false));
        inj.submit(H, key(B, false));
        os.calls.set(0);
        for _ in 0..100 {
            inj.submit(H, Action::Motion { dx: 1, dy: 0 });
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
        inj.submit(H, key(A, true));
        assert!(inj.repeat_key(A));
        os.blocked.set(true);
        assert!(!inj.repeat_key(A), "refusal stops the repeat task");
        assert!(inj.is_down(A), "repeat refusal does not forget the key");
        os.blocked.set(false);
        inj.submit(H, key(A, false));
        assert!(!inj.repeat_key(A));
    }

    #[test]
    fn unmapped_input_is_ignored() {
        let mut inj = Injector::new(|_| Outcome::Unmapped);
        assert_eq!(inj.submit(H, key(9999, true)), Outcome::Unmapped);
        assert_eq!(inj.release_all(), 0);
    }

    #[test]
    fn duplicate_refused_releases_are_queued_once() {
        let (os, mut inj) = setup();
        inj.submit(H, key(A, true));
        os.blocked.set(true);
        inj.submit(H, key(A, false));
        inj.submit(H, key(A, false));
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        inj.submit(H, Action::Motion { dx: 0, dy: 0 });
        let ups = os
            .sent
            .borrow()
            .iter()
            .filter(|a| **a == key(A, false))
            .count();
        assert_eq!(ups, 1);
    }

    #[test]
    fn releasing_one_handle_leaves_what_another_holds() {
        let (os, mut inj) = setup();
        inj.submit(1, key(A, true));
        inj.submit(2, key(B, true));
        inj.submit(
            2,
            Action::Button {
                button: LEFT,
                down: true,
            },
        );
        os.sent.borrow_mut().clear();

        assert_eq!(inj.release_handle(1), 0);
        assert_eq!(*os.sent.borrow(), vec![key(A, false)]);
        assert!(!inj.is_down(A));
        assert!(inj.is_down(B), "the other handle's key is still down");

        // and the other handle's inputs are released with that handle
        os.sent.borrow_mut().clear();
        assert_eq!(inj.release_handle(2), 0);
        assert_eq!(os.sent.borrow().len(), 2);
        assert!(!inj.is_down(B));
    }

    #[test]
    fn a_key_pressed_again_by_another_handle_belongs_to_it() {
        // reconnect: the new session presses the key the old one still holds
        let (os, mut inj) = setup();
        inj.submit(1, key(A, true));
        inj.submit(2, key(A, true));
        os.sent.borrow_mut().clear();
        assert_eq!(inj.release_handle(1), 0);
        assert!(os.sent.borrow().is_empty());
        assert!(inj.is_down(A));
        assert_eq!(inj.release_handle(2), 0);
        assert_eq!(*os.sent.borrow(), vec![key(A, false)]);
    }

    #[test]
    fn a_refused_release_of_a_destroyed_handle_stays_pending_and_only_that() {
        let (os, mut inj) = setup();
        inj.submit(1, key(A, true));
        inj.submit(2, key(B, true));
        os.blocked.set(true);
        assert_eq!(inj.release_handle(1), 1);
        assert!(inj.has_pending());
        os.blocked.set(false);
        os.sent.borrow_mut().clear();
        inj.retry_pending();
        assert_eq!(*os.sent.borrow(), vec![key(A, false)]);
        assert!(!inj.has_pending());
        assert!(inj.is_down(B));
    }

    #[tokio::test]
    async fn refused_releases_are_retried_on_a_timer_without_further_input() {
        let (os, inj) = setup();
        let inj = Mutex::new(inj);
        inj.lock().unwrap().submit(H, key(A, true));
        os.blocked.set(true);
        // the handle is destroyed while the OS refuses the release
        assert_eq!(inj.lock().unwrap().release_handle(H), 1);
        os.calls.set(0);

        let interval = Duration::from_millis(10);
        let task = retry_pending_releases(&inj, interval);
        tokio::pin!(task);
        // still blocked: keeps going, one attempt per tick, nothing else
        assert!(
            tokio::time::timeout(Duration::from_millis(105), task.as_mut())
                .await
                .is_err()
        );
        assert!(os.calls.get() <= 10, "{} attempts", os.calls.get());
        assert!(inj.lock().unwrap().has_pending());

        // accepted again: released and the task ends by itself
        os.blocked.set(false);
        tokio::time::timeout(Duration::from_secs(5), task.as_mut())
            .await
            .expect("the retry task must stop once nothing is pending");
        assert_eq!(*os.sent.borrow(), vec![key(A, true), key(A, false)]);
        assert!(!inj.lock().unwrap().has_pending());
    }

    #[tokio::test]
    async fn the_retry_task_with_nothing_left_pending_ends_after_one_tick() {
        let (_os, inj) = setup();
        let inj = Mutex::new(inj);
        tokio::time::timeout(
            Duration::from_secs(5),
            retry_pending_releases(&inj, Duration::from_millis(1)),
        )
        .await
        .unwrap();
    }
}
