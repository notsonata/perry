//! The clipboard of Windows, on a thread of its own.
//!
//! Files that are too large for being copied right away are put in like in a drag: Explorer reads
//! their contents when they are pasted. The other programs ask this thread for them, so it handles
//! its messages all the time.

use std::{
    cell::Cell,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{
        CLIPBRD_E_CANT_OPEN, DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_LINDEX, E_NOTIMPL,
        E_POINTER, GlobalFree, HANDLE, HGLOBAL, LPARAM, OLE_E_ADVISENOTSUPPORTED, S_OK, WPARAM,
    },
    System::{
        Com::{
            DATADIR_GET, FORMATETC, IAdviseSink, IBindCtx, IDataObject, IDataObject_Impl,
            IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTREAM,
        },
        DataExchange::{
            CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardData,
            GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
            SetClipboardData,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, OleSetClipboard},
        Threading::GetCurrentThreadId,
    },
    UI::{
        Shell::{
            CFSTR_PREFERREDDROPEFFECT, IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl,
            SHCreateStdEnumFmtEtc,
        },
        WindowsAndMessaging::{
            MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, QS_ALLINPUT, WM_NULL,
        },
    },
};
use windows_core::{BOOL, HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

use super::{
    Ole,
    data::{ZONE, contents, effect, format, is_same, memory, names, registered, zone},
    handle_messages, stream,
};
use crate::drag::{
    Events,
    clip::{
        Board, Content, Failed, Found, Kind, Later, MARK, MARK_OF_SERVICE, Put, Request, html,
        picture,
    },
    contents::{drop_files, dropped_paths},
    engine::MAX_ITEMS,
};

/// Windows keeps what has these set to 0 out of its clipboard history, and does not upload it.
const KEEP_OUT: [&str; 2] = ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"];
/// content that is not for others
const EXCLUDED: &str = "ExcludeClipboardContentFromMonitorProcessing";
const HTML: &str = "HTML Format";
const RTF: &str = "Rich Text Format";
const PNG: &str = "PNG";
/// Attempts to open the clipboard, before trying again after a pause.
const ATTEMPTS: usize = 5;
const PAUSE: Duration = Duration::from_millis(5);
/// in bytes; more is not looked at
const LARGEST: usize = 600_000_000;

pub struct General {
    events: Events,
    /// Files that nobody can deliver once the helper has ended. Released before OLE is.
    later: Option<IDataObject>,
    _ole: Ole,
}

impl General {
    /// on the thread that uses it
    pub fn new(events: Events) -> std::result::Result<Self, String> {
        let ole = Ole::new().map_err(|e| e.to_string())?;
        Ok(Self {
            events,
            later: None,
            _ole: ole,
        })
    }
}

impl Drop for General {
    fn drop(&mut self) {
        // only files that are not here yet are described
        if self.later.is_some() && has(named(MARK)) && has(names().cfFormat) {
            // SAFETY: on the thread of the apartment
            let _ = unsafe { OleSetClipboard(None) };
        }
    }
}

/// The clipboard, which nobody else can change as long as this exists.
struct Opened;

impl Opened {
    fn new() -> std::result::Result<Self, Failed> {
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                thread::sleep(PAUSE);
            }
            // SAFETY: closed in `drop`
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(Self);
            }
        }
        Err(Failed::Busy)
    }

    /// a copy of what is there in this format
    fn get(&self, format: u16) -> Option<Vec<u8>> {
        // SAFETY: the block belongs to the clipboard, which is open, and is only read while it
        // is locked
        unsafe {
            let block = HGLOBAL(GetClipboardData(format.into()).ok()?.0);
            let size = GlobalSize(block);
            if size == 0 || size > LARGEST {
                return None;
            }
            let start = GlobalLock(block);
            if start.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(start.cast::<u8>(), size).to_vec();
            // an "error" only says that it is no longer locked
            let _ = GlobalUnlock(block);
            Some(bytes)
        }
    }

    fn set(&self, format: u16, bytes: &[u8]) -> Result<()> {
        let medium = memory(bytes)?;
        // SAFETY: a block of ours, which belongs to the clipboard if this works
        unsafe {
            let block = medium.u.hGlobal;
            let set = SetClipboardData(format.into(), Some(HANDLE(block.0)));
            if let Err(e) = set {
                let _ = GlobalFree(Some(block));
                return Err(e);
            }
        }
        Ok(())
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: opened in `new`
        let _ = unsafe { CloseClipboard() };
    }
}

fn named(name: &str) -> u16 {
    registered(PCWSTR(HSTRING::from(name).as_ptr()))
}

fn has(format: u16) -> bool {
    // SAFETY: a plain query
    unsafe { IsClipboardFormatAvailable(format.into()) }.is_ok()
}

fn until_zero(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|byte| *byte == 0);
    &bytes[..end.unwrap_or(bytes.len())]
}

fn text(bytes: &[u8]) -> String {
    let units = bytes
        .as_chunks()
        .0
        .iter()
        .map(|two| u16::from_le_bytes(*two));
    let units: Vec<_> = units.take_while(|unit| *unit != 0).collect();
    String::from_utf16_lossy(&units)
}

/// what is put in, each with its format
fn parts(put: &Put) -> std::result::Result<Vec<(u16, Vec<u8>)>, Failed> {
    let mut parts = Vec::new();
    match put {
        // `Later` is an object, see `Pasted`
        Put::Nothing | Put::Later(_) => {}
        Put::Files(paths) => {
            let paths = paths.iter().map(|p| p.as_os_str().encode_wide().collect());
            parts.push((CF_HDROP.0, drop_files(paths)));
            let copy = DROPEFFECT_COPY.0.to_ne_bytes().to_vec();
            parts.push((registered(CFSTR_PREFERREDDROPEFFECT), copy));
        }
        Put::Content(content) => {
            // the best one first: some programs take the first one they know
            if let Some(png) = &content.png {
                parts.push((named(PNG), png.clone()));
                if let Some(bitmap) = picture::from_png(png) {
                    parts.push((CF_DIBV5.0, bitmap));
                }
            }
            if let Some(html) = &content.html {
                parts.push((named(HTML), html::to_windows(html)));
            }
            if let Some(rtf) = &content.rtf {
                parts.push((named(RTF), [rtf, &[0][..]].concat()));
            }
            if let Some(text) = &content.text {
                let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
                let units = text.encode_utf16().chain([0]);
                parts.push((CF_UNICODETEXT.0, units.flat_map(u16::to_le_bytes).collect()));
            }
            if parts.is_empty() {
                return Err(Failed::Failed);
            }
        }
    }
    Ok(parts)
}

fn marks() -> impl Iterator<Item = u16> {
    KEEP_OUT.into_iter().chain([MARK]).map(named)
}

impl Board for General {
    fn count(&mut self) -> i64 {
        // SAFETY: a plain query
        unsafe { GetClipboardSequenceNumber() }.into()
    }

    fn kind(&mut self) -> std::result::Result<Kind, Failed> {
        // SAFETY: a plain query
        if unsafe { CountClipboardFormats() } == 0 {
            return Ok(Kind::Empty);
        }
        if has(named(MARK)) {
            return Ok(Kind::Own);
        }
        if has(named(MARK_OF_SERVICE)) {
            return Ok(Kind::Received);
        }
        if has(named(EXCLUDED)) {
            return Ok(Kind::Private);
        }
        let history = named(KEEP_OUT[0]);
        if has(history) {
            // a `DWORD`; when in doubt, it is private
            let value = Opened::new()?.get(history).unwrap_or_default();
            if value.iter().take(4).all(|byte| *byte == 0) {
                return Ok(Kind::Private);
            }
        }
        Ok(Kind::Copied)
    }

    fn may_read(&mut self) -> bool {
        true
    }

    fn read(&mut self) -> std::result::Result<Found, Failed> {
        let opened = Opened::new()?;
        if has(CF_HDROP.0) {
            let paths = opened.get(CF_HDROP.0);
            let paths = paths.and_then(|bytes| dropped_paths(&bytes, MAX_ITEMS));
            let Some(paths) = paths else {
                return Ok(Found::Nothing);
            };
            let paths = paths.iter().map(|path| OsString::from_wide(path).into());
            return Ok(Found::Files(paths.collect::<Vec<PathBuf>>()));
        }
        let get = |opened: &Opened, format: u16| match has(format) {
            true => opened.get(format),
            false => None,
        };
        let text = get(&opened, CF_UNICODETEXT.0).map(|bytes| text(&bytes));
        let html = get(&opened, named(HTML)).and_then(|bytes| html::from_windows(&bytes));
        let rtf = get(&opened, named(RTF)).map(|bytes| until_zero(&bytes).to_vec());
        let content = Content::new(text, html, rtf, || {
            let png = get(&opened, named(PNG));
            let bitmap = match &png {
                Some(_) => None,
                None => get(&opened, CF_DIBV5.0).or_else(|| get(&opened, CF_DIB.0)),
            };
            // the rest takes a while, and others may want to have the clipboard
            drop(opened);
            png.or_else(|| picture::to_png(&bitmap?))
        });
        Ok(content.map_or(Found::Nothing, Found::Content))
    }

    fn put(&mut self, put: &Put) -> std::result::Result<(), Failed> {
        if let Put::Later(later) = put {
            let object: IDataObject = Pasted {
                later: later.clone(),
                events: self.events.clone(),
                in_operation: Cell::new(false),
            }
            .into();
            // SAFETY: our own object, on the thread of its apartment, which handles messages
            unsafe { OleSetClipboard(&object) }.map_err(|e| match e.code() {
                CLIPBRD_E_CANT_OPEN => Failed::Busy,
                _ => Failed::Failed,
            })?;
            self.later = Some(object);
            return Ok(());
        }
        let parts = parts(put)?;
        let opened = Opened::new()?;
        // Nothing is ever there without its marks. Better nothing at all than something that
        // ends up where it should not.
        let put = || -> Result<()> {
            // SAFETY: it is open
            unsafe { EmptyClipboard() }?;
            for mark in marks() {
                opened.set(mark, &[0; 4])?;
            }
            for (format, bytes) in &parts {
                opened.set(*format, bytes)?;
            }
            Ok(())
        };
        put().map_err(|e| {
            log::debug!("the clipboard does not take it: {e}");
            // SAFETY: it is open
            let _ = unsafe { EmptyClipboard() };
            Failed::Failed
        })?;
        self.later = None;
        Ok(())
    }

    fn waker(&mut self) -> Box<dyn Fn() + Send + Sync> {
        let mut message = MSG::default();
        // SAFETY: Writes to a valid structure. This makes the queue, without which nothing can
        // be posted.
        let thread = unsafe {
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            GetCurrentThreadId()
        };
        Box::new(move || {
            // SAFETY: a message without a meaning; a thread that is gone is only an error
            let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
        })
    }

    fn rest(
        &mut self,
        pause: Option<Duration>,
        requests: &Receiver<Request>,
    ) -> std::result::Result<Request, RecvTimeoutError> {
        const FOREVER: u32 = u32::MAX;
        let until = pause.map(|pause| Instant::now() + pause);
        loop {
            handle_messages();
            match requests.try_recv() {
                Ok(request) => return Ok(request),
                Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
                Err(TryRecvError::Empty) => {}
            }
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err(RecvTimeoutError::Timeout);
            }
            // rounded up, so that it does not run in circles at the end
            let limit = left.map_or(FOREVER, |left| left.as_millis() as u32 + 1);
            // SAFETY: a plain wait
            unsafe { MsgWaitForMultipleObjectsEx(None, limit, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        }
    }
}

// --- files that are only copied when they are pasted ---

/// Not agile: all calls come on the thread of the clipboard. The streams have their own.
#[implement(IDataObject, IDataObjectAsyncCapability, Agile = false)]
struct Pasted {
    later: Later,
    events: Events,
    in_operation: Cell<bool>,
}

impl Pasted {
    fn formats() -> Vec<FORMATETC> {
        let mut formats = vec![names(), contents(), effect(), zone()];
        formats.extend(marks().map(|mark| format(mark, -1, TYMED_HGLOBAL)));
        formats
    }
}

impl IDataObject_Impl for Pasted_Impl {
    fn GetData(&self, wanted: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: null or valid for the call
        let wanted = unsafe { wanted.as_ref() }.ok_or(E_POINTER)?;
        let listing = &self.later.listing;
        if is_same(&names(), wanted) {
            return memory(&listing.descriptors());
        }
        if is_same(&contents(), wanted) {
            // some leave out the number of the only file
            let index = usize::try_from(wanted.lindex.max(0)).unwrap_or(0);
            let file = listing.entries.get(index).filter(|e| e.size.is_some());
            let stream = stream::create(self.later.id, &self.events, file.ok_or(DV_E_LINDEX)?)?;
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: std::mem::ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            });
        }
        if is_same(&effect(), wanted) {
            return memory(&DROPEFFECT_COPY.0.to_ne_bytes());
        }
        if is_same(&zone(), wanted) {
            return memory(&ZONE.to_ne_bytes());
        }
        match marks().any(|mark| is_same(&format(mark, -1, TYMED_HGLOBAL), wanted)) {
            true => memory(&[0; 4]),
            false => Err(DV_E_FORMATETC.into()),
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, wanted: *const FORMATETC) -> HRESULT {
        // SAFETY: null or valid for the call
        let Some(wanted) = (unsafe { wanted.as_ref() }) else {
            return E_POINTER;
        };
        match Pasted::formats().iter().any(|own| is_same(own, wanted)) {
            true => S_OK,
            false => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: null or valid for the call
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    /// Explorer says what became of it. Nobody needs to know that here.
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // SAFETY: the list is copied
        unsafe { SHCreateStdEnumFmtEtc(&Pasted::formats()) }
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

/// Lets Explorer read in the background, instead of hanging until everything is there.
impl IDataObjectAsyncCapability_Impl for Pasted_Impl {
    fn SetAsyncMode(&self, _: BOOL) -> Result<()> {
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(true.into())
    }

    fn StartOperation(&self, _: Ref<'_, IBindCtx>) -> Result<()> {
        self.in_operation.set(true);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.in_operation.get().into())
    }

    fn EndOperation(&self, result: HRESULT, _: Ref<'_, IBindCtx>, _: u32) -> Result<()> {
        self.in_operation.set(false);
        log::info!("pasting ended with {:#010x}", result.0);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
