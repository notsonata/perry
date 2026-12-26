//! Takes over a drag that the user holds at the edge, see [`Catch`].
//!
//! Files that an app only promises, such as a picture from a browser or an attachment, are
//! written to a folder of Perry's own after the drop, and only then said to be caught.

use std::{cell::RefCell, path::PathBuf, ptr::NonNull, sync::OnceLock, time::Instant};

use block2::RcBlock;
use objc2::{
    ClassType, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSColor, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSFilePromiseReceiver,
    NSPanel, NSPasteboard, NSPasteboardItem, NSPasteboardNameDrag, NSView,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSOperationQueue, NSPoint, NSPointInRect, NSRect, NSSize,
    NSString, NSURL, ns_string,
};

use super::{Main, input, on_main, on_main_after, panel, with_main};
use crate::drag::{
    catch::{Act, Catch, RECEIVE, TICK},
    early::{Folder, KEEP},
    engine::MAX_ITEMS,
    flow::Drag,
    system::Event,
};

/// Large enough that the pointer does not leave it in the meantime.
const SIZE: NSSize = NSSize::new(160., 160.);
/// Windows that are fully transparent are skipped by the system.
const ALPHA: f64 = 0.02;

fn file_url() -> &'static NSString {
    ns_string!("public.file-url")
}

pub struct Catcher {
    /// made beforehand, as that takes time
    panel: Retained<NSPanel>,
    current: RefCell<Option<Current>>,
    receiving: RefCell<Option<Receiving>>,
}

struct Current {
    drag: Drag,
    catch: Catch,
    /// to which side the last movement went
    side: f64,
}

/// what was dropped on our window, while the app that it comes from writes it
struct Receiving {
    drag: Drag,
    folder: Folder,
    /// also those that were on the disk already
    paths: Vec<PathBuf>,
    /// how many are still to come
    left: usize,
}

impl Catcher {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let panel = panel(SIZE, mtm);
        panel.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(
            0.5, 0.5, 0.5, ALPHA,
        )));
        panel.setContentView(Some(&CatchView::new(mtm)));
        Self {
            panel,
            current: RefCell::new(None),
            receiving: RefCell::new(None),
        }
    }

    fn take(&self, drag: Option<Drag>) -> Option<Current> {
        let mut current = self.current.borrow_mut();
        current.take_if(|current| drag.is_none_or(|drag| current.drag == drag))
    }

    fn may_hide(&self) -> bool {
        let current = self.current.borrow();
        current
            .as_ref()
            .is_none_or(|current| current.catch.may_hide())
    }

    fn middle(&self) -> NSPoint {
        let frame = self.panel.frame();
        NSPoint::new(
            frame.origin.x + frame.size.width / 2.,
            frame.origin.y + frame.size.height / 2.,
        )
    }
}

fn drag_pasteboard() -> Retained<NSPasteboard> {
    // SAFETY: a constant of the system
    NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag })
}

/// changes whenever something new is dragged
pub fn drag_count() -> isize {
    drag_pasteboard().changeCount()
}

/// Whether there is nothing but files and folders, on the disk or promised.
fn holds_files(board: &NSPasteboard) -> bool {
    let Some(items) = board.pasteboardItems() else {
        return false;
    };
    let wanted = NSFilePromiseReceiver::readableDraggedTypes();
    let wanted = wanted.arrayByAddingObject(file_url());
    let is_file = |item: Retained<NSPasteboardItem>| item.availableTypeFromArray(&wanted).is_some();
    (1..=MAX_ITEMS).contains(&items.count()) && items.iter().all(is_file)
}

fn path(item: &NSPasteboardItem) -> Option<PathBuf> {
    let url = NSURL::URLWithString(&*item.stringForType(file_url())?)?;
    // Finder may give a number instead of a path
    let path = url.filePathURL()?.path()?;
    Some(PathBuf::from(path.to_string()))
}

/// what is on the disk, and what the app has yet to write
#[derive(Default)]
struct Files {
    paths: Vec<PathBuf>,
    promised: Vec<Retained<NSFilePromiseReceiver>>,
}

fn files(board: &NSPasteboard) -> Files {
    let mut files = Files::default();
    let is_promise = |item: &NSPasteboardItem| {
        let promise = NSFilePromiseReceiver::readableDraggedTypes();
        item.availableTypeFromArray(&promise).is_some()
    };
    let items = board.pasteboardItems();
    let items: Vec<_> = items.iter().flatten().collect();
    // in the order of the items that have one
    let mut receivers = match items.iter().any(|item| is_promise(item)) {
        true => receivers(board).into_iter(),
        false => Vec::new().into_iter(),
    };
    for item in items {
        let path = path(&item);
        if !is_promise(&item) {
            files.paths.extend(path);
            continue;
        }
        let receiver = receivers.next();
        // some also say where it will be
        match path.filter(|path| path.exists()) {
            Some(path) => files.paths.push(path),
            None => files.promised.extend(receiver),
        }
    }
    files
}

fn receivers(board: &NSPasteboard) -> Vec<Retained<NSFilePromiseReceiver>> {
    let class = NSArray::from_slice(&[NSFilePromiseReceiver::class()]);
    // SAFETY: a class that can be read from a pasteboard, and no options
    let objects = unsafe { board.readObjectsForClasses_options(&class, None) };
    let objects = objects.iter().flatten();
    objects.filter_map(|o| o.downcast().ok()).collect()
}

/// Has the app write its files into this folder. `told` is called for each of them, on another
/// thread, with where it is, or a number for what went wrong. Returns how many there will be.
fn receive(
    promised: &[Retained<NSFilePromiseReceiver>],
    folder: &Folder,
    told: impl Fn(Result<PathBuf, isize>) + Clone + Send + 'static,
) -> usize {
    static QUEUE: OnceLock<Retained<NSOperationQueue>> = OnceLock::new();
    let Some(path) = folder.path().to_str() else {
        return 0;
    };
    let folder = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true);
    let ask = |receiver: &Retained<NSFilePromiseReceiver>| {
        let told = told.clone();
        let reader = RcBlock::new(move |url: NonNull<NSURL>, error: *mut NSError| {
            // SAFETY: both are valid for the call, and the error may be null
            let (url, error) = unsafe { (url.as_ref(), error.as_ref()) };
            told(match (error, url.path()) {
                (Some(error), _) => Err(error.code()),
                (None, Some(path)) => Ok(PathBuf::from(path.to_string())),
                (None, None) => Err(0),
            });
        });
        // SAFETY: There are no options, and the block can be called on any thread, as `told` can.
        unsafe {
            receiver.receivePromisedFilesAtDestination_options_operationQueue_reader(
                &folder,
                &NSDictionary::new(),
                QUEUE.get_or_init(NSOperationQueue::new),
                &reader,
            );
        }
        // only old programs promise several at once; the names are known from now on
        let (names, types) = (receiver.fileNames(), receiver.fileTypes());
        names.count().max(types.count()).max(1)
    };
    promised.iter().map(ask).sum()
}

impl Main {
    pub fn catch(&self, drag: Drag) {
        // A release that is on its way still needs the panel.
        if !self.catcher.may_hide() {
            return self.events.system(Event::NotCaught { drag });
        }
        if self.catcher.take(None).is_some() {
            self.catcher.panel.orderOut(None);
        }
        self.catcher.receiving.replace(None);
        let board = drag_pasteboard();
        let is_new = self.pressed.get() != Some(board.changeCount());
        if !(input::is_permitted() && input::is_held() && is_new && holds_files(&board)) {
            return self.events.system(Event::NotCaught { drag });
        }
        let pointer = input::pointer();
        let origin = NSPoint::new(pointer.x - SIZE.width / 2., pointer.y - SIZE.height / 2.);
        self.catcher.panel.setFrameOrigin(origin);
        self.catcher.panel.orderFrontRegardless();
        self.catcher.current.replace(Some(Current {
            drag,
            catch: Catch::new(Instant::now()),
            side: 1.,
        }));
        // The system only looks what is under a drag when it moves, so do that at once.
        self.catch_tick(drag);
    }

    pub fn let_go(&self, drag: Drag) {
        // A release that is on its way has to find our window; the drop or the timeout hides it.
        if self.catcher.may_hide() && self.catcher.take(Some(drag)).is_some() {
            self.catcher.panel.orderOut(None);
        }
        let mut receiving = self.catcher.receiving.borrow_mut();
        receiving.take_if(|receiving| receiving.drag == drag);
    }

    fn not_caught(&self, drag: Drag) {
        if self.catcher.take(Some(drag)).is_some() {
            self.catcher.panel.orderOut(None);
            self.events.system(Event::NotCaught { drag });
        }
    }

    fn catch_tick(&self, drag: Drag) {
        let over = NSPointInRect(input::pointer(), self.catcher.panel.frame());
        let (act, side) = {
            let mut current = self.catcher.current.borrow_mut();
            let Some(current) = current.as_mut().filter(|current| current.drag == drag) else {
                return;
            };
            current.side = -current.side;
            let act = current.catch.tick(input::is_held(), over, Instant::now());
            (act, current.side)
        };
        let middle = self.catcher.middle();
        match act {
            Act::Nothing => {}
            Act::Nudge => input::drag_to(NSPoint::new(middle.x + 2. * side, middle.y)),
            // in the middle of our window, wherever the pointer is going
            Act::Release => input::release(middle),
            Act::GiveUp => return self.not_caught(drag),
        }
        on_main_after(TICK, move |main| main.catch_tick(drag));
    }

    /// the drag is over our window; returns whether it is taken
    fn entered(&self, mask: NSDragOperation) -> bool {
        // Without this, the source would not let it be copied, and might even move it.
        let can_copy = mask.contains(NSDragOperation::Copy);
        let mut current = self.catcher.current.borrow_mut();
        let Some(current) = current.as_mut() else {
            return false;
        };
        match can_copy {
            true => current.catch.entered(Instant::now()),
            false => give_up_later(current.drag),
        }
        can_copy
    }

    fn exited(&self) {
        let mut current = self.catcher.current.borrow_mut();
        if let Some(current) = current.as_mut() {
            if current.catch.exited() {
                give_up_later(current.drag);
            }
        }
    }

    fn dropped(&self, board: &NSPasteboard) -> bool {
        // the user's own release means that nothing should be dragged on
        let released = |current: &mut Current| current.catch.is_released();
        let Some(current) = self.catcher.current.borrow_mut().take_if(released) else {
            return false;
        };
        let drag = current.drag;
        // not within the call that brings the drop
        on_main(move |main| {
            if main.catcher.current.borrow().is_none() {
                main.catcher.panel.orderOut(None);
            }
        });
        let Files { paths, promised } = files(board);
        if !promised.is_empty() {
            self.receive(drag, paths, &promised);
            return true;
        }
        let event = match paths.is_empty() {
            true => Event::NotCaught { drag },
            false => Event::Caught {
                drag,
                paths,
                folder: None,
            },
        };
        self.events.system(event);
        true
    }

    /// The app only starts to write its files when it is asked to within the drop.
    fn receive(
        &self,
        drag: Drag,
        paths: Vec<PathBuf>,
        promised: &[Retained<NSFilePromiseReceiver>],
    ) {
        let base = self.dropped_files.as_deref();
        let folder = base.map(|base| Folder::new(base, KEEP));
        let folder = match folder {
            Some(Ok(folder)) => folder,
            other => {
                let why = other.and_then(Result::err).map(|e| e.kind());
                log::warn!("there is no folder for promised files: {why:?}");
                return self.events.system(Event::NotCaught { drag });
            }
        };
        log::info!("{} item(s) are written by an app first", promised.len());
        self.events.system(Event::Receiving { drag });
        let left = receive(promised, &folder, move |result| {
            on_main(move |main| main.received(drag, result));
        });
        // what was already told comes to the main thread later than this
        self.catcher.receiving.replace(Some(Receiving {
            drag,
            folder,
            paths,
            left,
        }));
        on_main_after(RECEIVE, move |main| main.not_received(drag, "too slow"));
    }

    fn received(&self, drag: Drag, result: Result<PathBuf, isize>) {
        let path = match result {
            Ok(path) => path,
            Err(code) => return self.not_received(drag, &format!("error {code}")),
        };
        let done = {
            let mut receiving = self.catcher.receiving.borrow_mut();
            let Some(current) = receiving.as_mut().filter(|r| r.drag == drag) else {
                return;
            };
            current.paths.push(path);
            current.left = current.left.saturating_sub(1);
            receiving.take_if(|receiving| receiving.left == 0)
        };
        if let Some(Receiving { folder, paths, .. }) = done {
            self.events.system(Event::Caught {
                drag,
                paths,
                folder: Some(folder),
            });
        }
    }

    fn not_received(&self, drag: Drag, why: &str) {
        let mut receiving = self.catcher.receiving.borrow_mut();
        if receiving.take_if(|r| r.drag == drag).is_some() {
            log::warn!("an app did not write the files it has promised: {why}");
            self.events.system(Event::NotCaught { drag });
        }
    }
}

/// not within a call of AppKit about this very drag
fn give_up_later(drag: Drag) {
    on_main(move |main| main.not_caught(drag));
}

define_class!(
    // SAFETY: NSView has no special rules for subclasses, and `Drop` is not implemented.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct CatchView;

    unsafe impl NSObjectProtocol for CatchView {}

    unsafe impl NSDraggingDestination for CatchView {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            let mut taken = false;
            with_main(|main| taken = main.entered(sender.draggingSourceOperationMask()));
            match taken {
                true => NSDragOperation::Copy,
                false => NSDragOperation::None,
            }
        }

        #[unsafe(method(draggingUpdated:))]
        fn updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            sender.draggingSourceOperationMask() & NSDragOperation::Copy
        }

        #[unsafe(method(draggingExited:))]
        fn exited(&self, _: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            with_main(|main| main.exited());
        }

        #[unsafe(method(performDragOperation:))]
        fn perform(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let mut taken = false;
            with_main(|main| taken = main.dropped(&sender.draggingPasteboard()));
            taken
        }
    }
);

impl CatchView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        let rect = NSRect::new(NSPoint::ZERO, SIZE);
        // SAFETY: the designated initialiser of NSView
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect] };
        let types = NSFilePromiseReceiver::readableDraggedTypes();
        this.registerForDraggedTypes(&types.arrayByAddingObject(file_url()));
        this
    }
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::NSPasteboardWriting;

    use super::*;
    use crate::drag::{Events, macos::promise, system::Item};

    /// on a pasteboard that nobody else sees
    #[test]
    fn only_files_are_taken() {
        let board = NSPasteboard::pasteboardWithUniqueName();
        let write = |items: &[&[(&str, &str)]]| {
            board.clearContents();
            let items: Vec<_> = items
                .iter()
                .map(|types| {
                    let item = NSPasteboardItem::new();
                    for (kind, text) in *types {
                        let (kind, text) = (NSString::from_str(kind), NSString::from_str(text));
                        item.setString_forType(&text, &kind);
                    }
                    ProtocolObject::<dyn NSPasteboardWriting>::from_retained(item)
                })
                .collect();
            assert!(board.writeObjects(&NSArray::from_retained_slice(&items)));
        };
        let file = [("public.file-url", "file:///tmp/a%20file.txt")];
        let folder = [
            ("public.file-url", "file:///tmp/folder/"),
            ("public.utf8-plain-text", "folder"),
        ];
        let text = [("public.utf8-plain-text", "some text")];
        let promise = [(
            "com.apple.pasteboard.promised-file-content-type",
            "public.png",
        )];

        assert!(!holds_files(&board), "nothing at all");
        write(&[&file, &folder]);
        assert!(holds_files(&board));
        let expected = ["/tmp/a file.txt", "/tmp/folder"].map(PathBuf::from);
        let found = files(&board);
        assert_eq!(found.paths, expected);
        assert!(found.promised.is_empty());
        write(&[&text]);
        assert!(!holds_files(&board));
        assert!(files(&board).paths.is_empty());
        write(&[&file, &text]);
        assert!(!holds_files(&board));
        // an app has yet to write it
        write(&[&file, &promise]);
        assert!(holds_files(&board));
        let found = files(&board);
        assert_eq!(found.paths, expected[..1]);
        assert_eq!(found.promised.len(), 1);
        // SAFETY: our own pasteboard, which is not used after this
        unsafe {
            let _: () = msg_send![&*board, releaseGlobally];
        }
    }

    /// A promise as apps make them now. Redeeming it only works within a real drop.
    #[test]
    fn a_promise_of_an_app_is_found() {
        let item = Item {
            name: "a picture.png".to_owned(),
            folder: false,
        };
        let events = Events(tokio::sync::mpsc::unbounded_channel().0);
        let provider = promise::provider(7, 0, &item, &events);
        let board = NSPasteboard::pasteboardWithUniqueName();
        let provider = ProtocolObject::<dyn NSPasteboardWriting>::from_retained(provider);
        assert!(board.writeObjects(&NSArray::from_retained_slice(&[provider])));
        assert!(holds_files(&board));
        let found = files(&board);
        assert!(found.paths.is_empty());
        assert_eq!(found.promised.len(), 1);
        let types = found.promised[0].fileTypes();
        let types: Vec<_> = types.iter().map(|kind| kind.to_string()).collect();
        assert_eq!(types, ["public.png"]);
        // SAFETY: our own pasteboard, which is not used after this
        unsafe {
            let _: () = msg_send![&*board, releaseGlobally];
        }
    }
}
