//! Copies for apps that only take files that are on the disk already, and so ask for them
//! before the drop. They are in a folder of Perry's own, each drag in one of its own there.
//!
//! What was dropped into an app stays there for a while: many an app only remembers where a
//! file is. Everything else goes with the drag.
//!
//! What an app here only promises is written there as well before it goes to the other device.

use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use file_transfer::IncomingOffer;
use tokio::task::{JoinSet, spawn_blocking};

use super::{system::Unsaved, transfers};

/// More than this is not copied before the drop: the user or the app has to wait for it.
pub const LIMIT: u64 = 300_000_000;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// how long copies stay that were dropped into an app
pub const KEEP: Duration = DAY.saturating_mul(30);
/// The same for files that were copied on another device: they can be pasted for so long. An app
/// that takes files from the clipboard makes its own copies.
pub const KEEP_COPIED: Duration = DAY;
/// how old something unfinished has to be to come from a crash
const LEFT: Duration = DAY;
/// Is written when everything is there. What was changed later than that is the user's work.
const COMPLETE: &str = ".perry-complete";
/// how exact the times of a file system may be
const EXACT: Duration = Duration::from_secs(3);

/// The items of a drag. They are removed with this, unless they are kept.
pub struct Copies {
    folder: Folder,
    /// in the order of the items
    paths: Vec<PathBuf>,
    /// everything that is offered, by its number
    entries: Vec<PathBuf>,
    /// files that could not be read on the other device
    pub missing: u32,
}

/// Where copies are made, and for how long.
#[derive(Clone, Debug)]
pub struct Store {
    pub path: PathBuf,
    /// after that, they are removed when something new comes
    pub keep: Duration,
    /// more than this is not copied, in bytes
    pub limit: u64,
}

/// A folder of Perry's own, which is removed with this, unless it is kept. Also for files that
/// another program writes for a drag to the other device.
pub struct Folder {
    path: PathBuf,
    keep: AtomicBool,
}

impl Copies {
    /// `placed` is told where they will be as soon as that is known.
    pub async fn make(
        offer: Arc<IncomingOffer>,
        store: Store,
        device: &str,
        placed: impl FnOnce(Vec<PathBuf>),
    ) -> Result<Self, Unsaved> {
        let failed = |e| transfers::failed(&e, device);
        let summary = offer.complete().await.map_err(failed)?;
        if summary.bytes > store.limit {
            return Err(Unsaved::Failed("they are too large for that".to_owned()));
        }
        let folder = blocking(move || Folder::new(&store.path, store.keep));
        let folder = folder.await.map_err(failed)?;
        let mut saving = JoinSet::new();
        let entries = offer.entries(0..summary.items).into_iter();
        let places: Vec<_> = entries.map(|entry| folder.path.join(entry.name)).collect();
        placed(places.clone());
        for (item, path) in (0..).zip(places) {
            let offer = offer.clone();
            saving.spawn(async move { (item, offer.save_item(item, &path).await) });
        }
        let mut saved = Vec::new();
        while let Some(result) = saving.join_next().await {
            let (item, result) = result.map_err(|e| failed(io::Error::from(e).into()))?;
            saved.push((item, result.map_err(failed)?));
        }
        saved.sort_by_key(|(item, _): &(u32, _)| *item);
        let missing: usize = saved.iter().map(|(_, saved)| saved.missing.len()).sum();
        let missing = u32::try_from(missing).unwrap_or(u32::MAX);
        let paths: Vec<_> = saved.into_iter().map(|(_, saved)| saved.path).collect();
        let mut entries = paths.clone();
        for entry in offer.entries(0..u32::MAX).into_iter().skip(paths.len()) {
            let parent = entry.parent.and_then(|parent| entries.get(parent as usize));
            // one without a folder it is in would be a mistake there, and is nowhere
            entries.push(parent.map(|p| p.join(entry.name)).unwrap_or_default());
        }
        fs::write(folder.path.join(COMPLETE), "").map_err(|e| failed(e.into()))?;
        Ok(Self {
            folder,
            paths,
            entries,
            missing,
        })
    }

    pub fn path(&self, item: u32) -> Option<&Path> {
        self.paths.get(item as usize).map(PathBuf::as_path)
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// of any file or folder in it
    pub fn entry(&self, entry: u32) -> Option<&Path> {
        self.entries.get(entry as usize).map(PathBuf::as_path)
    }

    pub fn keep(&self) {
        self.folder.keep.store(true, Ordering::Relaxed);
    }

    /// For a target that wants an item at a place of its own after all. Waits for the disk.
    pub fn copy(&self, item: u32, to: &Path) -> io::Result<()> {
        let from = self.path(item).ok_or(ErrorKind::NotFound)?;
        // never over something that is there, and only what was begun is removed again
        if to.symlink_metadata().is_ok() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        copy(from, to).inspect_err(|_| remove(to))
    }
}

impl Folder {
    /// `keep`: how long others there are kept
    pub fn new(base: &Path, keep: Duration) -> io::Result<Self> {
        fs::create_dir_all(base)?;
        sweep(base, keep, SystemTime::now());
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let path = base.join(now.unwrap_or_default().as_nanos().to_string());
        fs::create_dir(&path)?;
        let keep = AtomicBool::new(false);
        Ok(Self { path, keep })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::Relaxed) {
            remove(&self.path);
        }
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, file_transfer::Error> {
    Ok(spawn_blocking(work).await.map_err(io::Error::from)??)
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if !from.symlink_metadata()?.is_dir() {
        return fs::copy(from, to).map(|_| ());
    }
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        copy(&from.join(&name), &to.join(&name))?;
    }
    Ok(())
}

fn remove(path: &Path) {
    let removed = match path.symlink_metadata() {
        Ok(about) if about.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    if let Err(e) = removed.or_else(|e| match e.kind() {
        ErrorKind::NotFound => Ok(()),
        _ => Err(e),
    }) {
        log::warn!("a copy could not be removed: {}", e.kind());
    }
}

/// Removes old copies, but nothing that was changed or added by the user, and nothing that is
/// not from here.
pub fn sweep(base: &Path, keep: Duration, now: SystemTime) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let (name, path) = (entry.file_name(), entry.path());
        let is_ours = name
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()));
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_ours && is_folder && is_old(&path, keep, now).unwrap_or(false) {
            remove(&path);
        }
    }
}

fn is_old(folder: &Path, keep: Duration, now: SystemTime) -> io::Result<bool> {
    let age = |time: SystemTime| now.duration_since(time).unwrap_or_default();
    match folder.join(COMPLETE).symlink_metadata() {
        Ok(complete) => {
            let complete = complete.modified()?;
            Ok(age(complete) > keep && !is_changed(folder, complete + EXACT)?)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            Ok(age(folder.symlink_metadata()?.modified()?) > LEFT)
        }
        Err(e) => Err(e),
    }
}

fn is_changed(path: &Path, since: SystemTime) -> io::Result<bool> {
    let about = path.symlink_metadata()?;
    if about.modified()? > since {
        return Ok(true);
    }
    if about.is_dir() {
        for entry in fs::read_dir(path)? {
            if is_changed(&entry?.path(), since)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// Windows does not open folders to set their time
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn set_modified(path: &Path, time: SystemTime) {
        let file = fs::File::open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn only_old_copies_that_nobody_has_changed_are_removed() {
        let base = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        // name, complete since, and when the file in it was changed
        for (name, complete, changed) in [
            ("1", Some(31), 40),
            ("2", Some(29), 40),
            ("3", Some(31), 5),
            ("4", None, 2),
            ("5", None, 0),
            ("notes", Some(31), 40),
        ] {
            let folder = base.path().join(name);
            let deep = folder.join("folder");
            fs::create_dir_all(&deep).unwrap();
            fs::write(deep.join("file"), "text").unwrap();
            set_modified(&deep.join("file"), now - day * changed);
            set_modified(&deep, now - day * 40);
            if let Some(complete) = complete {
                fs::write(folder.join(COMPLETE), "").unwrap();
                set_modified(&folder.join(COMPLETE), now - day * complete);
            }
            set_modified(&folder, now - day * complete.unwrap_or(changed));
        }
        fs::write(base.path().join("6"), "a file").unwrap();
        sweep(base.path(), KEEP, now);
        let left = fs::read_dir(base.path()).unwrap();
        let mut left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["2", "3", "5", "6", "notes"]);
    }
}
