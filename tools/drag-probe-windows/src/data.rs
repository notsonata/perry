//! The data object with the made-up files: descriptors at once, contents as slow streams.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::c_void,
    mem::{ManuallyDrop, size_of},
    path::PathBuf,
    ptr::{null_mut, write_bytes},
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

use clap::ValueEnum;
use windows::Win32::{
    Foundation::{
        DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_LINDEX, E_ABORT, E_INVALIDARG, E_NOTIMPL,
        E_POINTER, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, POINT, S_FALSE, S_OK,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
    System::{
        Com::{
            DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject,
            IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream,
            IStream_Impl, LOCKTYPE, STATFLAG, STATFLAG_NONAME, STATSTG, STGC, STGMEDIUM,
            STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END,
            STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM, Urlmon::CopyStgMedium,
        },
        DataExchange::{GetClipboardFormatNameW, RegisterClipboardFormatW},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::{CF_HDROP, DROPEFFECT_COPY, ReleaseStgMedium},
    },
    UI::Shell::{
        CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, DROPFILES,
        FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FILEDESCRIPTORW,
        IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
        SHStrDupW,
    },
};
use windows_core::{BOOL, HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

use crate::{
    desktop, input,
    report::{lock, log, mark},
    safety,
};

const MB: u64 = 1_000_000;
const RATE: f64 = 2. * MB as f64;

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Files {
    /// one file of 10 MB
    One,
    /// 10, 2 and 2 MB
    Several,
    /// a folder with three files of 3 MB
    Folder,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub files: Files,
    /// offer `IDataObjectAsyncCapability`
    pub asynchronous: bool,
}

pub static OPTIONS: OnceLock<Options> = OnceLock::new();
/// also offer the path of an existing small file, like Explorer does (`hover --with-file`)
pub static REAL_FILE: OnceLock<PathBuf> = OnceLock::new();
/// (program under the pointer, what was asked for) -> how often
static ASKED: Mutex<BTreeMap<(String, String), u32>> = Mutex::new(BTreeMap::new());
static READ: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Clone, Debug)]
pub struct Entry {
    /// with the folder, as the descriptor wants it
    pub name: String,
    /// `None` for a folder
    pub size: Option<u64>,
}

fn options() -> Options {
    *OPTIONS.get().expect("set at the start")
}

/// What is dragged; the names cannot exist yet, as they have our process number.
pub fn entries() -> Vec<Entry> {
    let entry = |rest: &str, size| Entry {
        name: format!("Perry probe {} {rest}", std::process::id()),
        size,
    };
    match options().files {
        Files::One => vec![entry("video.txt", Some(10 * MB))],
        Files::Several => vec![
            entry("video.txt", Some(10 * MB)),
            entry("notes.txt", Some(2 * MB)),
            entry("data.bin", Some(2 * MB)),
        ],
        Files::Folder => vec![
            entry("folder", None),
            entry("folder\\one.txt", Some(3 * MB)),
            entry("folder\\two.txt", Some(3 * MB)),
            entry("folder\\three.txt", Some(3 * MB)),
        ],
    }
}

/// What the picture says: the first name and how many more there are.
pub fn headline() -> (Entry, usize) {
    let entries = entries();
    let more = match options().files {
        Files::Folder => 0,
        _ => entries.len() - 1,
    };
    (entries[0].clone(), more)
}

pub fn all_read() -> bool {
    lock(&READ).len() == entries().iter().filter(|e| e.size.is_some()).count()
}

// --- who asked for what ---

pub fn format_name(format: u16) -> String {
    let mut name = [0; 128];
    // SAFETY: a valid buffer.
    let length = unsafe { GetClipboardFormatNameW(format.into(), &mut name) };
    match length {
        0 if format == CF_HDROP.0 => "CF_HDROP".into(),
        0 => format!("CF_{format}"),
        _ => String::from_utf16_lossy(&name[..length as usize]),
    }
}

fn asked(what: String) {
    let program = desktop::program(desktop::window_at(input::pointer()));
    let mut all = lock(&ASKED);
    let count = all.entry((program.clone(), what.clone())).or_default();
    *count += 1;
    if *count == 1 {
        log(format!("over {program}: {what}"));
    }
}

pub fn all_asked() -> String {
    let all = lock(&ASKED);
    match all.is_empty() {
        true => "nothing".into(),
        false => all
            .iter()
            .map(|((program, what), count)| format!("{program}: {what} x{count}"))
            .collect::<Vec<_>>()
            .join("; "),
    }
}

// --- helpers for memory and formats ---

fn registered(name: PCWSTR) -> u16 {
    // SAFETY: a constant string.
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

pub fn format(format: u16, index: i32, medium: u32) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: index,
        tymed: medium,
    }
}

pub fn descriptor_format() -> FORMATETC {
    format(
        registered(CFSTR_FILEDESCRIPTORW),
        -1,
        TYMED_HGLOBAL.0 as u32,
    )
}

fn memory(bytes: &[u8]) -> Result<STGMEDIUM> {
    // SAFETY: the block is as long as what is copied; whoever gets it frees it.
    let block: HGLOBAL = unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let target = GlobalLock(block);
        if target.is_null() {
            return Err(windows_core::Error::from_win32());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
        // an "error" here only says that it is no longer locked
        let _ = GlobalUnlock(block);
        block
    };
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: block },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

/// The bytes of a plain structure.
fn bytes_of<T: Copy>(value: &T) -> &[u8] {
    // SAFETY: only used for the C structures below; they have no padding that is not zeroed.
    unsafe { std::slice::from_raw_parts((value as *const T).cast(), size_of::<T>()) }
}

/// FILEGROUPDESCRIPTORW: a number and that many FILEDESCRIPTORW, without a gap.
fn descriptors() -> Vec<u8> {
    let entries = entries();
    let mut bytes = (entries.len() as u32).to_ne_bytes().to_vec();
    for entry in entries {
        let mut item = FILEDESCRIPTORW::default();
        let size = entry.size.unwrap_or(0);
        let mut flags = FD_ATTRIBUTES.0 | FD_PROGRESSUI.0 | FD_UNICODE.0;
        let attributes = match entry.size {
            Some(_) => {
                flags |= FD_FILESIZE.0;
                FILE_ATTRIBUTE_NORMAL
            }
            None => FILE_ATTRIBUTE_DIRECTORY,
        };
        item.dwFlags = flags as u32;
        item.dwFileAttributes = attributes.0;
        item.nFileSizeHigh = (size >> 32) as u32;
        item.nFileSizeLow = size as u32;
        let mut name = [0; 260];
        for (to, from) in name[..259].iter_mut().zip(entry.name.encode_utf16()) {
            *to = from;
        }
        item.cFileName = name;
        bytes.extend_from_slice(bytes_of(&item));
    }
    bytes
}

/// CF_HDROP with one path.
fn path_list(path: &std::path::Path) -> Vec<u8> {
    let head = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut bytes = bytes_of(&head).to_vec();
    // one zero ends the path, a second one the list
    for unit in path.to_string_lossy().encode_utf16().chain([0, 0]) {
        bytes.extend_from_slice(&unit.to_ne_bytes());
    }
    bytes
}

// --- the data object ---

/// Not agile: all calls come on the thread that owns it.
#[implement(IDataObject, IDataObjectAsyncCapability, Agile = false)]
pub struct Data {
    /// what others put in, above all the image of the drag
    stored: RefCell<Vec<(FORMATETC, STGMEDIUM)>>,
    in_operation: Cell<bool>,
}

impl Data {
    pub fn new() -> Self {
        Self {
            stored: RefCell::default(),
            in_operation: Cell::new(false),
        }
    }

    fn own_formats(&self) -> Vec<FORMATETC> {
        let global = TYMED_HGLOBAL.0 as u32;
        let mut formats = vec![
            descriptor_format(),
            format(registered(CFSTR_FILECONTENTS), -1, TYMED_ISTREAM.0 as u32),
            format(registered(CFSTR_PREFERREDDROPEFFECT), -1, global),
        ];
        if REAL_FILE.get().is_some() {
            formats.push(format(CF_HDROP.0, -1, global));
        }
        formats
    }

    fn formats(&self) -> Vec<FORMATETC> {
        let mut formats = self.own_formats();
        formats.extend(self.stored.borrow().iter().map(|(format, _)| *format));
        formats
    }
}

impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, wanted: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: checked for null, and valid for the call.
        let wanted = unsafe { wanted.as_ref() }.ok_or(E_POINTER)?;
        let name = format_name(wanted.cfFormat);
        let contents = registered(CFSTR_FILECONTENTS);
        asked(match wanted.cfFormat == contents {
            true => format!("GetData {name}[{}]", wanted.lindex),
            false => format!("GetData {name}"),
        });
        let known = self
            .formats()
            .into_iter()
            .any(|own| own.cfFormat == wanted.cfFormat && own.tymed & wanted.tymed != 0);
        if !known {
            return Err(DV_E_FORMATETC.into());
        }
        if wanted.cfFormat == contents {
            let entries = entries();
            let entry = entries
                .get(wanted.lindex.max(0) as usize)
                .ok_or(DV_E_LINDEX)?;
            let size = entry.size.ok_or(DV_E_LINDEX)?;
            mark("content asked for");
            let stream: IStream = Stream {
                name: entry.name.clone(),
                size,
                position: Cell::new(0),
            }
            .into();
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }
        if wanted.cfFormat == descriptor_format().cfFormat {
            mark("names asked for");
            return memory(&descriptors());
        }
        if let Some((_, medium)) = self
            .stored
            .borrow()
            .iter()
            .find(|(own, _)| own.cfFormat == wanted.cfFormat)
        {
            // SAFETY: a valid medium that we own.
            return unsafe { CopyStgMedium(medium) };
        }
        match REAL_FILE.get() {
            Some(path) if wanted.cfFormat == CF_HDROP.0 => memory(&path_list(path)),
            _ => memory(&DROPEFFECT_COPY.0.to_ne_bytes()),
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, wanted: *const FORMATETC) -> HRESULT {
        // SAFETY: checked for null, and valid for the call.
        let Some(wanted) = (unsafe { wanted.as_ref() }) else {
            return E_POINTER;
        };
        asked(format!("QueryGetData {}", format_name(wanted.cfFormat)));
        let known = self
            .formats()
            .into_iter()
            .any(|own| own.cfFormat == wanted.cfFormat && own.tymed & wanted.tymed != 0);
        match known {
            true => S_OK,
            false => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: checked for null, and valid for the call.
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    /// The shell keeps the image of the drag in the data object, so everything is accepted.
    fn SetData(&self, at: *const FORMATETC, medium: *const STGMEDIUM, ours: BOOL) -> Result<()> {
        if at.is_null() || medium.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: valid for the call. With `ours` the medium belongs to us from now on, so a
        // plain copy of the structure takes it over; otherwise we make a copy of our own.
        let (mut format, medium) = unsafe {
            let medium = match ours.as_bool() {
                true => std::ptr::read(medium),
                false => CopyStgMedium(medium)?,
            };
            (*at, medium)
        };
        format.ptd = null_mut();
        asked(format!("SetData {}", format_name(format.cfFormat)));
        let mut stored = self.stored.borrow_mut();
        if let Some(index) = stored
            .iter()
            .position(|(own, _)| own.cfFormat == format.cfFormat)
        {
            let (_, mut old) = stored.swap_remove(index);
            // SAFETY: we own it and forget it.
            unsafe { ReleaseStgMedium(&mut old) };
        }
        stored.push((format, medium));
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        asked("EnumFormatEtc".into());
        // SAFETY: the list is copied.
        unsafe { SHCreateStdEnumFmtEtc(&self.formats()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for Data_Impl {
    fn SetAsyncMode(&self, _: BOOL) -> Result<()> {
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        mark("target asks whether it may work in the background");
        Ok(options().asynchronous.into())
    }

    fn StartOperation(&self, _: Ref<'_, IBindCtx>) -> Result<()> {
        mark("StartOperation");
        self.in_operation.set(true);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.in_operation.get().into())
    }

    fn EndOperation(&self, result: HRESULT, _: Ref<'_, IBindCtx>, effects: u32) -> Result<()> {
        mark("EndOperation");
        log(format!(
            "the target ended with {result:?}, effect {effects}"
        ));
        self.in_operation.set(false);
        Ok(())
    }
}

// --- the contents ---

/// Made-up text that comes with `RATE`.
#[implement(IStream, Agile = false)]
struct Stream {
    name: String,
    size: u64,
    position: Cell<u64>,
}

impl Stream {
    /// How much can be read, after the time that takes.
    fn slowly(&self, wanted: u64) -> Result<u64> {
        mark("first byte asked for");
        let count = wanted.min(self.size - self.position.get());
        let mut left = Duration::from_secs_f64(count as f64 / RATE);
        while !left.is_zero() {
            if safety::stopped() {
                return Err(E_ABORT.into());
            }
            let part = left.min(Duration::from_millis(50));
            thread::sleep(part);
            left -= part;
        }
        self.position.set(self.position.get() + count);
        let mut read = lock(&READ);
        if self.position.get() == self.size && !read.contains(&self.name) {
            log(format!("completely read: {}", self.name));
            read.push(self.name.clone());
            drop(read);
            if all_read() {
                mark("everything read");
            }
        }
        Ok(count)
    }
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut c_void, wanted: u32, done: *mut u32) -> HRESULT {
        if to.is_null() {
            return E_POINTER;
        }
        let (count, result) = match self.slowly(wanted.into()) {
            Ok(count) if count == u64::from(wanted) => (count, S_OK),
            Ok(count) => (count, S_FALSE),
            Err(e) => (0, e.code()),
        };
        // SAFETY: the caller's buffer has room for `wanted` bytes, `done` may be null.
        unsafe {
            write_bytes(to.cast::<u8>(), b'P', count as usize);
            if let Some(done) = done.as_mut() {
                *done = count as u32;
            }
        }
        result
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        E_NOTIMPL
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let start = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.position.get(),
            STREAM_SEEK_END => self.size,
            _ => return Err(E_INVALIDARG.into()),
        };
        let position = start.checked_add_signed(by).ok_or(E_INVALIDARG)?;
        self.position.set(position.min(self.size));
        // SAFETY: may be null, otherwise valid for the call.
        if let Some(now) = unsafe { now.as_mut() } {
            *now = self.position.get();
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn CopyTo(
        &self,
        to: Ref<'_, IStream>,
        wanted: u64,
        read: *mut u64,
        written: *mut u64,
    ) -> Result<()> {
        let to = to.ok()?;
        let mut total = 0;
        while total < wanted {
            let count = self.slowly((wanted - total).min(64_000))?;
            if count == 0 {
                break;
            }
            let bytes = vec![b'P'; count as usize];
            // SAFETY: a valid buffer of that length.
            unsafe { to.Write(bytes.as_ptr().cast(), count as u32, None) }.ok()?;
            total += count;
        }
        for out in [read, written] {
            // SAFETY: may be null, otherwise valid for the call.
            if let Some(out) = unsafe { out.as_mut() } {
                *out = total;
            }
        }
        Ok(())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Stat(&self, out: *mut STATSTG, flag: &STATFLAG) -> Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        let mut stat = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.size,
            ..Default::default()
        };
        if flag.0 & STATFLAG_NONAME.0 == 0 {
            // SAFETY: a valid string; the caller frees the copy.
            stat.pwcsName = unsafe { SHStrDupW(&HSTRING::from(&self.name)) }?;
        }
        // SAFETY: not null, and the caller's structure need not be initialised.
        unsafe { out.write(stat) };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}
