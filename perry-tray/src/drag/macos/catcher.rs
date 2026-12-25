//! Takes over a drag that the user holds at the edge, see [`Catch`].

use std::{cell::RefCell, path::PathBuf, time::Instant};

use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSColor, NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSPanel, NSPasteboard,
    NSPasteboardNameDrag, NSView,
};
use objc2_foundation::{
    NSArray, NSPoint, NSPointInRect, NSRect, NSSize, NSString, NSURL, ns_string,
};

use super::{Main, input, on_main, on_main_after, panel, with_main};
use crate::drag::{
    catch::{Act, Catch, TICK},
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
}

struct Current {
    drag: Drag,
    catch: Catch,
    /// to which side the last movement went
    side: f64,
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

/// Whether there is nothing but existing files and folders. Files that are only promised, such
/// as a picture from a browser, are left alone.
fn holds_files(board: &NSPasteboard) -> bool {
    let Some(items) = board.pasteboardItems() else {
        return false;
    };
    let wanted = NSArray::from_slice(&[file_url()]);
    let is_file = |item: Retained<objc2_app_kit::NSPasteboardItem>| {
        item.availableTypeFromArray(&wanted).is_some()
    };
    (1..=MAX_ITEMS).contains(&items.count()) && items.iter().all(is_file)
}

fn paths(board: &NSPasteboard) -> Vec<PathBuf> {
    let items = board.pasteboardItems();
    let path = |item: Retained<objc2_app_kit::NSPasteboardItem>| {
        let url = NSURL::URLWithString(&*item.stringForType(file_url())?)?;
        // Finder may give a number instead of a path
        let path = url.filePathURL()?.path()?;
        Some(PathBuf::from(path.to_string()))
    };
    items.iter().flatten().filter_map(path).collect()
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
        let paths = paths(board);
        let event = match paths.is_empty() {
            true => Event::NotCaught { drag },
            false => Event::Caught { drag, paths },
        };
        self.events.system(event);
        true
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
        this.registerForDraggedTypes(&NSArray::from_slice(&[file_url()]));
        this
    }
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::{NSPasteboardItem, NSPasteboardWriting};

    use super::*;

    /// on a pasteboard that nobody else sees
    #[test]
    fn only_files_that_exist_are_taken() {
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
        assert_eq!(paths(&board), expected);
        for other in [&text, &promise] {
            write(&[other]);
            assert!(!holds_files(&board));
            assert!(paths(&board).is_empty());
            write(&[&file, other]);
            assert!(!holds_files(&board));
        }
        // SAFETY: our own pasteboard, which is not used after this
        unsafe {
            let _: () = msg_send![&*board, releaseGlobally];
        }
    }
}
