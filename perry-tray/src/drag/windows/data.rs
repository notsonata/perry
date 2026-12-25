//! What is in the native drag: names and sizes, the contents as streams, and what the shell
//! keeps in there. Everything comes on the thread of the drag, whoever asks.

use std::{
    cell::{Cell, RefCell},
    mem::ManuallyDrop,
    ptr::null_mut,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{
        DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_LINDEX, E_ABORT, E_FAIL, E_NOTIMPL,
        E_OUTOFMEMORY, E_POINTER, ERROR_CANCELLED, GlobalFree, OLE_E_ADVISENOTSUPPORTED, S_OK,
    },
    System::{
        Com::{
            DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject,
            IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED,
            TYMED_HGLOBAL, TYMED_ISTREAM, Urlmon::CopyStgMedium,
        },
        DataExchange::RegisterClipboardFormatW,
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::{DROPEFFECT_COPY, ReleaseStgMedium},
    },
    UI::Shell::{
        CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, CFSTR_ZONEIDENTIFIER,
        IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
    },
};
use windows_core::{BOOL, Error, HRESULT, PCWSTR, Ref, Result, implement};

use super::{handle_until, lock, stream};
use crate::drag::{
    Events,
    contents::Listing,
    flow::Drag,
    system::{Event, Unsaved},
};

/// How long a target that already has the drop waits for the names. The other device may still
/// be looking at its folders.
const LIST: Duration = Duration::from_secs(60);
/// What others may put in; the shell needs about ten.
const STORED: usize = 64;
/// `URLZONE_INTERNET`: the files are marked as those of a download, as on macOS.
const ZONE: u32 = 3;
/// the user has cancelled in the shell's window
const COPYENGINE_E_USER_CANCELLED: HRESULT = HRESULT(0x8027_0000_u32 as i32);

/// everything that is in the items, once that is known; from any thread
#[derive(Default)]
pub struct Known(Mutex<Option<std::result::Result<Arc<Listing>, Unsaved>>>);

impl Known {
    pub fn set(&self, listing: std::result::Result<Listing, Unsaved>) {
        lock(&self.0).get_or_insert(listing.map(Arc::new));
    }

    fn get(&self) -> Option<std::result::Result<Arc<Listing>, Unsaved>> {
        lock(&self.0).clone()
    }
}

/// what the drag and its data know of each other
#[derive(Default)]
pub struct State {
    /// The target has it: from now on contents are given.
    pub dropped: Cell<bool>,
    /// the target works in the background
    pub in_operation: Cell<bool>,
    /// nobody has the data any more
    pub gone: Cell<bool>,
}

/// Not agile: all calls come on the thread that made it.
#[implement(IDataObject, IDataObjectAsyncCapability, Agile = false)]
pub struct Data {
    drag: Drag,
    events: Events,
    known: Arc<Known>,
    state: Rc<State>,
    /// the names were given, so the target knows what to do
    named: Cell<bool>,
    /// [`Event::Finished`] was sent
    finished: Cell<bool>,
    /// what others put in, above all the image of the drag
    stored: RefCell<Vec<(FORMATETC, Medium)>>,
}

/// one that is ours
struct Medium(STGMEDIUM);

impl Drop for Medium {
    fn drop(&mut self) {
        // SAFETY: ours, and not used any more
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn registered(name: PCWSTR) -> u16 {
    // SAFETY: a constant string; the result is within 16 bits
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

pub fn format(format: u16, index: i32, medium: TYMED) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: index,
        tymed: medium.0 as u32,
    }
}

fn names() -> FORMATETC {
    format(registered(CFSTR_FILEDESCRIPTORW), -1, TYMED_HGLOBAL)
}

fn contents() -> FORMATETC {
    format(registered(CFSTR_FILECONTENTS), -1, TYMED_ISTREAM)
}

fn effect() -> FORMATETC {
    format(registered(CFSTR_PREFERREDDROPEFFECT), -1, TYMED_HGLOBAL)
}

fn zone() -> FORMATETC {
    format(registered(CFSTR_ZONEIDENTIFIER), -1, TYMED_HGLOBAL)
}

fn is_same(own: &FORMATETC, wanted: &FORMATETC) -> bool {
    own.cfFormat == wanted.cfFormat && own.tymed & wanted.tymed != 0
}

fn memory(bytes: &[u8]) -> Result<STGMEDIUM> {
    // SAFETY: the block is as long as what is copied, and belongs to whoever gets it
    let block = unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let target = GlobalLock(block);
        if target.is_null() {
            let _ = GlobalFree(Some(block));
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
        // an "error" only says that it is no longer locked
        let _ = GlobalUnlock(block);
        block
    };
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: block },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

impl Data {
    pub(super) fn new(drag: Drag, events: Events, known: Arc<Known>, state: Rc<State>) -> Self {
        Self {
            drag,
            events,
            known,
            state,
            named: Cell::new(false),
            finished: Cell::new(false),
            stored: RefCell::default(),
        }
    }

    fn formats(&self) -> Vec<FORMATETC> {
        let mut formats = vec![names(), contents(), effect(), zone()];
        if let Ok(stored) = self.stored.try_borrow() {
            formats.extend(stored.iter().map(|(format, _)| *format));
        }
        formats
    }

    fn listing(&self) -> Result<Arc<Listing>> {
        let until = Instant::now() + LIST;
        loop {
            match self.known.get() {
                Some(Ok(listing)) => return Ok(listing),
                Some(Err(why)) => return Err(stream::error(&why).into()),
                // While something is only dragged over a program, that must not have to wait.
                None if !self.state.dropped.get() => return Err(E_FAIL.into()),
                None if Instant::now() >= until => {
                    log::warn!("the other device did not say in time what is dragged");
                    return Err(E_FAIL.into());
                }
                // a message comes with the names; other calls are answered meanwhile
                None => handle_until(until),
            }
        }
    }

    /// The target is done, or was never going to do anything.
    fn finish(&self, result: std::result::Result<(), Unsaved>) {
        if self.state.dropped.get() && !self.finished.replace(true) {
            let drag = self.drag;
            self.events.system(Event::Finished { drag, result });
        }
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        // one that ended its operation has already said it
        let result = match self.named.get() && !self.state.in_operation.get() {
            true => Ok(()),
            false => Err(Unsaved::Cancelled),
        };
        self.finish(result);
        self.state.gone.set(true);
    }
}

impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, wanted: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: null or valid for the call
        let wanted = unsafe { wanted.as_ref() }.ok_or(E_POINTER)?;
        if is_same(&names(), wanted) {
            let listing = self.listing()?;
            let medium = memory(&listing.descriptors())?;
            self.named.set(true);
            return Ok(medium);
        }
        if is_same(&contents(), wanted) {
            // A program that only looks at a drag must not start the transfer.
            if !self.state.dropped.get() {
                return Err(E_FAIL.into());
            }
            let listing = self.listing()?;
            // some leave out the number of the only file
            let index = usize::try_from(wanted.lindex.max(0)).unwrap_or(0);
            let file = listing.entries.get(index).filter(|e| e.size.is_some());
            let stream = stream::create(self.drag, &self.events, file.ok_or(DV_E_LINDEX)?)?;
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }
        if is_same(&effect(), wanted) {
            return memory(&DROPEFFECT_COPY.0.to_ne_bytes());
        }
        if is_same(&zone(), wanted) {
            return memory(&ZONE.to_ne_bytes());
        }
        let stored = self.stored.try_borrow().map_err(|_| Error::from(E_FAIL))?;
        let found = stored.iter().find(|(own, _)| is_same(own, wanted));
        let (_, Medium(medium)) = found.ok_or(DV_E_FORMATETC)?;
        // SAFETY: a valid medium of ours
        unsafe { CopyStgMedium(medium) }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, wanted: *const FORMATETC) -> HRESULT {
        // SAFETY: null or valid for the call
        let Some(wanted) = (unsafe { wanted.as_ref() }) else {
            return E_POINTER;
        };
        match self.formats().iter().any(|own| is_same(own, wanted)) {
            true => S_OK,
            false => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: null or valid for the call
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    /// The shell keeps the image of the drag in here.
    fn SetData(&self, at: *const FORMATETC, medium: *const STGMEDIUM, ours: BOOL) -> Result<()> {
        // SAFETY: null or valid for the call
        let at = unsafe { at.as_ref() }.ok_or(E_POINTER)?;
        if medium.is_null() {
            return Err(E_POINTER.into());
        }
        let own = [names(), contents(), effect(), zone()];
        if own.iter().any(|own| own.cfFormat == at.cfFormat) {
            return Err(DV_E_FORMATETC.into());
        }
        let is_full = |stored: &Vec<_>| stored.len() >= STORED;
        // when it fails, the medium stays the caller's
        if self.stored.try_borrow().map_or(true, |s| is_full(&s)) {
            return Err(E_OUTOFMEMORY.into());
        }
        // SAFETY: Valid for the call. With `ours` it belongs to us from now on, so the plain
        // copy of the structure takes it over.
        let medium = Medium(unsafe {
            match ours.as_bool() {
                true => std::ptr::read(medium),
                false => CopyStgMedium(medium)?,
            }
        });
        let at = FORMATETC {
            ptd: null_mut(),
            ..*at
        };
        // Released at the end, when nothing is borrowed: that can call other programs.
        let mut old = None;
        if let Ok(mut stored) = self.stored.try_borrow_mut() {
            let same = stored
                .iter()
                .position(|(own, _)| own.cfFormat == at.cfFormat);
            old = same.map(|index| stored.swap_remove(index));
            stored.push((at, medium));
        }
        drop(old);
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // SAFETY: the list is copied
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

/// Lets the target read in the background, instead of hanging until everything is there.
impl IDataObjectAsyncCapability_Impl for Data_Impl {
    fn SetAsyncMode(&self, _: BOOL) -> Result<()> {
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(true.into())
    }

    fn StartOperation(&self, _: Ref<'_, IBindCtx>) -> Result<()> {
        self.state.in_operation.set(true);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok(self.state.in_operation.get().into())
    }

    fn EndOperation(&self, result: HRESULT, _: Ref<'_, IBindCtx>, _: u32) -> Result<()> {
        if self.state.in_operation.replace(false) {
            log::info!("the target ended with {:#010x}", result.0);
            self.finish(outcome(result));
        }
        Ok(())
    }
}

fn outcome(result: HRESULT) -> std::result::Result<(), Unsaved> {
    let cancelled = [
        ERROR_CANCELLED.to_hresult(),
        E_ABORT,
        COPYENGINE_E_USER_CANCELLED,
    ];
    if result.is_ok() {
        Ok(())
    } else if cancelled.contains(&result) {
        Err(Unsaved::Cancelled)
    } else {
        let why = "Windows could not save the files there";
        Err(Unsaved::Failed(why.into()))
    }
}

#[cfg(test)]
mod tests;
