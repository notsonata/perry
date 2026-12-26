//! Authenticated QUIC connections between two allowed devices (Perry, ADR 0007).
//!
//! An [`Endpoint`] is one UDP socket that both accepts connections and opens them. It uses
//! the certificate the input connection uses ([`Identity`]), and peers are known by its
//! [`Fingerprint`]. Nothing here knows what the connections are used for.
//!
//! # Who is let in
//!
//! TLS 1.3 only, and both sides show a certificate. It is accepted if its fingerprint is
//! allowed at that moment and the peer proves in the handshake that it has the key. Names,
//! dates and issuers mean nothing in these self-signed certificates and are not looked at.
//! A dialled device must also be the one that was asked for. Sessions are never resumed,
//! as a resumed one would skip these checks. [`Endpoint::set_allowed`] closes the
//! connections of devices that are no longer on the list.
//!
//! # One connection per pair
//!
//! Both devices may dial at the same time, and end up with the same connection. The one
//! with the lower fingerprint decides which. After the handshake, each side opens one
//! stream in one direction, before any other:
//!
//! ```text
//! higher fingerprint -> lower    epoch u64, big endian
//! lower fingerprint -> higher    1 u8                      (this connection is the one)
//! ```
//!
//! `epoch` is a random number that the device replaces whenever it lost a connection to the
//! other one, and when it starts. If the deciding device already has a connection, the same
//! epoch means that both dialled at once, and the new connection is closed with
//! [`code::DUPLICATE`]. Another epoch means that the other device does not have the old
//! connection any more, which then makes way for the new one.
//!
//! The version of all this is in the ALPN name, `perry-link/1`.

mod endpoint;
mod identity;
mod registry;
mod socket;
mod steady;
mod tls;

pub use endpoint::{Config, Connection, Endpoint, Error};
pub use identity::{Fingerprint, Identity, IdentityError, InvalidFingerprint};
pub use quinn;
pub use socket::Traffic;

/// with which codes connections are closed
pub mod code {
    /// by the user of this crate, or because the program ends
    pub const CLOSED: u32 = 0;
    /// there is another connection between the two
    pub const DUPLICATE: u32 = 1;
    /// the peer opened a new connection because it lost this one
    pub const REPLACED: u32 = 2;
    /// the device is not allowed (any more)
    pub const NOT_ALLOWED: u32 = 3;
    /// the peer did not follow the protocol
    pub const PROTOCOL: u32 = 4;
    /// the peer's program does not take new connections fast enough
    pub const BUSY: u32 = 5;
}
