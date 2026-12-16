//! The small windows, the dragging source and destination, and the promised files.
//!
//! AppKit lives on the main thread; the modes run on a thread of their own and come here with
//! [`on_main`], which also works while AppKit tracks a drag.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    ptr::null_mut,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use block2::{DynBlock, RcBlock};
use dispatch2::DispatchQueue;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::*;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGDisplayBounds, CGMainDisplayID};
use objc2_foundation::{
    NSArray, NSError, NSOperationQueue, NSPoint, NSRect, NSSize, NSString, NSURL, ns_string,
};
use objc2_uniform_type_identifiers::UTType;

use crate::{
    content,
    desktop::{self, Window},
    report::{lock, log, mark, mark_quietly},
};

const FILE_URL: &str = "public.file-url";
const CARD: NSSize = NSSize::new(240., 44.);

/// also offer the path of an existing small file, like Finder does (`hover --with-file`)
pub static REAL_FILE: OnceLock<PathBuf> = OnceLock::new();
/// (program under the pointer, what was asked for) -> how often
static ASKED: Mutex<BTreeMap<(String, String), u32>> = Mutex::new(BTreeMap::new());
/// draw the accepting window opaque
pub static VISIBLE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static PANELS: RefCell<Vec<Retained<NSPanel>>> = const { RefCell::new(Vec::new()) };
    static DELEGATE: RefCell<Option<Retained<Promises>>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role {
    /// shows the card, a press in it starts the drag
    Source,
    /// nearly invisible, takes every drag of files as a copy
    Acceptor,
    /// accepts nothing
    Deaf,
}

pub fn on_main<T: Send>(work: impl FnOnce(MainThreadMarker) -> T + Send) -> T {
    let mut result = None;
    DispatchQueue::main().exec_sync(|| {
        result = Some(work(MainThreadMarker::new().expect("main queue")));
    });
    result.expect("exec_sync returns after the work")
}

/// From our coordinates (top left) to those of AppKit (bottom left) and back.
fn flip(at: CGPoint) -> NSPoint {
    NSPoint::new(at.x, CGDisplayBounds(CGMainDisplayID()).size.height - at.y)
}

/// The window a click at this point would reach.
pub fn window_at(at: CGPoint) -> Option<Window> {
    let number =
        on_main(|mtm| NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(flip(at), 0, mtm));
    desktop::windows()
        .into_iter()
        .find(|window| window.number == number as i64)
}

/// Show a window with its middle at `at`. Returns its number.
pub fn show(role: Role, at: CGPoint) -> i64 {
    on_main(move |mtm| {
        let panel = panel(role, mtm);
        let size = panel.frame().size;
        let middle = flip(at);
        panel.setFrameOrigin(NSPoint::new(
            middle.x - size.width / 2.,
            middle.y - size.height / 2.,
        ));
        panel.orderFrontRegardless();
        let number = panel.windowNumber() as i64;
        PANELS.with_borrow_mut(|panels| panels.push(panel));
        number
    })
}

pub fn hide_all() {
    on_main(|_| PANELS.with_borrow(|panels| panels.iter().for_each(|panel| panel.orderOut(None))));
}

pub fn beep() {
    on_main(|_| NSBeep());
}

fn panel(role: Role, mtm: MainThreadMarker) -> Retained<NSPanel> {
    let size = match role {
        Role::Source => CARD,
        Role::Acceptor => NSSize::new(160., 160.),
        Role::Deaf => NSSize::new(240., 120.),
    };
    let rect = NSRect::new(NSPoint::ZERO, size);
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        rect,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: `PANELS` owns the window, closing must not release it once more.
    unsafe { panel.setReleasedWhenClosed(false) };
    // above the Dock and the menu bar, below the image of a drag
    panel.setLevel(NSPopUpMenuWindowLevel + 1);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    panel.setHidesOnDeactivate(false);
    panel.setHasShadow(role != Role::Acceptor);
    panel.setOpaque(false);
    let visible = role != Role::Acceptor || VISIBLE.load(Ordering::SeqCst);
    let alpha = if visible { 1. } else { 0.02 };
    panel.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(
        0.95, 0.85, 0.55, alpha,
    )));
    // set explicitly, otherwise clicks fall through where a window is transparent
    panel.setIgnoresMouseEvents(false);
    let view = ProbeView::new(role, rect, mtm);
    panel.setContentView(Some(&view));
    panel
}

// --- the view ---

struct ViewState {
    role: Role,
    started: Cell<bool>,
}

define_class!(
    // SAFETY: NSView has no special rules for subclasses, and `Drop` is not implemented.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewState]
    struct ProbeView;

    unsafe impl NSObjectProtocol for ProbeView {}

    impl ProbeView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if self.ivars().role == Role::Source && !self.ivars().started.replace(true) {
                mark("press arrived in the window");
                self.begin(event);
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            match self.ivars().role {
                Role::Source => card().drawInRect(self.bounds()),
                Role::Deaf => draw_text("This window accepts nothing", 20., 50.),
                Role::Acceptor => {}
            }
        }
    }

    unsafe impl NSDraggingDestination for ProbeView {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            let mask = sender.draggingSourceOperationMask();
            if mark_quietly("draggingEntered") {
                log(format!("draggingEntered, the source allows {}", operations(mask)));
            }
            mask & NSDragOperation::Copy
        }

        #[unsafe(method(draggingUpdated:))]
        fn updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            sender.draggingSourceOperationMask() & NSDragOperation::Copy
        }

        #[unsafe(method(draggingExited:))]
        fn exited(&self, _: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            mark("draggingExited");
        }

        // The drop is accepted and that is all: neither contents nor promised files are asked for.
        #[unsafe(method(performDragOperation:))]
        fn perform(&self, _: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            mark("performDragOperation");
            true
        }

        #[unsafe(method(draggingEnded:))]
        fn ended(&self, _: &ProtocolObject<dyn NSDraggingInfo>) {
            mark("draggingEnded");
        }
    }

    unsafe impl NSDraggingSource for ProbeView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn mask(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingSession:willBeginAtPoint:))]
        fn will_begin(&self, _: &NSDraggingSession, _: NSPoint) {
            mark("session begins");
        }

        #[unsafe(method(draggingSession:movedToPoint:))]
        fn moved(&self, _: &NSDraggingSession, _: NSPoint) {
            mark("session follows the pointer");
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn session_ended(&self, _: &NSDraggingSession, _: NSPoint, operation: NSDragOperation) {
            mark("session ended");
            log(format!("the target said: {}", operations(operation)));
            *lock(&OPERATION) = operations(operation);
        }
    }
);

/// what the target did, after "session ended"
pub static OPERATION: Mutex<String> = Mutex::new(String::new());

fn operations(mask: NSDragOperation) -> String {
    match mask {
        NSDragOperation::None => "none".into(),
        NSDragOperation::Every => "every".into(),
        mask => [
            (NSDragOperation::Copy, "copy"),
            (NSDragOperation::Link, "link"),
            (NSDragOperation::Generic, "generic"),
            (NSDragOperation::Private, "private"),
            (NSDragOperation::Move, "move"),
            (NSDragOperation::Delete, "delete"),
        ]
        .iter()
        .filter(|(bit, _)| mask.contains(*bit))
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join("+"),
    }
}

impl ProbeView {
    fn new(role: Role, rect: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewState {
            role,
            started: Cell::new(false),
        });
        // SAFETY: the designated initialiser of NSView.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect] };
        if role == Role::Acceptor {
            let mut types = vec![NSString::from_str(FILE_URL)];
            types.extend(NSFilePromiseReceiver::readableDraggedTypes());
            this.registerForDraggedTypes(&NSArray::from_retained_slice(&types));
        }
        this
    }

    fn begin(&self, event: &NSEvent) {
        let items: Vec<_> = providers()
            .iter()
            .enumerate()
            .map(|(index, provider)| {
                let item = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(super_of(provider)),
                );
                // the first one carries the picture for all
                let (size, image) = match index {
                    0 => (CARD, Some(card())),
                    _ => (NSSize::new(1., 1.), None),
                };
                let rect = NSRect::new(NSPoint::ZERO, size);
                // SAFETY: an image (or nothing) is what the contents have to be.
                unsafe {
                    item.setDraggingFrame_contents(
                        rect,
                        image.as_ref().map(|i| -> &AnyObject { i }),
                    )
                };
                item
            })
            .collect();
        let session = self.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&items),
            event,
            ProtocolObject::from_ref(self),
        );
        session.setDraggingFormation(NSDraggingFormation::None);
        // From here on only the image under the pointer is to be seen.
        if let Some(window) = self.window() {
            window.setAlphaValue(0.);
            window.setIgnoresMouseEvents(true);
        }
        mark("session started");
    }
}

// --- the picture ---

fn draw_text(text: &str, x: f64, y: f64) {
    // SAFETY: no attributes, so none with a wrong type.
    unsafe {
        NSString::from_str(text).drawAtPoint_withAttributes(NSPoint::new(x, y), None);
    }
}

/// Icon by type, name, and "+2 more".
fn card() -> Retained<NSImage> {
    let draw = RcBlock::new(|rect: NSRect| -> Bool {
        NSColor::whiteColor().setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, 8., 8.).fill();
        let names = content::names();
        let kind = NSString::from_str(content::uniform_type(&names[0]));
        if let Some(kind) = UTType::typeWithIdentifier(&kind) {
            NSWorkspace::sharedWorkspace()
                .iconForContentType(&kind)
                .drawInRect(NSRect::new(NSPoint::new(6., 6.), NSSize::new(32., 32.)));
        }
        draw_text(&names[0], 44., 22.);
        if names.len() > 1 {
            draw_text(&format!("+{} more", names.len() - 1), 44., 6.);
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(CARD, false, &draw)
}

// --- the promised files ---

define_class!(
    // SAFETY: NSFilePromiseProvider is documented to be subclassed, `Drop` is not implemented.
    #[unsafe(super(NSFilePromiseProvider))]
    struct Provider;

    unsafe impl NSObjectProtocol for Provider {}

    // Only to see what is asked for, and to add the path of a real file.
    impl Provider {
        #[unsafe(method_id(writableTypesForPasteboard:))]
        fn types(&self, pasteboard: &NSPasteboard) -> Retained<NSArray<NSString>> {
            // SAFETY: the signature of the protocol.
            let types: Retained<NSArray<NSString>> =
                unsafe { msg_send![super(self), writableTypesForPasteboard: pasteboard] };
            let mut types = types.to_vec();
            if REAL_FILE.get().is_some() {
                types.push(NSString::from_str(FILE_URL));
            }
            NSArray::from_retained_slice(&types)
        }

        #[unsafe(method(writingOptionsForType:pasteboard:))]
        fn options(&self, kind: &NSString, board: &NSPasteboard) -> NSPasteboardWritingOptions {
            if kind.to_string() == FILE_URL {
                return NSPasteboardWritingOptions::Promised;
            }
            // SAFETY: the signature of the protocol; `self_check` makes sure that it exists.
            unsafe { msg_send![super(self), writingOptionsForType: kind, pasteboard: board] }
        }

        #[unsafe(method_id(pasteboardPropertyListForType:))]
        fn data(&self, kind: &NSString) -> Option<Retained<AnyObject>> {
            asked(&format!("pasteboard type {kind}"));
            match REAL_FILE.get() {
                Some(path) if kind.to_string() == FILE_URL => {
                    let path = NSString::from_str(&path.to_string_lossy());
                    NSURL::fileURLWithPath(&path)
                        .absoluteString()
                        .map(|url| Retained::into_super(Retained::into_super(url)))
                }
                // SAFETY: the signature of the protocol.
                _ => unsafe { msg_send![super(self), pasteboardPropertyListForType: kind] },
            }
        }
    }
);

define_class!(
    // SAFETY: NSObject has no rules for subclasses, `Drop` is not implemented.
    #[unsafe(super(NSObject))]
    struct Promises;

    unsafe impl NSObjectProtocol for Promises {}

    unsafe impl NSFilePromiseProviderDelegate for Promises {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn name(&self, provider: &NSFilePromiseProvider, _: &NSString) -> Retained<NSString> {
            mark("name asked for");
            asked("file name");
            NSString::from_str(&name_of(provider))
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write(
            &self,
            provider: &NSFilePromiseProvider,
            url: &NSURL,
            done: &DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let path = url.path().map(|path| PathBuf::from(path.to_string()));
            let written = match path {
                Some(path) => content::write_item(&name_of(provider), &path),
                None => Err(std::io::Error::other("no path")),
            };
            match written {
                Ok(()) => done.call((null_mut(),)),
                Err(_) => {
                    // SAFETY: a domain, a code and no further information.
                    let error = unsafe {
                        NSError::errorWithDomain_code_userInfo(
                            ns_string!("PerryDragProbe"),
                            1,
                            None,
                        )
                    };
                    done.call((Retained::as_ptr(&error).cast_mut(),));
                }
            }
        }

        // In the background: the writing is slow.
        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn queue(&self, _: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            static QUEUE: OnceLock<Retained<NSOperationQueue>> = OnceLock::new();
            QUEUE.get_or_init(NSOperationQueue::new).clone()
        }
    }
);

fn name_of(provider: &NSFilePromiseProvider) -> String {
    provider
        .userInfo()
        .and_then(|info| info.downcast::<NSString>().ok())
        .map_or("?".into(), |name| name.to_string())
}

fn providers() -> Vec<Retained<Provider>> {
    let delegate = DELEGATE.with_borrow_mut(|delegate| {
        delegate
            .get_or_insert_with(|| {
                // SAFETY: plain `init` of NSObject.
                unsafe { msg_send![Promises::alloc(), init] }
            })
            .clone()
    });
    let delegate: &ProtocolObject<dyn NSFilePromiseProviderDelegate> =
        ProtocolObject::from_ref(&*delegate);
    content::names()
        .iter()
        .map(|name| {
            let kind = NSString::from_str(content::uniform_type(name));
            // SAFETY: the convenience initialiser, inherited; the name is an object like any.
            unsafe {
                let provider: Retained<Provider> = msg_send![
                    Provider::alloc(),
                    initWithFileType: &*kind,
                    delegate: delegate
                ];
                provider.setUserInfo(Some(&NSString::from_str(name)));
                provider
            }
        })
        .collect()
}

/// Our subclass as what it inherits from, which is known to be a pasteboard writer.
fn super_of(provider: &Provider) -> &NSFilePromiseProvider {
    provider
}

/// Remember who asked: the program under the pointer, as a drag does not say it.
fn asked(what: &str) {
    let program = match MainThreadMarker::new() {
        Some(mtm) => {
            let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(
                NSEvent::mouseLocation(),
                0,
                mtm,
            );
            desktop::windows()
                .into_iter()
                .find(|window| window.number == number as i64)
                .map_or("?".into(), |window| window.owner)
        }
        None => "?".into(),
    };
    let key = (program, what.to_string());
    let mut all = lock(&ASKED);
    let count = all.entry(key.clone()).or_default();
    *count += 1;
    if *count == 1 {
        log(format!("over {}: asked for {}", key.0, key.1));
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

/// Create the promised files without a window or a drag, on a pasteboard of our own, and say
/// which types they offer. This also runs every method that replaces one of AppKit.
pub fn self_check() -> Vec<String> {
    let board = NSPasteboard::pasteboardWithUniqueName();
    let providers = providers();
    let objects: Vec<_> = providers
        .iter()
        .map(|p| ProtocolObject::<dyn NSPasteboardWriting>::from_ref(super_of(p)))
        .collect();
    let written = board.writeObjects(&NSArray::from_slice(&objects));
    let mut lines = vec![format!("a private pasteboard took them: {written}")];
    for item in board.pasteboardItems().iter().flatten() {
        for kind in item.types() {
            lines.push(format!(
                "{kind} = {:?}",
                item.stringForType(&kind).map(|s| s.to_string())
            ));
        }
    }
    // SAFETY: our own pasteboard, not used after this.
    unsafe {
        let _: () = msg_send![&*board, releaseGlobally];
    }
    lines
}
