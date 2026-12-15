use crate::wire::{Acknowledgement, CHUNK_SIZE, Chunk, chunk_count};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

/// Chunks that may be on their way at once. Must not exceed what the mask of an
/// [`Acknowledgement`] covers.
const WINDOW: usize = 16;
/// Chunks sent in one go, and the time until the next ones. Keys and the pointer share
/// the connection: they must never wait behind more than this.
const BURST: usize = 4;
const BURST_INTERVAL: Duration = Duration::from_millis(4);
/// pause before a chunk is repeated; doubled while nothing is confirmed
const FIRST_PAUSE: Duration = Duration::from_millis(60);
const LONGEST_PAUSE: Duration = Duration::from_millis(500);
/// how long to wait for progress
const GIVE_UP_AFTER: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
enum State {
    Unsent,
    Sent(Instant),
    Arrived,
}

/// the sending side of one transfer
pub(crate) struct Sender {
    transfer: u32,
    text: Arc<str>,
    copied: SystemTime,
    chunks: Vec<State>,
    /// first chunk that has not arrived
    first: usize,
    last_burst: Option<Instant>,
    pause: Duration,
    /// when `pause` was last extended
    extended: Option<Instant>,
    /// when the transfer started or last got ahead
    progress: Instant,
}

impl Sender {
    /// `text` was copied at `copied`. The empty text is a clearing: the clipboard was emptied
    /// at `copied`.
    pub(crate) fn new(transfer: u32, text: Arc<str>, copied: SystemTime, now: Instant) -> Self {
        Self {
            transfer,
            chunks: vec![State::Unsent; chunk_count(text.len())],
            text,
            copied,
            first: 0,
            last_burst: None,
            pause: FIRST_PAUSE,
            extended: None,
            progress: now,
        }
    }

    pub(crate) fn text(&self) -> &Arc<str> {
        &self.text
    }

    fn window(&self) -> std::ops::Range<usize> {
        self.first..(self.first + WINDOW).min(self.chunks.len())
    }

    /// the datagrams to send now
    pub(crate) fn datagrams(&mut self, now: Instant, wall: SystemTime) -> Vec<Vec<u8>> {
        let mut datagrams = vec![];
        if self.has_failed(now) || self.last_burst.is_some_and(|at| now < at + BURST_INTERVAL) {
            return datagrams;
        }
        let age = wall.duration_since(self.copied).unwrap_or_default();
        let age = u32::try_from(age.as_millis()).unwrap_or(u32::MAX);
        let mut repeated = false;
        for index in self.window() {
            match self.chunks[index] {
                State::Unsent => {}
                State::Sent(at) if now >= at + self.pause => repeated = true,
                State::Sent(_) | State::Arrived => continue,
            }
            self.chunks[index] = State::Sent(now);
            let start = index * CHUNK_SIZE;
            let end = (start + CHUNK_SIZE).min(self.text.len());
            let chunk = Chunk {
                transfer: self.transfer,
                total: self.text.len(),
                age,
                index,
                data: &self.text.as_bytes()[start..end],
            };
            datagrams.push(chunk.encode());
            if datagrams.len() == BURST {
                break;
            }
        }
        if !datagrams.is_empty() {
            self.last_burst = Some(now);
        }
        // once per round, not once per burst
        if repeated && self.extended.is_none_or(|at| now >= at + self.pause) {
            self.pause = (self.pause * 2).min(LONGEST_PAUSE);
            self.extended = Some(now);
        }
        datagrams
    }

    /// when [`Self::datagrams`] has to be called next if nothing happens until then
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        if self.is_finished() {
            return None;
        }
        let next = self
            .window()
            .filter_map(|index| match self.chunks[index] {
                State::Unsent => Some(self.progress),
                State::Sent(at) => Some(at + self.pause),
                State::Arrived => None,
            })
            .min()?;
        let next = match self.last_burst {
            Some(at) => next.max(at + BURST_INTERVAL),
            None => next,
        };
        Some(next.min(self.progress + GIVE_UP_AFTER))
    }

    pub(crate) fn acknowledged(&mut self, ack: Acknowledgement, now: Instant) {
        if ack.transfer != self.transfer || ack.next > self.chunks.len() {
            return;
        }
        let masked = (0..u32::BITS as usize)
            .filter(|i| ack.mask & 1 << i != 0)
            .map(|i| ack.next + 1 + i);
        let mut progress = false;
        for index in (self.first..ack.next).chain(masked) {
            // also ignores confirmations of chunks that were never sent
            if let Some(state @ State::Sent(_)) = self.chunks.get_mut(index) {
                *state = State::Arrived;
                progress = true;
            }
        }
        if progress {
            while matches!(self.chunks.get(self.first), Some(State::Arrived)) {
                self.first += 1;
            }
            self.progress = now;
            self.pause = FIRST_PAUSE;
            self.extended = None;
        }
    }

    /// the whole text has arrived
    pub(crate) fn is_finished(&self) -> bool {
        self.first == self.chunks.len()
    }

    /// the peer stopped confirming chunks
    pub(crate) fn has_failed(&self, now: Instant) -> bool {
        !self.is_finished() && now >= self.progress + GIVE_UP_AFTER
    }
}

const _: () = assert!(WINDOW <= u32::BITS as usize + 1);
