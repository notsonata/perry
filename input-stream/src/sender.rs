use crate::wire::{
    Acknowledgement, Discrete, Frame, Record, Totals, VERSION_WITH_MOTION_TIME,
    VERSION_WITH_SCROLL_TIME,
};
use input_event::{Event, PointerEvent};
use lan_mouse_proto::Position;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// pause before the first repetition; doubled for each further one
const FIRST_PAUSE: Duration = Duration::from_millis(20);
const LONGEST_PAUSE: Duration = Duration::from_millis(100);
/// How long to wait for progress. The connection's ping notices a dead peer earlier.
const GIVE_UP_AFTER: Duration = Duration::from_secs(5);
/// unacknowledged discrete events that are kept; far more than fit the time above
const MAX_PENDING: usize = 4096;

/// The sending side of one epoch, i.e. of one visit of the pointer to the peer.
///
/// Call [`Self::frame`] after adding events, after an acknowledgement, and when
/// [`Self::next_deadline`] has passed.
#[derive(Debug)]
pub struct Sender {
    epoch: u32,
    /// number of the next frame
    sequence: u32,
    /// number of the first pending event
    first: u32,
    pending: VecDeque<Record>,
    /// number after the last event that was part of a frame
    sent_until: u32,
    totals: Totals,
    /// the totals have changed since they were last confirmed
    totals_pending: bool,
    /// number of the first frame that contained the current totals
    totals_sent: Option<u32>,
    /// there is something new to send
    dirty: bool,
    last_sent: Option<Instant>,
    pause: Duration,
    /// since when a confirmation has been outstanding without any progress
    waiting_since: Option<Instant>,
    left: bool,
    failed: bool,
    /// the highest version the peer understands, as far as known
    version: u8,
}

impl Sender {
    /// Control enters the peer at `position`. Each epoch on a connection needs a higher
    /// number than those before. Input can be added right away.
    pub fn begin(epoch: u32, position: Position) -> Self {
        let mut sender = Self {
            epoch,
            sequence: 0,
            first: 0,
            pending: VecDeque::new(),
            sent_until: 0,
            totals: Totals::default(),
            totals_pending: false,
            totals_sent: None,
            dirty: false,
            last_sent: None,
            pause: FIRST_PAUSE,
            waiting_since: None,
            left: false,
            failed: false,
            version: 1,
        };
        sender.discrete(Discrete::Enter(position));
        sender
    }

    /// The version the peer announced ([`crate::Message::Capability`]). Without it, only what
    /// the first version understands is sent: it rejects frames with anything else.
    pub fn for_version(mut self, version: u8) -> Self {
        self.version = version;
        self
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Adds an input event. Ignored after [`Self::leave`].
    pub fn push(&mut self, mut event: Event) {
        if self.left || self.failed {
            return;
        }
        match &mut event {
            Event::Pointer(PointerEvent::Axis { time, .. })
                if self.version < VERSION_WITH_SCROLL_TIME =>
            {
                *time = 0
            }
            Event::Pointer(PointerEvent::Motion { time, .. })
                if self.version < VERSION_WITH_MOTION_TIME =>
            {
                *time = 0
            }
            _ => {}
        }
        let before = self.totals;
        if !self.totals.add(event) {
            self.discrete(Discrete::Input(event));
        } else if self.totals != before {
            self.totals_pending = true;
            self.totals_sent = None;
            if self.pending.is_empty() {
                // nothing was asked about these totals yet
                self.waiting_since = None;
            }
            self.pause = FIRST_PAUSE;
            self.dirty = true;
        }
    }

    /// The pointer brings the files of this drag. To be called right after [`Self::begin`], and
    /// only for peers that can do something with it; others skip it. `yours`: the peer's own user
    /// holds the button.
    pub fn drag(&mut self, drag: u64, yours: bool) {
        if !self.left && !self.failed {
            self.discrete(Discrete::Drag { drag, yours });
        }
    }

    /// Control leaves the peer: the last event of this epoch.
    pub fn leave(&mut self) {
        if !self.left && !self.failed {
            self.discrete(Discrete::Leave);
        }
        self.left = true;
    }

    fn discrete(&mut self, event: Discrete) {
        let numbers_left = u32::MAX - self.first;
        if self.pending.len() >= MAX_PENDING.min(numbers_left as usize) {
            self.fail();
            return;
        }
        self.pending.push_back(Record {
            event,
            totals: self.totals,
        });
        self.pause = FIRST_PAUSE;
        self.dirty = true;
    }

    fn fail(&mut self) {
        self.failed = true;
        self.pending.clear();
    }

    /// The frame to send now, if any: something is new, or a repetition is due.
    pub fn frame(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.failed {
            return None;
        }
        let repetition = !self.dirty;
        if repetition && self.next_deadline()? > now {
            return None;
        }
        // new totals alone are not confirmed, see below
        if repetition || !self.pending.is_empty() {
            let since = *self.waiting_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= GIVE_UP_AFTER {
                self.fail();
                return None;
            }
        }
        if repetition {
            self.pause = (self.pause * 2).min(LONGEST_PAUSE);
        }
        let (frame, count) = Frame::encode(
            self.epoch,
            self.sequence,
            self.first,
            self.pending.iter(),
            &self.totals,
            // Moving on confirms itself. When it stops, the first repetition asks.
            repetition,
        );
        if usize::from(count) == self.pending.len() {
            self.totals_sent.get_or_insert(self.sequence);
        }
        self.sequence = self.sequence.wrapping_add(1);
        self.sent_until = self.sent_until.max(self.first + u32::from(count));
        self.dirty = false;
        self.last_sent = Some(now);
        Some(frame)
    }

    /// when [`Self::frame`] has to be called next if nothing happens until then
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.failed || (self.pending.is_empty() && !self.totals_pending) {
            return None;
        }
        Some(self.last_sent? + self.pause)
    }

    /// The peer confirmed events or totals. Returns whether it thereby accepted the epoch,
    /// i.e. `true` at most once.
    pub fn acknowledged(&mut self, ack: Acknowledgement) -> bool {
        // also refuses confirmations of events that were never sent
        if self.failed
            || ack.epoch != self.epoch
            || ack.next > self.sent_until
            || ack.sequence >= self.sequence
        {
            return false;
        }
        if self.totals_sent.is_some_and(|sent| ack.sequence >= sent) {
            self.totals_pending = false;
            if self.pending.is_empty() {
                self.waiting_since = None;
            }
        }
        if ack.next <= self.first {
            return false;
        }
        let accepted = self.first == 0;
        let confirmed = (ack.next - self.first) as usize;
        self.pending.drain(..confirmed);
        self.first = ack.next;
        self.waiting_since = None;
        self.pause = FIRST_PAUSE;
        if !self.pending.is_empty() {
            // the window moved on if not everything fit
            self.dirty |= self.sent_until < self.first + self.pending.len() as u32;
        }
        accepted
    }

    /// whether the peer has confirmed the start of this epoch
    pub fn is_accepted(&self) -> bool {
        self.first > 0
    }

    /// whether [`Self::leave`] was called
    pub fn has_left(&self) -> bool {
        self.left
    }

    /// the peer stopped confirming events; nothing is sent any more
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    /// the epoch has ended and nothing is left to be sent
    pub fn is_finished(&self) -> bool {
        self.left && (self.failed || self.pending.is_empty())
    }
}
