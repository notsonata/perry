//! Clipboard text over a datagram connection that loses packets (Perry, ADR 0004).
//!
//! - [`Exchange`] decides what is sent to whom and what is written to the clipboard, and
//!   runs the transfers. Pure: no sockets, no timers, no clipboard.
//! - [`Watcher`] follows the clipboard on a thread of its own, because reading and writing
//!   it can block: other programs hold it, or macOS asks the user.
//! - [`system`] is the clipboard of this computer, where it is supported.
//!
//! Clipboard content must never be logged; the types that carry it have no `Debug`.
//!
//! # Wire format
//!
//! All integers are big endian.
//!
//! ```text
//! chunk           0xF8, transfer u32, total u32, age u32, index u16, data
//! acknowledgement 0xF9, transfer u32, next u16, mask u32
//! announcement    0xFA, version u8, flags u8       (bit 0: texts are welcome, bit 1: clearings)
//! ```
//!
//! A text is UTF-8 with LF line endings and `total` bytes long. Chunk `index` holds the
//! bytes from `index` * 1100, 1100 of them except in the last one. `age` is how many
//! milliseconds ago the text was copied: if both sides have copied something, the later
//! copy wins, without comparing clocks. A transfer with a higher number replaces the one
//! before. In an acknowledgement, all chunks before `next` have arrived, and bit `i` of
//! `mask` stands for chunk `next` + 1 + `i`.
//!
//! A chunk with `total` 0 and no data is a clearing: the clipboard of this computer became
//! empty, and the peer is asked to empty its own if it still holds the text that came from
//! here. `age` says how long ago that was. It is sent and acknowledged like a text of one
//! chunk, and only to peers that announced bit 1: the previous build drops chunks of 0
//! bytes as invalid, without ending the connection.

mod exchange;
mod receiver;
mod sender;
mod system;
mod text;
mod watcher;
mod wire;

pub use exchange::{ConnectionId, Exchange, Outcome};
pub use system::{Access, ReadText, SystemClipboard, WriteError, system};
pub use watcher::{Event, Watcher};
pub use wire::{Announcement, MAX_DATAGRAM_SIZE, MAX_TEXT_SIZE};
