//! What another program drags, and getting hold of its files. There are three kinds:
//!
//! - files on the disk (`CF_HDROP`), as Explorer has them. Some programs remove them right
//!   after the drop, such as those that unpack an archive for it.
//! - The same, but the program only gives them once the drag is over: a browser that has to
//!   download them first.
//! - files that are only described, and handed over one by one: a picture in a browser, an
//!   attachment, a mail, what is in a zip folder.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, ErrorKind, Write},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::S_OK,
    System::{
        Com::{
            IDataObject, IStream, STGC_DEFAULT, STGM_FAILIFTHERE, STGM_READWRITE,
            STGM_SHARE_EXCLUSIVE, STREAM_SEEK_SET,
            StructuredStorage::{IStorage, StgCreateDocfile},
            TYMED, TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_HDROP, DROPEFFECT_COPY},
    },
    UI::Shell::{CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, IDataObjectAsyncCapability},
};
use windows_core::{HSTRING, Interface, Result};

use super::data::{Medium, format, registered};
use crate::drag::{
    contents::{MAX_LISTED, dropped_paths},
    early::{Folder, KEEP},
    engine::MAX_ITEMS,
    received::{self, Described, described},
};

/// what is read at once
const CHUNK: usize = 256 * 1024;
/// How long a program may go on saying that there is nothing yet after the drag. It only has to
/// notice that it is over.
const NOTICE: Duration = Duration::from_secs(1);
/// how often it is asked
const ASK: Duration = Duration::from_millis(20);

#[derive(Debug, PartialEq)]
pub enum Found {
    Files(Vec<PathBuf>),
    /// Files that can only be asked for after the drag.
    Later,
    Described(Vec<Described>),
}

impl Found {
    pub fn count(&self) -> usize {
        match self {
            Self::Files(paths) => paths.len(),
            Self::Later => 1,
            Self::Described(all) => all.len(),
        }
    }
}

/// files that were caught, and where they are if they were only written for this
pub type Received = (Vec<PathBuf>, Option<Folder>);

fn memory<T>(data: &IDataObject, name: u16, read: impl FnOnce(&[u8]) -> T) -> Result<T> {
    // SAFETY: a valid format; the result is ours
    let medium = Medium(unsafe { data.GetData(&format(name, -1, TYMED_HGLOBAL)) }?);
    Ok(block(&medium, read))
}

/// `read` gets nothing if it is something else than a block of memory
fn block<T>(medium: &Medium, read: impl FnOnce(&[u8]) -> T) -> T {
    if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return read(&[]);
    }
    // SAFETY: The block is only read within its size, while it is locked.
    unsafe {
        let block = medium.0.u.hGlobal;
        let start = GlobalLock(block);
        if start.is_null() {
            return read(&[]);
        }
        let result = read(std::slice::from_raw_parts(start.cast(), GlobalSize(block)));
        // an "error" only says that it is no longer locked
        let _ = GlobalUnlock(block);
        result
    }
}

fn paths(data: &IDataObject) -> Result<Option<Vec<PathBuf>>> {
    let path = |units: Vec<u16>| PathBuf::from(OsString::from_wide(&units));
    memory(data, CF_HDROP.0, |bytes| {
        let paths = dropped_paths(bytes, MAX_ITEMS)?;
        Some(paths.into_iter().map(path).collect())
    })
}

/// Whether these are files, while the drag is over our window.
pub fn look(data: &IDataObject) -> Option<Found> {
    let has = |name| {
        // SAFETY: a valid format
        unsafe { data.QueryGetData(&format(name, -1, TYMED_HGLOBAL)) == S_OK }
    };
    let has_files = has(CF_HDROP.0);
    if has_files {
        if let Ok(paths) = paths(data) {
            return paths.map(Found::Files);
        }
    }
    let names = registered(CFSTR_FILEDESCRIPTORW);
    if has(names) {
        let read = |bytes: &[u8]| described(bytes, MAX_LISTED, MAX_ITEMS);
        if let Ok(Some(all)) = memory(data, names, read) {
            return Some(Found::Described(all));
        }
    }
    has_files.then_some(Found::Later)
}

/// Files on the disk stay where they are, unless they are likely to be removed.
pub fn files(paths: Vec<PathBuf>, base: Option<&Path>) -> io::Result<Received> {
    let temporary = std::env::temp_dir();
    let temporary = fs::canonicalize(&temporary).unwrap_or(temporary);
    let is_temporary = |path: &PathBuf| {
        let path = fs::canonicalize(path);
        path.is_ok_and(|path| path.starts_with(&temporary))
    };
    let Some(base) = base.filter(|_| paths.iter().any(is_temporary)) else {
        return Ok((paths, None));
    };
    let folder = Folder::new(base, KEEP)?;
    match received::keep(paths.clone(), folder.path()) {
        Ok(kept) => Ok((kept, Some(folder))),
        Err(e) => {
            log::warn!("temporary files are not kept: {e}");
            Ok((paths, None))
        }
    }
}

/// Has the program hand over what it has described. Waits for it, but between two pieces not
/// longer than until then.
pub fn contents(
    data: &IDataObject,
    all: &[Described],
    base: Option<&Path>,
    until: Instant,
) -> io::Result<Received> {
    let folder = Folder::new(base.ok_or(ErrorKind::NotFound)?, KEEP)?;
    let write = |index: usize, path: &Path| {
        in_time(until)?;
        let get = |index| {
            let media = TYMED(TYMED_HGLOBAL.0 | TYMED_ISTREAM.0 | TYMED_ISTORAGE.0);
            let wanted = format(registered(CFSTR_FILECONTENTS), index, media);
            // SAFETY: a valid format; the result is ours
            unsafe { data.GetData(&wanted) }.map(Medium)
        };
        // some leave out the number of the only file
        let medium = get(index as i32).or_else(|e| match all.len() {
            1 => get(-1),
            _ => Err(e),
        })?;
        save(&medium, all[index].size, path, until)
    };
    let paths = received::write(all, folder.path(), write)?;
    Ok((paths, Some(folder)))
}

fn in_time(until: Instant) -> io::Result<()> {
    match Instant::now() < until {
        true => Ok(()),
        false => Err(ErrorKind::TimedOut.into()),
    }
}

fn save(medium: &Medium, size: Option<u64>, path: &Path, until: Instant) -> io::Result<()> {
    let kind = TYMED(medium.0.tymed as i32);
    let new = || File::create_new(path);
    // SAFETY: what is in the union is as it says; the medium keeps its own reference
    unsafe {
        match kind {
            TYMED_HGLOBAL => block(medium, |bytes| {
                // the block may be larger
                let size = size.and_then(|size| usize::try_from(size).ok());
                let size = size.unwrap_or(bytes.len()).min(bytes.len());
                new()?.write_all(&bytes[..size])
            }),
            TYMED_ISTREAM => {
                let stream = (*medium.0.u.pstm).clone().ok_or(ErrorKind::NotFound)?;
                save_stream(&stream, new()?, until)
            }
            TYMED_ISTORAGE => {
                let storage = (*medium.0.u.pstg).clone().ok_or(ErrorKind::NotFound)?;
                Ok(save_storage(&storage, path)?)
            }
            _ => Err(ErrorKind::Unsupported.into()),
        }
    }
}

fn save_stream(stream: &IStream, mut file: File, until: Instant) -> io::Result<()> {
    let mut buffer = vec![0; CHUNK];
    // Some have just been written, and stand at their end. Others cannot go back.
    // SAFETY: a plain call
    let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
    loop {
        in_time(until)?;
        let mut count = 0;
        let start = buffer.as_mut_ptr().cast();
        // SAFETY: the buffer has room for that many
        unsafe { stream.Read(start, CHUNK as u32, Some(&mut count)) }.ok()?;
        match buffer.get(..count as usize) {
            Some([]) => return Ok(()),
            Some(bytes) => file.write_all(bytes)?,
            None => return Err(ErrorKind::InvalidData.into()),
        }
    }
}

/// a mail of Outlook, for example, which is a small file system of its own
fn save_storage(storage: &IStorage, path: &Path) -> Result<()> {
    let mode = STGM_FAILIFTHERE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE;
    // SAFETY: a valid path, and objects that are ours or were given to us
    unsafe {
        let file = StgCreateDocfile(&HSTRING::from(path), mode, None)?;
        storage.CopyTo(None, None, &file)?;
        file.Commit(STGC_DEFAULT.0 as u32)
    }
}

/// For [`Found::Later`], on a thread that may wait, once the drop was answered.
pub fn later(data: &IDataObject, base: Option<&Path>, until: Instant) -> io::Result<Received> {
    // a program that works like this wants to know when it begins and ends
    let work = data.cast::<IDataObjectAsyncCapability>().ok();
    // SAFETY: plain calls
    let work = work.filter(|work| unsafe { work.GetAsyncMode() }.is_ok_and(|on| on.as_bool()));
    if let Some(work) = &work {
        // SAFETY: as above
        unsafe { work.StartOperation(None) }?;
    }
    let notice = until.min(Instant::now() + NOTICE);
    let paths = loop {
        match paths(data) {
            Ok(paths) => break paths.ok_or(io::Error::from(ErrorKind::InvalidData)),
            Err(_) if Instant::now() < notice => thread::sleep(ASK),
            Err(e) => break Err(e.into()),
        }
    };
    // it may remove them after the end
    let received = paths.and_then(|paths| files(paths, base));
    if let Some(work) = &work {
        // SAFETY: as above
        let _ = unsafe { work.EndOperation(S_OK, None, DROPEFFECT_COPY.0) };
    }
    received
}
