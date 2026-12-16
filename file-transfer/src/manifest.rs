//! What a peer offers, as far as it is known. Pure.

use crate::{
    names::Names,
    wire::{Malformed, WireEntry},
};
use std::time::{Duration, SystemTime};

/// files and folders in one offer
pub(crate) const MAX_ENTRIES: usize = 500_000;
/// of all names together, as they were sent
pub(crate) const MAX_NAMES: usize = 64 * 1024 * 1024;
/// folders within folders
pub(crate) const MAX_DEPTH: u16 = 64;
/// of all files together; far more than any disk has
const MAX_BYTES: u64 = 1 << 60;
/// The year 2255. Some systems count nanoseconds in 64 bits, which ends in 2262.
const MAX_TIME: u64 = 9_000_000_000_000;

/// A file or folder of an offer. Its index is its position in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Safe to use as a file name on any system, and different from the others in the same
    /// folder.
    pub name: String,
    /// the folder it is in, or `None` for what was chosen by the user
    pub parent: Option<u32>,
    /// the index of the chosen file or folder it belongs to, or its own
    pub item: u32,
    pub folder: bool,
    /// in bytes; 0 for folders
    pub size: u64,
    pub modified: SystemTime,
    pub executable: bool,
}

/// How much an offer contains, as far as it is known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// what the user has chosen; they are the first entries
    pub items: u32,
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    /// links, special files and unreadable ones, which the sender does not offer
    pub left_out: u32,
    /// nothing will be added any more
    pub complete: bool,
}

#[derive(Default)]
pub(crate) struct Manifest {
    entries: Vec<Entry>,
    depths: Vec<u16>,
    /// for each item, what is in it
    members: Vec<Vec<u32>>,
    names: Names,
    name_bytes: usize,
    items_listed: bool,
    summary: Summary,
}

impl Manifest {
    /// The entries up to an invalid one are kept, but the offer should be ended then.
    pub(crate) fn add(&mut self, entry: WireEntry) -> Result<&Entry, Malformed> {
        let index = self.entries.len();
        self.name_bytes += entry.name.len();
        let bytes = self.summary.bytes.checked_add(entry.size);
        if self.summary.complete
            // first what was chosen, then what is in it
            || entry.parent.is_some() != self.items_listed
            || index >= MAX_ENTRIES
            || self.name_bytes > MAX_NAMES
            || bytes.is_none_or(|bytes| bytes > MAX_BYTES)
            || (entry.folder && (entry.size != 0 || entry.executable))
        {
            return Err(Malformed);
        }
        let index = index as u32;
        let (item, depth) = match entry.parent {
            None => {
                self.members.push(Vec::new());
                self.summary.items += 1;
                (index, 0)
            }
            Some(parent) => {
                let folder = self.entries.get(parent as usize).ok_or(Malformed)?;
                let depth = self.depths[parent as usize] + 1;
                if !folder.folder || depth > MAX_DEPTH {
                    return Err(Malformed);
                }
                self.members[folder.item as usize].push(index);
                (folder.item, depth)
            }
        };
        if entry.folder {
            self.summary.folders += 1;
        } else {
            self.summary.files += 1;
        }
        self.summary.bytes += entry.size;
        self.depths.push(depth);
        let modified = Duration::from_millis(entry.modified.min(MAX_TIME));
        self.entries.push(Entry {
            name: self.names.add(entry.parent, &entry.name, entry.folder),
            parent: entry.parent,
            item,
            folder: entry.folder,
            size: entry.size,
            modified: SystemTime::UNIX_EPOCH + modified,
            executable: entry.executable,
        });
        Ok(&self.entries[index as usize])
    }

    pub(crate) fn items_listed(&mut self) -> Result<(), Malformed> {
        if self.items_listed || self.entries.is_empty() {
            return Err(Malformed);
        }
        self.items_listed = true;
        Ok(())
    }

    pub(crate) fn all_listed(&mut self, left_out: u32) -> Result<(), Malformed> {
        if !self.items_listed || self.summary.complete {
            return Err(Malformed);
        }
        self.summary.left_out = left_out;
        self.summary.complete = true;
        self.names = Names::default();
        Ok(())
    }

    pub(crate) fn summary(&self) -> Summary {
        self.summary
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(crate) fn get(&self, index: u32) -> Option<&Entry> {
        self.entries.get(index as usize)
    }

    /// what is in an item, in an order in which folders come before their contents
    pub(crate) fn members(&self, item: u32) -> &[u32] {
        self.members.get(item as usize).map_or(&[], Vec::as_slice)
    }

    /// The names from the item (included) to the entry.
    pub(crate) fn path(&self, index: u32) -> Vec<String> {
        let mut path = Vec::new();
        let mut next = Some(index);
        while let Some(entry) = next.and_then(|index| self.get(index)) {
            path.push(entry.name.clone());
            next = entry.parent;
        }
        path.reverse();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(parent: Option<u32>, folder: bool, name: &str) -> WireEntry {
        WireEntry {
            parent,
            folder,
            executable: false,
            size: if folder { 0 } else { 10 },
            modified: 1000,
            name: name.into(),
        }
    }

    fn with_folder() -> Manifest {
        let mut manifest = Manifest::default();
        manifest.add(entry(None, true, "top")).unwrap();
        manifest.add(entry(None, false, "single")).unwrap();
        manifest.items_listed().unwrap();
        manifest
    }

    #[test]
    fn counts_and_paths() {
        let mut manifest = with_folder();
        manifest.add(entry(Some(0), true, "a/b")).unwrap();
        manifest.add(entry(Some(2), false, "..")).unwrap();
        manifest.add(entry(Some(2), false, "_")).unwrap();
        manifest.all_listed(3).unwrap();
        assert_eq!(manifest.path(4), ["top", "a_b", "_ (2)"]);
        assert_eq!(manifest.members(0), [2, 3, 4]);
        assert_eq!(manifest.members(1), []);
        assert_eq!(manifest.get(3).unwrap().item, 0);
        assert_eq!(
            manifest.summary(),
            Summary {
                items: 2,
                files: 3,
                folders: 2,
                bytes: 30,
                left_out: 3,
                complete: true
            }
        );
    }

    #[test]
    fn order_is_enforced() {
        let mut manifest = Manifest::default();
        assert!(manifest.items_listed().is_err(), "nothing offered");
        assert!(manifest.all_listed(0).is_err());
        assert!(manifest.add(entry(Some(0), false, "x")).is_err());
        let mut manifest = with_folder();
        assert!(manifest.add(entry(None, false, "late")).is_err());
        assert!(manifest.items_listed().is_err());
        manifest.all_listed(0).unwrap();
        assert!(manifest.add(entry(Some(0), false, "late")).is_err());
        assert!(manifest.all_listed(0).is_err());
    }

    #[test]
    fn parents_have_to_be_folders_that_came_before() {
        for parent in [1, 2, 3, u32::MAX - 1] {
            let mut manifest = with_folder();
            assert!(manifest.add(entry(Some(parent), true, "x")).is_err());
        }
    }

    #[test]
    fn folders_have_no_size() {
        let mut manifest = Manifest::default();
        let mut folder = entry(None, true, "x");
        folder.size = 1;
        assert!(manifest.add(folder).is_err());
    }

    #[test]
    fn depth_is_limited() {
        let mut manifest = with_folder();
        let mut parent = 0;
        for _ in 0..MAX_DEPTH {
            manifest.add(entry(Some(parent), true, "x")).unwrap();
            parent = manifest.entries().len() as u32 - 1;
        }
        assert!(manifest.add(entry(Some(parent), false, "x")).is_err());
    }

    #[test]
    fn number_names_and_sizes_are_limited() {
        let mut manifest = with_folder();
        // filled up without the checks, which take long without optimization
        let filler = manifest.entries[1].clone();
        manifest.entries.resize(MAX_ENTRIES - 1, filler);
        manifest.depths.resize(MAX_ENTRIES - 1, 0);
        manifest.add(entry(Some(0), false, "last")).unwrap();
        assert!(manifest.add(entry(Some(0), false, "x")).is_err());

        let mut manifest = with_folder();
        manifest.name_bytes = MAX_NAMES - 5;
        manifest.add(entry(Some(0), true, "12345")).unwrap();
        assert!(manifest.add(entry(Some(0), true, "6")).is_err());

        let mut manifest = with_folder();
        let mut huge = entry(Some(0), false, "huge");
        huge.size = u64::MAX;
        assert!(manifest.add(huge.clone()).is_err(), "overflow");
        huge.size = MAX_BYTES;
        assert!(manifest.add(huge).is_err());
    }

    #[test]
    fn any_time_is_usable() {
        let mut manifest = Manifest::default();
        let mut late = entry(None, false, "x");
        late.modified = u64::MAX;
        let modified = manifest.add(late).unwrap().modified;
        assert_eq!(
            modified.duration_since(SystemTime::UNIX_EPOCH).unwrap(),
            Duration::from_millis(MAX_TIME)
        );
    }
}
