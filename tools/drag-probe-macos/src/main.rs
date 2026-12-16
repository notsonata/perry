//! Dev-only probe: can a drag of files be taken over at the screen edge, and continued by
//! injected events? See README.md.

#[cfg(target_os = "macos")]
mod content;
#[cfg(target_os = "macos")]
mod desktop;
#[cfg(target_os = "macos")]
mod events;
#[cfg(target_os = "macos")]
mod modes;
#[cfg(target_os = "macos")]
mod report;
#[cfg(target_os = "macos")]
mod safety;
#[cfg(target_os = "macos")]
mod ui;

#[cfg(target_os = "macos")]
fn main() {
    modes::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This probe is for macOS only.");
}
