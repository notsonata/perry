//! Takes over a drag that the user holds at the edge, see [`Catch`].

use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{POINT, POINTL, S_OK, SIZE},
    System::{
        Com::{IDataObject, TYMED_HGLOBAL},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{
            CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
            RegisterDragDrop, ReleaseStgMedium,
        },
        SystemServices::MODIFIERKEYS_FLAGS,
    },
};
use windows_core::{Ref, Result, implement};

use super::{Window, data, dpi, hide_or_end, input, lock, scaled, wake};
use crate::drag::{
    Events,
    catch::{Act, Catch, TICK},
    contents::dropped_paths,
    engine::MAX_ITEMS,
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
}

/// for other threads
pub struct Handle {
    inbox: Arc<Inbox>,
    window: isize,
    events: Events,
}

impl Handle {
    pub fn catch(&self, drag: Drag) {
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
    paths: Vec<PathBuf>,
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
            paths: Vec::new(),
            give_up: false,
        }
    }
}

impl Catcher {
    pub fn new(events: Events) -> Result<Rc<Self>> {
        let catcher = Rc::new(Self {
            window: Window::new(ALPHA)?,
            events,
            inbox: Arc::default(),
            current: RefCell::new(None),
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
        let paths = data.filter(|_| can_copy).and_then(paths);
        let mut current = self.current.borrow_mut();
        let Some(current) = current.as_mut() else {
            return false;
        };
        let now = Instant::now();
        match paths {
            Some(paths) => {
                log::info!(
                    "a drag of {} item(s) came over the window after {} ms",
                    paths.len(),
                    now.duration_since(current.since).as_millis()
                );
                current.paths = paths;
                current.catch.entered(now);
                true
            }
            None => {
                // files that are only promised as well
                current.give_up = !current.catch.is_released();
                false
            }
        }
    }

    fn is_taken(&self) -> bool {
        let current = self.current.borrow();
        current
            .as_ref()
            .is_some_and(|current| !current.give_up && !current.paths.is_empty())
    }

    fn exited(&self) {
        if let Some(current) = self.current.borrow_mut().as_mut() {
            current.give_up |= current.catch.exited();
        }
    }

    /// Returns whether it was the drop that was made here.
    fn dropped(&self) -> bool {
        let caught = {
            let mut current = self.current.borrow_mut();
            if let Some(current) = current.as_mut() {
                // the user's own release means that nothing should be dragged on
                current.give_up |= !current.catch.is_released();
            }
            current.take_if(|current| !current.give_up)
        };
        let Some(Current {
            drag, paths, since, ..
        }) = caught
        else {
            return false;
        };
        log::info!("taken over after {} ms", since.elapsed().as_millis());
        let taken = !paths.is_empty();
        self.events.system(match taken {
            true => Event::Caught { drag, paths },
            false => Event::NotCaught { drag },
        });
        taken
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
        _: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: null or valid for the call
        unsafe { answer(effect, self.0.dropped()) };
        Ok(())
    }
}

/// The files and folders in a drag of another program, if it is one of existing files.
fn paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    let wanted = data::format(CF_HDROP.0, -1, TYMED_HGLOBAL);
    // SAFETY: The block is only read within its size, while it is locked, and then released.
    let paths = unsafe {
        if data.QueryGetData(&wanted) != S_OK {
            return None;
        }
        let mut medium = data.GetData(&wanted).ok()?;
        let mut paths = None;
        if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let block = medium.u.hGlobal;
            let start = GlobalLock(block);
            if !start.is_null() {
                let bytes = std::slice::from_raw_parts(start.cast::<u8>(), GlobalSize(block));
                paths = dropped_paths(bytes, MAX_ITEMS);
                // an "error" only says that it is no longer locked
                let _ = GlobalUnlock(block);
            }
        }
        ReleaseStgMedium(&mut medium);
        paths
    };
    let path = |units: Vec<u16>| PathBuf::from(OsString::from_wide(&units));
    paths.map(|paths| paths.into_iter().map(path).collect())
}

/// None of them shows a window or moves the pointer.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use windows::Win32::{
        Foundation::HGLOBAL,
        System::{
            Com::{STGMEDIUM, STGMEDIUM_0},
            Memory::{GMEM_MOVEABLE, GlobalAlloc},
        },
    };

    use super::*;
    use crate::drag::{self, windows::Ole};

    struct Test {
        catcher: Rc<Catcher>,
        target: IDropTarget,
        events: UnboundedReceiver<drag::Event>,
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
            let catcher = Catcher::new(Events(sender)).unwrap();
            let middle = POINT { x: 100, y: 100 };
            catcher.current.replace(Some(Current::new(7, middle)));
            Self {
                target: Target(catcher.clone()).into(),
                catcher,
                events,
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
    }

    /// like the drag of a program, with these bytes as CF_HDROP
    fn dragged(bytes: Option<&[u8]>) -> IDataObject {
        let (known, state) = (Arc::default(), Rc::default());
        let events = Events(unbounded_channel().0);
        let object: IDataObject = data::Data::new(7, events, known, state).into();
        if let Some(bytes) = bytes {
            // SAFETY: the block is as long as what is copied, and the object takes it over
            unsafe {
                let block: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).unwrap();
                let start = GlobalLock(block).cast::<u8>();
                start.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
                let _ = GlobalUnlock(block);
                let medium = STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    u: STGMEDIUM_0 { hGlobal: block },
                    ..Default::default()
                };
                let format = data::format(CF_HDROP.0, -1, TYMED_HGLOBAL);
                object.SetData(&format, &medium, true).unwrap();
            }
        }
        object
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
        let data = dragged(Some(&files("C:\\a.txt\0C:\\Ordner ä\0\0")));
        assert_eq!(test.enter(&data, COPY_OR_MOVE), DROPEFFECT_COPY);
        assert!(test.catcher.is_taken());
        test.release();
        assert_eq!(test.drop(&data), DROPEFFECT_COPY);
        let Some(Event::Caught { drag: 7, paths }) = test.event() else {
            panic!("not caught");
        };
        assert_eq!(paths, [Path::new("C:\\a.txt"), Path::new("C:\\Ordner ä")]);
        // nothing is left to be done
        assert!(test.catcher.work().is_none());
        assert!(test.event().is_none());
    }

    #[test]
    fn a_drop_of_the_user_is_not_ours() {
        let mut test = Test::new();
        let data = dragged(Some(&files("C:\\a.txt\0\0")));
        test.enter(&data, COPY_OR_MOVE);
        assert_eq!(test.drop(&data), DROPEFFECT_NONE);
        assert!(test.event().is_none());
        assert!(test.catcher.work().is_none());
        assert!(matches!(test.event(), Some(Event::NotCaught { drag: 7 })));
    }

    #[test]
    fn other_drags_are_left_alone() {
        let list = files("C:\\a.txt\0\0");
        for (bytes, effect) in [
            // files that are only promised
            (None, COPY_OR_MOVE),
            // they could only be moved
            (Some(&list[..]), MOVE),
            // nonsense
            (Some(&list[..30]), COPY_OR_MOVE),
            (Some(&[0xFF; 64]), COPY_OR_MOVE),
        ] {
            let mut test = Test::new();
            let data = dragged(bytes);
            assert_eq!(test.enter(&data, effect), DROPEFFECT_NONE);
            assert!(!test.catcher.is_taken());
            assert!(test.catcher.work().is_none());
            assert!(matches!(test.event(), Some(Event::NotCaught { drag: 7 })));
        }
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
