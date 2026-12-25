//! Goes on with a drag from another device: a card under the pointer, and once it is pressed,
//! a native drag that looks the same.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSDragOperation, NSDraggingContext, NSDraggingFormation, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSEvent, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSImage, NSLineBreakMode, NSMutableParagraphStyle, NSPanel,
    NSParagraphStyleAttributeName, NSScreen, NSStringDrawing, NSView, NSWindow, NSWorkspace,
};
use objc2_foundation::{NSArray, NSDictionary, NSPoint, NSPointInRect, NSRect, NSSize, NSString};

use super::{Main, input, on_main, on_main_after, panel, promise, with_main};
use crate::drag::{
    flow::Drag,
    system::{Event, Item, lines},
};

const SIZE: NSSize = NSSize::new(230., 44.);
/// where the pointer holds the card, from the bottom left
const GRIP: NSPoint = NSPoint::new(22., 22.);
/// how often the card follows the pointer
const FOLLOW: Duration = Duration::from_millis(8);
/// How long an app waits for the files, and with it the drag. The connection may be slow.
const WAIT: Duration = Duration::from_secs(10);
/// how long the system may take to end a native drag that was cancelled
const END: Duration = Duration::from_millis(500);

/// Usually one at most. An older one stays until its native drag has ended.
#[derive(Default)]
pub struct Cards(RefCell<Vec<Rc<Card>>>);

struct Card {
    drag: Drag,
    title: String,
    /// empty until it is known what is dragged
    items: RefCell<Vec<Item>>,
    panel: Retained<NSPanel>,
    view: Retained<CardView>,
    /// [`Event::CardShown`] was sent
    shown: Cell<bool>,
    /// pressed, so that the native drag runs or is about to
    dragging: Cell<bool>,
    begun: Cell<bool>,
    /// an app has asked for the files, and waits until then at most
    wait_until: Cell<Option<Instant>>,
    /// release the button when the drag has ended
    release: Cell<bool>,
    cancelled: Cell<bool>,
    /// the native drag has ended, and that has been said
    over: Cell<bool>,
}

impl Cards {
    fn get(&self, drag: Drag) -> Option<Rc<Card>> {
        let cards = self.0.borrow();
        cards.iter().find(|card| card.drag == drag).cloned()
    }

    fn remove(&self, drag: Drag) {
        let removed = self.get(drag);
        self.0.borrow_mut().retain(|card| card.drag != drag);
        if let Some(card) = removed {
            card.panel.orderOut(None);
        }
    }
}

impl Main {
    pub fn show_card(&self, drag: Drag, title: String) {
        // one that was never pressed is of no use any more
        let unused = |card: &Rc<Card>| (!card.dragging.get()).then_some(card.drag);
        let unused: Vec<_> = self.cards.0.borrow().iter().filter_map(unused).collect();
        unused.into_iter().for_each(|drag| self.cards.remove(drag));

        let panel = panel(SIZE, self.mtm);
        panel.setHasShadow(true);
        let view = CardView::new(drag, self.mtm);
        panel.setContentView(Some(&view));
        let card = Rc::new(Card {
            drag,
            title,
            items: RefCell::default(),
            panel,
            view,
            shown: Cell::new(false),
            dragging: Cell::new(false),
            begun: Cell::new(false),
            wait_until: Cell::new(None),
            release: Cell::new(false),
            cancelled: Cell::new(false),
            over: Cell::new(false),
        });
        self.cards.0.borrow_mut().push(card.clone());
        card.panel.setFrameOrigin(self.place());
        card.panel.orderFrontRegardless();
        self.follow(drag);
    }

    /// Under the pointer, and all of it on the screen.
    fn place(&self) -> NSPoint {
        let pointer = input::pointer();
        let mut origin = NSPoint::new(pointer.x - GRIP.x, pointer.y - GRIP.y);
        let screens = NSScreen::screens(self.mtm);
        let screen = screens.iter().find(|s| {
            // the pointer can be on the upper border, which does not count as inside
            let below = NSPoint::new(pointer.x, pointer.y - 1.);
            NSPointInRect(pointer, s.frame()) || NSPointInRect(below, s.frame())
        });
        if let Some(screen) = screen.map(|screen| screen.frame()) {
            // the pointer has to stay inside, also on the upper and right borders
            let most = |start: f64, length: f64, size: f64| start + length - size + 1.;
            let (x, y) = (screen.origin.x, screen.origin.y);
            origin.x = origin.x.min(most(x, screen.size.width, SIZE.width)).max(x);
            origin.y = origin
                .y
                .min(most(y, screen.size.height, SIZE.height))
                .max(y);
        }
        origin
    }

    /// until it is pressed or hidden
    fn follow(&self, drag: Drag) {
        let Some(card) = self.cards.get(drag).filter(|card| !card.dragging.get()) else {
            return;
        };
        let place = self.place();
        let now = card.panel.frame().origin;
        if (now.x, now.y) != (place.x, place.y) {
            card.panel.setFrameOrigin(place);
        }
        if !card.shown.get() {
            let under = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(
                input::pointer(),
                0,
                self.mtm,
            );
            if under == card.panel.windowNumber() {
                card.shown.set(true);
                self.events.system(Event::CardShown { drag });
            }
        }
        on_main_after(FOLLOW, move |main| main.follow(drag));
    }

    pub fn fill_card(&self, drag: Drag, items: Vec<Item>) {
        if let Some(card) = self.cards.get(drag) {
            card.items.replace(items);
            card.view.setNeedsDisplay(true);
        }
    }

    pub fn cancel_card(&self, drag: Drag, release: bool) {
        match self.cards.get(drag) {
            // only its removal is still to come; Escape would reach the program in front
            Some(card) if card.over.get() => {}
            // it says when it has ended
            Some(card) if card.dragging.get() => {
                card.release.set(release);
                card.cancelled.set(true);
                input::escape();
                // in case the system never says so
                on_main_after(END, move |main| main.ended(drag, false));
            }
            card => {
                // the press that was made into the card must not stay
                if card.is_some() && release && input::is_held() {
                    input::release(input::pointer());
                }
                self.cards.remove(drag);
                let dropped = false;
                self.events.system(Event::Ended { drag, dropped });
            }
        }
    }

    /// the native drag is about to run
    fn begun(&self, drag: Drag) {
        let card = self.cards.get(drag);
        if let Some(card) = &card {
            card.begun.set(true);
        }
        if card.is_none_or(|card| card.cancelled.get()) {
            // the Escape may have come too early to find a drag
            input::escape();
        } else {
            self.events.system(Event::Running { drag });
        }
    }

    fn pressed(&self, drag: Drag, event: &NSEvent) {
        let Some(card) = self.cards.get(drag) else {
            return;
        };
        let items = card.items.borrow().clone();
        // before it is filled, there is nothing to drag
        if items.is_empty() || !card.shown.get() || card.dragging.replace(true) {
            return;
        }
        let image = image(&card.title, &items);
        let dragged: Vec<_> = items
            .iter()
            .zip(0..)
            .map(|(item, index)| {
                let provider = promise::provider(drag, index, item, &self.events);
                let dragged = NSDraggingItem::initWithPasteboardWriter(
                    NSDraggingItem::alloc(),
                    ProtocolObject::from_ref(&*provider),
                );
                // the first one carries the picture for all
                let (size, image) = match index {
                    0 => (SIZE, Some(&image)),
                    _ => (NSSize::new(1., 1.), None),
                };
                let rect = NSRect::new(NSPoint::ZERO, size);
                let image = image.map(|image| -> &AnyObject { image });
                // SAFETY: the contents have to be an image or nothing
                unsafe { dragged.setDraggingFrame_contents(rect, image) };
                dragged
            })
            .collect();
        let session = card.view.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&dragged),
            event,
            ProtocolObject::from_ref(&*card.view),
        );
        session.setDraggingFormation(NSDraggingFormation::None);
        // It came from another device, so there is no place to fly back to. And the service
        // waits for the end before it releases the button.
        session.setAnimatesToStartingPositionsOnCancelOrFail(false);
        // From here on only the image under the pointer is to be seen. The window stays until
        // the end, as it is the source of the drag.
        card.panel.setAlphaValue(0.);
        card.panel.setIgnoresMouseEvents(true);
    }

    /// How long an app that asks for the files at once can be made to wait, for all of them
    /// together. Not before the drag runs: the service waits for that.
    pub fn may_wait(&self, drag: Drag) -> Option<Duration> {
        let card = self.cards.get(drag)?;
        if !card.begun.get() || card.cancelled.get() || card.over.get() {
            return None;
        }
        let now = Instant::now();
        let until = card.wait_until.get().unwrap_or(now + WAIT);
        card.wait_until.set(Some(until));
        Some(until.saturating_duration_since(now))
    }

    fn ended(&self, drag: Drag, dropped: bool) {
        // once: the system may say so after it was given up on
        let card = self.cards.get(drag);
        let Some(card) = card.filter(|card| !card.over.replace(true)) else {
            return;
        };
        let release = card.release.get();
        // not within the call of its own view
        on_main(move |main| main.cards.remove(drag));
        if release && input::is_held() {
            input::release(input::pointer());
        }
        self.events.system(Event::Ended { drag, dropped });
    }
}

define_class!(
    // SAFETY: NSView has no special rules for subclasses, and `Drop` is not implemented.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Drag]
    struct CardView;

    unsafe impl NSObjectProtocol for CardView {}

    impl CardView {
        /// Perry is never in front, and the first press has to count.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            with_main(|main| main.pressed(*self.ivars(), event));
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            with_main(|main| {
                if let Some(card) = main.cards.get(*self.ivars()) {
                    draw(self.bounds(), &card.title, &card.items.borrow());
                }
            });
        }
    }

    unsafe impl NSDraggingSource for CardView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn mask(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifier_keys(&self, _: &NSDraggingSession) -> bool {
            true
        }

        #[unsafe(method(draggingSession:willBeginAtPoint:))]
        fn will_begin(&self, _: &NSDraggingSession, _: NSPoint) {
            let drag = *self.ivars();
            with_main(|main| main.begun(drag));
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn session_ended(&self, _: &NSDraggingSession, _: NSPoint, operation: NSDragOperation) {
            with_main(|main| main.ended(*self.ivars(), operation != NSDragOperation::None));
        }
    }
);

impl CardView {
    fn new(drag: Drag, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(drag);
        let rect = NSRect::new(NSPoint::ZERO, SIZE);
        // SAFETY: the designated initialiser of NSView
        unsafe { msg_send![super(this), initWithFrame: rect] }
    }
}

// --- the picture ---

/// the same as the card, for the native drag
fn image(title: &str, items: &[Item]) -> Retained<NSImage> {
    let (title, items) = (title.to_owned(), items.to_vec());
    let draw = RcBlock::new(move |rect: NSRect| -> Bool {
        draw(rect, &title, &items);
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(SIZE, false, &draw)
}

/// Icon by type, name, and "+2 more".
fn draw(rect: NSRect, title: &str, items: &[Item]) {
    let border = NSRect::new(
        NSPoint::new(rect.origin.x + 0.5, rect.origin.y + 0.5),
        NSSize::new(rect.size.width - 1., rect.size.height - 1.),
    );
    let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(border, 9., 9.);
    NSColor::windowBackgroundColor().setFill();
    shape.fill();
    NSColor::separatorColor().setStroke();
    shape.stroke();

    let mut left = 14.;
    if let Some(item) = items.first() {
        let place = NSRect::new(NSPoint::new(7., 6.), NSSize::new(32., 32.));
        let icon = NSWorkspace::sharedWorkspace().iconForContentType(&promise::kind(item));
        icon.drawInRect(place);
        left = 46.;
    }
    let (name, more) = lines(title, items);
    let width = rect.size.width - left - 10.;
    let line = |y| NSRect::new(NSPoint::new(left, y), NSSize::new(width, 17.));
    let name_y = if more.is_some() { 21. } else { 13. };
    text(&name, line(name_y), 13., &NSColor::labelColor());
    if let Some(more) = more {
        text(&more, line(4.), 11., &NSColor::secondaryLabelColor());
    }
}

/// in one line; what is too long is shortened in the middle, so that the ending stays
fn text(text: &str, rect: NSRect, size: f64, colour: &NSColor) {
    let style = NSMutableParagraphStyle::new();
    style.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    let font = NSFont::systemFontOfSize(size);
    // SAFETY: constants of the system, and each attribute has the type it has to have.
    unsafe {
        let attributes = NSDictionary::from_slices(
            &[
                NSFontAttributeName,
                NSForegroundColorAttributeName,
                NSParagraphStyleAttributeName,
            ],
            &[
                AsRef::<AnyObject>::as_ref(&*font),
                AsRef::<AnyObject>::as_ref(colour),
                AsRef::<AnyObject>::as_ref(&*style),
            ],
        );
        NSString::from_str(text).drawInRect_withAttributes(rect, Some(&attributes));
    }
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};

    use super::*;

    fn item(name: &str, folder: bool) -> Item {
        let name = name.to_owned();
        Item { name, folder }
    }

    #[test]
    fn what_the_card_says() {
        let (one, two) = (item("a.txt", false), item("b", true));
        let more = Some("+1 more".to_owned());
        assert_eq!(lines("Files from PC", &[]), ("Files from PC".into(), None));
        assert_eq!(
            lines("", std::slice::from_ref(&one)),
            ("a.txt".into(), None)
        );
        assert_eq!(lines("", &[one, two]), ("a.txt".into(), more));
    }

    /// Not a test: draws the card to look at it, without showing a window.
    ///
    /// `PERRY_SHOTS=<dir> cargo test -p perry-tray card_shots -- --ignored`
    #[test]
    #[ignore = "draws pictures to look at"]
    fn card_shots() {
        let dir = std::env::var("PERRY_SHOTS").expect("PERRY_SHOTS is a directory");
        std::fs::create_dir_all(&dir).unwrap();
        let long = "A report with quite a long name, final version (2).pdf";
        for (name, items) in [
            ("waiting", vec![]),
            ("one", vec![item("Notes.txt", false)]),
            (
                "several",
                vec![item(long, false), item("b", true), item("c", true)],
            ),
            ("folder", vec![item("Holidays 2026", true)]),
        ] {
            let image = image("Files from Jazzy Kite", &items);
            let data = image.TIFFRepresentation().unwrap();
            let bitmap = NSBitmapImageRep::imageRepWithData(&data).unwrap();
            // SAFETY: no properties, so none with a wrong type
            let png = unsafe {
                bitmap.representationUsingType_properties(
                    NSBitmapImageFileType::PNG,
                    &NSDictionary::new(),
                )
            };
            let path = std::path::Path::new(&dir).join(format!("card-{name}.png"));
            std::fs::write(path, png.unwrap().to_vec()).unwrap();
        }
    }
}
