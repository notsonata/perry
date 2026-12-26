//! What is in the native drag: names and sizes, the contents as streams, the places of copies for
//! programs that only take files on the disk, and what the shell keeps in there. Everything comes on the thread of the drag, whoever asks.

use std::{
    cell::{Cell, OnceCell, RefCell},
    mem::ManuallyDrop,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    ptr::null_mut,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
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
        Ole::{CF_HDROP, DROPEFFECT_COPY, ReleaseStgMedium},
    },
    UI::Shell::{
        CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, CFSTR_ZONEIDENTIFIER,
        IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
    },
};
use windows_core::{BOOL, Error, HRESULT, PCWSTR, Ref, Result, implement};

use super::{answer_others, handle_until, input, lock, stream};
use crate::drag::{
    Events,
    contents::{Listing, drop_files},
    early::LIMIT,
    flow::Drag,
    system::{Event, Place, Unsaved},
};

/// How long a target that already has the drop waits for the names. The other device may still
/// be looking at its folders.
const LIST: Duration = Duration::from_secs(60);
/// How long a program that only looks at the files on the disk has to wait: most are there by
/// then, and the drag must not stand still.
const LOOK: Duration = Duration::from_millis(400);
/// How long the copies may take once the button is up.
const COPY: Duration = Duration::from_secs(10);
/// how often is looked whether they are there
const PAUSE: Duration = Duration::from_millis(10);
/// What others may put in; the shell needs about ten.
const STORED: usize = 64;
/// `URLZONE_INTERNET`: the files are marked as those of a download, as on macOS.
pub(super) const ZONE: u32 = 3;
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

/// Copies on the disk, which begin when the first program asks for them; from any thread.
#[derive(Default)]
struct Copies(Mutex<Copying>);

#[derive(Clone, Default)]
struct Copying {
    /// where they will be
    places: Vec<PathBuf>,
    /// whether all of them are there
    done: Option<bool>,
}

/// what the drag and its data know of each other
#[derive(Default)]
pub struct State {
    copies: OnceCell<Arc<Copies>>,
    /// Whether it was dropped on Explorer, see [`is_over_explorer`].
    pub on_explorer: Cell<bool>,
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

impl State {
    fn copying(&self) -> Option<Copying> {
        self.copies.get().map(|copies| lock(&copies.0).clone())
    }

    /// The button is up. If a program was told where the copies are, they have to be there before
    /// it gets the drop: many only look once. Waits for that; returns whether to drop.
    pub fn may_drop(&self, is_cancelled: impl Fn() -> bool) -> bool {
        let until = Instant::now() + COPY;
        loop {
            match self.copying().map(|copying| copying.done) {
                None | Some(Some(true)) => return true,
                Some(Some(false)) => return false,
                Some(None) if is_cancelled() => return false,
                Some(None) if Instant::now() >= until => {
                    log::warn!("the copies for a program take too long");
                    return false;
                }
                // Not the messages: they belong to the drag, which goes on after this.
                Some(None) => {
                    answer_others();
                    thread::sleep(PAUSE);
                }
            }
        }
    }
}

/// one that is ours
pub(super) struct Medium(pub(super) STGMEDIUM);

impl Drop for Medium {
    fn drop(&mut self) {
        // SAFETY: ours, and not used any more
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

pub(super) fn registered(name: PCWSTR) -> u16 {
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

pub(super) fn names() -> FORMATETC {
    format(registered(CFSTR_FILEDESCRIPTORW), -1, TYMED_HGLOBAL)
}

pub(super) fn contents() -> FORMATETC {
    format(registered(CFSTR_FILECONTENTS), -1, TYMED_ISTREAM)
}

pub(super) fn effect() -> FORMATETC {
    format(registered(CFSTR_PREFERREDDROPEFFECT), -1, TYMED_HGLOBAL)
}

pub(super) fn zone() -> FORMATETC {
    format(registered(CFSTR_ZONEIDENTIFIER), -1, TYMED_HGLOBAL)
}

pub(super) fn files() -> FORMATETC {
    format(CF_HDROP.0, -1, TYMED_HGLOBAL)
}

/// Explorer would copy the copies, after waiting for them, while it can save the contents itself
/// and show how far it is.
pub fn is_over_explorer() -> bool {
    input::pointer().is_some_and(|at| input::is_explorer(input::window_at(at)))
}

pub(super) fn is_same(own: &FORMATETC, wanted: &FORMATETC) -> bool {
    own.cfFormat == wanted.cfFormat && own.tymed & wanted.tymed != 0
}

pub(super) fn memory(bytes: &[u8]) -> Result<STGMEDIUM> {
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
        if self.has_files() {
            formats.push(files());
        }
        if let Ok(stored) = self.stored.try_borrow() {
            formats.extend(stored.iter().map(|(format, _)| *format));
        }
        formats
    }

    /// Whether there are copies on the disk for the program that asks.
    fn has_files(&self) -> bool {
        let is_small = |listing: Arc<Listing>| listing.bytes() <= LIMIT && listing.too_long == 0;
        // one that has the drop keeps it, wherever the pointer goes
        let is_explorer = match self.state.dropped.get() {
            true => self.state.on_explorer.get(),
            false => is_over_explorer(),
        };
        !is_explorer && self.known.get().and_then(|k| k.ok()).is_some_and(is_small)
    }

    /// The first program that wants to know where they are starts the copying.
    fn files(&self) -> Result<STGMEDIUM> {
        let (drag, begun) = (self.drag, Instant::now());
        let copies = self.state.copies.get_or_init(|| {
            let copies = Arc::<Copies>::default();
            let (placed, done) = (copies.clone(), copies.clone());
            self.events.system(Event::Place(Place {
                drag,
                placed: Box::new(move |places| lock(&placed.0).places = places),
                done: Box::new(move |ok| lock(&done.0).done = Some(ok)),
            }));
            copies
        });
        loop {
            let Copying { places, done } = lock(&copies.0).clone();
            let dropped = self.state.dropped.get();
            let is_over = begun.elapsed() >= if dropped { COPY } else { LOOK };
            // Before the drop, it may already know them: they are complete when it gets it.
            let is_known = !dropped && is_over && !places.is_empty();
            if done == Some(true) || (done.is_none() && is_known) {
                let paths = places.iter().map(|p| p.as_os_str().encode_wide().collect());
                return memory(&drop_files(paths));
            }
            if done == Some(false) || is_over {
                log::info!("a program does not get the files on the disk");
                return Err(E_FAIL.into());
            }
            handle_until(Instant::now() + PAUSE);
        }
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
        if is_same(&files(), wanted) && self.has_files() {
            return self.files();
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
