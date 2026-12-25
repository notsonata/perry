//! Files that another program only describes when they are dragged, and hands over one by one
//! after the drop, as on Windows. Everything in the description comes from that program, so
//! nothing in it is relied on: whatever it says, all of it ends up in the folder of the drag.

use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use file_transfer::clean_name;

use super::contents::{DESCRIPTOR, UNTIL_1970};

/// a file or folder in what is dragged
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Described {
    /// names that can be used anywhere, at least one
    path: Vec<String>,
    folder: bool,
    /// of a file, if the program says it
    pub size: Option<u64>,
    modified: Option<SystemTime>,
}

/// What a `FILEGROUPDESCRIPTORW` says. `None` if it is not one or empty, if there are more than
/// `most` entries, or more than `items` that are not in a folder.
pub fn described(bytes: &[u8], most: usize, items: usize) -> Option<Vec<Described>> {
    const ATTRIBUTES: u32 = 0x4;
    const WRITE_TIME: u32 = 0x20;
    const FILE_SIZE: u32 = 0x40;
    const FOLDER: u32 = 0x10;

    let count = u32::from_le_bytes(*bytes.first_chunk()?) as usize;
    if !(1..=most).contains(&count) {
        return None;
    }
    // the block may be larger, but not smaller
    let all = bytes[4..].get(..count.checked_mul(DESCRIPTOR)?)?;
    let one = |bytes: &[u8]| {
        let number = |at: usize| {
            let four = bytes.get(at..at + 4)?;
            Some(u32::from_le_bytes(four.try_into().ok()?))
        };
        let long = |high: usize, low: usize| {
            Some(u64::from(number(high)?) << 32 | u64::from(number(low)?))
        };
        let flags = number(0)?;
        let has = |flag| flags & flag != 0;
        let units = bytes[72..].as_chunks().0.iter();
        let units = units.map(|two| u16::from_le_bytes(*two));
        let units: Vec<u16> = units.take_while(|unit| *unit != 0).collect();
        let path = String::from_utf16_lossy(&units);
        let path = path.split(['\\', '/']).filter(|name| !name.is_empty());
        let path: Vec<_> = path.map(clean_name).collect();
        let folder = has(ATTRIBUTES) && number(36)? & FOLDER != 0;
        let size = long(64, 68).filter(|_| has(FILE_SIZE) && !folder);
        let modified = long(60, 56).filter(|_| has(WRITE_TIME));
        (!path.is_empty()).then_some(Described {
            path,
            folder,
            size,
            modified: modified.and_then(system_time),
        })
    };
    let all: Vec<_> = all.chunks(DESCRIPTOR).map(one).collect::<Option<_>>()?;
    let alone = all.iter().filter(|one| one.path.len() == 1).count();
    let first: HashSet<_> = all.iter().map(|one| &one.path[0]).collect();
    (alone.max(first.len()) <= items).then_some(all)
}

/// from steps of 100 ns since 1601
fn system_time(time: u64) -> Option<SystemTime> {
    let since = time.checked_sub(UNTIL_1970 * 10_000_000)?;
    // some leave it at 0, or at anything
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_micros(since / 10))
}

/// Creates everything in this folder; `contents` writes a file that does not exist yet, given
/// its number. Returns what is there now, without what is in folders.
pub fn write(
    all: &[Described],
    folder: &Path,
    mut contents: impl FnMut(usize, &Path) -> io::Result<()>,
) -> io::Result<Vec<PathBuf>> {
    let (mut items, mut known) = (Vec::new(), HashSet::new());
    let mut item = |path: PathBuf| {
        if known.insert(path.clone()) {
            items.push(path);
        }
    };
    for (index, one) in all.iter().enumerate() {
        let Some((name, folders)) = one.path.split_last() else {
            continue;
        };
        let mut place = folder.to_owned();
        place.extend(folders);
        if !folders.is_empty() {
            fs::create_dir_all(&place)?;
            item(folder.join(&folders[0]));
        }
        let mut path = place.join(name);
        if one.folder {
            fs::create_dir_all(&path)?;
        } else {
            // for example two mails with the same subject
            path = free(path)?;
            contents(index, &path)?;
            if let Some(modified) = one.modified {
                // nothing depends on it
                let file = fs::File::options().write(true).open(&path);
                let _ = file.and_then(|file| file.set_modified(modified));
            }
        }
        if folders.is_empty() {
            item(path);
        }
    }
    Ok(items)
}

/// this one, or with a number if there is something already
fn free(path: PathBuf) -> io::Result<PathBuf> {
    let stem = path.file_stem().unwrap_or_default().to_owned();
    let extension = path.extension().map(OsStr::to_owned);
    let numbered = |number: usize| {
        let mut name = stem.clone();
        name.push(format!(" ({number})"));
        if let Some(extension) = &extension {
            name.push(".");
            name.push(extension);
        }
        path.with_file_name(name)
    };
    let mut candidates = std::iter::once(path.clone()).chain((2..10_000).map(numbered));
    let free = candidates.find(|path| path.symlink_metadata().is_err());
    free.ok_or(ErrorKind::AlreadyExists.into())
}

/// Files of a program that removes them right after the drop, such as those of an archive it
/// has unpacked for this: keep them in this folder as well.
pub fn keep(paths: Vec<PathBuf>, folder: &Path) -> io::Result<Vec<PathBuf>> {
    let keep = |path: PathBuf| {
        let name = path.file_name().ok_or(ErrorKind::InvalidInput)?;
        let kept = free(folder.join(name))?;
        link(&path, &kept)?;
        Ok(kept)
    };
    paths.into_iter().map(keep).collect()
}

/// takes no time, unless they are on different disks
fn link(from: &Path, to: &Path) -> io::Result<()> {
    if !from.symlink_metadata()?.is_dir() {
        return fs::hard_link(from, to).or_else(|_| fs::copy(from, to).map(|_| ()));
    }
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        link(&from.join(&name), &to.join(&name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use file_transfer::Entry;

    use super::*;
    use crate::drag::contents::Listing;

    fn time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_500)
    }

    fn entry(parent: Option<u32>, name: &str, size: Option<u64>) -> Entry {
        Entry {
            name: name.to_owned(),
            parent,
            item: 0,
            folder: size.is_none(),
            size: size.unwrap_or(0),
            modified: time(),
            executable: false,
        }
    }

    /// as a program would describe them, also those with odd names
    fn bytes(entries: &[Entry]) -> Vec<u8> {
        Listing::new(entries).descriptors()
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    #[test]
    fn everything_that_is_described_is_written() {
        let bytes = bytes(&[
            entry(None, "folder", None),
            entry(Some(0), "ä.txt", Some(5_000_000_000)),
            entry(Some(0), "empty", None),
            entry(None, "RE: hello.msg", Some(3)),
            entry(None, "RE: hello.msg", Some(4)),
            // its folder is never mentioned
            entry(None, "other\\deep\\b", Some(1)),
        ]);
        let all = described(&bytes, 6, 4).unwrap();
        let sizes: Vec<_> = all.iter().map(|one| one.size).collect();
        let expected = [None, Some(5_000_000_000), None, Some(3), Some(4), Some(1)];
        assert_eq!(sizes, expected);
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let written = write(&all, base, |index, path| fs::write(path, index.to_string()));
        let expected = ["folder", "RE_ hello.msg", "RE_ hello (2).msg", "other"];
        assert_eq!(written.unwrap(), expected.map(|name| base.join(name)));
        assert_eq!(names(&base.join("folder")), ["empty", "ä.txt"]);
        assert_eq!(fs::read(base.join("folder/ä.txt")).unwrap(), b"1");
        assert_eq!(fs::read(base.join("RE_ hello (2).msg")).unwrap(), b"4");
        assert_eq!(fs::read(base.join("other/deep/b")).unwrap(), b"5");
        let about = fs::metadata(base.join("RE_ hello.msg")).unwrap();
        assert_eq!(about.modified().unwrap(), time());
    }

    #[test]
    fn nothing_is_written_anywhere_else() {
        let bytes = bytes(&[
            entry(None, "..\\..\\up", Some(1)),
            entry(None, "C:\\Windows\\a", Some(1)),
            entry(None, "/etc/b", Some(1)),
            entry(None, "\\\\server\\share\\c", Some(1)),
            entry(None, "file:stream", Some(1)),
        ]);
        let all = described(&bytes, 9, 9).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        fs::create_dir(&base).unwrap();
        write(&all, &base, |_, path| fs::write(path, "")).unwrap();
        assert_eq!(names(temp.path()), ["base"]);
        let expected = ["C_", "_", "etc", "file_stream", "server"];
        assert_eq!(names(&base), expected);
        // the first thing that goes wrong is the end of it
        let failed = write(&all, &base, |_, _| Err(ErrorKind::TimedOut.into()));
        assert_eq!(failed.unwrap_err().kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn what_makes_no_sense_or_is_too_much_is_not_taken() {
        let good = bytes(&[
            entry(None, "a", Some(1)),
            entry(None, "b", None),
            entry(Some(1), "c", Some(1)),
        ]);
        assert_eq!(described(&good, 3, 2).unwrap().len(), 3);
        assert_eq!(described(&good, 2, 2), None);
        assert_eq!(described(&good, 3, 1), None);
        assert_eq!(described(&good[..good.len() - 1], 3, 2), None);
        let mut huge = good.clone();
        huge[..4].copy_from_slice(&[0xFF; 4]);
        assert_eq!(described(&huge, usize::MAX, 9), None);
        assert_eq!(described(&[], 9, 9), None);
        assert_eq!(described(&[0; 700], 9, 9), None);
        assert_eq!(described(&bytes(&[entry(None, "\\", Some(1))]), 9, 9), None);
        // a time that cannot be
        let mut odd = good;
        odd[4 + 56..4 + 64].copy_from_slice(&[0; 8]);
        assert_eq!(described(&odd, 3, 2).unwrap()[0].modified, None);
        odd[4 + 56..4 + 64].copy_from_slice(&[0xFF; 8]);
        assert!(described(&odd, 3, 2).is_some());
    }

    #[test]
    fn files_that_will_be_removed_are_kept() {
        let temp = tempfile::tempdir().unwrap();
        let (theirs, ours) = (temp.path().join("theirs"), temp.path().join("ours"));
        fs::create_dir_all(theirs.join("folder/deep")).unwrap();
        fs::create_dir_all(theirs.join("2")).unwrap();
        fs::create_dir(&ours).unwrap();
        fs::write(theirs.join("folder/deep/file"), "text").unwrap();
        fs::write(theirs.join("a.b.txt"), "one").unwrap();
        fs::write(theirs.join("2/a.b.txt"), "two").unwrap();
        let paths = ["folder", "a.b.txt", "2/a.b.txt"].map(|path| theirs.join(path));
        let kept = keep(paths.to_vec(), &ours).unwrap();
        fs::remove_dir_all(&theirs).unwrap();
        let expected = ["folder", "a.b.txt", "a.b (2).txt"];
        assert_eq!(kept, expected.map(|name| ours.join(name)));
        assert_eq!(fs::read(ours.join("folder/deep/file")).unwrap(), b"text");
        assert_eq!(fs::read(ours.join("a.b (2).txt")).unwrap(), b"two");
        assert!(keep(vec![theirs.join("gone")], &ours).is_err());
        assert!(keep(vec!["/".into()], &ours).is_err());
    }
}
