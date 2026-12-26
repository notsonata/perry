//! Files and folders for another device, over a connection of `peer-link` (Perry, ADR 0007).
//!
//! Made for dragging: an *offer* goes out as soon as the pointer gets to the other screen,
//! costs nothing and shows what is coming. Only after it was dropped, the receiver *pulls*
//! the contents it wants, file by file.
//!
//! - [`Session`] is one connection, on which both sides can make offers.
//! - [`OutgoingOffer`] is the side that has the files. It answers pulls on its own.
//! - [`IncomingOffer`] is the other one. It can read the files in order
//!   ([`IncomingOffer::open`]), for programs that take them piece by piece, write one item
//!   to a given path ([`IncomingOffer::save_item`]), or all into a folder
//!   ([`IncomingOffer::save_into`]).
//!
//! Nothing that arrives is ever opened or run. File names are only logged at `debug`.
//!
//! # Wire format
//!
//! All integers are big endian. Every offer and every pull is a stream in both directions,
//! whose first byte says which.
//!
//! ```text
//! offer stream, opened by the side that has the files
//!   ->  1 u8, id u64
//!   ->  any number of
//!         1 u8, length u32, entries       (up to 256 KiB)
//!         2 u8                            all items have been listed
//!         3 u8, left out u32              all entries have been listed
//!   <-  1 u8                              dropped
//!   <-  2 u8                              done
//!
//! entry       flags u8 (1: folder, 2: executable), parent u32, size u64, modified u64,
//!             length u16, name (UTF-8)
//!
//! offer stream of files that were copied and not dragged
//!   ->  4 u8, id u64, age u64             (in milliseconds; the rest as above)
//!
//! message stream, for the program that uses this crate
//!   ->  3 u8, anything up to 128 MiB, and the end of the stream
//!
//! pull stream, opened by the other side
//!   ->  2 u8, id of the offer u64, index of the entry u32
//!   <-  the contents, and the end of the stream
//!   ->  0 u8                              received
//! ```
//!
//! An entry is known by its position among all entries, from 0. `parent` is the index of
//! its folder plus 1, or 0 for an *item*, which is what the user has chosen. Items come
//! first, so that they can be shown while folders are still being read. `modified` is in
//! milliseconds since 1970.
//!
//! The offer stream stays open as long as the offer. Either side ends the offer by
//! resetting it, which also ends its pulls. The sender ends it after a while if nothing is
//! dropped or, later, if nothing is pulled any more.
//!
//! A pull is answered only for a file of that offer, by index, after it was dropped, and
//! only once unless the first attempt failed or the files were copied. The contents are exactly as long as
//! announced. If the file was changed meanwhile or cannot be read, the stream is reset
//! instead of ended, so a file is only complete if the end of the stream arrives. The codes
//! are in `wire.rs`.
//!
//! # What is not trusted
//!
//! The peer is an allowed device, but maybe not in good hands. Names are cleaned and made
//! unique ([`Entry::name`]), numbers are limited, and the sender's word is not taken for
//! anything. Somebody may also change the folder that is written to meanwhile, see
//! `staging.rs`. And the receiver never gets anything but the files that were offered,
//! also if one is replaced by a link, see `source.rs`.

mod manifest;
mod names;
mod offer;
mod pace;
mod receiver;
mod sender;
mod session;
mod source;
mod staging;
mod system;
mod wire;

pub use manifest::{Entry, Summary};
pub use names::clean as clean_name;
pub use offer::{End, Error};
pub use pace::{Amount, Progress, ProgressWatch, RateLimit};
pub use receiver::{BlockingReader, EntryReader, IncomingOffer, Saved, SavedItem};
pub use sender::{OfferOptions, OutgoingOffer};
pub use session::{MAX_MESSAGE, Message, Session};
pub use source::{LeftOut, Reason};
pub use staging::clean_up;
pub use system::free_space;

/// All that is locked stays consistent after every single change, so a panic elsewhere does
/// not matter.
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
