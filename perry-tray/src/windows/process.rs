//! Stub: on Windows no launch is recorded and a running daemon is never
//! recognized as Perry's own, so it is adopted and left alone. There are no orphans to
//! recognize: the child ends with Perry ([`super::job`]).

use std::time::Duration;

use perry_tray::orphan::Identity;

pub fn server_pid() -> Option<u32> {
    None
}

pub fn identity(_pid: u32) -> Option<Identity> {
    None
}

pub fn stop(_process: &Identity, _grace: Duration, _urgent: impl Fn() -> bool) -> bool {
    false
}
