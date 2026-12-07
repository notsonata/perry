//! Dev-only probe for Spike S1/S2: what do macOS trackpad gestures look like to
//! a `CGEventTap` and to the private MultitouchSupport framework? See README.md.

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod logger;
#[cfg(target_os = "macos")]
mod multitouch;
#[cfg(target_os = "macos")]
mod summary;
#[cfg(target_os = "macos")]
mod tap;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    app::run()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("gesture-probe is macOS-only");
}
