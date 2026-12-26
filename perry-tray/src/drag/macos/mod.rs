//! The system's part on macOS, found out with `tools/drag-probe-macos` (ADR 0007).
//!
//! - [`catcher`] takes over a drag of the user: a nearly invisible window, and a release.
//! - [`card`] goes on with a drag from another device: a card and a native drag.
//! - [`clip`] is the clipboard.
//! - [`promise`] is what is in that drag, and [`progress`] what Finder shows while it fills.
//!
//! AppKit is only used on the main thread. Everything there is in [`Main`], which is never
//! borrowed while AppKit is called, as AppKit may call back at once.

mod card;
mod catcher;
pub mod clip;
mod input;
mod progress;
mod promise;

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::{Path, PathBuf},
    ptr::NonNull,
    time::Duration,
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{
    MainThreadMarker, MainThreadOnly,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEvent,
    NSEventMask, NSPanel, NSPopUpMenuWindowLevel, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSActivityOptions, NSPoint, NSProcessInfo, NSRect, NSSize, ns_string};

use super::{
    Events,
    system::{Command, Shown, System},
};

/// commands are handed to the main thread
pub struct Mac(());

/// what lives on the main thread
struct Main {
    mtm: MainThreadMarker,
    events: Events,
    /// where files go that are only promised, until they are sent
    dropped_files: Option<PathBuf>,
    catcher: catcher::Catcher,
    cards: card::Cards,
    /// what an app is told that pastes files which are not here yet
    pasted: RefCell<Vec<Retained<clip::Provider>>>,
    /// The change count of the drag pasteboard when the button was last pressed. If it is
    /// still the same, what is on it is from an earlier drag.
    pressed: Cell<Option<isize>>,
    /// both are in force as long as they exist
    _monitor: Option<Retained<AnyObject>>,
    _activity: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

thread_local! {
    static MAIN: OnceCell<Main> = const { OnceCell::new() };
}

/// Nothing happens on other threads, or before [`Mac::new`].
fn with_main(work: impl FnOnce(&Main)) {
    MAIN.with(|main| main.get().map(work));
}

/// also while AppKit tracks a drag
fn on_main(work: impl FnOnce(&Main) + Send + 'static) {
    DispatchQueue::main().exec_async(move || autoreleasepool(|_| with_main(work)));
}

fn on_main_after(pause: Duration, work: impl FnOnce(&Main) + Send + 'static) {
    let when = DispatchTime::try_from(pause).unwrap_or(DispatchTime::NOW);
    let work = move || autoreleasepool(|_| with_main(work));
    if DispatchQueue::main().after(when, work).is_err() {
        // only for times that are too far away
        log::error!("a pause is too long");
    }
}

impl Mac {
    /// on the main thread
    pub fn new(events: Events, dropped_files: Option<PathBuf>) -> Self {
        let Some(mtm) = MainThreadMarker::new() else {
            log::error!("not on the main thread, no files can be dragged");
            return Self(());
        };
        // no Dock icon, and never in front
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        // One look at a counter for each click is all that is done while nothing is dragged.
        // Mouse events need no permission for this.
        let pressed = RcBlock::new(|_: NonNull<NSEvent>| {
            with_main(|main| main.pressed.set(Some(catcher::drag_count())));
        });
        let monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown,
            &pressed,
        );
        if monitor.is_none() {
            log::warn!("the mouse cannot be watched");
        }
        // Without this, the system slows down a program without windows, just when it is needed.
        let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
            ns_string!("Answers when files are dragged to another device"),
        );
        MAIN.with(|main| {
            main.get_or_init(|| Main {
                mtm,
                events,
                dropped_files,
                catcher: catcher::Catcher::new(mtm),
                cards: card::Cards::default(),
                pasted: RefCell::default(),
                pressed: Cell::new(None),
                _monitor: monitor,
                _activity: activity,
            });
        });
        Self(())
    }

    /// the system's event loop, on the main thread
    pub fn run() {
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).run();
        }
    }
}

impl System for Mac {
    fn command(&self, command: Command) {
        on_main(move |main| match command {
            Command::Catch(drag) => main.catch(drag),
            Command::LetGo(drag) => main.let_go(drag),
            Command::Card { drag, title } => main.show_card(drag, title),
            Command::Fill { drag, items } => main.fill_card(drag, items),
            Command::Cancel { drag, release } => main.cancel_card(drag, release),
        });
    }

    fn show_progress(
        &self,
        path: &Path,
        cancel: Box<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn Shown>> {
        autoreleasepool(|_| progress::publish(path, cancel))
    }
}

/// A window without a frame that never becomes the active one, above the Dock and the menu
/// bar, and below the image of a drag.
fn panel(size: NSSize, mtm: MainThreadMarker) -> Retained<NSPanel> {
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::new(NSPoint::ZERO, size),
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: We own the window, so closing it must not release it once more.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSPopUpMenuWindowLevel + 1);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    panel.setHidesOnDeactivate(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    // set explicitly, otherwise clicks fall through where a window is transparent
    panel.setIgnoresMouseEvents(false);
    panel
}
