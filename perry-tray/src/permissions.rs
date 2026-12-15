//! The macOS privacy permissions as plain data, and what a change of them means
//! for the daemon. The system calls are in the binary's `macos::privacy`.

/// What Perry.app is allowed to do. The daemon it spawns is covered by the same
/// grants. Without them it cannot work, but it may still report "Enabled"
/// (it falls back to a dummy emulation backend).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Permissions {
    /// needed for both capture and emulation
    pub accessibility: bool,
    /// needed for capture
    pub input_monitoring: bool,
    /// needed for emulation
    pub post_event: bool,
}

impl Permissions {
    /// The first one to ask for, by the name of its pane in System Settings. Input control
    /// is granted through Accessibility as well.
    pub fn missing(&self) -> Option<&'static str> {
        if !self.accessibility {
            Some("Accessibility")
        } else if !self.input_monitoring {
            Some("Input Monitoring")
        } else if !self.post_event {
            Some("Accessibility")
        } else {
            None
        }
    }
}

/// something to do about a permission change
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaction {
    /// kill the daemon Perry spawned and don't start another one: a live event
    /// tap can wedge all input once Accessibility is gone
    Hold,
    /// lift a hold and (re)start the spawned daemon, so it starts with the grant
    Reload,
    /// ask a daemon Perry did not spawn to retry capture and emulation
    Reenable,
}

/// `adopted`: the daemon in use was not spawned by Perry
pub fn reactions(before: Permissions, after: Permissions, adopted: bool) -> &'static [Reaction] {
    if !after.accessibility {
        // nothing else can be of use without it
        return if before.accessibility {
            &[Reaction::Hold]
        } else {
            &[]
        };
    }
    let granted = !before.accessibility
        || (!before.input_monitoring && after.input_monitoring)
        || (!before.post_event && after.post_event);
    match (granted, adopted) {
        (false, _) => &[],
        (true, false) => &[Reaction::Reload],
        // `Reload` still lifts a hold, for when the adopted daemon goes away
        (true, true) => &[Reaction::Reload, Reaction::Reenable],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn permissions(
        accessibility: bool,
        input_monitoring: bool,
        post_event: bool,
    ) -> Permissions {
        Permissions {
            accessibility,
            input_monitoring,
            post_event,
        }
    }

    const NONE: Permissions = permissions(false, false, false);
    const ALL: Permissions = permissions(true, true, true);

    #[test]
    fn a_revoke_holds_the_daemon() {
        for adopted in [false, true] {
            assert_eq!(reactions(ALL, NONE, adopted), [Reaction::Hold]);
            // the others may still read as granted
            let after = permissions(false, true, true);
            assert_eq!(reactions(ALL, after, adopted), [Reaction::Hold]);
        }
    }

    #[test]
    fn a_grant_restarts_our_daemon_or_reenables_an_adopted_one() {
        assert_eq!(reactions(NONE, ALL, false), [Reaction::Reload]);
        assert_eq!(
            reactions(NONE, ALL, true),
            [Reaction::Reload, Reaction::Reenable]
        );
        // Accessibility alone is enough to try again
        let accessibility = permissions(true, false, false);
        assert_eq!(reactions(NONE, accessibility, false), [Reaction::Reload]);
    }

    #[test]
    fn later_grants_restart_the_daemon_too() {
        for before in [
            permissions(true, false, true),
            permissions(true, true, false),
        ] {
            assert_eq!(reactions(before, ALL, false), [Reaction::Reload]);
        }
    }

    #[test]
    fn nothing_else_touches_the_daemon() {
        for (before, after) in [
            (ALL, ALL),
            (NONE, NONE),
            // useless without Accessibility
            (NONE, permissions(false, true, true)),
            // losing one of the others leaves no active tap to worry about
            (ALL, permissions(true, false, false)),
        ] {
            assert!(reactions(before, after, false).is_empty());
            assert!(reactions(before, after, true).is_empty());
        }
    }
}
