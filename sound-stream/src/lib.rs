//! Sound on its way from one device to another (Perry, ADR 0010), without the devices and
//! without the network.
//!
//! - [`Packer`] cuts recorded sound into [`Packet`]s and leaves out silence.
//! - [`Player`] makes even sound of packets that arrive unevenly, or not at all, from a device
//!   whose clock is a little faster or slower.
//!
//! Neither waits, and [`Player::play`] does not allocate, so that it can be called where the
//! system asks for sound.
//!
//! # Wire format
//!
//! One packet per datagram, integers in little endian:
//!
//! ```text
//! kind u8, reserved u8, stream u16, number u32, 240 frames of (left i16, right i16)
//! ```
//!
//! The kind is 0x01 for what a device plays, and 0x02 for its microphone, which has streams of
//! its own.
//!
//! The packets of a stream are numbered from 0 and are [`PACKET`] apart. After silence, or a
//! gap in the recording, there is a new stream, with the next number.

mod packer;
mod packet;
mod player;
mod resampler;

pub use packer::Packer;
pub use packet::{PACKET_BYTES, Packet, Source};
pub use player::{Player, Report};
pub use resampler::Resampler;

use std::time::Duration;

/// frames per second, of everything here
pub const RATE: u32 = 48_000;
/// frames in a packet
pub const FRAMES: usize = 240;
/// how long a packet is
pub const PACKET: Duration = Duration::from_millis(5);

/// left and right
pub type Frame = [i16; 2];
