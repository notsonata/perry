//! Takes over a drag that the user holds at the edge, see [`Catch`].
//!
//! If its files are not on the disk, [`receive`] writes them after the drop, and only then they
//! are said to be caught.

use std::{
    cell::RefCell,
    collections::VecDeque,
    io,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{POINT, POINTL, SIZE},
    System::{
        Com::IDataObject,
        Ole::{
            DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
            RegisterDragDrop,
        },
        SystemServices::MODIFIERKEYS_FLAGS,
    },
};
use windows_core::{AgileReference, Ref, Result, implement};

use super::{
    Ole, Window, dpi, hide_or_end, input, lock,
    receive::{self, Found, Received},
    scaled, wake,
};
use crate::drag::{
    Events,
    catch::{Act, Catch, RECEIVE, TICK},
    flow::Drag,
    system::Event,
};

/// Large enough that the pointer does not leave it in the meantime.
const SIZE_: i32 = 160;
/// nearly invisible
const ALPHA: u8 = 2;
/// how far the pointer is moved to and fro
const NUDGE: i32 = 2;
/// Longer than [`Catch`] ever takes: the thread hangs, for example in the source of the drag.
const WATCH: Duration = Duration::from_millis(1200);

enum Command {
    Catch(Drag),
    LetGo(Drag),
}

#[derive(Default)]
struct Inbox {
    commands: Mutex<VecDeque<Command>>,
    /// for which drag the window is shown
    shown: Mutex<Option<Drag>>,
    /// The thread waits for the program that the drag came from, and nothing else.
    receiving: AtomicBool,
}

/// for other threads
pub struct Handle {
    inbox: Arc<Inbox>,
    window: isize,
    events: Events,
}

impl Handle {
    pub fn catch(&self, drag: Drag) {
        // it is given up after a while, unless that program hangs
        if self.inbox.receiving.load(Ordering::SeqCst) {
            log::warn!("another program still has not handed over its files");
            return self.events.system(Event::NotCaught { drag });
        }
        // The window must not stay if something hangs.
        let (inbox, window) = (self.inbox.clone(), self.window);
        let watch = move || {
            thread::sleep(WATCH);
            if *lock(&inbox.shown) == Some(drag) {
                log::warn!("taking a drag over hangs");
                hide_or_end(window);
            }
        };
        let watched = thread::Builder::new().name("watch".into()).spawn(watch);
        let result = watched.map_err(|e| e.to_string()).and_then(|_| {
            lock(&self.inbox.commands).push_back(Command::Catch(drag));
            let woken = wake(self.window);
            woken.then_some(()).ok_or("no window".to_owned())
        });
        if let Err(e) = result {
            log::warn!("cannot take a drag over: {e}");
            lock(&self.inbox.commands).clear();
            self.events.system(Event::NotCaught { drag });
        }
    }

    pub fn let_go(&self, drag: Drag) {
        lock(&self.inbox.commands).push_back(Command::LetGo(drag));
        wake(self.window);
    }
}

/// On the main thread. What OLE calls only changes [`Current`]; [`Catcher::work`] acts on it.
pub struct Catcher {
    /// made beforehand, as that takes time
    window: Window,
    events: Events,
    inbox: Arc<Inbox>,
    current: RefCell<Option<Current>>,
    /// where files go that are not on the disk
    dropped_files: Option<PathBuf>,
}

struct Current {
    drag: Drag,
    catch: Catch,
    since: Instant,
    next: Instant,
    /// of the window
    middle: POINT,
    /// to which side the last movement went
    side: i32,
    /// what is dragged, once it is over the window
    found: Option<Found>,
    give_up: bool,
}

impl Current {
    fn new(drag: Drag, middle: POINT) -> Self {
        let now = Instant::now();
        Self {
            drag,
            catch: Catch::new(now),
            since: now,
            next: now,
            middle,
            side: 1,
            found: None,
            give_up: false,
        }
    }
}

impl Catcher {
    pub fn new(events: Events, dropped_files: Option<PathBuf>) -> Result<Rc<Self>> {
        let catcher = Rc::new(Self {
            window: Window::new(ALPHA)?,
            events,
            inbox: Arc::default(),
            current: RefCell::new(None),
            dropped_files,
        });
        let target: IDropTarget = Target(catcher.clone()).into();
        // SAFETY: our own window, on its thread, which uses OLE
        unsafe { RegisterDragDrop(catcher.window.0, &target) }?;
        Ok(catcher)
    }

    pub fn handle(&self) -> Handle {
        Handle {
            inbox: self.inbox.clone(),
            window: self.window.0.0 as isize,
            events: self.events.clone(),
        }
    }

    /// Whatever is to be done now. Returns how long there is nothing more to do, or `None` if
    /// that is until the next message.
    pub fn work(&self) -> Option<Duration> {
        loop {
            // not in the loop's condition, which would keep it locked
            let command = lock(&self.inbox.commands).pop_front();
            match command {
                Some(Command::Catch(drag)) => self.catch(drag),
                Some(Command::LetGo(drag)) => self.let_go(drag),
                None => break,
            }
        }
        let now = Instant::now();
        let (give_up, due) = match &*self.current.borrow() {
            Some(current) => (current.give_up, current.next <= now),
            None => (false, false),
        };
        if give_up {
            self.not_caught();
        } else if due {
            self.tick();
        }
        let next = self.current.borrow().as_ref().map(|current| current.next);
        if next.is_none() {
            // also after a drop
            self.hide();
        }
        next.map(|next| next.saturating_duration_since(Instant::now()))
    }

    fn hide(&self) {
        let shown = lock(&self.inbox.shown).is_some();
        if shown {
            self.window.hide();
            *lock(&self.inbox.shown) = None;
        }
    }

    fn catch(&self, drag: Drag) {
        // A release that is on its way still needs the window.
        let is_released = |current: &Current| !current.catch.may_hide();
        let busy = self.current.borrow().as_ref().is_some_and(is_released);
        let pointer = input::pointer().filter(|_| !busy && input::is_held());
        let Some(pointer) = pointer else {
            return self.events.system(Event::NotCaught { drag });
        };
        self.current.replace(None);
        *lock(&self.inbox.shown) = Some(drag);
        let size = scaled(SIZE_, dpi(pointer));
        let place = POINT {
            x: pointer.x - size / 2,
            y: pointer.y - size / 2,
        };
        if let Err(e) = self.window.show(place, SIZE { cx: size, cy: size }) {
            log::warn!("cannot take a drag over: {e}");
            self.hide();
            return self.events.system(Event::NotCaught { drag });
        }
        // The system only looks what is under a drag when it moves, so that is done at once,
        // see `work`.
        self.current.replace(Some(Current::new(drag, pointer)));
    }

    fn let_go(&self, drag: Drag) {
        // A release that is on its way has to find our window; the drop or the timeout hides it.
        let unwanted = |current: &mut Current| current.drag == drag && current.catch.may_hide();
        self.current.borrow_mut().take_if(unwanted);
    }

    fn not_caught(&self) {
        let current = self.current.borrow_mut().take();
        if let Some(Current { drag, since, .. }) = current {
            self.hide();
            // it also comes to this if a program of the administrator is there
            log::info!(
                "a drag was left alone after {} ms: none of files, or it could not be taken over",
                since.elapsed().as_millis()
            );
            self.events.system(Event::NotCaught { drag });
        }
    }

    fn tick(&self) {
        let middle = self.current.borrow().as_ref().map(|c| c.middle);
        let Some(middle) = middle else {
            return;
        };
        // Both where the pointer is and where the button is released, whatever else may have
        // come above our window.
        let is_free = self.window.is_at(middle);
        let over = is_free && input::pointer().is_some_and(|at| self.window.is_at(at));
        let held = input::is_held();
        let (act, side) = {
            let mut current = self.current.borrow_mut();
            let Some(current) = current.as_mut() else {
                return;
            };
            let now = Instant::now();
            current.next = now + TICK;
            current.side = -current.side;
            (current.catch.tick(held, over, now), current.side)
        };
        let done = match act {
            Act::Nothing => true,
            Act::Nudge => {
                if !is_free {
                    self.raise();
                }
                input::move_to(POINT {
                    x: middle.x + NUDGE * side,
                    y: middle.y,
                })
            }
            // in the middle of our window, wherever the pointer is going
            Act::Release => input::release(middle),
            Act::GiveUp => return self.not_caught(),
        };
        if !done {
            log::warn!("Windows does not let the pointer be moved now");
            self.not_caught();
        }
    }

    /// above whatever has come there
    fn raise(&self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
        };
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        // SAFETY: our own window; if it fails, the drag does not come in
        let _ = unsafe { SetWindowPos(self.window.0, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) };
    }

    // --- called by OLE, for the program that the drag comes from ---

    /// The drag is over our window; returns whether it is taken.
    fn entered(&self, data: Option<&IDataObject>, allowed: DROPEFFECT) -> bool {
        if self.current.borrow().is_none() {
            return false;
        }
        // Without this, the source would not let it be copied, and might even move it.
        let can_copy = allowed.0 & DROPEFFECT_COPY.0 != 0;
        // asks the other program, so nothing is borrowed
        let found = data.filter(|_| can_copy).and_then(receive::look);
        let mut current = self.current.borrow_mut();
        let Some(current) = current.as_mut() else {
            return false;
        };
        let now = Instant::now();
        match found {
            Some(found) => {
                log::info!(
                    "a drag of {} item(s) came over the window after {} ms",
                    found.count(),
                    now.duration_since(current.since).as_millis()
                );
                current.found = Some(found);
                current.catch.entered(now);
                true
            }
            None => {
                current.give_up = !current.catch.is_released();
                false
            }
        }
    }

    fn is_taken(&self) -> bool {
        let current = self.current.borrow();
        current
            .as_ref()
            .is_some_and(|current| !current.give_up && current.found.is_some())
    }

    fn exited(&self) {
        if let Some(current) = self.current.borrow_mut().as_mut() {
            current.give_up |= current.catch.exited();
        }
    }

    /// Returns whether it was the drop that was made here.
    fn dropped(&self, data: Option<&IDataObject>) -> bool {
        let caught = {
            let mut current = self.current.borrow_mut();
            if let Some(current) = current.as_mut() {
                // the user's own release means that nothing should be dragged on
                current.give_up |= !current.catch.is_released();
            }
            current.take_if(|current| !current.give_up)
        };
        let Some(Current {
            drag, found, since, ..
        }) = caught
        else {
            return false;
        };
        log::info!("taken over after {} ms", since.elapsed().as_millis());
        let (Some(found), Some(data)) = (found, data) else {
            self.events.system(Event::NotCaught { drag });
            return false;
        };
        // This can take a while, and nothing else is done by this thread then.
        self.hide();
        self.events.system(Event::Receiving { drag });
        let base = self.dropped_files.as_deref();
        let until = Instant::now() + RECEIVE;
        self.inbox.receiving.store(true, Ordering::SeqCst);
        let received = match found {
            Found::Files(paths) => receive::files(paths, base),
            Found::Described(all) => receive::contents(data, &all, base, until),
            Found::Later => {
                self.inbox.receiving.store(false, Ordering::SeqCst);
                return self.receive_later(drag, data);
            }
        };
        self.inbox.receiving.store(false, Ordering::SeqCst);
        let taken = received.is_ok();
        self.events.system(answer_with(drag, received));
        taken
    }

    /// On a thread of its own: the program only hands over the files once it has its answer.
    fn receive_later(&self, drag: Drag, data: &IDataObject) -> bool {
        let (events, base) = (self.events.clone(), self.dropped_files.clone());
        let started = AgileReference::new(data)
            .map_err(io::Error::from)
            .and_then(|data| {
                let run = move || {
                    // in this order: the data has to go before OLE does
                    let received = Ole::new().map_err(io::Error::from).and_then(|_ole| {
                        let until = Instant::now() + RECEIVE;
                        receive::later(&data.resolve()?, base.as_deref(), until)
                    });
                    events.system(answer_with(drag, received));
                };
                thread::Builder::new().name("receive".into()).spawn(run)
            });
        let is_started = started.is_ok();
        if let Err(e) = started {
            self.events.system(answer_with(drag, Err(e)));
        }
        is_started
    }
}

fn answer_with(drag: Drag, received: io::Result<Received>) -> Event {
    match received {
        Ok((paths, folder)) => Event::Caught {
            drag,
            paths,
            folder,
        },
        Err(e) => {
            // these errors have no names in them
            log::warn!("another program did not hand over its files: {e}");
            Event::NotCaught { drag }
        }
    }
}

#[implement(IDropTarget, Agile = false)]
struct Target(Rc<Catcher>);

/// Tell the source that it is a copy, or nothing. Never a move: it might remove the files.
///
/// # Safety
/// `effect` is null or valid.
unsafe fn answer(effect: *mut DROPEFFECT, taken: bool) {
    // SAFETY: see above
    if let Some(effect) = unsafe { effect.as_mut() } {
        *effect = match taken {
            true => DROPEFFECT_COPY,
            false => DROPEFFECT_NONE,
        };
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: null or valid for the call
        let allowed = unsafe { effect.as_ref() }.copied();
        let taken = self
            .0
            .entered(data.as_ref(), allowed.unwrap_or(DROPEFFECT_NONE));
        // SAFETY: as above
        unsafe { answer(effect, taken) };
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        // SAFETY: null or valid for the call
        unsafe { answer(effect, self.0.is_taken()) };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.0.exited();
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: null or valid for the call
        unsafe { answer(effect, self.0.dropped(data.as_ref())) };
        Ok(())
    }
}

/// None of them shows a window or moves the pointer.
#[cfg(test)]
mod tests {
    use std::{cell::Cell, fs, mem::ManuallyDrop, path::Path, time::SystemTime};

    use file_transfer::Entry;
    use tempfile::TempDir;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use windows::Win32::{
        Foundation::{DV_E_FORMATETC, E_NOTIMPL, HGLOBAL, S_OK},
        System::{
            Com::{
                FORMATETC, IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, IStream,
                STGM, STGM_CREATE, STGM_DELETEONRELEASE, STGM_READWRITE, STGM_SHARE_EXCLUSIVE,
                STGMEDIUM, STGMEDIUM_0, STREAM_SEEK_END,
                StructuredStorage::{CreateStreamOnHGlobal, StgCreateDocfile, StgOpenStorage},
                TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::CF_HDROP,
        },
        UI::Shell::{CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW},
    };
    use windows_core::{BOOL, HRESULT, HSTRING, w};

    use super::*;
    use crate::drag::{
        self,
        contents::Listing,
        windows::{
            data::{self, registered},
            handle_until,
        },
    };

    struct Test {
        catcher: Rc<Catcher>,
        target: IDropTarget,
        events: UnboundedReceiver<drag::Event>,
        /// where files go that are not on the disk
        base: TempDir,
        // the last one, as it has to go after the others
        _ole: Ole,
    }

    const COPY_OR_MOVE: DROPEFFECT = DROPEFFECT(3);
    const MOVE: DROPEFFECT = DROPEFFECT(2);

    impl Test {
        /// a drag that is being taken over
        fn new() -> Self {
            let ole = Ole::new().unwrap();
            let (sender, events) = unbounded_channel();
            let base = tempfile::tempdir().unwrap();
            let folder = Some(base.path().to_owned());
            let catcher = Catcher::new(Events(sender), folder).unwrap();
            let middle = POINT { x: 100, y: 100 };
            catcher.current.replace(Some(Current::new(7, middle)));
            Self {
                target: Target(catcher.clone()).into(),
                catcher,
                events,
                base,
                _ole: ole,
            }
        }

        fn enter(&self, data: &IDataObject, mut effect: DROPEFFECT) -> DROPEFFECT {
            let (keys, at) = (MODIFIERKEYS_FLAGS(1), POINTL { x: 100, y: 100 });
            // SAFETY: everything is valid for the call
            unsafe { self.target.DragEnter(data, keys, at, &mut effect) }.unwrap();
            effect
        }

        fn drop(&self, data: &IDataObject) -> DROPEFFECT {
            let mut effect = COPY_OR_MOVE;
            let (keys, at) = (MODIFIERKEYS_FLAGS(0), POINTL { x: 100, y: 100 });
            // SAFETY: everything is valid for the call
            unsafe { self.target.Drop(data, keys, at, &mut effect) }.unwrap();
            effect
        }

        /// as if the button had been released here
        fn release(&self) {
            let mut current = self.catcher.current.borrow_mut();
            let catch = &mut current.as_mut().unwrap().catch;
            let later = Instant::now() + Duration::from_millis(50);
            assert_eq!(catch.tick(true, true, later), Act::Release);
        }

        fn event(&mut self) -> Option<Event> {
            match self.events.try_recv() {
                Ok(drag::Event::System(event)) => Some(event),
                _ => None,
            }
        }

        /// it is dragged over the window, and the button is released there
        fn take(&mut self, data: &IDataObject) {
            assert_eq!(self.enter(data, COPY_OR_MOVE), DROPEFFECT_COPY);
            assert!(self.catcher.is_taken());
            self.release();
            assert_eq!(self.drop(data), DROPEFFECT_COPY);
            assert!(matches!(self.event(), Some(Event::Receiving { drag: 7 })));
        }

        /// The files, once they are here. Other threads may ask this one for them.
        fn caught(&mut self) -> Received {
            let until = Instant::now() + Duration::from_secs(20);
            loop {
                match self.event() {
                    Some(Event::Caught {
                        drag: 7,
                        paths,
                        folder,
                    }) => return (paths, folder),
                    Some(_) => panic!("not caught"),
                    None => assert!(Instant::now() < until, "nothing is said"),
                }
                handle_until(Instant::now() + Duration::from_millis(5));
            }
        }

        fn is_empty(&self) -> bool {
            fs::read_dir(self.base.path()).unwrap().next().is_none()
        }
    }

    /// The drag of a program: what it gives for a format and a number.
    #[implement(IDataObject, Agile = false)]
    struct Dragged {
        gives: Vec<(u16, i32, Given)>,
        /// Files on the disk are only given after the drag.
        over: Rc<Cell<bool>>,
    }

    enum Given {
        Memory(Vec<u8>),
        Stream(Vec<u8>),
        /// with one stream in it
        Storage(Vec<u8>),
    }

    fn dragged(gives: Vec<(u16, i32, Given)>) -> IDataObject {
        let over = Rc::new(Cell::new(true));
        Dragged { gives, over }.into()
    }

    /// with these bytes as CF_HDROP
    fn on_disk(bytes: &[u8]) -> IDataObject {
        dragged(vec![(CF_HDROP.0, -1, Given::Memory(bytes.to_vec()))])
    }

    fn block(bytes: &[u8]) -> HGLOBAL {
        // SAFETY: the block is as long as what is copied
        unsafe {
            let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).unwrap();
            let start = GlobalLock(block).cast::<u8>();
            start.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            let _ = GlobalUnlock(block);
            block
        }
    }

    /// stands at its end
    fn stream(bytes: &[u8]) -> IStream {
        // SAFETY: the stream owns the block
        unsafe { CreateStreamOnHGlobal(block(bytes), true) }
            .and_then(|stream| {
                // SAFETY: a plain call
                unsafe { stream.Seek(0, STREAM_SEEK_END, None) }.map(|()| stream)
            })
            .unwrap()
    }

    const MODE: STGM = STGM(STGM_READWRITE.0 | STGM_SHARE_EXCLUSIVE.0 | STGM_CREATE.0);

    impl IDataObject_Impl for Dragged_Impl {
        fn GetData(&self, wanted: *const FORMATETC) -> Result<STGMEDIUM> {
            // SAFETY: valid for the call
            let wanted = unsafe { &*wanted };
            let fits = |(name, index, _): &&(u16, i32, _)| {
                (*name, *index) == (wanted.cfFormat, wanted.lindex)
            };
            let found = self.gives.iter().find(fits);
            let (name, _, given) = found.ok_or(DV_E_FORMATETC)?;
            if *name == CF_HDROP.0 && !self.over.get() {
                return Err(DV_E_FORMATETC.into());
            }
            let (kind, u) = match given {
                Given::Memory(bytes) => {
                    let u = STGMEDIUM_0 {
                        hGlobal: block(bytes),
                    };
                    (TYMED_HGLOBAL, u)
                }
                Given::Stream(bytes) => {
                    let pstm = ManuallyDrop::new(Some(stream(bytes)));
                    (TYMED_ISTREAM, STGMEDIUM_0 { pstm })
                }
                Given::Storage(bytes) => {
                    // SAFETY: a storage of ours, in a temporary file of the system
                    let storage = unsafe {
                        let mode = MODE | STGM_DELETEONRELEASE;
                        let storage = StgCreateDocfile(None, mode, None)?;
                        let part = storage.CreateStream(w!("part"), MODE, 0, 0)?;
                        let mut done = 0;
                        let start = bytes.as_ptr().cast();
                        part.Write(start, bytes.len() as u32, Some(&mut done))
                            .ok()?;
                        storage
                    };
                    let pstg = ManuallyDrop::new(Some(storage));
                    (TYMED_ISTORAGE, STGMEDIUM_0 { pstg })
                }
            };
            Ok(STGMEDIUM {
                tymed: kind.0 as u32,
                u,
                ..Default::default()
            })
        }

        fn QueryGetData(&self, wanted: *const FORMATETC) -> HRESULT {
            // SAFETY: valid for the call
            let wanted = unsafe { &*wanted };
            let known = self.gives.iter().any(|(name, ..)| *name == wanted.cfFormat);
            if known { S_OK } else { DV_E_FORMATETC }
        }

        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumFormatEtc(&self, _: u32) -> Result<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }

        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
            Err(E_NOTIMPL.into())
        }

        fn DUnadvise(&self, _: u32) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
            Err(E_NOTIMPL.into())
        }
    }

    /// described as files with these names and sizes, and given like this
    fn described(files: Vec<(&str, u64, Given)>) -> IDataObject {
        let entry = |(name, size, _): &(&str, u64, _)| Entry {
            name: (*name).to_owned(),
            parent: None,
            item: 0,
            folder: false,
            size: *size,
            modified: SystemTime::UNIX_EPOCH,
            executable: false,
        };
        let entries: Vec<_> = files.iter().map(entry).collect();
        let names = Given::Memory(Listing::new(&entries).descriptors());
        let mut gives = vec![(registered(CFSTR_FILEDESCRIPTORW), -1, names)];
        let contents = registered(CFSTR_FILECONTENTS);
        let given = files.into_iter().zip(0..);
        gives.extend(given.map(|((_, _, given), index)| (contents, index, given)));
        dragged(gives)
    }

    /// a `DROPFILES` with these paths
    fn files(paths: &str) -> Vec<u8> {
        let mut bytes = [20u32, 0, 0, 0, 1].map(u32::to_le_bytes).concat();
        bytes.extend(paths.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    }

    #[test]
    fn files_are_taken_as_a_copy_once_the_button_was_released_here() {
        let mut test = Test::new();
        test.take(&on_disk(&files("C:\\a.txt\0C:\\Ordner ä\0\0")));
        let (paths, folder) = test.caught();
        assert!(folder.is_none() && test.is_empty());
        assert_eq!(paths, [Path::new("C:\\a.txt"), Path::new("C:\\Ordner ä")]);
        // nothing is left to be done
        assert!(test.catcher.work().is_none());
        assert!(test.event().is_none());
    }

    #[test]
    fn a_drop_of_the_user_is_not_ours() {
        let mut test = Test::new();
        let data = on_disk(&files("C:\\a.txt\0\0"));
        test.enter(&data, COPY_OR_MOVE);
        assert_eq!(test.drop(&data), DROPEFFECT_NONE);
        assert!(test.event().is_none());
        assert!(test.catcher.work().is_none());
        assert!(matches!(test.event(), Some(Event::NotCaught { drag: 7 })));
    }

    #[test]
    fn other_drags_are_left_alone() {
        let list = files("C:\\a.txt\0\0");
        for (data, effect) in [
            // text, for example
            (dragged(Vec::new()), COPY_OR_MOVE),
            // they could only be moved
            (on_disk(&list), MOVE),
            // nonsense
            (on_disk(&list[..30]), COPY_OR_MOVE),
            (on_disk(&[0xFF; 64]), COPY_OR_MOVE),
            (described(Vec::new()), COPY_OR_MOVE),
        ] {
            let mut test = Test::new();
            assert_eq!(test.enter(&data, effect), DROPEFFECT_NONE);
            assert!(!test.catcher.is_taken());
            assert!(test.catcher.work().is_none());
            assert!(matches!(test.event(), Some(Event::NotCaught { drag: 7 })));
        }
    }

    #[test]
    fn files_that_are_only_described_are_written_first() {
        let mut test = Test::new();
        let long: Vec<u8> = (0..600_000u32).map(|at| at as u8).collect();
        let data = described(vec![
            ("photos\\ä.png", 600_000, Given::Stream(long.clone())),
            // the block is larger than the file
            ("a.txt", 4, Given::Memory(b"text and more".to_vec())),
            ("RE: hello.msg", 0, Given::Storage(b"a mail".to_vec())),
        ]);
        test.take(&data);
        let (paths, folder) = test.caught();
        let folder = folder.unwrap();
        let base = folder.path();
        assert!(base.starts_with(test.base.path()));
        let names = ["photos", "a.txt", "RE_ hello.msg"];
        assert_eq!(paths, names.map(|name| base.join(name)));
        assert!(fs::read(base.join("photos/ä.png")).unwrap() == long);
        assert_eq!(fs::read(&paths[1]).unwrap(), b"text");
        // SAFETY: plain calls with valid arguments
        let mail = unsafe {
            let mode = STGM_READWRITE | STGM_SHARE_EXCLUSIVE;
            let path = HSTRING::from(paths[2].as_path());
            let storage = StgOpenStorage(&path, None, mode, None, 0).unwrap();
            let part = storage.OpenStream(w!("part"), None, mode, 0).unwrap();
            let (mut bytes, mut count) = ([0; 20], 0);
            let result = part.Read(bytes.as_mut_ptr().cast(), 20, Some(&mut count));
            assert!(result.is_ok());
            bytes[..count as usize].to_vec()
        };
        assert_eq!(mail, b"a mail");
        drop(folder);
        assert!(test.is_empty());
    }

    #[test]
    fn files_that_are_not_handed_over_are_not_caught() {
        let mut test = Test::new();
        let first = ("a.txt", 4, Given::Memory(b"text".to_vec()));
        let names = described(vec![first, ("b.txt", 4, Given::Memory(Vec::new()))]);
        // SAFETY: a valid format
        let names = unsafe {
            let format = data::format(registered(CFSTR_FILEDESCRIPTORW), -1, TYMED_HGLOBAL);
            let medium = data::Medium(names.GetData(&format).unwrap());
            let block = medium.0.u.hGlobal;
            let start = GlobalLock(block).cast::<u8>();
            let bytes = std::slice::from_raw_parts(start, 4 + 2 * 592).to_vec();
            let _ = GlobalUnlock(block);
            bytes
        };
        let first = Given::Memory(b"text".to_vec());
        let data = dragged(vec![
            (registered(CFSTR_FILEDESCRIPTORW), -1, Given::Memory(names)),
            (registered(CFSTR_FILECONTENTS), 0, first),
        ]);
        test.enter(&data, COPY_OR_MOVE);
        test.release();
        assert_eq!(test.drop(&data), DROPEFFECT_NONE);
        assert!(matches!(test.event(), Some(Event::Receiving { drag: 7 })));
        assert!(matches!(test.event(), Some(Event::NotCaught { drag: 7 })));
        assert!(test.is_empty());
    }

    /// As a browser does it that has to download the file.
    #[test]
    fn files_that_are_given_after_the_drag_are_waited_for() {
        let mut test = Test::new();
        let over = Rc::new(Cell::new(false));
        let list = files("C:\\download.zip\0\0");
        let gives = vec![(CF_HDROP.0, -1, Given::Memory(list))];
        let data: IDataObject = Dragged {
            gives,
            over: over.clone(),
        }
        .into();
        test.take(&data);
        assert!(test.event().is_none(), "too early");
        over.set(true);
        let (paths, folder) = test.caught();
        assert_eq!(paths, [Path::new("C:\\download.zip")]);
        assert!(folder.is_none());
        // it never comes
        let mut test = Test::new();
        over.set(false);
        test.take(&data);
        let until = Instant::now() + Duration::from_secs(20);
        let said = loop {
            if let Some(event) = test.event() {
                break event;
            }
            assert!(Instant::now() < until, "nothing is said");
            handle_until(Instant::now() + Duration::from_millis(5));
        };
        assert!(matches!(said, Event::NotCaught { drag: 7 }));
    }

    /// Some programs unpack files for a drag and remove them after it.
    #[test]
    fn temporary_files_are_kept() {
        let mut test = Test::new();
        let theirs = tempfile::tempdir().unwrap();
        let file = theirs.path().join("a.txt");
        fs::write(&file, "text").unwrap();
        test.take(&on_disk(&files(&format!("{}\0\0", file.display()))));
        drop(theirs);
        let (paths, folder) = test.caught();
        assert_eq!(paths, [folder.as_ref().unwrap().path().join("a.txt")]);
        assert_eq!(fs::read(&paths[0]).unwrap(), b"text");
        drop(folder);
        assert!(test.is_empty());
    }

    #[test]
    fn a_drag_that_is_not_wanted_any_more_is_let_go_without_an_answer() {
        let mut test = Test::new();
        test.catcher.handle().let_go(7);
        assert!(test.catcher.work().is_none());
        assert!(test.catcher.current.borrow().is_none());
        assert!(test.event().is_none());
    }

    #[test]
    fn odd_arguments_do_no_harm() {
        let test = Test::new();
        let (keys, at) = (MODIFIERKEYS_FLAGS(0), POINTL::default());
        // SAFETY: null is what is tested
        unsafe {
            let none = std::ptr::null_mut();
            assert!(test.target.DragEnter(None, keys, at, none).is_ok());
            assert!(test.target.DragOver(keys, at, none).is_ok());
            assert!(test.target.DragLeave().is_ok());
            assert!(test.target.Drop(None, keys, at, none).is_ok());
        }
    }
}
