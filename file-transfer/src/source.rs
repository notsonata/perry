//! The files that are offered: finding and opening them.
//!
//! Everything is opened by its name within an open folder, beginning at the one the chosen
//! file is in, and never through a link. A folder that is replaced by a link meanwhile
//! thus leads to an error and not to files that were not offered.

use crate::{
    manifest::{MAX_DEPTH, MAX_ENTRIES, MAX_NAMES},
    wire::{MAX_WIRE_NAME, WireEntry},
};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, Metadata, OpenOptions},
};
use std::{
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

/// how long found files may wait until they are announced
const ANNOUNCE: Duration = Duration::from_millis(50);
const BATCH: usize = 1000;

/// Why something that was chosen is not offered, or was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// symbolic links and junctions are not followed
    Link,
    /// a pipe, a device or a socket
    Special,
    Unreadable,
    /// it changed while it was sent
    Changed,
    TooDeep,
    /// the name is too long, or there is none, as for a whole disk
    Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub path: PathBuf,
    pub reason: Reason,
}

#[derive(Clone)]
pub(crate) struct Source {
    parent: Option<u32>,
    /// where a chosen file or folder is
    place: Option<Arc<Path>>,
    name: OsString,
    pub(crate) item: u32,
    pub(crate) folder: bool,
    pub(crate) size: u64,
}

#[derive(Default)]
pub(crate) struct Sources(Vec<Source>);

impl Sources {
    pub(crate) fn get(&self, index: u32) -> Option<&Source> {
        self.0.get(index as usize)
    }

    /// how to get to an entry: the folder to begin with, and the names from there
    pub(crate) fn locate(&self, index: u32) -> Option<Location> {
        let mut names = Vec::new();
        let mut source = self.get(index)?;
        loop {
            names.push(source.name.clone());
            match source.parent {
                Some(parent) => source = self.get(parent)?,
                None => break,
            }
        }
        names.reverse();
        Some(Location {
            place: source.place.clone()?,
            names,
        })
    }
}

pub(crate) struct Location {
    place: Arc<Path>,
    /// not empty
    names: Vec<OsString>,
}

impl Location {
    pub(crate) fn path(&self) -> PathBuf {
        let mut path = self.place.to_path_buf();
        path.extend(&self.names);
        path
    }

    fn open_parent(&self) -> io::Result<(Dir, &OsString)> {
        let (name, folders) = self.names.split_last().ok_or(io::ErrorKind::NotFound)?;
        let mut dir = Dir::open_ambient_dir(&self.place, ambient_authority())?;
        for folder in folders {
            dir = dir.open_dir_nofollow(folder)?;
        }
        Ok((dir, name))
    }

    fn open_folder(&self) -> io::Result<Dir> {
        let (parent, name) = self.open_parent()?;
        parent.open_dir_nofollow(name)
    }

    /// `None` if it has not the announced size any more
    pub(crate) fn open_file(&self, source: &Source) -> io::Result<Option<OpenSource>> {
        let (parent, name) = self.open_parent()?;
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            // a pipe in its place would wait for a writer
            options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
        }
        let file = parent.open_with(name, &options)?.into_std();
        let modified = file.metadata()?.modified().ok();
        let opened = OpenSource {
            file,
            size: source.size,
            modified,
        };
        Ok(opened.is_unchanged()?.then_some(opened))
    }
}

pub(crate) struct OpenSource {
    pub(crate) file: File,
    size: u64,
    /// When it was opened. What was seen before is no measure, because the listing of a
    /// folder can be out of date on Windows.
    modified: Option<SystemTime>,
}

impl OpenSource {
    /// since it was opened
    pub(crate) fn is_unchanged(&self) -> io::Result<bool> {
        let metadata = self.file.metadata()?;
        Ok(metadata.is_file()
            && metadata.len() == self.size
            && metadata.modified().ok() == self.modified)
    }
}

pub(crate) struct Found {
    pub(crate) source: Source,
    pub(crate) entry: WireEntry,
}

/// Looks at one file or folder, without opening it.
fn look(metadata: io::Result<Metadata>, name: OsString) -> Result<Found, Reason> {
    let metadata = metadata.map_err(|_| Reason::Unreadable)?;
    if metadata.is_symlink() {
        return Err(Reason::Link);
    }
    let folder = metadata.is_dir();
    if !folder && !metadata.is_file() {
        return Err(Reason::Special);
    }
    // Invalid characters are replaced; the file is still found by its own name.
    let text = name.to_string_lossy().into_owned();
    if text.is_empty() || text.len() > MAX_WIRE_NAME {
        return Err(Reason::Name);
    }
    let modified = metadata.modified().ok().map(|time| time.into_std());
    let size = if folder { 0 } else { metadata.len() };
    Ok(Found {
        entry: WireEntry {
            parent: None,
            folder,
            executable: !folder && is_executable(&metadata),
            size,
            modified: modified.map_or(0, milliseconds),
            name: text,
        },
        source: Source {
            parent: None,
            place: None,
            name,
            item: 0,
            folder,
            size,
        },
    })
}

#[cfg(unix)]
fn is_executable(metadata: &Metadata) -> bool {
    use cap_std::fs::PermissionsExt;
    metadata.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &Metadata) -> bool {
    false
}

fn milliseconds(time: SystemTime) -> u64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

/// What the user has chosen. Only looks at these files and folders themselves, so that the
/// offer can go out at once.
pub(crate) fn look_at_items(paths: &[PathBuf]) -> (Vec<Found>, Vec<LeftOut>) {
    let (mut found, mut left_out) = (Vec::new(), Vec::new());
    // mostly all in the same folder
    let mut last: Option<(Arc<Path>, io::Result<Dir>)> = None;
    for path in paths {
        let result = (|| {
            let path = std::path::absolute(path).map_err(|_| Reason::Unreadable)?;
            let (Some(place), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(Reason::Name);
            };
            if last.as_ref().is_none_or(|(last, _)| **last != *place) {
                let dir = Dir::open_ambient_dir(place, ambient_authority());
                last = Some((place.into(), dir));
            }
            let Some((place, Ok(dir))) = &last else {
                return Err(Reason::Unreadable);
            };
            let mut item = look(dir.symlink_metadata(name), name.to_owned())?;
            item.source.place = Some(place.clone());
            Ok(item)
        })();
        match result {
            Ok(_) if found.len() == MAX_ENTRIES => break,
            Ok(mut item) => {
                item.source.item = found.len() as u32;
                found.push(item);
            }
            Err(reason) => left_out.push(LeftOut {
                path: path.clone(),
                reason,
            }),
        }
    }
    (found, left_out)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ListError {
    TooMany,
    /// `announce` returned false
    Stopped,
}

/// Lists what is in the folders among the items. `announce` gets new entries, in the order
/// of their indices, soon after they were found.
pub(crate) fn list(
    items: Vec<(u32, Location)>,
    mut next_index: u32,
    mut announce: impl FnMut(Vec<Found>, Vec<LeftOut>) -> bool,
) -> Result<(), ListError> {
    let (mut found, mut left_out) = (Vec::new(), Vec::new());
    let mut names = 0;
    let mut last = Instant::now();
    // Depth first, with nothing held open, as the number of open files is limited.
    let mut folders: Vec<(u32, u32, u16, Location)> = items
        .into_iter()
        .rev()
        .map(|(item, location)| (item, item, 0, location))
        .collect();
    while let Some((folder, item, depth, location)) = folders.pop() {
        let mut leave_out = |name: Option<OsString>, reason| {
            let mut path = location.path();
            path.extend(name);
            left_out.push(LeftOut { path, reason });
        };
        let entries = match location.open_folder().and_then(|dir| dir.entries()) {
            Ok(entries) => entries,
            Err(_) => {
                leave_out(None, Reason::Unreadable);
                continue;
            }
        };
        let first_subfolder = folders.len();
        for entry in entries {
            let Ok(entry) = entry else {
                leave_out(None, Reason::Unreadable);
                break;
            };
            let name = entry.file_name();
            let mut new = match look(entry.metadata(), name.clone()) {
                Ok(_) if depth == MAX_DEPTH => {
                    leave_out(Some(name), Reason::TooDeep);
                    continue;
                }
                Ok(new) => new,
                Err(reason) => {
                    leave_out(Some(name), reason);
                    continue;
                }
            };
            names += new.entry.name.len();
            if next_index as usize >= MAX_ENTRIES || names > MAX_NAMES / 2 {
                return Err(ListError::TooMany);
            }
            new.entry.parent = Some(folder);
            new.source.parent = Some(folder);
            new.source.item = item;
            if new.source.folder {
                let mut names = location.names.clone();
                names.push(name);
                let place = location.place.clone();
                let location = Location { place, names };
                folders.push((next_index, item, depth + 1, location));
            }
            found.push(new);
            next_index += 1;
            if found.len() >= BATCH || last.elapsed() >= ANNOUNCE {
                last = Instant::now();
                if !announce(std::mem::take(&mut found), Vec::new()) {
                    return Err(ListError::Stopped);
                }
            }
        }
        folders[first_subfolder..].reverse();
    }
    if announce(found, left_out) {
        Ok(())
    } else {
        Err(ListError::Stopped)
    }
}

impl Sources {
    pub(crate) fn push(&mut self, source: Source) {
        self.0.push(source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn list_all(paths: &[PathBuf]) -> (Sources, Vec<WireEntry>, Vec<LeftOut>) {
        let (items, mut left_out) = look_at_items(paths);
        let (mut sources, mut entries) = (Sources::default(), Vec::new());
        for found in items {
            sources.push(found.source);
            entries.push(found.entry);
        }
        let count = entries.len() as u32;
        let folders = (0..count)
            .filter(|i| sources.get(*i).unwrap().folder)
            .map(|i| (i, sources.locate(i).unwrap()))
            .collect();
        list(folders, count, |found, left| {
            for found in found {
                sources.push(found.source);
                entries.push(found.entry);
            }
            left_out.extend(left);
            true
        })
        .unwrap();
        (sources, entries, left_out)
    }

    #[test]
    fn folders_are_listed_before_their_contents() {
        let temp = tempfile::tempdir().unwrap();
        let top = temp.path().join("top");
        fs::create_dir_all(top.join("a/b/c")).unwrap();
        fs::write(top.join("a/b/file"), "12345").unwrap();
        fs::write(temp.path().join("single"), "1").unwrap();
        let (sources, entries, left_out) =
            list_all(&[top.clone(), temp.path().join("single"), "/".into()]);
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[1].name, "single");
        for (i, entry) in entries.iter().enumerate() {
            assert!(entry.parent.is_none_or(|parent| (parent as usize) < i));
        }
        let file = entries.iter().position(|e| e.name == "file").unwrap() as u32;
        assert_eq!(sources.locate(file).unwrap().path(), top.join("a/b/file"));
        assert_eq!(sources.get(file).unwrap().item, 0);
        assert_eq!(entries[file as usize].size, 5);
        assert_eq!(left_out.len(), 1);
        assert_eq!(left_out[0].reason, Reason::Name);
    }

    #[cfg(unix)]
    #[test]
    fn links_and_special_files_are_left_out() {
        use std::os::unix::{fs::symlink, net::UnixListener};
        let temp = tempfile::tempdir().unwrap();
        let top = temp.path().join("top");
        fs::create_dir(&top).unwrap();
        fs::write(temp.path().join("secret"), "x").unwrap();
        symlink(temp.path().join("secret"), top.join("file-link")).unwrap();
        symlink(temp.path(), top.join("folder-link")).unwrap();
        symlink("nowhere", top.join("broken-link")).unwrap();
        let chosen = temp.path().join("chosen-link");
        symlink(&top, &chosen).unwrap();
        let _socket = UnixListener::bind(top.join("s")).unwrap();
        let (_, entries, left_out) = list_all(&[top, chosen]);
        assert_eq!(entries.len(), 1);
        let reason = |reason| left_out.iter().filter(|l| l.reason == reason).count();
        assert_eq!((reason(Reason::Link), reason(Reason::Special)), (4, 1));
    }

    #[cfg(unix)]
    #[test]
    fn what_became_a_link_is_not_opened() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let top = temp.path().join("top");
        fs::create_dir_all(top.join("sub")).unwrap();
        fs::write(top.join("sub/file"), "12345").unwrap();
        let (sources, entries, _) = list_all(std::slice::from_ref(&top));
        let file = entries.iter().position(|e| e.name == "file").unwrap() as u32;
        let open = || {
            let source = sources.get(file).unwrap();
            sources.locate(file).unwrap().open_file(source)
        };
        assert!(open().unwrap().is_some());

        // the folder, with the same file behind the link
        fs::rename(top.join("sub"), temp.path().join("elsewhere")).unwrap();
        symlink(temp.path().join("elsewhere"), top.join("sub")).unwrap();
        assert!(open().is_err());

        // the file itself
        fs::remove_file(top.join("sub")).unwrap();
        fs::create_dir(top.join("sub")).unwrap();
        symlink(temp.path().join("elsewhere/file"), top.join("sub/file")).unwrap();
        assert!(open().is_err());
    }

    #[test]
    fn changed_files_are_noticed() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, "12345").unwrap();
        let (sources, _, _) = list_all(std::slice::from_ref(&path));
        let source = sources.get(0).unwrap();
        let file = sources.locate(0).unwrap().open_file(source).unwrap();
        let file = file.unwrap();
        fs::write(&path, "123456").unwrap();
        assert!(!file.is_unchanged().unwrap());
        assert!(
            sources
                .locate(0)
                .unwrap()
                .open_file(source)
                .unwrap()
                .is_none()
        );
    }
}
