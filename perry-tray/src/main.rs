//! `perry`: menu bar (macOS) / notification area (Windows) app that drives an
//! unmodified `lan-mouse daemon` over `lan-mouse-ipc`.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(target_os = "macos", windows))]
mod app;
#[cfg(any(target_os = "macos", windows))]
mod autostart;
#[cfg(any(target_os = "macos", windows))]
mod child;
#[cfg(any(target_os = "macos", windows))]
mod cover;
#[cfg(any(target_os = "macos", windows))]
mod drag;
#[cfg(any(target_os = "macos", windows))]
mod files;
#[cfg(any(target_os = "macos", windows))]
mod files_host;
#[cfg(any(target_os = "macos", windows))]
mod helper;
#[cfg(any(target_os = "macos", windows))]
mod helper_host;
#[cfg(any(target_os = "macos", windows))]
mod instance;
#[cfg(any(target_os = "macos", windows))]
mod ipc;
#[cfg(any(target_os = "macos", windows))]
mod logging;
#[cfg(any(target_os = "macos", windows))]
mod look;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", windows))]
mod media;
#[cfg(any(target_os = "macos", windows))]
mod media_host;
#[cfg(any(target_os = "macos", windows))]
mod platform;
#[cfg(any(target_os = "macos", windows))]
mod supervisor;
#[cfg(any(target_os = "macos", windows))]
mod tray;
#[cfg(any(target_os = "macos", windows))]
mod window;
#[cfg(any(target_os = "macos", windows))]
mod window_host;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "macos", windows))]
fn main() {
    match std::env::args().nth(1).as_deref() {
        // started by the app
        Some(window_host::WINDOW_ARG) => window::run(),
        Some(files_host::FILES_ARG) => drag::run(),
        Some(media_host::MEDIA_ARG) => media::run(),
        _ => app::run(),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn main() {
    eprintln!("perry is only available on macOS and Windows");
    std::process::exit(1);
}
