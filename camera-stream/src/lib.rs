//! The picture of a camera on its way from one device to another (Perry, ADR 0013), without the
//! devices and without the network.
//!
//! - [`Picture`] is what is sent, [`Order`] puts pictures that arrive unevenly into order, and
//!   [`Pace`] leaves some out when the network does not keep up.
//! - [`local`] is what the virtual camera (the crate `perry-camera`, which Windows loads into a
//!   service of its own) and Perry say to each other on the same PC.
//!
//! # Between two devices
//!
//! One QUIC stream in one direction for each picture, integers in little endian:
//!
//! ```text
//! kind u8 = 0x01, flags u8 (1: whole), width u16, height u16, reserved u16, number u32,
//! H.264 with start codes (Annex B), until the end of the stream
//! ```
//!
//! A picture that is not whole only holds what is new since the one before, by number. The
//! numbers of a connection go on when the camera is turned off and on.

pub mod local;
mod pace;
mod picture;

pub use pace::Pace;
pub use picture::{Encoded, HEADER, MOST_BYTES, Order, Picture};

/// Width and height of a picture. Both are even.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    /// what programs can choose from; the first one is the default
    pub const ALL: [Self; 2] = [Self::new(1280, 720), Self::new(1920, 1080)];

    const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// if it is one of [`Self::ALL`]
    pub fn find(width: u32, height: u32) -> Option<Self> {
        let size = Self { width, height };
        Self::ALL.contains(&size).then_some(size)
    }

    /// The bytes of a picture as NV12 without gaps: a brightness for each pixel, then the two
    /// colours for each four of them.
    pub const fn nv12_bytes(self) -> usize {
        self.width as usize * self.height as usize * 3 / 2
    }
}

/// pictures per second
pub const RATE: u32 = 30;
