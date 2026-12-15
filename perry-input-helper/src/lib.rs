//! Lets the daemon's input reach UAC prompts and elevated windows on Windows.
//!
//! The library is the daemon's side ([`send`] on Windows) plus the platform-neutral logic of
//! both sides, so that it is unit tested on any platform. The binary is the LocalSystem
//! service, its per-session agent and the installer. See
//! `docs/decisions/0002-windows-input-helper.md`.

pub mod client;
pub mod lock_gate;
pub mod protocol;
pub mod routing;
pub mod session;
#[cfg(windows)]
pub mod win;

#[cfg(windows)]
pub use win::transport::{diverted, send};
