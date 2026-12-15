//! Decides for each event whether it goes to `SendInput` directly or to the helper.

use crate::client::{Client, Reply, Transport};
use crate::protocol::InputEvent;

/// Environment variable that selects the [`Mode`].
pub const MODE_VAR: &str = "PERRY_INPUT_HELPER";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    /// direct, the helper only for what was refused
    Fallback,
    /// the helper first, direct if it is unavailable
    Always,
    /// never use the helper
    Off,
}

impl Mode {
    /// `None` for an unknown value; unset or empty is the default.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "fallback" => Some(Mode::Fallback),
            "always" => Some(Mode::Always),
            "off" => Some(Mode::Off),
            _ => None,
        }
    }

    pub fn from_env() -> Self {
        let value = std::env::var(MODE_VAR).unwrap_or_default();
        Self::parse(&value).unwrap_or_else(|| {
            log::warn!("{MODE_VAR} must be fallback, always or off; using fallback");
            Mode::Fallback
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Routed {
    pub accepted: bool,
    pub via_helper: bool,
}

/// `direct` returns whether the OS accepted the event. Each path is tried at most once.
pub fn route(
    mode: Mode,
    is_release: bool,
    direct: impl FnOnce() -> bool,
    helper: impl FnOnce() -> Reply,
) -> Routed {
    let directly = |accepted| Routed {
        accepted,
        via_helper: false,
    };
    let by_helper = |reply| Routed {
        accepted: match reply {
            Reply::Sent => true,
            Reply::Refused | Reply::Unavailable => false,
            // a press that may have arrived has to be released later, and a release that may
            // not have arrived has to be sent again
            Reply::Unknown => !is_release,
        },
        via_helper: reply != Reply::Unavailable,
    };
    match mode {
        Mode::Off => directly(direct()),
        Mode::Fallback => {
            if direct() {
                directly(true)
            } else {
                by_helper(helper())
            }
        }
        Mode::Always => match helper() {
            Reply::Unavailable => directly(direct()),
            reply => by_helper(reply),
        },
    }
}

/// [`route`] with the client and the once-per-episode logging.
pub struct Router<T: Transport> {
    mode: Mode,
    client: Client<T>,
    /// input currently goes through the helper
    helping: bool,
    /// `SendInput` currently refuses
    refused: bool,
}

impl<T: Transport> Router<T> {
    pub fn new(mode: Mode, transport: T) -> Self {
        Self {
            mode,
            client: Client::new(transport),
            helping: false,
            refused: false,
        }
    }

    /// Does input currently not reach Windows by the direct way: it goes through the helper, or
    /// the last direct attempt was refused (an elevated window or the secure desktop has focus)?
    /// Input that cannot use the helper, such as a synthetic touchpad, should not be used now.
    pub fn diverted(&self) -> bool {
        self.helping || self.refused
    }

    /// Returns whether the event counts as sent. `direct` is called at most once and returns
    /// the OS error code if `SendInput` refused.
    pub fn send(&mut self, event: &InputEvent, direct: impl FnOnce() -> Result<(), u32>) -> bool {
        let Self {
            mode,
            client,
            helping,
            refused,
        } = self;
        let routed = route(
            *mode,
            event.is_release(),
            || match direct() {
                Ok(()) => {
                    *refused = false;
                    true
                }
                Err(code) => {
                    if !std::mem::replace(refused, true) {
                        log::debug!("SendInput refused an event, GetLastError = {code}");
                    }
                    false
                }
            },
            || client.request(event),
        );
        if routed.accepted && routed.via_helper != std::mem::replace(helping, routed.via_helper) {
            if routed.via_helper {
                log::info!("input now goes through the input helper");
            } else {
                log::debug!("input no longer needs the input helper");
            }
        }
        routed.accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::RoundTripError;
    use crate::client::tests::{Fake, MOTION};
    use crate::protocol::{KEYUP, SCANCODE};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// outcome and the order in which the paths were tried
    fn run(mode: Mode, is_release: bool, direct: bool, helper: Reply) -> (bool, bool, String) {
        let calls = RefCell::new(String::new());
        let routed = route(
            mode,
            is_release,
            || {
                calls.borrow_mut().push('d');
                direct
            },
            || {
                calls.borrow_mut().push('h');
                helper
            },
        );
        (routed.accepted, routed.via_helper, calls.into_inner())
    }

    const REPLIES: [Reply; 4] = [
        Reply::Sent,
        Reply::Refused,
        Reply::Unavailable,
        Reply::Unknown,
    ];

    #[test]
    fn modes_are_parsed() {
        assert_eq!(Mode::parse(""), Some(Mode::Fallback));
        assert_eq!(Mode::parse("fallback"), Some(Mode::Fallback));
        assert_eq!(Mode::parse(" Always "), Some(Mode::Always));
        assert_eq!(Mode::parse("OFF"), Some(Mode::Off));
        assert_eq!(Mode::parse("1"), None);
    }

    #[test]
    fn off_never_asks_the_helper() {
        for reply in REPLIES {
            assert_eq!(
                run(Mode::Off, false, true, reply),
                (true, false, "d".into())
            );
            assert_eq!(
                run(Mode::Off, false, false, reply),
                (false, false, "d".into())
            );
        }
    }

    #[test]
    fn fallback_asks_only_after_a_refusal() {
        for reply in REPLIES {
            assert_eq!(
                run(Mode::Fallback, false, true, reply),
                (true, false, "d".into())
            );
        }
        let refused = |release, reply| run(Mode::Fallback, release, false, reply);
        assert_eq!(refused(false, Reply::Sent), (true, true, "dh".into()));
        assert_eq!(refused(false, Reply::Refused), (false, true, "dh".into()));
        assert_eq!(
            refused(false, Reply::Unavailable),
            (false, false, "dh".into())
        );
    }

    #[test]
    fn always_goes_direct_only_without_a_helper() {
        let always = |direct, reply| run(Mode::Always, false, direct, reply);
        assert_eq!(always(false, Reply::Sent), (true, true, "h".into()));
        assert_eq!(always(true, Reply::Refused), (false, true, "h".into()));
        assert_eq!(always(true, Reply::Unknown), (true, true, "h".into()));
        assert_eq!(always(true, Reply::Unavailable), (true, false, "hd".into()));
        assert_eq!(
            always(false, Reply::Unavailable),
            (false, false, "hd".into())
        );
    }

    #[test]
    fn an_unknown_outcome_keeps_presses_and_repeats_releases() {
        for mode in [Mode::Fallback, Mode::Always] {
            assert!(run(mode, false, false, Reply::Unknown).0);
            assert!(!run(mode, true, false, Reply::Unknown).0);
        }
    }

    #[test]
    fn router_says_when_input_is_diverted() {
        let fake = Fake::new();
        let mut router = Router::new(Mode::Fallback, Rc::clone(&fake));
        assert!(!router.diverted());
        assert!(router.send(&MOTION, || Ok(())));
        assert!(!router.diverted());
        // refused, and the helper takes it
        assert!(router.send(&MOTION, || Err(5)));
        assert!(router.diverted());
        // refused, and nobody takes it: still diverted
        fake.next(Err(RoundTripError::NotDelivered));
        assert!(!router.send(&MOTION, || Err(5)));
        assert!(router.diverted());
        // direct input works again
        assert!(router.send(&MOTION, || Ok(())));
        assert!(!router.diverted());
    }

    #[test]
    fn router_switches_back_when_direct_input_works_again() {
        let fake = Fake::new();
        let mut router = Router::new(Mode::Fallback, Rc::clone(&fake));
        let blocked = Cell::new(false);
        let mut send = |event: &InputEvent| {
            let accepted = router.send(event, || if blocked.get() { Err(5) } else { Ok(()) });
            (accepted, router.helping, router.refused)
        };
        assert_eq!(send(&MOTION), (true, false, false));
        assert_eq!(fake.connects.get(), 0);
        blocked.set(true);
        assert_eq!(send(&MOTION), (true, true, true));
        // a release whose reply got lost is refused, so that it is sent again
        fake.next(Err(RoundTripError::Unknown));
        let release = InputEvent::Key {
            scan: 0x1e,
            flags: SCANCODE | KEYUP,
        };
        assert!(!send(&release).0);
        blocked.set(false);
        assert_eq!(send(&release), (true, false, false));
    }
}
