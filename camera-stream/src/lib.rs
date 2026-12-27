//! The picture of a camera on its way from one device to another (Perry, ADR 0012), without the
//! devices and without the network.
//!
//! - [`local`] is what the virtual camera (the crate `perry-camera`, which Windows loads into a
//!   service of its own) and Perry say to each other on the same PC.

pub mod local;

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
