//! Goes on with a drag from another device: a card under the pointer, and once it is pressed,
//! a native drag that looks the same. Each drag has its own thread.

use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{
        COLORREF, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, POINT,
        RECT, S_OK, SIZE,
    },
    Graphics::Gdi::{
        BeginPaint, DeleteObject, EndPaint, GetMonitorInfoW, InvalidateRect, MONITORINFO,
        PAINTSTRUCT,
    },
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject},
        Ole::{
            DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl,
        },
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::{
        Shell::{CLSID_DragDropHelper, IDragSourceHelper, SHDRAGIMAGE},
        WindowsAndMessaging::{KillTimer, SetTimer, WM_LBUTTONDOWN, WM_PAINT, WM_TIMER},
    },
};
use windows_core::{BOOL, Error, HRESULT, Result, implement};

use super::{
    Ole, Window, data, display, dpi, handle_until, hide_or_end, input, lock,
    picture::{self, Icon, Picture},
    scaled, wake,
};
use crate::drag::{
    Events,
    flow::Drag,
    system::{Event, Item, List},
};

/// where the pointer holds the card, at 96 dpi
const GRIP: i32 = 22;
/// how often the card follows the pointer
const FOLLOW: Duration = Duration::from_millis(10);
/// how long the native drag may take to end after it was cancelled
const END: Duration = Duration::from_millis(500);
/// For waits that a message or the timer ends anyway.
const PAUSE: Duration = Duration::from_secs(1);

/// what other threads know of a card
pub struct Shared {
    pub drag: Drag,
    events: Events,
    title: String,
    inbox: Mutex<Inbox>,
    /// 0 while there is none
    window: AtomicIsize,
    /// [`Event::Ended`] was sent
    over: AtomicBool,
    known: Arc<data::Known>,
}

#[derive(Default)]
struct Inbox {
    items: Option<Vec<Item>>,
    /// and whether to release the button
    cancelled: Option<bool>,
}

impl Shared {
    pub fn new(drag: Drag, title: String, events: Events) -> Self {
        Self {
            drag,
            events,
            title,
            inbox: Mutex::default(),
            window: AtomicIsize::new(0),
            over: AtomicBool::new(false),
            known: Arc::default(),
        }
    }

    pub fn is_over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    fn wake(&self) {
        match self.window.load(Ordering::SeqCst) {
            // it looks when it is ready
            0 => {}
            window => {
                wake(window);
            }
        }
    }

    pub fn fill(self: &Arc<Self>, items: Vec<Item>) {
        lock(&self.inbox).items = Some(items);
        self.wake();
        // so that the names are there when the first program wants to see them
        let shared = self.clone();
        self.events.system(Event::List(List {
            drag: self.drag,
            done: Box::new(move |listing| {
                shared.known.set(listing);
                shared.wake();
            }),
        }));
    }

    pub fn cancel(self: &Arc<Self>, release: bool) {
        lock(&self.inbox).cancelled = Some(release);
        self.wake();
        let shared = self.clone();
        let watch = move || {
            thread::sleep(END);
            if shared.is_over() {
                return;
            }
            // the program under the pointer hangs, for example
            log::warn!("a cancelled drag does not end");
            if release {
                // the next step can end the helper
                release_button();
            }
            let window = shared.window.load(Ordering::SeqCst);
            if window != 0 {
                hide_or_end(window);
            }
            shared.end(false);
        };
        let watched = thread::Builder::new().name("watch".into()).spawn(watch);
        if let Err(e) = watched {
            log::warn!("cannot watch the end of a drag: {e}");
        }
    }

    fn cancelled(&self) -> Option<bool> {
        lock(&self.inbox).cancelled
    }

    /// Says once that the drag has ended. The button is released before that, as asked for:
    /// nothing is dropped any more, as the source refuses that from the cancelling on.
    fn end(&self, dropped: bool) {
        if !self.over.swap(true, Ordering::SeqCst) {
            if self.cancelled() == Some(true) {
                release_button();
            }
            let drag = self.drag;
            self.events.system(Event::Ended { drag, dropped });
        }
    }
}

/// if it is held
pub fn release_button() {
    if input::is_held() {
        let at = input::pointer().unwrap_or_default();
        if !input::release(at) {
            log::warn!("Windows does not let the button be released now");
        }
    }
}

pub fn start(shared: Arc<Shared>) {
    let of_thread = shared.clone();
    let run = move || {
        let shared = of_thread;
        // in this order: the card has to go before OLE does
        let result = Ole::new().and_then(|_ole| Card::run(&shared));
        if let Err(e) = result {
            log::warn!("cannot go on with a drag: {e}");
        }
        shared.end(false);
    };
    let started = thread::Builder::new().name("card".into()).spawn(run);
    if let Err(e) = started {
        log::warn!("cannot go on with a drag: {e}");
        shared.end(false);
    }
}

thread_local! {
    /// the one of this thread
    static CARD: RefCell<Option<Rc<Card>>> = const { RefCell::new(None) };
}

struct Card {
    shared: Arc<Shared>,
    window: Window,
    /// empty until it is known what is dragged
    items: RefCell<Vec<Item>>,
    icon: OnceCell<Icon>,
    /// where it is, and for which scaling
    place: Cell<Option<(POINT, i32)>>,
    /// [`Event::CardShown`] was sent
    shown: Cell<bool>,
    pressed: Cell<bool>,
    /// the native drag is about to run or does
    dragging: Cell<bool>,
    /// [`Event::Running`] was sent
    running: Cell<bool>,
    /// to which side the pointer was moved last
    side: Cell<i32>,
}

impl Card {
    fn run(shared: &Arc<Shared>) -> Result<()> {
        let card = Rc::new(Self {
            shared: shared.clone(),
            window: Window::new(255)?,
            items: RefCell::default(),
            icon: OnceCell::new(),
            place: Cell::new(None),
            shown: Cell::new(false),
            pressed: Cell::new(false),
            dragging: Cell::new(false),
            running: Cell::new(false),
            side: Cell::new(1),
        });
        CARD.set(Some(card.clone()));
        let window = card.window.0.0 as isize;
        shared.window.store(window, Ordering::SeqCst);
        let result = card.wait_and_drag();
        // the last one, so the window is destroyed here
        shared.window.store(0, Ordering::SeqCst);
        card.window.hide();
        CARD.set(None);
        result
    }

    fn wait_and_drag(self: &Rc<Self>) -> Result<()> {
        // `follow` is also needed while `DoDragDrop` has the thread
        // SAFETY: our own window; without a procedure it gets messages
        if unsafe { SetTimer(Some(self.window.0), 1, FOLLOW.as_millis() as u32, None) } == 0 {
            return Err(Error::from_thread());
        }
        self.follow();
        loop {
            let (items, cancelled) = {
                let mut inbox = lock(&self.shared.inbox);
                (inbox.items.take(), inbox.cancelled)
            };
            if cancelled.is_some() {
                return Ok(());
            }
            if let Some(items) = items {
                self.fill(items);
            }
            // before it is filled, there is nothing to drag
            let pressed = self.pressed.take();
            if pressed && self.shown.get() && !self.items.borrow().is_empty() {
                return self.drag();
            }
            handle_until(Instant::now() + PAUSE);
        }
    }

    fn fill(&self, items: Vec<Item>) {
        if let Some(icon) = items.first().and_then(Icon::of) {
            let _ = self.icon.set(icon);
        }
        self.items.replace(items);
        self.redraw();
    }

    fn redraw(&self) {
        // SAFETY: our own window
        let _ = unsafe { InvalidateRect(Some(self.window.0), None, false) };
    }

    /// until it is pressed
    fn follow(&self) {
        // the screen is locked, for example
        let Some(pointer) = input::pointer() else {
            return;
        };
        let dpi = dpi(pointer);
        let size = picture::size(dpi);
        let place = place(pointer, scaled(GRIP, dpi), size, area(pointer));
        let before = self.place.get();
        // as long as something else is above it, it is raised again
        if before != Some((place, dpi)) || !self.shown.get() {
            if self.window.show(place, size).is_err() {
                return;
            }
            self.place.set(Some((place, dpi)));
            if before.is_none_or(|(_, before)| before != dpi) {
                self.redraw();
            }
        }
        if !self.shown.get() && self.window.is_at(pointer) {
            self.shown.set(true);
            let drag = self.shared.drag;
            self.shared.events.system(Event::CardShown { drag });
        }
    }

    /// `DoDragDrop` only asks the source when something happens, such as a movement.
    fn nudge(&self) {
        let side = -self.side.get();
        self.side.set(side);
        if let Some(at) = input::pointer() {
            input::move_to(POINT {
                x: at.x + side,
                y: at.y,
            });
        }
    }

    fn timer(&self) {
        if self.shared.is_over() {
            // also if a program hangs: the pointer must not tremble for ever
        } else if !self.dragging.get() {
            self.follow();
        } else if !self.running.get() || self.shared.cancelled().is_some() {
            self.nudge();
        }
    }

    fn draw(&self) {
        let mut paint = PAINTSTRUCT::default();
        let (_, dpi) = self.place.get().unwrap_or((POINT::default(), 96));
        // SAFETY: our own window; begin and end belong together
        unsafe {
            let dc = BeginPaint(self.window.0, &mut paint);
            self.picture(&self.items.borrow(), dpi).draw(dc);
            let _ = EndPaint(self.window.0, &paint);
        }
    }

    fn picture<'a>(&'a self, items: &'a [Item], dpi: i32) -> Picture<'a> {
        Picture {
            title: &self.shared.title,
            items,
            icon: self.icon.get(),
            dpi,
        }
    }

    /// Returns when nobody needs what was dragged any more.
    fn drag(self: &Rc<Self>) -> Result<()> {
        let shared = &self.shared;
        let state = Rc::new(data::State::default());
        let data = data::Data::new(
            shared.drag,
            shared.events.clone(),
            shared.known.clone(),
            state.clone(),
        );
        let data: IDataObject = data.into();
        if let Err(e) = self.set_image(&data) {
            log::warn!("a drag has no picture: {e}");
        }
        let source: IDropSource = Source {
            card: self.clone(),
            state: state.clone(),
        }
        .into();
        self.dragging.set(true);
        // From here on only the image under the pointer is to be seen. The window lets the
        // drag through then, and it stays, as the timer belongs to it.
        self.window.set_alpha(0)?;
        let mut effect = DROPEFFECT_NONE;
        // SAFETY: our own objects, on a thread that uses OLE
        let result = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
        drop(source);
        self.window.hide();
        // there is nothing to follow or to move any more, however long the copying takes
        // SAFETY: our own window
        let _ = unsafe { KillTimer(Some(self.window.0), 1) };
        // A target that works in the background may not say yet what it does.
        let taken = effect != DROPEFFECT_NONE || state.in_operation.get();
        let dropped = result == DRAGDROP_S_DROP && taken;
        match result {
            DRAGDROP_S_DROP | DRAGDROP_S_CANCEL => {}
            other => log::warn!("the native drag failed: {:#010x}", other.0),
        }
        shared.end(dropped);
        // The target may still need it, and its calls come to this thread. With a drop that
        // can take as long as the copying.
        drop(data);
        while !state.gone.get() {
            handle_until(Instant::now() + PAUSE);
        }
        Ok(())
    }

    fn set_image(&self, data: &IDataObject) -> Result<()> {
        let pointer = input::pointer().unwrap_or_default();
        let (place, dpi) = self.place.get().unwrap_or((pointer, 96));
        let SIZE { cx, cy } = picture::size(dpi);
        let bitmap = self.picture(&self.items.borrow(), dpi).bitmap()?;
        let image = SHDRAGIMAGE {
            sizeDragImage: SIZE { cx, cy },
            // where the pointer is in it, so that nothing jumps
            ptOffset: POINT {
                x: (pointer.x - place.x).clamp(0, cx - 1),
                y: (pointer.y - place.y).clamp(0, cy - 1),
            },
            hbmpDragImage: bitmap,
            crColorKey: COLORREF(0xFFFF_FFFF),
        };
        // SAFETY: the bitmap is valid, and belongs to the shell if that works
        unsafe {
            CoCreateInstance::<_, IDragSourceHelper>(
                &CLSID_DragDropHelper,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .and_then(|helper| helper.InitializeFromBitmap(&image, data))
            .inspect_err(|_| {
                let _ = DeleteObject(bitmap.into());
            })
        }
    }
}

/// Messages of a card. Returns whether it was one.
pub fn handle(window: HWND, message: u32) -> bool {
    let card = CARD.with(|card| card.try_borrow().ok().and_then(|card| card.clone()));
    let Some(card) = card.filter(|card| card.window.0 == window) else {
        return false;
    };
    match message {
        WM_PAINT => card.draw(),
        WM_TIMER => card.timer(),
        // the native drag is not started from within this
        WM_LBUTTONDOWN => card.pressed.set(true),
        _ => return false,
    }
    true
}

#[implement(IDropSource, Agile = false)]
struct Source {
    card: Rc<Card>,
    state: Rc<data::State>,
}

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let card = &self.card;
        let running = card.running.get();
        // Checked first: once a drag is cancelled, a release must not drop it.
        if escape.as_bool() || card.shared.cancelled().is_some() {
            DRAGDROP_S_CANCEL
        } else if keys.contains(MK_LBUTTON) {
            if !running {
                card.running.set(true);
                let drag = card.shared.drag;
                card.shared.events.system(Event::Running { drag });
            }
            S_OK
        } else if running {
            let on_explorer = data::is_over_explorer();
            self.state.on_explorer.set(on_explorer);
            let is_cancelled = || card.shared.cancelled().is_some();
            // Explorer has not asked for copies
            if !on_explorer && !self.state.may_drop(is_cancelled) {
                return DRAGDROP_S_CANCEL;
            }
            self.state.dropped.set(true);
            DRAGDROP_S_DROP
        } else {
            // released before it was a drag
            DRAGDROP_S_CANCEL
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// of the display
fn area(at: POINT) -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure has its size set; without a display it stays empty
    let _ = unsafe { GetMonitorInfoW(display(at), &mut info) };
    info.rcMonitor
}

/// Under the pointer, and all of it on the display.
fn place(pointer: POINT, grip: i32, size: SIZE, area: RECT) -> POINT {
    let within = |at: i32, length, start: i32, end: i32| (at - grip).min(end - length).max(start);
    POINT {
        x: within(pointer.x, size.cx, area.left, area.right),
        y: within(pointer.y, size.cy, area.top, area.bottom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_stays_on_the_display_and_under_the_pointer() {
        let (width, height) = (230, 44);
        let size = SIZE {
            cx: width,
            cy: height,
        };
        // the left one of two displays
        let area = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let at = |x, y| place(POINT { x, y }, GRIP, size, area);
        assert_eq!(at(-900, 500), POINT { x: -922, y: 478 });
        for (x, y) in [(-1920, 0), (-1, 1079), (-1920, 1079), (-1, 0)] {
            let POINT { x: left, y: top } = at(x, y);
            assert!((-1920..=-width).contains(&left) && (0..=1080 - height).contains(&top));
            assert!((left..left + width).contains(&x) && (top..top + height).contains(&y));
        }
    }
}
