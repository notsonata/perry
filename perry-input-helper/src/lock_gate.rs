//! Keeps the agent off the lock screen.
//!
//! UAC prompts and the lock screen share the Winlogon desktop, so the desktop does not tell
//! them apart. The session's lock state decides, whatever the desktop is.

use std::time::{Duration, Instant};

const MAX_AGE: Duration = Duration::from_millis(200);

#[derive(Default)]
pub struct LockGate {
    /// when the state was read, and whether the session was known to be unlocked
    last: Option<(Instant, bool)>,
}

impl LockGate {
    /// Whether an event may be injected. `query_locked` returns `None` if the lock state
    /// cannot be read, which counts as locked.
    ///
    /// "Unlocked" is reused for pointer motion only: keys, buttons and the wheel always read
    /// the state again, so a stale answer can never let one of them through after locking.
    pub fn may_inject(
        &mut self,
        is_motion: bool,
        now: Instant,
        query_locked: impl FnOnce() -> Option<bool>,
    ) -> bool {
        if let Some((read_at, unlocked)) = self.last {
            if now.duration_since(read_at) < MAX_AGE && (is_motion || !unlocked) {
                return unlocked;
            }
        }
        let unlocked = query_locked() == Some(false);
        self.last = Some((now, unlocked));
        unlocked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNLOCKED: Option<bool> = Some(false);
    const LOCKED: Option<bool> = Some(true);

    fn not_queried() -> Option<bool> {
        panic!("must not query")
    }

    #[test]
    fn locked_or_unknown_refuses() {
        let now = Instant::now();
        for state in [LOCKED, None] {
            for motion in [true, false] {
                assert!(!LockGate::default().may_inject(motion, now, || state));
            }
        }
        assert!(LockGate::default().may_inject(false, now, || UNLOCKED));
    }

    #[test]
    fn unlocked_is_reused_for_motion_only_and_briefly() {
        let mut gate = LockGate::default();
        let t = Instant::now();
        assert!(gate.may_inject(true, t, || UNLOCKED));
        assert!(gate.may_inject(true, t + MAX_AGE / 2, not_queried));
        // locked in the meantime: a key sees it at once, and motion after it too
        assert!(!gate.may_inject(false, t + MAX_AGE / 2, || LOCKED));
        assert!(!gate.may_inject(true, t + MAX_AGE / 2, not_queried));
    }

    #[test]
    fn the_answer_expires() {
        let mut gate = LockGate::default();
        let t = Instant::now();
        assert!(gate.may_inject(true, t, || UNLOCKED));
        assert!(!gate.may_inject(true, t + MAX_AGE, || LOCKED));
        assert!(!gate.may_inject(false, t + MAX_AGE, not_queried));
        assert!(gate.may_inject(false, t + MAX_AGE * 2, || UNLOCKED));
    }
}
