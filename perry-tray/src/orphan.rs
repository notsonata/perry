//! Whether a daemon that is already running is Perry's own, left behind by a
//! Perry that did not quit cleanly. Running Perry's daemon binary is not enough:
//! somebody may have started it by hand. So Perry records what it launches, and
//! only that very process is its own. The system lookups are in the binary.

use std::path::{Path, PathBuf};

/// One process, told apart from any other that gets the same pid later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub pid: u32,
    /// when the process started: seconds and microseconds since the epoch
    pub started: (u64, u64),
    /// canonical path of what it runs
    pub executable: PathBuf,
}

impl Identity {
    /// the launch record: `pid seconds microseconds path`, on one line. `None`
    /// for a path that is not UTF-8.
    pub fn encode(&self) -> Option<String> {
        let (seconds, microseconds) = self.started;
        let path = self.executable.to_str()?;
        Some(format!("{} {seconds} {microseconds} {path}\n", self.pid))
    }

    /// `None` for anything but a complete record
    pub fn decode(record: &str) -> Option<Self> {
        // the path comes last, as it may contain spaces
        let mut fields = record.strip_suffix('\n')?.splitn(4, ' ');
        let pid = fields.next()?.parse().ok()?;
        let started = (fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
        let executable = fields.next().filter(|path| !path.is_empty())?;
        Some(Self {
            pid,
            started,
            executable: PathBuf::from(executable),
        })
    }
}

/// what to do with a daemon that is already running
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// our own orphan: stop it and spawn a supervised one
    Reclaim,
    /// use it, and never signal it: its permissions belong to whoever started it
    Adopt,
}

/// `server`: the process serving the IPC endpoint. `record`: the last daemon
/// Perry launched and did not see exit. `ours`: the canonical path of the daemon
/// binary Perry spawns. `None` means it could not be told; only a positive match
/// of all of them reclaims.
pub fn classify(
    server: Option<&Identity>,
    record: Option<&Identity>,
    ours: Option<&Path>,
) -> Verdict {
    match (server, record, ours) {
        (Some(server), Some(record), Some(ours))
            if server == record && server.executable == ours =>
        {
            Verdict::Reclaim
        }
        _ => Verdict::Adopt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: &str = "/Applications/Perry.app/Contents/MacOS/lan-mouse";

    fn identity(pid: u32, started: (u64, u64), executable: &str) -> Identity {
        Identity {
            pid,
            started,
            executable: PathBuf::from(executable),
        }
    }

    fn launched() -> Identity {
        identity(42, (1_700_000_000, 5), OURS)
    }

    fn verdict(server: &Identity, record: &Identity) -> Verdict {
        classify(Some(server), Some(record), Some(Path::new(OURS)))
    }

    #[test]
    fn the_recorded_process_is_reclaimed() {
        assert_eq!(verdict(&launched(), &launched()), Verdict::Reclaim);
    }

    #[test]
    fn a_reused_pid_is_adopted() {
        for started in [(1_700_000_001, 5), (1_700_000_000, 6)] {
            let server = identity(42, started, OURS);
            assert_eq!(verdict(&server, &launched()), Verdict::Adopt);
        }
    }

    #[test]
    fn another_process_of_our_binary_is_adopted() {
        // started by hand, with and without a stale record around
        let by_hand = identity(43, (1_700_000_100, 0), OURS);
        assert_eq!(verdict(&by_hand, &launched()), Verdict::Adopt);
        let ours = Some(Path::new(OURS));
        assert_eq!(classify(Some(&by_hand), None, ours), Verdict::Adopt);
        assert_eq!(classify(Some(&launched()), None, ours), Verdict::Adopt);
    }

    #[test]
    fn a_different_path_is_adopted() {
        let elsewhere = identity(42, (1_700_000_000, 5), "/usr/local/bin/lan-mouse");
        // the process does not run what was recorded
        assert_eq!(verdict(&elsewhere, &launched()), Verdict::Adopt);
        // it does, but that is not the binary this Perry spawns
        assert_eq!(verdict(&elsewhere, &elsewhere), Verdict::Adopt);
    }

    #[test]
    fn anything_unknown_is_adopted() {
        let ours = Some(Path::new(OURS));
        let known = launched();
        assert_eq!(classify(None, Some(&known), ours), Verdict::Adopt);
        assert_eq!(classify(Some(&known), Some(&known), None), Verdict::Adopt);
        assert_eq!(classify(None, None, ours), Verdict::Adopt);
        assert_eq!(classify(None, None, None), Verdict::Adopt);
    }

    #[test]
    fn a_record_survives_the_file() {
        let identity = identity(7, (1, 2), "/Apps/My Apps/Perry.app/lan-mouse");
        let record = identity.encode().unwrap();
        assert_eq!(Identity::decode(&record), Some(identity));
    }

    #[test]
    fn a_damaged_record_is_no_record() {
        for record in [
            "",
            "\n",
            "7 1 2 /bin/lan-mouse",
            "7 1 2 \n",
            "7 1 2\n",
            "x 1 2 /bin/lan-mouse\n",
            "7 1 /bin/lan-mouse\n",
            "-7 1 2 /bin/lan-mouse\n",
        ] {
            assert_eq!(Identity::decode(record), None, "{record:?}");
        }
    }
}
