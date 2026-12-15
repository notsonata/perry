//! Which session gets an agent, and when it is (re)started.

use std::time::{Duration, Instant};

/// `WTSGetActiveConsoleSessionId` while no session is attached to the console
const NO_SESSION: u32 = u32::MAX;

/// The console session if somebody is signed in there. Not on the sign-in screen, and never
/// session 0, where only services run.
pub fn target_session(console: u32, signed_in: impl FnOnce(u32) -> bool) -> Option<u32> {
    (console != NO_SESSION && console != 0 && signed_in(console)).then_some(console)
}

#[derive(Debug, Eq, PartialEq)]
pub enum Step {
    /// nothing to do until something changes
    Wait,
    Stop,
    Start(u32),
}

/// `running`: session of the running agent. An agent in the wrong session is stopped first,
/// the replacement is started in the next step.
pub fn next_step(running: Option<u32>, target: Option<u32>, may_start: bool) -> Step {
    match (running, target) {
        (Some(running), target) if target != Some(running) => Step::Stop,
        (None, Some(target)) if may_start => Step::Start(target),
        _ => Step::Wait,
    }
}

/// Delays restarts of an agent that keeps failing.
#[derive(Default)]
pub struct Backoff {
    failures: u32,
    not_before: Option<Instant>,
}

impl Backoff {
    const MAX_DELAY: Duration = Duration::from_secs(60);
    /// an agent that ran this long was fine, its end starts a new streak
    const STABLE: Duration = Duration::from_secs(30);

    /// The agent ended by itself after `uptime`, or could not be started (zero). Returns
    /// whether this is the first failure of a streak.
    pub fn failed(&mut self, uptime: Duration, now: Instant) -> bool {
        if uptime >= Self::STABLE {
            self.failures = 0;
        }
        let delay = Duration::from_secs(1 << self.failures.min(6)).min(Self::MAX_DELAY);
        self.failures = self.failures.saturating_add(1);
        self.not_before = Some(now + delay);
        self.failures == 1
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// How long to hold off; zero if a start is allowed.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.not_before
            .map_or(Duration::ZERO, |t| t.saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_signed_in_console_session_is_a_target() {
        assert_eq!(target_session(2, |_| true), Some(2));
        assert_eq!(target_session(2, |_| false), None, "sign-in screen");
        assert_eq!(target_session(NO_SESSION, |_| true), None);
        assert_eq!(target_session(0, |_| true), None);
    }

    #[test]
    fn steps() {
        assert_eq!(next_step(None, None, true), Step::Wait);
        assert_eq!(next_step(None, Some(1), true), Step::Start(1));
        assert_eq!(next_step(None, Some(1), false), Step::Wait);
        assert_eq!(next_step(Some(1), Some(1), true), Step::Wait);
        assert_eq!(next_step(Some(1), None, true), Step::Stop);
        assert_eq!(next_step(Some(1), Some(2), false), Step::Stop);
    }

    #[test]
    fn backoff_grows_to_a_limit() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        assert_eq!(backoff.remaining(now), Duration::ZERO);
        for (i, secs) in [1, 2, 4, 8, 16, 32, 60, 60, 60].into_iter().enumerate() {
            assert_eq!(backoff.failed(Duration::ZERO, now), i == 0);
            assert_eq!(backoff.remaining(now), Duration::from_secs(secs));
        }
        assert_eq!(
            backoff.remaining(now + Duration::from_secs(60)),
            Duration::ZERO
        );
    }

    #[test]
    fn a_stable_run_or_a_reset_starts_over() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        backoff.failed(Duration::ZERO, now);
        backoff.failed(Duration::ZERO, now);
        assert!(backoff.failed(Backoff::STABLE, now));
        assert_eq!(backoff.remaining(now), Duration::from_secs(1));
        backoff.reset();
        assert_eq!(backoff.remaining(now), Duration::ZERO);
    }
}
