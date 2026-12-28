mod capture;
pub mod capture_test;
pub mod client;
mod clipboard;
#[cfg(windows)]
mod close_request;
pub mod config;
mod connect;
mod crypto;
mod device_names;
mod dns;
mod emulation;
pub mod emulation_test;
mod files;
mod helpers;
mod listen;
#[cfg(windows)]
pub mod logging;
mod redial;
mod search;
pub mod service;
mod settings_sync;
mod shared_layout;
