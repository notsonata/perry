//! Writing files that arrive.
//!
//! What arrives is collected in a hidden folder next to where it will be, the "staging
//! folder", and is put into its place when it is complete. Until then, there is an empty
//! file or folder with the final name, the "placeholder". So a partial file never has the
//! name of a complete one, whatever happens, and the name is reserved.
//!
//! ```text
//! Downloads/
//!     photo.jpg                        placeholder, 0 bytes
//!     .perry-incoming-0123456789abcdef/
//!         lock                         locked as long as the transfer runs
//!         3.claim                      which placeholder belongs to item 3
//!         3                            its contents so far
//! ```
//!
//! # Links
//!
//! Every file and folder is created by a single name within an open folder, and it is an
//! error if the name exists, also as a link. Subfolders are opened one by one, never
//! through a link (`O_NOFOLLOW` on Unix; `FILE_FLAG_OPEN_REPARSE_POINT` and a check of the
//! opened handle on Windows). An open folder stays the same folder if something else gets
//! its name: on Unix because names are looked up in the open folder (`openat`), on Windows
//! because `NtCreateFile` does that too, and because a folder that is open without
//! `FILE_SHARE_DELETE` cannot be renamed, nor can those above it. What remains there:
//! subfolders are created by their path, and a program of the same user could turn an empty
//! subfolder into a junction in the moment before that. It would gain an empty folder.

use crate::{
    names::{STAGING_PREFIX, numbered},
    system,
};
use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt, SystemTimeSpec};
use cap_std::{
    ambient_authority,
    fs::{Dir, DirBuilder, Metadata, OpenOptions},
};
use std::{
    collections::hash_map::RandomState,
    fs::{File, TryLockError},
    hash::{BuildHasher, Hasher},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

const LOCK: &str = "lock";
const CLAIM: &str = ".claim";
/// how often another name is tried
const MAX_TRIES: usize = 10_000;
/// A staging folder without a lock file may just be created.
const NEW: Duration = Duration::from_secs(60);

/// A folder files are written to, with its staging folder, which is removed on drop.
pub(crate) struct Place {
    dest: Dir,
    path: PathBuf,
    staging_name: String,
    /// `None` only while it is dropped, as open folders cannot be removed on Windows
    open: Option<(Dir, File)>,
}

impl Place {
    pub(crate) fn open(folder: &Path) -> io::Result<Arc<Self>> {
        let path = std::path::absolute(folder)?;
        let dest = Dir::open_ambient_dir(&path, ambient_authority())?;
        let staging_name = format!(
            "{STAGING_PREFIX}{:016x}",
            RandomState::new().build_hasher().finish()
        );
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use cap_std::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        dest.create_dir_with(&staging_name, builder.recursive(false))?;
        let mut place = Self {
            dest,
            path,
            staging_name,
            open: None,
        };
        // from here on, it is removed if something fails
        let staging = place.dest.open_dir_nofollow(&place.staging_name)?;
        let lock = staging.open_with(LOCK, &create_new())?.into_std();
        if let Err(TryLockError::Error(e)) = lock.try_lock() {
            log::debug!("the file system does not support locks: {e}");
        }
        system::hide(&place.path.join(&place.staging_name));
        place.open = Some((staging, lock));
        Ok(Arc::new(place))
    }

    fn staging(&self) -> io::Result<&Dir> {
        let open = self.open.as_ref().ok_or(io::ErrorKind::NotFound)?;
        Ok(&open.0)
    }

    /// Creates a placeholder with this name, or with a number if the name is taken.
    pub(crate) fn claim(
        self: &Arc<Self>,
        item: u32,
        name: &str,
        folder: bool,
    ) -> io::Result<Claim> {
        let placeholder = self.create_placeholder(item, name, folder)?;
        Ok(Claim {
            place: self.clone(),
            item,
            folder,
            wanted: name.to_owned(),
            placeholder: Mutex::new(Some(placeholder)),
        })
    }

    fn create_placeholder(&self, item: u32, name: &str, folder: bool) -> io::Result<Placeholder> {
        for number in 1..=MAX_TRIES {
            let name = numbered(name, folder, number);
            let created = if folder {
                self.dest.create_dir(&name)
            } else {
                self.dest.open_with(&name, &create_new()).map(drop)
            };
            match created {
                Err(e) if is_taken(&e, &self.dest, &name) => continue,
                result => result?,
            }
            let metadata = self.dest.symlink_metadata(&name)?;
            let placeholder = Placeholder {
                id: (metadata.dev(), metadata.ino()),
                name,
                folder,
            };
            let record = self.record(item, &placeholder);
            if let Err(e) = record {
                placeholder.remove(&self.dest);
                return Err(e);
            }
            return Ok(placeholder);
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// for [`clean_up`]
    fn record(&self, item: u32, placeholder: &Placeholder) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        options.follow(FollowSymlinks::No);
        let mut file = self
            .staging()?
            .open_with(format!("{item}{CLAIM}"), &options)?;
        file.write_all(placeholder.to_record().as_bytes())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.open = None;
        if let Err(e) = self.dest.remove_dir_all(&self.staging_name) {
            log::warn!("could not remove a temporary folder: {e}");
        }
    }
}

fn create_new() -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .follow(FollowSymlinks::No);
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        // see `system::mark`
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    options
}

/// Windows says "access denied" if a folder has the name of a new file.
fn is_taken(e: &io::Error, dir: &Dir, name: &str) -> bool {
    e.kind() == io::ErrorKind::AlreadyExists
        || (e.kind() == io::ErrorKind::PermissionDenied && dir.symlink_metadata(name).is_ok())
}

struct Placeholder {
    name: String,
    folder: bool,
    /// volume and file
    id: (u64, u64),
}

impl Placeholder {
    fn to_record(&self) -> String {
        let kind = if self.folder { "folder" } else { "file" };
        format!("{} {} {kind} {}", self.id.0, self.id.1, self.name)
    }

    fn from_record(record: &str) -> Option<Self> {
        let mut parts = record.splitn(4, ' ');
        let id = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        let folder = match parts.next()? {
            "folder" => true,
            "file" => false,
            _ => return None,
        };
        let name = parts.next()?;
        let mut components = Path::new(name).components();
        match (components.next()?, components.next()) {
            (Component::Normal(only), None) if only == name => Some(Self {
                name: name.to_owned(),
                folder,
                id,
            }),
            _ => None,
        }
    }

    /// whether this is it, and nobody has put anything into it
    fn is(&self, metadata: &Metadata) -> bool {
        (metadata.dev(), metadata.ino()) == self.id
            && metadata.is_dir() == self.folder
            && (self.folder || metadata.len() == 0)
    }

    fn is_in_place(&self, dest: &Dir) -> bool {
        let metadata = dest.symlink_metadata(&self.name);
        metadata.is_ok_and(|metadata| self.is(&metadata))
    }

    fn remove(&self, dest: &Dir) {
        if !self.is_in_place(dest) {
            return;
        }
        // a folder is only removed if it is empty
        let removed = if self.folder {
            dest.remove_dir(&self.name)
        } else {
            dest.remove_file(&self.name)
        };
        if let Err(e) = removed {
            log::warn!("could not remove a placeholder: {e}");
        }
    }
}

/// A reserved name, for one item. The placeholder is removed on drop, unless the item was
/// put into its place.
pub(crate) struct Claim {
    place: Arc<Place>,
    item: u32,
    folder: bool,
    wanted: String,
    placeholder: Mutex<Option<Placeholder>>,
}

/// what has to be known about a file or folder to create it
#[derive(Clone)]
pub(crate) struct NewFile {
    /// Below the item. Empty for the item itself.
    pub(crate) path: Vec<String>,
    pub(crate) modified: SystemTime,
    pub(crate) executable: bool,
}

impl Claim {
    pub(crate) fn path(&self) -> PathBuf {
        let placeholder = crate::lock(&self.placeholder);
        let name = placeholder.as_ref().map_or(&self.wanted, |p| &p.name);
        self.place.path.join(name)
    }

    /// the folder a file is in, and its name there
    fn locate<'a>(&self, path: &'a [String]) -> io::Result<(Dir, std::borrow::Cow<'a, str>)> {
        let staging = self.place.staging()?;
        let item = self.item.to_string();
        let Some((name, folders)) = path.split_last() else {
            return Ok((staging.try_clone()?, item.into()));
        };
        let mut dir = staging.open_dir_nofollow(item)?;
        for folder in folders {
            dir = dir.open_dir_nofollow(folder)?;
        }
        Ok((dir, name.into()))
    }

    pub(crate) fn create_folder(&self, path: &[String]) -> io::Result<()> {
        let (parent, name) = self.locate(path)?;
        parent.create_dir(&*name)?;
        // programs on macOS are folders
        #[cfg(target_os = "macos")]
        system::mark(&parent.open_dir_nofollow(&*name)?.into_std_file())?;
        Ok(())
    }

    /// After everything is in it, as that changes its time.
    pub(crate) fn finish_folder(&self, path: &[String], modified: SystemTime) -> io::Result<()> {
        let (parent, name) = self.locate(path)?;
        let modified = SystemTimeSpec::Absolute(cap_std::time::SystemTime::from_std(modified));
        parent.set_symlink_times(&*name, None, Some(modified))
    }

    /// `fill` writes the contents. If that fails, nothing is left of the file.
    pub(crate) fn create_file<E: From<io::Error>>(
        &self,
        new: &NewFile,
        fill: impl FnOnce(&mut File) -> Result<(), E>,
    ) -> Result<(), E> {
        let (parent, name) = self.locate(&new.path)?;
        let options = create_new();
        // less what the umask takes away; there is no such thing on Windows
        let mode = if new.executable { 0o777 } else { 0o666 };
        #[cfg(unix)]
        let options = {
            use cap_std::fs::OpenOptionsExt;
            let mut options = options;
            options.mode(mode);
            options
        };
        #[cfg(not(unix))]
        let _ = mode;
        let mut file = parent.open_with(&*name, &options)?.into_std();
        let result = fill(&mut file).and_then(|()| {
            system::mark(&file)?;
            file.set_modified(new.modified)?;
            Ok(())
        });
        drop(file);
        if result.is_err() {
            if let Err(e) = parent.remove_file(&*name) {
                log::warn!("could not remove an incomplete file: {e}");
            }
        }
        result
    }

    /// Puts the item into its place. If something happened to the placeholder, it gets
    /// another name instead, so that nothing is overwritten and nothing is lost.
    pub(crate) fn finish(&self) -> io::Result<PathBuf> {
        let mut placeholder = crate::lock(&self.placeholder);
        for _ in 0..10 {
            let Some(current) = placeholder.as_ref() else {
                return Err(io::ErrorKind::NotFound.into());
            };
            if self.replace(current)? {
                let path = self.place.path.join(&current.name);
                *placeholder = None;
                return Ok(path);
            }
            log::info!("a placeholder was changed, using another name");
            let place = &self.place;
            *placeholder = Some(place.create_placeholder(self.item, &self.wanted, self.folder)?);
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// `false` if there is something else in the place of the placeholder
    fn replace(&self, placeholder: &Placeholder) -> io::Result<bool> {
        let (staging, dest) = (self.place.staging()?, &self.place.dest);
        let (item, name) = (&*self.item.to_string(), &*placeholder.name);
        if !placeholder.is_in_place(dest) {
            return Ok(false);
        }
        // Nothing can be lost between the look and the exchange: if it was something else,
        // it is put back. Where there is no exchange, this gap of microseconds remains.
        match system::exchange((staging, item), (dest, name)) {
            Ok(true) => {
                let replaced = staging.symlink_metadata(item)?;
                let empty =
                    !self.folder || staging.open_dir_nofollow(item)?.entries()?.next().is_none();
                if placeholder.is(&replaced) && empty {
                    return Ok(true);
                }
                system::exchange((staging, item), (dest, name))?;
                return Ok(false);
            }
            Ok(false) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
        if self.folder && dest.remove_dir(name).is_err() {
            // not empty any more
            return Ok(false);
        }
        patiently(|| staging.rename(item, dest, name))?;
        Ok(true)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let placeholder = crate::lock(&self.placeholder).take();
        if let Some(placeholder) = placeholder {
            placeholder.remove(&self.place.dest);
        }
    }
}

/// On Windows, a new file can be open in a virus scanner for a moment.
fn patiently(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut tries = if cfg!(windows) { 40 } else { 0 };
    loop {
        match action() {
            Err(e) if tries > 0 && is_in_use(&e) => {
                tries -= 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

fn is_in_use(e: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

/// Removes what a crash has left behind in a folder that files were written to: temporary
/// folders and the empty placeholders that belong to them. What a running transfer uses
/// stays. Returns how many transfers were cleaned up.
pub fn clean_up(folder: &Path) -> io::Result<usize> {
    let dest = Dir::open_ambient_dir(folder, ambient_authority())?;
    let mut cleaned = 0;
    for entry in dest.entries()? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        if !is_staging_name(&name) {
            continue;
        }
        match clean_up_staging(&dest, &name) {
            Ok(removed) => cleaned += usize::from(removed),
            Err(e) => log::warn!("could not remove an old temporary folder: {e}"),
        }
    }
    Ok(cleaned)
}

fn is_staging_name(name: &str) -> bool {
    name.strip_prefix(STAGING_PREFIX).is_some_and(|rest| {
        rest.len() == 16 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn clean_up_staging(dest: &Dir, name: &str) -> io::Result<bool> {
    let metadata = dest.symlink_metadata(name)?;
    if !metadata.is_dir() {
        return Ok(false);
    }
    let staging = dest.open_dir_nofollow(name)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).follow(FollowSymlinks::No);
    let lock = match staging.open_with(LOCK, &options) {
        Ok(lock) => lock.into_std(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let age = metadata.modified()?.into_std().elapsed();
            if age.is_ok_and(|age| age < NEW) {
                return Ok(false);
            }
            drop(staging);
            dest.remove_dir_all(name)?;
            return Ok(true);
        }
        Err(e) => return Err(e),
    };
    if let Err(TryLockError::WouldBlock) = lock.try_lock() {
        return Ok(false);
    }
    for entry in staging.entries()? {
        let entry = entry?.file_name();
        if !entry.to_string_lossy().ends_with(CLAIM) {
            continue;
        }
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        let record = staging
            .open_with(entry, &options)
            .and_then(|file| io::read_to_string(io::Read::take(file, 4096)));
        if let Some(placeholder) = record.ok().and_then(|r| Placeholder::from_record(&r)) {
            placeholder.remove(dest);
        }
    }
    drop((staging, lock));
    dest.remove_dir_all(name)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn new_file(path: &[&str]) -> NewFile {
        NewFile {
            path: path.iter().map(|s| s.to_string()).collect(),
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000),
            executable: false,
        }
    }

    fn write(claim: &Claim, path: &[&str], text: &str) -> io::Result<()> {
        claim.create_file(&new_file(path), |file| file.write_all(text.as_bytes()))
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_placeholder_becomes_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let place = Place::open(temp.path()).unwrap();
        let claim = place.claim(0, "a.txt", false).unwrap();
        let path = temp.path().join("a.txt");
        assert_eq!(claim.path(), path);
        assert_eq!(fs::read(&path).unwrap(), b"");
        write(&claim, &[], "contents").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"", "not before it is complete");
        assert_eq!(claim.finish().unwrap(), path);
        drop((claim, place));
        assert_eq!(fs::read(&path).unwrap(), b"contents");
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(modified, new_file(&[]).modified);
        assert_eq!(names(temp.path()), ["a.txt"]);
    }

    #[test]
    fn nothing_is_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.txt"), "mine").unwrap();
        fs::create_dir(temp.path().join("a (2).txt")).unwrap();
        fs::create_dir(temp.path().join("b.c")).unwrap();
        let place = Place::open(temp.path()).unwrap();
        let file = place.claim(0, "a.txt", false).unwrap();
        let folder = place.claim(1, "b.c", true).unwrap();
        write(&file, &[], "new").unwrap();
        folder.create_folder(&[]).unwrap();
        write(&folder, &["x"], "x").unwrap();
        assert_eq!(file.finish().unwrap(), temp.path().join("a (3).txt"));
        assert_eq!(folder.finish().unwrap(), temp.path().join("b.c (2)"));
        drop((file, folder, place));
        assert_eq!(fs::read(temp.path().join("a.txt")).unwrap(), b"mine");
        assert_eq!(fs::read(temp.path().join("b.c (2)/x")).unwrap(), b"x");
        assert_eq!(
            names(temp.path()),
            ["a (2).txt", "a (3).txt", "a.txt", "b.c", "b.c (2)"]
        );
    }

    #[test]
    fn a_changed_placeholder_is_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let place = Place::open(temp.path()).unwrap();
        let written = place.claim(0, "written", false).unwrap();
        let replaced = place.claim(1, "replaced", false).unwrap();
        let removed = place.claim(2, "removed", false).unwrap();
        let used = place.claim(3, "used", true).unwrap();
        for claim in [&written, &replaced, &removed] {
            write(claim, &[], "new").unwrap();
        }
        used.create_folder(&[]).unwrap();
        fs::write(temp.path().join("written"), "mine").unwrap();
        fs::write(temp.path().join("other"), "").unwrap();
        fs::rename(temp.path().join("other"), temp.path().join("replaced")).unwrap();
        fs::remove_file(temp.path().join("removed")).unwrap();
        fs::write(temp.path().join("used/file"), "mine").unwrap();

        assert_eq!(written.finish().unwrap(), temp.path().join("written (2)"));
        assert_eq!(replaced.finish().unwrap(), temp.path().join("replaced (2)"));
        assert_eq!(removed.finish().unwrap(), temp.path().join("removed"));
        assert_eq!(used.finish().unwrap(), temp.path().join("used (2)"));
        assert_eq!(fs::read(temp.path().join("written")).unwrap(), b"mine");
        assert_eq!(fs::read(temp.path().join("replaced")).unwrap(), b"");
        assert_eq!(fs::read(temp.path().join("used/file")).unwrap(), b"mine");
    }

    #[test]
    fn giving_up_leaves_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let place = Place::open(temp.path()).unwrap();
        let file = place.claim(0, "file", false).unwrap();
        let folder = place.claim(1, "folder", true).unwrap();
        let edited = place.claim(2, "edited", false).unwrap();
        folder.create_folder(&[]).unwrap();
        write(&folder, &["x"], "x").unwrap();
        fs::write(temp.path().join("edited"), "mine").unwrap();
        let failed = file.create_file(&new_file(&[]), |file| {
            file.write_all(b"half")?;
            Err(io::Error::other("broken"))
        });
        assert!(failed.is_err());
        drop((file, folder, edited, place));
        assert_eq!(names(temp.path()), ["edited"]);
    }

    /// in the target folder, and in the staging folder while files arrive
    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_links() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("victim"), "mine").unwrap();
        symlink(outside.path().join("victim"), temp.path().join("a")).unwrap();
        symlink(outside.path().join("new"), temp.path().join("b")).unwrap();
        symlink(outside.path(), temp.path().join("c")).unwrap();

        let place = Place::open(temp.path()).unwrap();
        let staging = temp.path().join(&place.staging_name);
        for (item, name) in ["a", "b", "c"].into_iter().enumerate() {
            let claim = place.claim(item as u32, name, item == 2).unwrap();
            assert_eq!(claim.path(), temp.path().join(format!("{name} (2)")));
        }

        let claim = place.claim(7, "folder", true).unwrap();
        claim.create_folder(&[]).unwrap();
        claim.create_folder(&["sub".into()]).unwrap();
        write(&claim, &["sub", "before"], "x").unwrap();
        // a subfolder is replaced
        fs::remove_dir_all(staging.join("7/sub")).unwrap();
        symlink(outside.path(), staging.join("7/sub")).unwrap();
        assert!(write(&claim, &["sub", "new"], "x").is_err());
        assert!(claim.create_folder(&["sub".into(), "new".into()]).is_err());
        // the file itself
        symlink(outside.path().join("new"), staging.join("7/file")).unwrap();
        assert!(write(&claim, &["file"], "x").is_err());
        // the placeholder
        fs::remove_dir(temp.path().join("folder")).unwrap();
        symlink(outside.path(), temp.path().join("folder")).unwrap();
        assert_eq!(claim.finish().unwrap(), temp.path().join("folder (2)"));

        // removing the staging folder does not follow them either
        drop((claim, place));
        assert_eq!(names(outside.path()), ["victim"]);
        assert_eq!(fs::read(outside.path().join("victim")).unwrap(), b"mine");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn files_and_folders_are_marked() {
        let temp = tempfile::tempdir().unwrap();
        let place = Place::open(temp.path()).unwrap();
        let claim = place.claim(0, "folder", true).unwrap();
        claim.create_folder(&[]).unwrap();
        write(&claim, &["file"], "x").unwrap();
        let path = claim.finish().unwrap();
        for path in [path.join("file"), path] {
            let mut value = [0_u8; 100];
            let length = rustix::fs::getxattr(&path, "com.apple.quarantine", &mut value).unwrap();
            assert!(value[..length].starts_with(b"0081;"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn programs_stay_executable() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let place = Place::open(temp.path()).unwrap();
        for (item, executable) in [(0, true), (1, false)] {
            let claim = place.claim(item, "program", false).unwrap();
            let new = NewFile {
                executable,
                ..new_file(&[])
            };
            claim.create_file(&new, |_| io::Result::Ok(())).unwrap();
            let mode = fs::metadata(claim.finish().unwrap()).unwrap().permissions();
            assert_eq!(mode.mode() & 0o100 != 0, executable);
            assert_eq!(mode.mode() & 0o7000, 0);
        }
    }

    #[test]
    fn a_crash_is_cleaned_up() {
        let temp = tempfile::tempdir().unwrap();
        let running = Place::open(temp.path()).unwrap();
        let running_claim = running.claim(0, "running", false).unwrap();

        // as a killed process leaves it: nothing is dropped except the lock
        let mut crashed = Arc::into_inner(Place::open(temp.path()).unwrap()).unwrap();
        let leave = |item, name, folder| {
            let placeholder = crashed.create_placeholder(item, name, folder).unwrap();
            assert_eq!(placeholder.name, name);
        };
        leave(0, "file with spaces", false);
        leave(1, "folder", true);
        leave(2, "edited", false);
        leave(3, "replaced", false);
        fs::write(temp.path().join("edited"), "mine").unwrap();
        fs::remove_file(temp.path().join("replaced")).unwrap();
        fs::write(temp.path().join("blocker"), "").unwrap();
        fs::write(temp.path().join("replaced"), "").unwrap();
        crashed.open = None;
        std::mem::forget(crashed);

        // not ours
        fs::create_dir(temp.path().join(".perry-incoming-notes")).unwrap();
        fs::write(temp.path().join(".perry-incoming-0000000000000000"), "").unwrap();
        // just created by another process
        fs::create_dir(temp.path().join(".perry-incoming-0000000000000001")).unwrap();

        assert_eq!(clean_up(temp.path()).unwrap(), 1);
        assert_eq!(clean_up(temp.path()).unwrap(), 0);
        write(&running_claim, &[], "still works").unwrap();
        running_claim.finish().unwrap();
        drop((running_claim, running));
        assert_eq!(
            names(temp.path()),
            [
                ".perry-incoming-0000000000000000",
                ".perry-incoming-0000000000000001",
                ".perry-incoming-notes",
                "blocker",
                "edited",
                "replaced",
                "running"
            ]
        );
    }

    #[test]
    fn records_cannot_name_other_folders() {
        for record in [
            "",
            "1 2",
            "1 2 file ",
            "1 2 file ../x",
            "1 2 file /x",
            "1 2 file .",
            "1 2 file a/b",
            "1 2 other x",
            "x 2 file x",
        ] {
            assert!(Placeholder::from_record(record).is_none(), "{record}");
        }
        let placeholder = Placeholder::from_record("1 2 folder a b").unwrap();
        assert_eq!((&*placeholder.name, placeholder.id), ("a b", (1, 2)));
        assert_eq!(placeholder.to_record(), "1 2 folder a b");
    }
}
