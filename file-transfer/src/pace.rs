//! How fast it may go, how fast it goes, and how far it is.

use crate::lock;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, watch},
    time::{sleep, sleep_until},
};
use tokio_util::sync::CancellationToken;

/// How much may be sent at once after a pause, as the time it takes.
const BURST: Duration = Duration::from_millis(50);
/// the shortest time between two [`Progress`]
const INTERVAL: Duration = Duration::from_millis(100);
/// over how long the speed is averaged
const SMOOTHING: f64 = 1.5;
/// the most that is sent or written at once
pub(crate) const CHUNK: usize = 256 * 1024;

/// Lets bytes through at a given rate.
struct Bucket {
    /// Negative after more was let through than there was, which is how a piece of any size
    /// gets through at a low rate.
    available: f64,
    since: Instant,
}

impl Bucket {
    /// how long to wait before asking again; none if the bytes may go
    fn take(&mut self, now: Instant, bytes: usize, rate: u64) -> Option<Duration> {
        let rate = rate.max(1) as f64;
        let elapsed = now.saturating_duration_since(self.since).as_secs_f64();
        self.since = now;
        self.available = (self.available + elapsed * rate).min(BURST.as_secs_f64() * rate);
        if self.available < 0.0 {
            let wait = (-self.available / rate).min(60.0);
            return Some(Duration::from_secs_f64(wait).max(Duration::from_millis(1)));
        }
        self.available -= bytes as f64;
        None
    }
}

struct Limit {
    /// bytes per second
    rate: watch::Sender<Option<u64>>,
    bucket: Mutex<Bucket>,
}

/// The highest speed, which can be changed at any time, for all offers it was given to
/// together. Clones are the same limit.
///
/// What was already handed to the connection is not held back: after the limit is lowered,
/// up to 4 MB are still sent at full speed.
#[derive(Clone)]
pub struct RateLimit(Arc<Limit>);

impl Default for RateLimit {
    fn default() -> Self {
        Self::new(None)
    }
}

impl RateLimit {
    /// in bytes per second; `None`: as fast as possible
    pub fn new(rate: Option<u64>) -> Self {
        Self(Arc::new(Limit {
            rate: watch::Sender::new(rate),
            bucket: Mutex::new(Bucket {
                available: 0.0,
                since: Instant::now(),
            }),
        }))
    }

    pub fn set(&self, rate: Option<u64>) {
        self.0.rate.send_replace(rate);
    }

    /// how much to ask for at once, so that it goes evenly
    pub(crate) fn piece(&self) -> usize {
        match *self.0.rate.borrow() {
            None => CHUNK,
            Some(rate) => usize::try_from(rate / 50)
                .unwrap_or(CHUNK)
                .clamp(1024, CHUNK),
        }
    }

    pub(crate) async fn wait(&self, bytes: usize) {
        let mut changes = self.0.rate.subscribe();
        loop {
            let Some(rate) = *changes.borrow_and_update() else {
                return;
            };
            let wait = lock(&self.0.bucket).take(Instant::now(), bytes, rate);
            let Some(wait) = wait else { return };
            tokio::select! {
                () = sleep(wait) => {}
                _ = changes.changed() => {
                    // what was let through at another rate does not count for the new one
                    lock(&self.0.bucket).available = 0.0;
                }
            }
        }
    }
}

/// how much of something is done
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Amount {
    pub bytes: u64,
    pub files: u64,
    /// as far as it is known
    pub total_bytes: u64,
    pub total_files: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub total: Amount,
    /// The items for which something changed since the last time, by index.
    pub items: Vec<(u32, Amount)>,
    pub bytes_per_second: u64,
    /// the file that was begun last
    pub current: Option<u32>,
}

#[derive(Default)]
struct Counts {
    total: Amount,
    items: Vec<(Amount, bool)>,
    changed: Vec<u32>,
    current: Option<u32>,
    /// including what was sent in vain
    moved: u64,
}

impl Counts {
    fn change(&mut self, item: u32, change: impl Fn(&mut Amount)) {
        let index = item as usize;
        if self.items.len() <= index {
            self.items.resize(index + 1, Default::default());
        }
        change(&mut self.total);
        let (amount, changed) = &mut self.items[index];
        change(amount);
        if !std::mem::replace(changed, true) {
            self.changed.push(item);
        }
    }
}

/// counts for one offer
#[derive(Default)]
pub(crate) struct Tally {
    counts: Mutex<Counts>,
    notify: Notify,
}

impl Tally {
    fn change(&self, change: impl FnOnce(&mut Counts)) {
        change(&mut lock(&self.counts));
        self.notify.notify_one();
    }

    pub(crate) fn announced(&self, item: u32, folder: bool, bytes: u64) {
        self.change(|counts| {
            counts.change(item, |amount| {
                amount.total_files += u64::from(!folder);
                amount.total_bytes += bytes;
            });
        });
    }

    pub(crate) fn begun(&self, entry: u32) {
        self.change(|counts| counts.current = Some(entry));
    }

    pub(crate) fn moved(&self, item: u32, bytes: u64) {
        self.change(|counts| {
            counts.moved += bytes;
            counts.change(item, |amount| amount.bytes += bytes);
        });
    }

    pub(crate) fn finished(&self, item: u32) {
        self.change(|counts| counts.change(item, |amount| amount.files += 1));
    }

    /// what was moved for a file is worth nothing
    pub(crate) fn lost(&self, item: u32, bytes: u64) {
        self.change(|counts| {
            counts.change(item, |amount| {
                amount.bytes = amount.bytes.saturating_sub(bytes);
            });
        });
    }

    pub(crate) fn item(&self, item: u32) -> Amount {
        let counts = lock(&self.counts);
        counts
            .items
            .get(item as usize)
            .copied()
            .unwrap_or_default()
            .0
    }

    pub(crate) fn total(&self) -> Amount {
        lock(&self.counts).total
    }
}

#[derive(Default)]
struct Speed {
    moved: u64,
    average: Option<f64>,
}

impl Speed {
    fn update(&mut self, moved: u64, elapsed: Duration) -> u64 {
        let seconds = elapsed.as_secs_f64().max(0.001);
        let now = moved.saturating_sub(self.moved) as f64 / seconds;
        self.moved = moved;
        let average = match self.average {
            None if now == 0.0 => return 0,
            None => now,
            Some(before) => {
                let weight = (-seconds / SMOOTHING).exp();
                before * weight + now * (1.0 - weight)
            }
        };
        self.average = Some(average);
        average as u64
    }
}

/// How an offer gets on. Only one at a time gets all the changes.
pub struct ProgressWatch {
    tally: Arc<Tally>,
    ended: CancellationToken,
    speed: Speed,
    reported: u64,
    last: tokio::time::Instant,
    over: bool,
}

impl ProgressWatch {
    pub(crate) fn new(tally: Arc<Tally>, ended: CancellationToken) -> Self {
        Self {
            tally,
            ended,
            speed: Speed::default(),
            reported: 0,
            last: tokio::time::Instant::now(),
            over: false,
        }
    }

    fn change(&mut self, elapsed: Duration) -> Option<Progress> {
        let mut counts = lock(&self.tally.counts);
        let speed = self.speed.update(counts.moved, elapsed);
        if counts.changed.is_empty() && speed == self.reported {
            return None;
        }
        self.reported = speed;
        let changed = std::mem::take(&mut counts.changed);
        let items = changed.into_iter().map(|item| {
            let (amount, changed) = &mut counts.items[item as usize];
            *changed = false;
            (item, *amount)
        });
        Some(Progress {
            items: items.collect(),
            total: counts.total,
            bytes_per_second: speed,
            current: counts.current,
        })
    }

    /// The next change, at most ten times a second. `None` after the last one of an offer
    /// that has ended.
    pub async fn next(&mut self) -> Option<Progress> {
        loop {
            if self.over {
                return None;
            }
            sleep_until(self.last + INTERVAL).await;
            let now = tokio::time::Instant::now();
            let elapsed = now - self.last;
            self.last = now;
            self.over = self.ended.is_cancelled();

            if let Some(progress) = self.change(elapsed) {
                return Some(progress);
            }
            if !self.over {
                tokio::select! {
                    () = self.tally.notify.notified() => {}
                    () = self.ended.cancelled() => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    /// how much gets through within a time, asking again and again
    fn let_through(bucket: &mut Bucket, start: Instant, time: Duration, rate: u64) -> u64 {
        let (mut now, mut bytes) = (start, 0);
        while now < start + time {
            match bucket.take(now, 20_000, rate) {
                None => bytes += 20_000,
                Some(wait) => now += wait,
            }
        }
        bytes
    }

    #[test]
    fn the_rate_is_kept() {
        let start = Instant::now();
        for rate in [10_000, MB, 100 * MB] {
            let mut bucket = Bucket {
                available: 0.0,
                since: start,
            };
            let bytes = let_through(&mut bucket, start, Duration::from_secs(20), rate);
            let expected = rate * 20;
            let tolerance = expected / 50 + 40_000;
            assert!(bytes.abs_diff(expected) <= tolerance, "{rate}: {bytes}");
            // a long pause does not add up
            let later = start + Duration::from_secs(1000);
            let bytes = let_through(&mut bucket, later, Duration::from_secs(1), rate);
            assert!(bytes <= rate * 11 / 10 + 40_000, "{rate}: {bytes}");
        }
    }

    #[tokio::test]
    async fn a_waiting_transfer_notices_a_new_limit() {
        let limit = RateLimit::new(Some(1));
        limit.wait(1_000_000).await;
        let waiting = tokio::spawn({
            let limit = limit.clone();
            async move { limit.wait(10).await }
        });
        sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        limit.set(None);
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("in time")
            .unwrap();
    }

    #[test]
    fn the_speed_follows_slowly() {
        let mut speed = Speed::default();
        let tick = Duration::from_millis(100);
        assert_eq!(speed.update(0, tick), 0);
        assert_eq!(speed.update(MB, tick), 10 * MB);
        let after_gap = speed.update(MB, tick);
        assert!((8 * MB..10 * MB).contains(&after_gap));
        let mut moved = MB;
        for _ in 0..200 {
            moved += 2 * MB;
            speed.update(moved, tick);
        }
        assert!(speed.update(moved + 2 * MB, tick).abs_diff(20 * MB) < MB / 10);
    }

    #[tokio::test]
    async fn progress_comes_at_most_ten_times_a_second() {
        let tally = Arc::new(Tally::default());
        let ended = CancellationToken::new();
        tally.announced(0, true, 0);
        tally.announced(0, false, 1000);
        tally.announced(1, false, 5);
        let mut watch = ProgressWatch::new(tally.clone(), ended.clone());
        let first = watch.next().await.unwrap();
        assert_eq!(first.items.len(), 2);
        assert_eq!(first.total.total_files, 2);

        let worker = tokio::spawn(async move {
            tally.begun(1);
            for _ in 0..100 {
                tally.moved(0, 10);
                sleep(Duration::from_millis(5)).await;
            }
            tally.finished(0);
            tally.moved(1, 5);
            tally.lost(1, 5);
            ended.cancel();
        });
        let start = Instant::now();
        let (mut count, mut last) = (0, None);
        while let Some(progress) = watch.next().await {
            count += 1;
            last = Some(progress);
        }
        worker.await.unwrap();
        assert!(count as f64 <= start.elapsed().as_secs_f64() * 10.0 + 1.0);
        let last = last.unwrap();
        assert_eq!((last.total.bytes, last.total.files), (1000, 1));
        assert_eq!(last.current, Some(1));
    }
}
