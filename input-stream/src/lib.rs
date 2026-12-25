//! Input events over a datagram connection that loses packets (Perry, ADR 0003).
//!
//! Pure state machines: no sockets, no timers, the caller passes the time in.
//!
//! - Every time control enters a machine, a new numbered *epoch* starts ([`Sender::begin`]).
//! - *Discrete* events (enter, keys, modifiers, buttons, leave) are numbered. A frame
//!   carries all of them that are not acknowledged yet, oldest first, and the
//!   [`Receiver`] applies each exactly once and in order.
//! - Movement and scrolling are running *totals* since the start of the epoch. The
//!   receiver applies the difference to what it has applied already, so the next frame
//!   makes up for a lost one. Each discrete event carries the totals at its moment: a
//!   click lands where the pointer was.
//! - With the totals go the times of the last scrolling and the last movement on the sender's
//!   clock, so that the receiver can play them out at the pace they happened, however unevenly
//!   the frames arrive.
//! - Totals are not acknowledged as long as the pointer moves: the next frame is on its
//!   way anyway. Only a repetition, sent when nothing new followed, asks for it.
//! - [`Receiver::close`] hands control back. The peer is told so repeatedly until it ends
//!   the epoch.
//!
//! # Wire format
//!
//! All integers and floats are big endian.
//!
//! ```text
//! frame           0xF0, epoch u32, sequence u32, first u32, count u8, flags u8,
//!                 count * record, [totals]
//!                 flags bit 0: totals follow
//!                       bit 1: acknowledge this frame even without records
//! record          kind u8, length u8, totals, length * payload byte
//! totals          mask u8, then the totals whose bit is set:
//!                 dx f64, dy f64, scroll f64 * 2, wheel i32 * 2,
//!                 bit 6 (since version 2): scroll time u32,
//!                 bit 7 (since version 3): movement time u32
//! acknowledgement 0xF1, epoch u32, next u32, sequence u32
//! capability      0xF2, version u8
//! ```
//!
//! Records, by kind:
//!
//! ```text
//! 1 enter         position u8
//! 2 key           time u32, key u32, state u8
//! 3 modifiers     depressed u32, latched u32, locked u32, group u32
//! 4 button        time u32, button u32, state u32
//! 6 leave         nothing
//! 7 drag          drag u64, yours u8; the pointer brings dragged files (ADR 0008), second in its
//!                 epoch. yours is 1 if the receiver's own user holds the button, otherwise 0
//! ```
//!
//! `sequence` numbers the frames of an epoch, `first` is the number of the first record.
//! Totals that are left out equal those of the record before (zero for the first one).
//! The totals at the end are the current ones and only sent if the frame contains every
//! pending record. Every frame with records is acknowledged, others only if flag bit 1 is
//! set, as it is in every repetition. `next` is the number of the first record that has not
//! arrived yet, `sequence` that of the frame being answered. Records of
//! unknown kinds are skipped and acknowledged: `drag` needs no version of its own, its meaning is
//! announced elsewhere.
//!
//! The times are in milliseconds of any clock of the sender and wrap around. They belong to the
//! last change of the scroll totals and of dx and dy, 0 means that it is not known. All bits of
//! the mask are taken: what comes next needs a record kind or a flag.
//!
//! # Versions
//!
//! A peer announces the highest version it understands, and that includes all before. Versions
//! reject frames with a time they do not know. So the scroll time is only sent to peers that
//! announced version 2, and the movement time to those that announced version 3
//! ([`Sender::for_version`]); otherwise the frames are those of the older version.

mod receiver;
mod sender;
mod wire;

pub use receiver::{Received, Receiver, StreamEvent};
pub use sender::Sender;
pub use wire::{Acknowledgement, CAPABILITY, InvalidFrame, MAX_FRAME_SIZE, Message};

/// Size of the buffer datagrams should be received into: a longer datagram would be an
/// error on a DTLS connection, so this leaves room for future messages.
pub const RECEIVE_BUFFER_SIZE: usize = 2048;
