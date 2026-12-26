//! The list of what is and was copied, for the window.

use std::time::{SystemTime, UNIX_EPOCH};

use file_transfer::{Amount, End, Error};
use perry_tray::control::{Transfer, TransferState};

use super::{flow::Drag, system::Unsaved};

/// how many that are over are remembered
const OVER: usize = 5;

#[derive(Default)]
pub struct Transfers(Vec<Transfer>);

impl Transfers {
    pub fn list(&self) -> &[Transfer] {
        &self.0
    }

    pub fn start(
        &mut self,
        id: Drag,
        device: String,
        receiving: bool,
        (files, folders): (u32, u32),
    ) {
        // files from the clipboard may be tried again
        self.0.retain(|transfer| transfer.id != id);
        self.0.push(Transfer {
            id,
            device,
            receiving,
            files,
            folders,
            state: TransferState::Copying { percent: 0 },
        });
    }

    /// Returns whether that is new.
    pub fn progress(&mut self, id: Drag, percent: u8) -> bool {
        self.set(id, TransferState::Copying { percent })
    }

    pub fn copied(&mut self, id: Drag, missing: u32) -> bool {
        let at = now();
        self.set(id, TransferState::Copied { at, missing })
    }

    pub fn unsaved(&mut self, id: Drag, why: Unsaved) -> bool {
        let at = now();
        let state = match why {
            Unsaved::Cancelled => TransferState::Cancelled { at },
            Unsaved::Failed(reason) => TransferState::Failed { at, reason },
        };
        self.set(id, state)
    }

    /// what is over stays as it is
    fn set(&mut self, id: Drag, state: TransferState) -> bool {
        let mut running = self.0.iter_mut().filter(|t| t.id == id && t.is_running());
        let Some(transfer) = running.next() else {
            return false;
        };
        let changed = transfer.state != state;
        transfer.state = state;
        let over = self.0.iter().filter(|t| !t.is_running()).count();
        let mut surplus = over.saturating_sub(OVER);
        self.0.retain(|t| {
            let drop = surplus > 0 && !t.is_running();
            surplus -= usize::from(drop);
            !drop
        });
        changed
    }
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

/// Below 100 until it is said to be complete.
pub fn percent(amount: Amount) -> u8 {
    let (done, total) = match amount.total_bytes {
        0 => (amount.files, amount.total_files),
        total => (amount.bytes, total),
    };
    let percent = u128::from(done) * 100 / u128::from(total.max(1));
    percent.min(99) as u8
}

/// How an offer ended that was not completed. `device` is the name of the other one.
pub fn ended(end: &End, device: &str) -> Unsaved {
    let reason = match end {
        End::Cancelled | End::CancelledByPeer | End::Refused => return Unsaved::Cancelled,
        End::ConnectionLost(_) => format!("the connection to {device} was lost"),
        End::Expired => format!("{device} did not go on"),
        End::PeerFailed => format!("{device} could not save them"),
        End::TooMany => "there are too many files".to_owned(),
        End::Busy => format!("{device} is copying too much already"),
        End::Failed => "they could not be saved here".to_owned(),
        // not expected
        End::Done | End::Protocol => format!("{device} answered something unexpected"),
    };
    Unsaved::Failed(reason)
}

/// why something was not saved here, or could not be offered
pub fn failed(error: &Error, device: &str) -> Unsaved {
    let reason = match error {
        Error::Ended(end) => return ended(end, device),
        Error::NoSpace { needed, free } => format!(
            "there is not enough space: {} are needed, {} are free",
            size(*needed),
            size(*free)
        ),
        Error::Changed => format!("a file changed on {device} meanwhile"),
        Error::Unreadable | Error::NoSuchFile => format!("a file cannot be read on {device}"),
        Error::Nothing => "they cannot be read".to_owned(),
        Error::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            "Perry is not allowed to write there".to_owned()
        }
        // what the system says has no path in it
        Error::Io(e) => format!("writing failed ({e})"),
        Error::NotDropped | Error::AlreadySent | Error::SameId => {
            format!("{device} answered something unexpected")
        }
    };
    Unsaved::Failed(reason)
}

fn size(bytes: u64) -> String {
    let (unit, name) = match bytes {
        0..1_000_000 => (1e3, "KB"),
        1_000_000..1_000_000_000 => (1e6, "MB"),
        _ => (1e9, "GB"),
    };
    format!("{:.1} {name}", bytes as f64 / unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_ones_that_are_over_are_kept() {
        let mut transfers = Transfers::default();
        for id in 0..9 {
            transfers.start(id, "Studio".to_owned(), false, (1, 0));
        }
        assert!(transfers.progress(0, 5));
        assert!(!transfers.progress(0, 5), "nothing new");
        for id in 1..9 {
            assert!(transfers.copied(id, 0));
        }
        let ids: Vec<_> = transfers.list().iter().map(|t| t.id).collect();
        assert_eq!(ids, [0, 4, 5, 6, 7, 8]);
        // it was over
        assert!(!transfers.unsaved(8, Unsaved::Cancelled));
        assert!(!transfers.progress(8, 1));
    }

    #[test]
    fn percentages() {
        let amount = |bytes, total_bytes, files, total_files| Amount {
            bytes,
            files,
            total_bytes,
            total_files,
        };
        assert_eq!(percent(Amount::default()), 0);
        assert_eq!(percent(amount(42, 100, 0, 1)), 42);
        assert_eq!(percent(amount(100, 100, 1, 1)), 99, "not yet confirmed");
        assert_eq!(percent(amount(0, 0, 1, 2)), 50, "empty files");
        assert_eq!(percent(amount(u64::MAX, u64::MAX, 0, 1)), 99);
    }

    #[test]
    fn reasons_are_words() {
        let error = Error::NoSpace {
            needed: 5_300_000_000,
            free: 20_000,
        };
        let expected = "there is not enough space: 5.3 GB are needed, 20.0 KB are free";
        assert_eq!(failed(&error, "PC"), Unsaved::Failed(expected.to_owned()));
        let cancelled = failed(&Error::Ended(End::CancelledByPeer), "PC");
        assert_eq!(cancelled, Unsaved::Cancelled);
    }
}
