//! `perry`: menu bar (macOS) / notification area (Windows) app that drives an
//! unmodified `lan-mouse daemon` over `lan-mouse-ipc`.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(target_os = "macos", windows))]
mod app;
#[cfg(any(target_os = "macos", windows))]
mod autostart;
#[cfg(any(target_os = "macos", windows))]
mod files;
#[cfg(any(target_os = "macos", windows))]
mod instance;
#[cfg(any(target_os = "macos", windows))]
mod ipc;
#[cfg(any(target_os = "macos", windows))]
mod logging;
#[cfg(target_os = "macos")]
mod macos;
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
    // the settings window, started by the app
    if std::env::args().nth(1).as_deref() == Some("--window") {
        return window::run();
    }
    app::run()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn main() {
    eprintln!("perry is only available on macOS and Windows");
    std::process::exit(1);
}
