//! A USB microphone without hardware. The system sees it through a driver that speaks USB/IP:
//! the driver connects to [`accept`], and [`serve`] answers what it asks the device.
//!
//! It is a USB Audio Class 1.0 microphone, for which every system brings a driver. Nothing in
//! here depends on a system, and everything that is read from the connection is checked.
//!
//! USB/IP: <https://docs.kernel.org/usb/usbip_protocol.html>

mod descriptors;
mod device;
mod pace;
mod server;
mod wire;

pub use descriptors::{MANUFACTURER, PRODUCT, PRODUCT_ID, SERIAL, VENDOR_ID};
pub use server::{Clock, Fill, Microphone, Playing, accept, serve};
pub use wire::BUS_ID;

/// frames per second
pub const RATE: u32 = 48_000;
/// frames in what the device sends every millisecond
const FRAMES: usize = RATE as usize / 1000;
/// two channels of 16 bits
const FRAME_BYTES: usize = 4;
/// what the device sends every millisecond
const PACKET: usize = FRAMES * FRAME_BYTES;
