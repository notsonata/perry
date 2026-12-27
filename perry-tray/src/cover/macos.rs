use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSPanel, NSPopUpMenuWindowLevel, NSScreen,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::NSRect;

use super::Place;

/// Windows that are fully transparent are skipped by the system.
const ALPHA: f64 = 0.01;

/// One for each screen, over all of it: a fast movement carries the pointer far from the edge
/// for a moment, before the service puts it back, and the program there would hear of it.
/// They are made when they are first needed.
#[derive(Default)]
pub struct Window(Vec<Retained<NSPanel>>);

/// Above the Dock and the menu bar, and below the windows for dragging files.
fn panel(mtm: MainThreadMarker) -> Retained<NSPanel> {
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::ZERO,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: We own the window, so closing it must not release it once more.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setHidesOnDeactivate(false);
    panel.setOpaque(false);
    panel.setHasShadow(false);
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(0.5, 0.5, 0.5, ALPHA);
    panel.setBackgroundColor(Some(&color));
    // set explicitly, otherwise the pointer goes through where a window is transparent
    panel.setIgnoresMouseEvents(false);
    panel
}

impl Place for Window {
    fn is_held(&self) -> bool {
        NSEvent::pressedMouseButtons() != 0
    }

    fn show(&mut self) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let screens = NSScreen::screens(mtm);
        while self.0.len() < screens.len() {
            self.0.push(panel(mtm));
        }
        for (panel, screen) in self.0.iter().zip(&screens) {
            panel.setFrame_display(screen.frame(), true);
            panel.orderFrontRegardless();
        }
        Ok(())
    }

    /// programs are told without it
    fn nudge(&mut self) -> bool {
        false
    }

    fn hide(&mut self) {
        for panel in &self.0 {
            panel.orderOut(None);
        }
    }
}
