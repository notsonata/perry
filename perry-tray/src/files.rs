//! Small files that are read and replaced as a whole.

use std::{
    collections::hash_map::RandomState,
    fs::{self, OpenOptions},
    hash::{BuildHasher, Hasher},
    io::{self, Read, Write},
    path::Path,
};

/// far more than any of them needs; anything longer is something else
const LIMIT: u64 = 4096;

/// Replace `path` with `contents`, so that a reader sees all of it or nothing
/// new. The temporary file is created exclusively under a random name, so a
/// leftover symlink or FIFO is neither followed nor opened.
///
/// Not synced to disk, which can take long and would delay a hold. The launch record
/// only matters while the process it names runs, which no power loss survives, and
/// unreadable settings only mean the defaults.
pub fn write(path: &Path, contents: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let random = RandomState::new().build_hasher().finish();
    let temporary = path.with_extension(format!("{random:016x}.tmp"));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&temporary)?;
    let written = file.write_all(contents.as_bytes());
    // Windows does not like to rename an open file
    drop(file);
    let written = written.and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// The contents of a regular file of at most [`LIMIT`] bytes. A symlink
/// is not followed, and a FIFO does not block.
pub fn read(path: &Path) -> io::Result<String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut contents = String::new();
    file.take(LIMIT + 1).read_to_string(&mut contents)?;
    if contents.len() as u64 > LIMIT {
        return Err(io::Error::other("too large"));
    }
    Ok(contents)
}

#[cfg(all(test, unix))]
mod tests {
    use std::{path::PathBuf, sync::mpsc, thread, time::Duration};

    use super::*;

    /// a fresh directory for one test
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("perry-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// fail instead of hanging if `f` blocks, as opening a FIFO can
    fn promptly<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || tx.send(f()));
        rx.recv_timeout(Duration::from_secs(10)).expect("blocked")
    }

    fn fifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt;

        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn writing_a_record_neither_follows_nor_blocks_on_leftovers() {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};

        let dir = temp_dir("write-record");
        let record = dir.join("daemon.record");
        let old_temporary = dir.join("daemon.tmp");
        let victim = dir.join("victim");
        fs::write(&victim, "keep me").unwrap();
        let write_new = || {
            let record = record.clone();
            promptly(move || write(&record, "new\n")).unwrap();
        };

        // at the old, predictable temporary path
        symlink(&victim, &old_temporary).unwrap();
        write_new();
        assert!(old_temporary.symlink_metadata().unwrap().is_symlink());
        fs::remove_file(&old_temporary).unwrap();
        fifo(&old_temporary);
        write_new();
        let kind = old_temporary.symlink_metadata().unwrap().file_type();
        assert!(kind.is_fifo());

        // at the record itself: replaced, not written through
        fs::remove_file(&record).unwrap();
        symlink(&victim, &record).unwrap();
        write_new();
        fs::remove_file(&record).unwrap();
        fifo(&record);
        write_new();

        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me");
        let metadata = record.symlink_metadata().unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(read(&record).unwrap(), "new\n");
        // record, victim and the old path: no temporary file is left
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_small_regular_file_is_read_as_a_record() {
        let dir = temp_dir("read-record");
        let largest = dir.join("largest");
        fs::write(&largest, "x".repeat(LIMIT as usize)).unwrap();
        assert_eq!(read(&largest).unwrap().len() as u64, LIMIT);

        let oversized = dir.join("oversized");
        fs::write(&oversized, "x".repeat(LIMIT as usize + 1)).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&largest, &link).unwrap();
        let pipe = dir.join("pipe");
        fifo(&pipe);
        for path in [oversized, link, pipe, dir.clone()] {
            let file = path.clone();
            let result = promptly(move || read(&file));
            assert!(result.is_err(), "{path:?}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
