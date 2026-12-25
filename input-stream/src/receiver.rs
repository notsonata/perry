use crate::wire::{Acknowledgement, Discrete, Frame, InvalidFrame, Totals};
use input_event::Event;
use lan_mouse_proto::Position;
use std::time::{Duration, Instant};

/// minimum time between two leave messages for a closed epoch
const LEAVE_INTERVAL: Duration = Duration::from_millis(50);
/// Pauses between leave messages double up to this one while the peer sends nothing ...
const LONGEST_LEAVE_INTERVAL: Duration = Duration::from_millis(250);
/// ... and end after this time. Its next frame is still answered with one.
const LEAVE_GIVE_UP_AFTER: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug)]
pub enum StreamEvent {
    /// the peer took control, entering at this position
    Enter(Position),
    /// The pointer brings the files of this drag. A well-behaved peer sends it right after
    /// `Enter`; that is not checked here. `yours`: the button is held on this side, so its
    /// release will not come from the peer.
    Drag {
        drag: u64,
        yours: bool,
    },
    Input(Event),
    /// The peer gave up control. Also reported if that message was lost and the peer
    /// enters again.
    Leave,
}

/// what to do because of a frame
#[derive(Debug, Default)]
pub struct Received {
    /// to be applied in this order
    pub events: Vec<StreamEvent>,
    /// to be sent back
    pub acknowledgement: Option<Acknowledgement>,
    /// The peer still sends input for this epoch although [`Receiver::close`] was called:
    /// it has to be told again to leave.
    pub repeat_leave: Option<u32>,
}

/// The receiving side of all epochs of one connection.
#[derive(Debug, Default)]
pub struct Receiver {
    current: Option<Epoch>,
}

#[derive(Debug)]
struct Epoch {
    number: u32,
    /// sequence number of the newest frame
    sequence: u32,
    /// number of the next discrete event
    next: u32,
    applied: Totals,
    state: State,
}

#[derive(Clone, Copy, Debug)]
enum State {
    Open,
    /// closed on this side
    Closed {
        since: Instant,
        /// when the peer was last told so
        told: Instant,
        /// until it is told again without having sent anything
        pause: Duration,
    },
    /// closed by the peer
    Left,
}

/// whether epoch or frame `a` comes after `b`, also across the wrap-around
fn newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

impl Receiver {
    /// Takes a datagram that [`crate::Message::decode`] identified as a frame.
    pub fn frame(&mut self, data: &[u8], now: Instant) -> Result<Received, InvalidFrame> {
        let frame = Frame::decode(data)?;
        let mut received = Received::default();
        let end = frame.first + frame.records.len() as u32;

        match &self.current {
            Some(epoch) if epoch.number == frame.epoch => {
                if !newer(frame.sequence, epoch.sequence) {
                    // Duplicated or overtaken. Whatever it contains has been applied or
                    // will be sent again.
                    return Ok(received);
                }
            }
            Some(epoch) if !newer(frame.epoch, epoch.number) => {
                // Superseded. Confirmed so that the peer stops repeating it.
                if frame.confirm || !frame.records.is_empty() {
                    received.acknowledgement = Some(Acknowledgement {
                        epoch: frame.epoch,
                        next: end,
                        sequence: frame.sequence,
                    });
                }
                return Ok(received);
            }
            _ => {
                // `decode` made sure that the first event is Enter
                if frame.first != 0 || frame.records.is_empty() {
                    return Err(InvalidFrame::Malformed("epoch without start"));
                }
                let previous = self.current.replace(Epoch {
                    number: frame.epoch,
                    sequence: frame.sequence,
                    next: 0,
                    applied: Totals::default(),
                    state: State::Open,
                });
                if previous.is_some_and(|epoch| matches!(epoch.state, State::Open)) {
                    received.events.push(StreamEvent::Leave);
                }
            }
        }

        let epoch = self.current.as_mut().expect("current epoch");
        if frame.first > epoch.next {
            // the peer only drops events that were confirmed
            return Err(InvalidFrame::Malformed("missing events"));
        }
        epoch.sequence = frame.sequence;

        let known = (epoch.next - frame.first) as usize;
        for record in frame.records.iter().skip(known) {
            epoch.next += 1;
            epoch.advance(&record.totals, &mut received.events);
            match (epoch.state, record.event) {
                (State::Left, _) | (_, Discrete::Unknown) => {}
                // reported for a closed epoch too: the peer is done with it
                (_, Discrete::Leave) => {
                    received.events.push(StreamEvent::Leave);
                    epoch.state = State::Left;
                }
                (State::Closed { .. }, _) => {}
                (State::Open, Discrete::Enter(position)) => {
                    received.events.push(StreamEvent::Enter(position))
                }
                (State::Open, Discrete::Drag { drag, yours }) => {
                    received.events.push(StreamEvent::Drag { drag, yours })
                }
                (State::Open, Discrete::Input(event)) => {
                    received.events.push(StreamEvent::Input(event))
                }
            }
        }
        if let Some(totals) = frame.totals.filter(|_| epoch.next == end) {
            epoch.advance(&totals, &mut received.events);
        }
        if frame.confirm || !frame.records.is_empty() {
            received.acknowledgement = Some(Acknowledgement {
                epoch: epoch.number,
                next: epoch.next,
                sequence: frame.sequence,
            });
        }
        if let State::Closed { told, .. } = &mut epoch.state {
            if now.saturating_duration_since(*told) >= LEAVE_INTERVAL {
                *told = now;
                received.repeat_leave = Some(epoch.number);
            }
        }
        Ok(received)
    }

    /// Control is handed back: what still arrives for the current epoch is not applied.
    /// Returns the number of the epoch, to be sent to the peer with the leave message.
    pub fn close(&mut self, now: Instant) -> Option<u32> {
        let epoch = self.current.as_mut()?;
        if !matches!(epoch.state, State::Left) {
            epoch.state = State::Closed {
                since: now,
                told: now,
                pause: LEAVE_INTERVAL,
            };
        }
        Some(epoch.number)
    }

    /// Whether the peer uses the stream: an epoch has started, even if it is over.
    pub fn has_started(&self) -> bool {
        self.current.is_some()
    }

    /// When [`Self::repeat_leave`] has to be called next. `None` unless the peer was told to
    /// leave and has not done so yet.
    pub fn next_deadline(&self) -> Option<Instant> {
        match self.current.as_ref()?.state {
            State::Closed { since, told, pause } => {
                Some(told + pause).filter(|&at| at < since + LEAVE_GIVE_UP_AFTER)
            }
            State::Open | State::Left => None,
        }
    }

    /// The epoch the peer has to be told again to leave, if that is due: the message may
    /// have been lost, and a peer that is idle sends no frame that would show it.
    pub fn repeat_leave(&mut self, now: Instant) -> Option<u32> {
        if self.next_deadline()? > now {
            return None;
        }
        let epoch = self.current.as_mut()?;
        if let State::Closed { told, pause, .. } = &mut epoch.state {
            *told = now;
            *pause = (*pause * 2).min(LONGEST_LEAVE_INTERVAL);
        }
        Some(epoch.number)
    }
}

impl Epoch {
    fn advance(&mut self, totals: &Totals, events: &mut Vec<StreamEvent>) {
        if matches!(self.state, State::Open) {
            self.applied
                .movement_to(totals, |e| events.push(StreamEvent::Input(e)));
            self.applied = *totals;
        }
    }
}
