//! encoding and decoding of frames, acknowledgements and the capability announcement

use input_event::{Event, KeyboardEvent, PointerEvent};
use lan_mouse_proto::Position;
use thiserror::Error;

/// upper bound for the size of an encoded frame
pub const MAX_FRAME_SIZE: usize = 1180;

// message types, far away from upstream's `EventType`
const FRAME: u8 = 0xF0;
const ACKNOWLEDGEMENT: u8 = 0xF1;
const ANNOUNCEMENT: u8 = 0xF2;

/// Oldest version of the frame format, which every peer that announces one understands.
const FIRST_VERSION: u8 = 1;
/// since this version, totals may contain the time of the scrolling
pub(crate) const VERSION_WITH_SCROLL_TIME: u8 = 2;
/// since this version, totals may contain the time of the movement
pub(crate) const VERSION_WITH_MOTION_TIME: u8 = 3;

/// datagram that tells the peer which frames are understood
pub const CAPABILITY: [u8; 2] = [ANNOUNCEMENT, VERSION_WITH_MOTION_TIME];

const HEADER_SIZE: usize = 1 + 3 * 4 + 2;
/// all totals change at once
const MAX_TOTALS_SIZE: usize = 1 + 4 * 8 + 2 * 4 + 2 * 4;
/// bits of the mask that say that the time of the scrolling or of the movement follows
const SCROLL_TIME: u8 = 1 << 6;
const MOTION_TIME: u8 = 1 << 7;

const FLAG_TOTALS: u8 = 1;
const FLAG_CONFIRM: u8 = 2;

// record kinds; 5 is reserved for scroll phases
const ENTER: u8 = 1;
const KEY: u8 = 2;
const MODIFIERS: u8 = 3;
const BUTTON: u8 = 4;
const LEAVE: u8 = 6;
const DRAG: u8 = 7;

/// Bound for every total. Not reachable by hand within one epoch, and the difference of
/// two wheel totals still fits an `i32`.
const LIMIT: i32 = 1_000_000_000;

/// a datagram of the input stream
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Message<'a> {
    /// to be passed to [`crate::Receiver::frame`]
    Frame(&'a [u8]),
    Acknowledgement(Acknowledgement),
    /// the peer understands frames up to this version, see [`crate::Sender::for_version`]
    Capability(u8),
}

impl<'a> Message<'a> {
    /// `None` if the datagram is not part of the input stream
    pub fn decode(datagram: &'a [u8]) -> Option<Self> {
        match *datagram.first()? {
            FRAME => Some(Self::Frame(datagram)),
            ACKNOWLEDGEMENT => {
                let mut data = Reader(&datagram[1..]);
                let ack = Acknowledgement {
                    epoch: data.u32().ok()?,
                    next: data.u32().ok()?,
                    sequence: data.u32().ok()?,
                };
                data.0.is_empty().then_some(Self::Acknowledgement(ack))
            }
            // newer versions are announced only by peers that still understand this one
            ANNOUNCEMENT if *datagram.get(1)? >= FIRST_VERSION => {
                Some(Self::Capability(datagram[1]))
            }
            _ => None,
        }
    }
}

/// Every discrete event of `epoch` before number `next` has arrived, and so has the frame
/// `sequence` with the totals in it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Acknowledgement {
    pub epoch: u32,
    pub next: u32,
    pub sequence: u32,
}

impl Acknowledgement {
    pub fn encode(self) -> [u8; 13] {
        let mut data = [0; 13];
        data[0] = ACKNOWLEDGEMENT;
        data[1..5].copy_from_slice(&self.epoch.to_be_bytes());
        data[5..9].copy_from_slice(&self.next.to_be_bytes());
        data[9..].copy_from_slice(&self.sequence.to_be_bytes());
        data
    }
}

/// the datagram is not a valid frame and was ignored
#[derive(Debug, Error, PartialEq)]
pub enum InvalidFrame {
    #[error("frame too long")]
    TooLong,
    #[error("frame truncated")]
    Truncated,
    #[error("malformed frame: {0}")]
    Malformed(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Discrete {
    Enter(Position),
    /// key, modifiers or button
    Input(Event),
    /// The pointer brings the files of this drag. `yours`: the receiver's own user holds them.
    Drag {
        drag: u64,
        yours: bool,
    },
    Leave,
    /// sent by a newer peer
    Unknown,
}

/// distances since the start of the epoch
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Totals {
    /// dx, dy, vertical scroll, horizontal scroll
    distance: [f64; 4],
    /// vertical, horizontal; 120 per wheel step
    wheel: [i32; 2],
    /// when `distance` was last scrolled, in ms of the sender's clock; 0 if unknown
    scroll_time: u32,
    /// the same for the last movement
    motion_time: u32,
}

impl Totals {
    /// Adds a movement or scroll event. `false` for all other events.
    pub(crate) fn add(&mut self, event: Event) -> bool {
        let before = self.distance;
        let mut distance = |i: usize, value: f64| {
            if let Some(total) = self.distance.get_mut(i) {
                let sum = *total + value;
                if sum.is_finite() {
                    *total = sum.clamp(-f64::from(LIMIT), f64::from(LIMIT));
                }
            }
        };
        match event {
            Event::Pointer(PointerEvent::Motion { time, dx, dy }) => {
                distance(0, dx);
                distance(1, dy);
                if self.distance != before {
                    self.motion_time = time;
                }
            }
            Event::Pointer(PointerEvent::Axis { time, axis, value }) => {
                distance(2 + usize::from(axis), value);
                if self.distance != before {
                    self.scroll_time = time;
                }
            }
            Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value }) => {
                if let Some(total) = self.wheel.get_mut(usize::from(axis)) {
                    *total = total.saturating_add(value).clamp(-LIMIT, LIMIT);
                }
            }
            _ => return false,
        }
        true
    }

    /// the events that lead from `self` to `to`
    pub(crate) fn movement_to(&self, to: &Totals, mut emit: impl FnMut(Event)) {
        let distance = |i: usize| to.distance[i] - self.distance[i];
        let (dx, dy) = (distance(0), distance(1));
        if dx != 0. || dy != 0. {
            emit(Event::Pointer(PointerEvent::Motion {
                time: to.motion_time,
                dx,
                dy,
            }));
        }
        for axis in 0..2u8 {
            let value = distance(2 + usize::from(axis));
            if value != 0. {
                emit(Event::Pointer(PointerEvent::Axis {
                    time: to.scroll_time,
                    axis,
                    value,
                }));
            }
            let value = to.wheel[usize::from(axis)] - self.wheel[usize::from(axis)];
            if value != 0 {
                emit(Event::Pointer(PointerEvent::AxisDiscrete120 {
                    axis,
                    value,
                }));
            }
        }
    }

    fn encode(&self, previous: &Totals, out: &mut Vec<u8>) {
        let mask_at = out.len();
        out.push(0);
        for (i, total) in self.distance.iter().enumerate() {
            if *total != previous.distance[i] {
                out[mask_at] |= 1 << i;
                out.extend(total.to_be_bytes());
            }
        }
        for (i, total) in self.wheel.iter().enumerate() {
            if *total != previous.wheel[i] {
                out[mask_at] |= 1 << (4 + i);
                out.extend(total.to_be_bytes());
            }
        }
        if self.scroll_time != previous.scroll_time {
            out[mask_at] |= SCROLL_TIME;
            out.extend(self.scroll_time.to_be_bytes());
        }
        if self.motion_time != previous.motion_time {
            out[mask_at] |= MOTION_TIME;
            out.extend(self.motion_time.to_be_bytes());
        }
    }

    fn decode(previous: &Totals, data: &mut Reader) -> Result<Self, InvalidFrame> {
        let mut totals = *previous;
        let mask = data.u8()?;
        for (i, total) in totals.distance.iter_mut().enumerate() {
            if mask & 1 << i != 0 {
                *total = f64::from_be_bytes(data.array()?);
                // not contained: NaN
                let limit = f64::from(LIMIT);
                if !(-limit..=limit).contains(total) {
                    return Err(InvalidFrame::Malformed("absurd distance"));
                }
            }
        }
        for (i, total) in totals.wheel.iter_mut().enumerate() {
            if mask & 1 << (4 + i) != 0 {
                *total = i32::from_be_bytes(data.array()?);
                if !(-LIMIT..=LIMIT).contains(total) {
                    return Err(InvalidFrame::Malformed("absurd wheel distance"));
                }
            }
        }
        if mask & SCROLL_TIME != 0 {
            totals.scroll_time = data.u32()?;
        }
        if mask & MOTION_TIME != 0 {
            totals.motion_time = data.u32()?;
        }
        Ok(totals)
    }
}

/// a discrete event and the totals at its moment
#[derive(Clone, Copy, Debug)]
pub(crate) struct Record {
    pub(crate) event: Discrete,
    pub(crate) totals: Totals,
}

impl Record {
    fn encode(&self, previous: &Totals, out: &mut Vec<u8>) {
        let mut payload = Vec::with_capacity(16);
        let kind = match self.event {
            Discrete::Enter(position) => {
                payload.push(position.into());
                ENTER
            }
            Discrete::Input(Event::Keyboard(KeyboardEvent::Key { time, key, state })) => {
                payload.extend(time.to_be_bytes());
                payload.extend(key.to_be_bytes());
                payload.push(state);
                KEY
            }
            Discrete::Input(Event::Keyboard(KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            })) => {
                for mask in [depressed, latched, locked, group] {
                    payload.extend(mask.to_be_bytes());
                }
                MODIFIERS
            }
            Discrete::Input(Event::Pointer(PointerEvent::Button {
                time,
                button,
                state,
            })) => {
                for value in [time, button, state] {
                    payload.extend(value.to_be_bytes());
                }
                BUTTON
            }
            Discrete::Drag { drag, yours } => {
                payload.extend(drag.to_be_bytes());
                payload.push(yours.into());
                DRAG
            }
            Discrete::Leave => LEAVE,
            // movement is part of the totals
            Discrete::Input(Event::Pointer(_)) | Discrete::Unknown => {
                unreachable!("not a discrete event")
            }
        };
        out.extend([kind, payload.len() as u8]);
        self.totals.encode(previous, out);
        out.extend(payload);
    }

    fn decode(previous: &Totals, data: &mut Reader) -> Result<Self, InvalidFrame> {
        let (kind, length) = (data.u8()?, data.u8()?);
        let totals = Totals::decode(previous, data)?;
        let mut payload = Reader(data.take(length.into())?);
        let event = match kind {
            ENTER => Discrete::Enter(
                Position::try_from(payload.u8()?)
                    .map_err(|_| InvalidFrame::Malformed("unknown position"))?,
            ),
            KEY => Discrete::Input(Event::Keyboard(KeyboardEvent::Key {
                time: payload.u32()?,
                key: payload.u32()?,
                state: payload.u8()?,
            })),
            MODIFIERS => Discrete::Input(Event::Keyboard(KeyboardEvent::Modifiers {
                depressed: payload.u32()?,
                latched: payload.u32()?,
                locked: payload.u32()?,
                group: payload.u32()?,
            })),
            BUTTON => Discrete::Input(Event::Pointer(PointerEvent::Button {
                time: payload.u32()?,
                button: payload.u32()?,
                state: payload.u32()?,
            })),
            DRAG => Discrete::Drag {
                drag: u64::from_be_bytes(payload.array()?),
                yours: match payload.u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(InvalidFrame::Malformed("unknown holder")),
                },
            },
            LEAVE => Discrete::Leave,
            _ => {
                payload = Reader(&[]);
                Discrete::Unknown
            }
        };
        if !payload.0.is_empty() {
            return Err(InvalidFrame::Malformed("wrong record length"));
        }
        Ok(Self { event, totals })
    }
}

#[derive(Debug)]
pub(crate) struct Frame {
    pub(crate) epoch: u32,
    pub(crate) sequence: u32,
    /// number of the first record
    pub(crate) first: u32,
    pub(crate) records: Vec<Record>,
    /// the current totals
    pub(crate) totals: Option<Totals>,
    /// the peer wants an acknowledgement even if there are no records
    pub(crate) confirm: bool,
}

impl Frame {
    /// Encodes as many of the `records` as fit, and `totals` if all of them do.
    /// Returns how many that were.
    pub(crate) fn encode<'a>(
        epoch: u32,
        sequence: u32,
        first: u32,
        records: impl ExactSizeIterator<Item = &'a Record>,
        totals: &Totals,
        confirm: bool,
    ) -> (Vec<u8>, u8) {
        let mut out = Vec::with_capacity(128);
        out.push(FRAME);
        for number in [epoch, sequence, first] {
            out.extend(number.to_be_bytes());
        }
        let count_at = out.len();
        out.extend([0, 0]);

        let available = records.len();
        let mut previous = Totals::default();
        let mut count = 0;
        for record in records {
            let end = out.len();
            record.encode(&previous, &mut out);
            if out.len() + MAX_TOTALS_SIZE > MAX_FRAME_SIZE || count == u8::MAX {
                out.truncate(end);
                break;
            }
            previous = record.totals;
            count += 1;
        }
        out[count_at] = count;
        if confirm {
            out[count_at + 1] |= FLAG_CONFIRM;
        }
        if usize::from(count) == available {
            out[count_at + 1] |= FLAG_TOTALS;
            totals.encode(&previous, &mut out);
        }
        (out, count)
    }

    pub(crate) fn decode(data: &[u8]) -> Result<Self, InvalidFrame> {
        if data.len() > MAX_FRAME_SIZE {
            return Err(InvalidFrame::TooLong);
        }
        if data.len() < HEADER_SIZE {
            return Err(InvalidFrame::Truncated);
        }
        let mut data = Reader(data);
        if data.u8()? != FRAME {
            return Err(InvalidFrame::Malformed("not a frame"));
        }
        let (epoch, sequence, first) = (data.u32()?, data.u32()?, data.u32()?);
        let (count, flags) = (data.u8()?, data.u8()?);
        if flags & !(FLAG_TOTALS | FLAG_CONFIRM) != 0 {
            return Err(InvalidFrame::Malformed("unknown flags"));
        }
        if first.checked_add(count.into()).is_none() {
            return Err(InvalidFrame::Malformed("absurd event number"));
        }
        let mut records = Vec::with_capacity(count.into());
        let mut previous = Totals::default();
        for i in 0..count {
            let record = Record::decode(&previous, &mut data)?;
            // an epoch starts with Enter and ends with Leave
            let starts = first == 0 && i == 0;
            if starts != matches!(record.event, Discrete::Enter(_)) {
                return Err(InvalidFrame::Malformed("misplaced enter"));
            }
            if matches!(record.event, Discrete::Leave) && i + 1 != count {
                return Err(InvalidFrame::Malformed("misplaced leave"));
            }
            previous = record.totals;
            records.push(record);
        }
        let totals = match flags & FLAG_TOTALS != 0 {
            true => Some(Totals::decode(&previous, &mut data)?),
            false => None,
        };
        if !data.0.is_empty() {
            return Err(InvalidFrame::Malformed("trailing data"));
        }
        Ok(Self {
            epoch,
            sequence,
            first,
            records,
            totals,
            confirm: flags & FLAG_CONFIRM != 0,
        })
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], InvalidFrame> {
        if length > self.0.len() {
            return Err(InvalidFrame::Truncated);
        }
        let (taken, rest) = self.0.split_at(length);
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], InvalidFrame> {
        Ok(self.take(N)?.try_into().expect("length"))
    }

    fn u8(&mut self) -> Result<u8, InvalidFrame> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32, InvalidFrame> {
        Ok(u32::from_be_bytes(self.array()?))
    }
}
