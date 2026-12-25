//! The progress that Finder shows on a file or folder.

use std::path::Path;

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
    NSProgress, NSProgressFileOperationKindReceiving, NSProgressKindFile, NSString, NSURL,
};

use crate::drag::system::Shown;

/// `NSProgress` can be used from any thread.
struct Published(Retained<NSProgress>);

pub fn publish(path: &Path, cancel: Box<dyn Fn() + Send + Sync>) -> Option<Box<dyn Shown>> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
    // the size of a folder may not be known yet
    let progress = NSProgress::discreteProgressWithTotalUnitCount(-1);
    let cancel = RcBlock::new(cancel);
    // SAFETY: constants of the system; and the block can be called from any thread, as what
    // is in it is `Send` and `Sync`.
    unsafe {
        progress.setKind(Some(NSProgressKindFile));
        progress.setFileOperationKind(Some(NSProgressFileOperationKindReceiving));
        progress.setCancellationHandler(Some(&cancel));
    }
    progress.setCancellable(true);
    progress.setFileURL(Some(&url));
    progress.publish();
    Some(Box::new(Published(progress)))
}

impl Shown for Published {
    fn set(&self, bytes: u64, total: u64) {
        let count = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        autoreleasepool(|_| {
            if total > 0 && self.0.totalUnitCount() != count(total) {
                self.0.setTotalUnitCount(count(total));
            }
            self.0.setCompletedUnitCount(count(bytes));
        });
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        autoreleasepool(|_| self.0.unpublish());
    }
}
