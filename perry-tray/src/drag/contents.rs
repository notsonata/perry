//! Files and folders for a system that asks for contents instead of naming a place to save
//! them, as Windows does: what is told about them, and reading them. Pure.

use std::time::SystemTime;

use file_transfer::Entry;

use super::system::{Contents, Unsaved};

/// More than this cannot be described: that takes 592 bytes for each, which are copied from
/// one program to the other at once.
pub const MAX_LISTED: usize = 100_000;
/// in UTF-16 units, without the zero at the end
const MAX_PATH: usize = 259;
/// of one `FILEDESCRIPTORW`
pub const DESCRIPTOR: usize = 592;
/// what is read at once to get to a later place
const SKIP: usize = 64 * 1024;

/// a file or folder in what is dragged
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// its number in the offer
    pub entry: u32,
    /// from the item on, with `\` in between
    pub path: String,
    /// `None` for a folder
    pub size: Option<u64>,
    pub modified: SystemTime,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// folders come before what is in them
    pub entries: Vec<Listed>,
    /// how many files cannot be described, as their path is too long
    pub too_long: u32,
}

impl Listing {
    /// of everything that is offered
    pub fn new(all: &[Entry]) -> Self {
        let mut listing = Self::default();
        // Those of folders. What is in one that is left out is left out as well, so this
        // stays small, however deep the folders are.
        let mut paths: Vec<Option<String>> = Vec::with_capacity(all.len());
        for (entry, index) in all.iter().zip(0..) {
            let path = match entry.parent {
                None => Some(entry.name.clone()),
                Some(parent) => paths
                    .get(parent as usize)
                    .and_then(Option::as_ref)
                    .map(|folder| format!("{folder}\\{}", entry.name)),
            };
            let path = path.filter(|path| path.encode_utf16().count() <= MAX_PATH);
            match &path {
                Some(path) => listing.entries.push(Listed {
                    entry: index,
                    path: path.clone(),
                    size: (!entry.folder).then_some(entry.size),
                    modified: entry.modified,
                }),
                None => listing.too_long += u32::from(!entry.folder),
            }
            paths.push(path.filter(|_| entry.folder));
        }
        listing
    }

    pub fn files(&self) -> usize {
        self.entries.iter().filter(|e| e.size.is_some()).count()
    }

    pub fn bytes(&self) -> u64 {
        let sizes = self.entries.iter().filter_map(|entry| entry.size);
        sizes.fold(0, u64::saturating_add)
    }

    /// A `FILEGROUPDESCRIPTORW`: how many there are, and a `FILEDESCRIPTORW` for each.
    pub fn descriptors(&self) -> Vec<u8> {
        const ATTRIBUTES: u32 = 0x4;
        const WRITE_TIME: u32 = 0x20;
        const FILE_SIZE: u32 = 0x40;
        const PROGRESS: u32 = 0x4000;
        const UNICODE: u32 = 0x8000_0000;
        const FOLDER: u32 = 0x10;
        const NORMAL: u32 = 0x80;

        let mut bytes = Vec::with_capacity(4 + self.entries.len() * DESCRIPTOR);
        bytes.extend((self.entries.len() as u32).to_le_bytes());
        for entry in &self.entries {
            let end = bytes.len() + DESCRIPTOR;
            let common = ATTRIBUTES | WRITE_TIME | PROGRESS | UNICODE;
            let (flags, attributes) = match entry.size {
                Some(_) => (common | FILE_SIZE, NORMAL),
                None => (common, FOLDER),
            };
            bytes.extend(flags.to_le_bytes());
            // an identifier, a size and a place for icons
            bytes.extend([0; 32]);
            bytes.extend(attributes.to_le_bytes());
            // created and last used
            bytes.extend([0; 16]);
            // the lower half comes first, as in any number
            bytes.extend(file_time(entry.modified).to_le_bytes());
            let size = entry.size.unwrap_or(0);
            bytes.extend(((size >> 32) as u32).to_le_bytes());
            bytes.extend((size as u32).to_le_bytes());
            // short enough, see `new`; the rest is zero
            bytes.extend(entry.path.encode_utf16().flat_map(u16::to_le_bytes));
            bytes.resize(end, 0);
        }
        bytes
    }
}

/// in seconds since 1601
pub const UNTIL_1970: u64 = 11_644_473_600;

/// in steps of 100 ns since 1601
fn file_time(time: SystemTime) -> u64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    let since = since.unwrap_or_default();
    (since.as_secs() + UNTIL_1970) * 10_000_000 + u64::from(since.subsec_nanos() / 100)
}

/// A `CF_HDROP` of these paths, as UTF-16.
pub fn drop_files(paths: impl IntoIterator<Item = Vec<u16>>) -> Vec<u8> {
    // DROPFILES: where the list begins, a point, two switches
    let mut bytes = [20u32, 0, 0, 0, 1].map(u32::to_le_bytes).concat();
    for path in paths {
        bytes.extend(path.into_iter().chain([0]).flat_map(u16::to_le_bytes));
    }
    // an empty one ends the list
    bytes.extend([0, 0]);
    bytes
}

/// The paths in a `CF_HDROP`, as UTF-16. `None` if it is not one, or if there are more than
/// `most`. It comes from another program, so nothing in it is relied on.
pub fn dropped_paths(bytes: &[u8], most: usize) -> Option<Vec<Vec<u16>>> {
    let number = |at: usize| {
        let four = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes(four.try_into().ok()?))
    };
    // DROPFILES: where the list begins, a point, two switches
    let (start, wide) = (number(0)? as usize, number(16)? != 0);
    let list = bytes.get(start.max(20)..)?;
    let units: Vec<u16> = match wide {
        true => list
            .as_chunks()
            .0
            .iter()
            .map(|two| u16::from_le_bytes(*two))
            .collect(),
        // only from very old programs; other letters depend on the settings of the system
        false => {
            let end = list.windows(2).position(|two| two == [0, 0])?;
            let list = &list[..end + 2];
            list.is_ascii()
                .then(|| list.iter().map(|byte| u16::from(*byte)).collect())?
        }
    };
    let mut paths = Vec::new();
    for path in units.split(|unit| *unit == 0) {
        // an empty one ends the list
        if path.is_empty() {
            return (!paths.is_empty()).then_some(paths);
        }
        if paths.len() == most {
            return None;
        }
        paths.push(path.to_vec());
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Start,
    Here,
    End,
}

/// Reads a file that comes from its beginning to its end only, for programs that may go to
/// and fro. The contents are opened when they are first needed.
pub struct Cursor {
    size: u64,
    position: u64,
    /// and how far they were read
    open: Option<(Contents, u64)>,
    failed: Option<Unsaved>,
}

impl Cursor {
    pub fn new(size: u64) -> Self {
        Self {
            size,
            position: 0,
            open: None,
            failed: None,
        }
    }

    /// Returns the new position, never behind the end; `None` if it would be before the start.
    pub fn seek(&mut self, from: Origin, by: i64) -> Option<u64> {
        let start = match from {
            Origin::Start => 0,
            Origin::Here => self.position,
            Origin::End => self.size,
        };
        self.position = start.checked_add_signed(by)?.min(self.size);
        Some(self.position)
    }

    /// Fills the buffer, or as much of it as there is until the end. After an error, there
    /// are only errors, so that nobody takes what came before for the whole file.
    pub fn read(
        &mut self,
        buffer: &mut [u8],
        open: impl FnMut() -> Result<Contents, Unsaved>,
    ) -> Result<usize, Unsaved> {
        if let Some(why) = &self.failed {
            return Err(why.clone());
        }
        self.try_read(buffer, open).inspect_err(|why| {
            self.failed = Some(why.clone());
            self.open = None;
        })
    }

    fn try_read(
        &mut self,
        buffer: &mut [u8],
        mut open: impl FnMut() -> Result<Contents, Unsaved>,
    ) -> Result<usize, Unsaved> {
        let left = self.size - self.position;
        let wanted = usize::try_from(left).map_or(buffer.len(), |left| left.min(buffer.len()));
        // an empty file has to be opened as well, as it can be gone
        if wanted == 0 && (self.size > 0 || self.open.is_some()) {
            return Ok(0);
        }
        if self
            .open
            .as_ref()
            .is_some_and(|(_, at)| *at > self.position)
        {
            self.open = None;
        }
        let (contents, at) = match &mut self.open {
            Some(open) => open,
            none => none.insert((open()?, 0)),
        };
        let mut fill = |buffer: &mut [u8]| {
            let mut filled = 0;
            while filled < buffer.len() {
                let rest = &mut buffer[filled..];
                let most = rest.len();
                match contents(rest)?.min(most) {
                    0 => return Err(Unsaved::Failed("it ended too early".to_owned())),
                    count => filled += count,
                }
            }
            *at += filled as u64;
            Ok(*at)
        };
        if self.position > 0 {
            let mut skipped = fill(&mut [])?;
            let mut buffer = Vec::new();
            while skipped < self.position {
                let most = (self.position - skipped).min(SKIP as u64) as usize;
                buffer.resize(most, 0);
                skipped = fill(&mut buffer)?;
            }
        }
        fill(&mut buffer[..wanted])?;
        self.position += wanted as u64;
        Ok(wanted)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::*;

    const GB: u64 = 1_000_000_000;

    fn entry(parent: Option<u32>, name: &str, size: Option<u64>) -> Entry {
        Entry {
            name: name.to_owned(),
            parent,
            item: 0,
            folder: size.is_none(),
            size: size.unwrap_or(0),
            modified: SystemTime::UNIX_EPOCH + Duration::from_millis(1500),
            executable: false,
        }
    }

    #[test]
    fn everything_in_folders_is_listed_with_its_path() {
        let listing = Listing::new(&[
            entry(None, "Photos", None),
            entry(None, "notes.txt", Some(0)),
            entry(Some(0), "empty", None),
            entry(Some(0), "2026", None),
            entry(Some(3), "ä.jpg", Some(6 * GB)),
        ]);
        let listed: Vec<_> = listing
            .entries
            .iter()
            .map(|e| (e.entry, e.path.as_str(), e.size))
            .collect();
        assert_eq!(
            listed,
            [
                (0, "Photos", None),
                (1, "notes.txt", Some(0)),
                (2, "Photos\\empty", None),
                (3, "Photos\\2026", None),
                (4, "Photos\\2026\\ä.jpg", Some(6 * GB)),
            ]
        );
        assert_eq!((listing.files(), listing.bytes()), (2, 6 * GB));
        assert_eq!(listing.too_long, 0);
    }

    #[test]
    fn paths_that_are_too_long_are_counted_and_left_out() {
        let long = "x".repeat(200);
        let listing = Listing::new(&[
            entry(None, &long, None),
            // 259 and 260 with what is before it
            entry(Some(0), &"y".repeat(58), Some(1)),
            entry(Some(0), &"y".repeat(59), Some(1)),
            entry(Some(0), &long, None),
            entry(Some(3), "a", Some(1)),
            // two units each
            entry(None, &"👩".repeat(130), Some(1)),
        ]);
        let entries: Vec<_> = listing.entries.iter().map(|e| e.entry).collect();
        assert_eq!(entries, [0, 1]);
        assert_eq!(listing.too_long, 3);
        assert_eq!(listing.descriptors().len(), 4 + 2 * DESCRIPTOR);
    }

    #[test]
    fn descriptors_say_what_there_is() {
        let listing = Listing::new(&[
            entry(None, "folder", None),
            entry(Some(0), "ä", Some(5 * GB)),
        ]);
        let bytes = listing.descriptors();
        let number = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        assert_eq!(number(0), 2);
        assert_eq!(bytes.len(), 4 + 2 * DESCRIPTOR);
        let (folder, file) = (4, 4 + DESCRIPTOR);
        assert_eq!(number(folder), 0x8000_4024);
        assert_eq!(number(folder + 36), 0x10);
        assert_eq!(number(file), 0x8000_4064);
        assert_eq!(number(file + 36), 0x80);
        let time = u64::from(number(file + 60)) << 32 | u64::from(number(file + 56));
        assert_eq!(time, 116_444_736_015_000_000);
        let size = u64::from(number(file + 64)) << 32 | u64::from(number(file + 68));
        assert_eq!(size, 5 * GB);
        let name: Vec<u16> = bytes[file + 72..file + DESCRIPTOR]
            .chunks(2)
            .map(|two| u16::from_le_bytes([two[0], two[1]]))
            .take_while(|unit| *unit != 0)
            .collect();
        assert_eq!(String::from_utf16(&name).unwrap(), "folder\\ä");
    }

    fn raw(start: u32, wide: bool, list: &[u8]) -> Vec<u8> {
        let mut bytes = start.to_le_bytes().to_vec();
        bytes.extend([0; 12]);
        bytes.extend(u32::from(wide).to_le_bytes());
        bytes.extend(list);
        bytes
    }

    #[test]
    fn paths_of_another_program() {
        let wide = |text: &str| -> Vec<u8> {
            let units = text.encode_utf16();
            units.flat_map(u16::to_le_bytes).collect()
        };
        let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        let list = wide("C:\\ä.txt\0D:\\b\0\0rest");
        let expected = Some(vec![units("C:\\ä.txt"), units("D:\\b")]);
        assert_eq!(dropped_paths(&raw(20, true, &list), 2), expected);
        assert_eq!(dropped_paths(&raw(20, true, &list), 1), None);
        let ours = drop_files([units("C:\\ä.txt"), units("D:\\b")]);
        assert_eq!(dropped_paths(&ours, 2), expected);
        let old = raw(20, false, b"C:\\a\0D:\\b\0\0\xff");
        let expected = Some(vec![units("C:\\a"), units("D:\\b")]);
        assert_eq!(dropped_paths(&old, 9), expected);

        for broken in [
            vec![],
            vec![0; 19],
            raw(20, true, &[]),
            raw(20, true, &[0, 0]),
            raw(u32::MAX, true, &list),
            // no end
            raw(20, true, &wide("C:\\a")),
            raw(20, true, &wide("C:\\a\0")[..9]),
            raw(20, false, b"C:\\a\0"),
            raw(20, false, b"C:\\\xe4\0\0"),
        ] {
            assert_eq!(dropped_paths(&broken, 9), None, "{broken:?}");
        }
    }

    /// `size` bytes that count up, in small pieces; fails at `until`
    fn counting(until: u64) -> Contents {
        let mut at = 0;
        Box::new(move |buffer| {
            if at == until {
                return Err(Unsaved::Failed("gone".to_owned()));
            }
            let count = buffer.len().min(7).min((until - at) as usize);
            for byte in &mut buffer[..count] {
                *byte = at as u8;
                at += 1;
            }
            Ok(count)
        })
    }

    #[test]
    fn reading_fills_the_buffer_until_the_end() {
        let mut cursor = Cursor::new(25);
        let mut buffer = [0; 10];
        let mut all: Vec<u8> = Vec::new();
        for expected in [10, 10, 5, 0, 0] {
            let read = cursor.read(&mut buffer, || Ok(counting(25)));
            assert_eq!(read, Ok(expected));
            all.extend(&buffer[..expected]);
        }
        assert_eq!(all, (0..25).collect::<Vec<u8>>());
    }

    #[test]
    fn an_error_is_never_a_short_file() {
        let mut cursor = Cursor::new(100);
        let mut buffer = [0; 30];
        let failed = Err(Unsaved::Failed("gone".to_owned()));
        assert_eq!(cursor.read(&mut buffer, || Ok(counting(50))), Ok(30));
        assert_eq!(cursor.read(&mut buffer, || Ok(counting(50))), failed);
        // and it stays, also for the end and the beginning
        assert_eq!(cursor.read(&mut buffer, || Ok(counting(100))), failed);
        cursor.seek(Origin::Start, 0);
        assert_eq!(cursor.read(&mut buffer, || Ok(counting(100))), failed);
        // less than announced
        let mut cursor = Cursor::new(100);
        let read = cursor.read(&mut buffer, || Ok(Box::new(|_| Ok(0))));
        assert!(matches!(read, Err(Unsaved::Failed(_))));
        let mut cursor = Cursor::new(100);
        let read = cursor.read(&mut buffer, || Err(Unsaved::Cancelled));
        assert_eq!(read, Err(Unsaved::Cancelled));
    }

    #[test]
    fn an_empty_file_is_opened_once() {
        let opened = AtomicUsize::new(0);
        let mut cursor = Cursor::new(0);
        for _ in 0..3 {
            let read = cursor.read(&mut [0; 8], || {
                opened.fetch_add(1, Ordering::Relaxed);
                Ok(Box::new(|_| Ok(0)))
            });
            assert_eq!(read, Ok(0));
        }
        assert_eq!(opened.into_inner(), 1);
    }

    #[test]
    fn going_to_another_place() {
        let opened = Arc::new(AtomicUsize::new(0));
        let mut cursor = Cursor::new(200);
        let read = |cursor: &mut Cursor| {
            let mut buffer = [0; 4];
            let count = cursor.read(&mut buffer, || {
                opened.fetch_add(1, Ordering::Relaxed);
                Ok(counting(200))
            });
            buffer[..count.unwrap()].to_vec()
        };
        // how large it is, and back
        assert_eq!(cursor.seek(Origin::End, 0), Some(200));
        assert_eq!(cursor.seek(Origin::Start, 0), Some(0));
        assert_eq!(read(&mut cursor), [0, 1, 2, 3]);
        assert_eq!(cursor.seek(Origin::Here, 96), Some(100));
        assert_eq!(read(&mut cursor), [100, 101, 102, 103]);
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert_eq!(cursor.seek(Origin::Start, 50), Some(50));
        assert_eq!(read(&mut cursor), [50, 51, 52, 53]);
        assert_eq!(opened.load(Ordering::Relaxed), 2);
        assert_eq!(cursor.seek(Origin::End, -2), Some(198));
        assert_eq!(read(&mut cursor), [198, 199]);

        assert_eq!(cursor.seek(Origin::Here, i64::MIN), None);
        assert_eq!(cursor.seek(Origin::End, i64::MAX), Some(200));
        assert!(read(&mut cursor).is_empty());
        // over 4 GB
        let mut large = Cursor::new(6 * GB);
        assert_eq!(large.seek(Origin::End, -1), Some(6 * GB - 1));
    }
}
