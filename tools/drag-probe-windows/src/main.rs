//! Dev-only probe: can a drag of files be taken over at the screen edge, and continued by
//! injected events? See README.md.

#[cfg(windows)]
mod data;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod modes;
#[cfg(windows)]
mod report;
#[cfg(windows)]
mod safety;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() {
    modes::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This probe is for Windows only.");
}
