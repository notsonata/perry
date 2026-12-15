//! `perry-input-helper`: the service, its per-session agent and the installer.

#[cfg(windows)]
mod cli;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    cli::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("perry-input-helper: Windows only");
    std::process::ExitCode::FAILURE
}
