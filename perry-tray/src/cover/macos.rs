use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSPanel, NSPopUpMenuWindowLevel,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use super::Place;

/// Fast movements carry the pointer away from the edge for a moment, before the service puts
/// it back.
const SIZE: f64 = 160.;
/// Windows that are fully transparent are skipped by the system.
const ALPHA: f64 = 0.01;

/// made when it is first needed
#[derive(Default)]
pub struct Window(Option<Retained<NSPanel>>);

/// Above the Dock and the menu bar, and below the windows for dragging files.
fn panel(mtm: MainThreadMarker) -> Retained<NSPanel> {
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(SIZE, SIZE)),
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
        let panel = self.0.get_or_insert_with(|| panel(mtm));
        let at = NSEvent::mouseLocation();
        panel.setFrameOrigin(NSPoint::new(at.x - SIZE / 2., at.y - SIZE / 2.));
        panel.orderFrontRegardless();
        Ok(())
    }

    /// programs are told without it
    fn nudge(&mut self) -> bool {
        false
    }

    fn hide(&mut self) {
        if let Some(panel) = &self.0 {
            panel.orderOut(None);
        }
    }
}
