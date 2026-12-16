//! How regularly movement comes, for the debug log (Perry, ADR 0003).
//!
//! Only counts events and the time between them: no distances, positions, buttons or keys.

use std::fmt::{self, Display};
use std::time::{Duration, Instant};

/// Without an event for this long, the hand rested. That is not a gap.
const REST: Duration = Duration::from_millis(250);

/// A summary comes at most this often, apart from the end of a visit.
const INTERVAL: Duration = Duration::from_secs(10);

/// Events and the gaps between them, separately for movement with and without a button held.
#[derive(Debug, Default)]
pub struct Rhythm {
    /// without, with a button
    kinds: [Gaps; 2],
    last: Option<(Instant, bool)>,
    /// the first event since the last summary
    since: Option<Instant>,
}

#[derive(Debug, Default)]
struct Gaps {
    events: usize,
    gaps: Vec<Duration>,
}

impl Rhythm {
    /// An event at `now`, with a button `held` or not. Returns a summary if one is due.
    pub fn note(&mut self, now: Instant, held: bool) -> Option<Summary> {
        let kind = &mut self.kinds[usize::from(held)];
        kind.events += 1;
        if let Some((last, _)) = self.last.filter(|(_, before)| *before == held) {
            let gap = now.saturating_duration_since(last);
            if gap < REST {
                kind.gaps.push(gap);
            }
        }
        self.last = Some((now, held));
        let since = *self.since.get_or_insert(now);
        if now.saturating_duration_since(since) < INTERVAL {
            return None;
        }
        self.summary()
    }

    /// What follows is not a continuation: the time until then is not a gap.
    pub fn interrupt(&mut self) {
        self.last = None;
    }

    /// The end of a visit: what was noted since the last summary, if anything.
    pub fn finish(&mut self) -> Option<Summary> {
        self.interrupt();
        self.summary()
    }

    fn summary(&mut self) -> Option<Summary> {
        self.since.take()?;
        Some(Summary(std::mem::take(&mut self.kinds)))
    }
}

#[derive(Debug)]
pub struct Summary([Gaps; 2]);

impl Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = "";
        for (kind, name) in self.0.iter().zip(["no button", "button held"]) {
            if kind.events == 0 {
                continue;
            }
            write!(f, "{separator}{name}: {} events", kind.events)?;
            separator = "; ";
            let mut gaps = kind.gaps.clone();
            gaps.sort_unstable();
            let Some(longest) = gaps.len().checked_sub(1) else {
                continue;
            };
            let ms = |percent: usize| gaps[longest * percent / 100].as_secs_f64() * 1000.;
            write!(
                f,
                ", gaps p50 {:.0} p95 {:.0} p99 {:.0} max {:.0} ms",
                ms(50),
                ms(95),
                ms(99),
                ms(100)
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn gaps_are_kept_apart_and_pauses_are_none() {
        let mut rhythm = Rhythm::default();
        assert!(rhythm.finish().is_none());
        let mut now = Instant::now();
        for (pause, held) in [(0, false), (8, false), (30, false), (3, true), (9, true)] {
            now += MS * pause;
            assert!(rhythm.note(now, held).is_none());
        }
        // the hand rests, and something else came in between
        now += REST;
        assert!(rhythm.note(now, true).is_none());
        rhythm.interrupt();
        now += MS * 50;
        assert!(rhythm.note(now, true).is_none());
        assert_eq!(
            rhythm.finish().unwrap().to_string(),
            "no button: 3 events, gaps p50 8 p95 8 p99 8 max 30 ms; \
             button held: 4 events, gaps p50 9 p95 9 p99 9 max 9 ms"
        );
        assert!(rhythm.finish().is_none());
        // a single event has no gap
        rhythm.note(now, true);
        assert_eq!(
            rhythm.finish().unwrap().to_string(),
            "button held: 1 events"
        );
    }

    #[test]
    fn a_summary_comes_every_ten_seconds() {
        let start = Instant::now();
        let mut rhythm = Rhythm::default();
        let due: Vec<u32> = (0..4000)
            .filter(|i| rhythm.note(start + MS * 8 * *i, false).is_some())
            .collect();
        assert_eq!(due, [1250, 2501, 3752]);
    }
}
