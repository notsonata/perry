use block2::RcBlock;
use objc2::{
    AnyThread,
    rc::Retained,
    runtime::{AnyObject, Bool},
    sel,
};
use objc2_app_kit::{
    NSAttributedStringAttachmentConveniences, NSAttributedStringNSStringDrawing, NSColor, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSImage, NSMenu, NSMenuItem,
    NSTextAttachment,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};
use perry_tray::{
    menu::Symbol,
    menu_text::{GAP, Text, WIDTH},
};
use tray_icon::menu::{ContextMenu, Menu};

pub const TWO_LINES: bool = true;

pub struct Native(Retained<NSMenu>);

impl Native {
    pub fn new(menu: &Menu) -> Self {
        // SAFETY: It is the `NSMenu` of `menu`, which is alive.
        let menu = unsafe { Retained::retain(menu.ns_menu().cast::<NSMenu>()) };
        Self(menu.expect("a menu"))
    }

    pub fn prepare(&mut self) {}

    fn item(&self, path: &[usize]) -> Option<Retained<NSMenuItem>> {
        let (last, above) = path.split_last()?;
        let mut menu = self.0.clone();
        for i in above {
            menu = menu.itemAtIndex(*i as isize)?.submenu()?;
        }
        menu.itemAtIndex(*last as isize)
    }

    pub fn set_symbol(&self, path: &[usize], symbol: Option<Symbol>) {
        let Some(item) = self.item(path) else { return };
        // Since macOS 27, menus have no images unless an item insists.
        if item.respondsToSelector(sel!(setPreferredImageVisibility:)) {
            const VISIBLE: isize = 1;
            // SAFETY: the item has this method, and it takes an `NSInteger`
            let () = unsafe { objc2::msg_send![&*item, setPreferredImageVisibility: VISIBLE] };
        }
        let image = symbol.and_then(image);
        item.setImage(image.as_deref());
    }

    pub fn set_text(&self, path: &[usize], text: &Text, shift: f32) {
        let Some(item) = self.item(path) else { return };
        // SAFETY: colours can be read from everywhere
        let colour = match item.isHighlighted() {
            true => NSColor::selectedMenuItemTextColor(),
            false => NSColor::labelColor(),
        };
        // a single line that fits is the plain title
        let is_plain = text.lines.len() == 1 && !text.moves;
        let title = (!is_plain).then(|| title(text, shift, colour));
        item.setAttributedTitle(title.as_deref());
    }
}

fn name(symbol: Symbol) -> &'static str {
    match symbol {
        Symbol::Connected => "link",
        Symbol::Controlling => "cursorarrow.motionlines",
        Symbol::NotConnected => "wifi.slash",
        Symbol::Starting => "hourglass",
        Symbol::Stopped => "pause.circle",
        Symbol::Warning => "exclamationmark.triangle",
        Symbol::Microphone => "mic",
        Symbol::NoMicrophone => "mic.slash",
        Symbol::Camera => "video",
        Symbol::NoCamera => "video.slash",
        Symbol::Device => "display",
        Symbol::NewDevice => "checkmark.shield",
        Symbol::AddDevice => "plus",
        Symbol::Quiet => "speaker.wave.1",
        Symbol::Sound => "speaker.wave.2",
        Symbol::Loud => "speaker.wave.3",
        Symbol::Permission => "hand.raised",
        Symbol::Keyboard => "keyboard",
        Symbol::Clipboard => "doc.on.clipboard",
        Symbol::Settings => "gearshape",
        Symbol::Logs => "doc.text",
        Symbol::Start => "play",
        Symbol::Stop => "stop",
        Symbol::Again => "arrow.clockwise",
        Symbol::Quit => "power",
    }
}

fn image(symbol: Symbol) -> Option<Retained<NSImage>> {
    let name = NSString::from_str(name(symbol));
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, None)
}

fn font() -> Retained<NSFont> {
    NSFont::menuFontOfSize(0.)
}

fn styled(text: &str, colour: Option<&NSColor>) -> Retained<NSAttributedString> {
    let font = font();
    // SAFETY: constants of AppKit
    let names = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let text = NSString::from_str(text);
    let attributes = match colour {
        Some(colour) => NSDictionary::<NSString, AnyObject>::from_slices(
            &names,
            &[font.as_ref(), colour.as_ref()],
        ),
        None => NSDictionary::from_slices(&names[..1], &[font.as_ref()]),
    };
    // SAFETY: a font and a colour are what these attributes are for
    unsafe { NSAttributedString::new_with_attributes(&text, &attributes) }
}

pub fn measure() -> Box<dyn Fn(&str) -> f32> {
    Box::new(|text| styled(text, None).size().width as f32)
}

/// The colour is only for a moving text. For the others it is up to the menu.
fn title(text: &Text, shift: f32, colour: Retained<NSColor>) -> Retained<NSAttributedString> {
    match text.moves {
        true => moving(&text.lines, shift, &colour),
        false => styled(&text.lines.join("\n"), None),
    }
}

/// An image of the lines, the only thing with a fixed width in a title. The last one moves. The
/// others are in there too, as menus don't draw an image that comes after a line break.
fn moving(lines: &[String], shift: f32, colour: &NSColor) -> Retained<NSAttributedString> {
    let descender = font().descender();
    let lines: Vec<_> = lines.iter().map(|l| styled(l, Some(colour))).collect();
    let height = lines.first().map_or(0., |line| line.size().height.ceil());
    let above = height * lines.len().saturating_sub(1) as f64;
    let size = NSSize::new(f64::from(WIDTH), above + height);
    let draw = RcBlock::new(move |_: NSRect| {
        let mut y = above;
        for (i, line) in lines.iter().enumerate() {
            if i + 1 < lines.len() {
                line.drawAtPoint(NSPoint::new(0., y));
            } else {
                let x = -f64::from(shift);
                line.drawAtPoint(NSPoint::new(x, y));
                let again = line.size().width + f64::from(GAP);
                line.drawAtPoint(NSPoint::new(x + again, y));
            }
            y -= height;
        }
        Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(size, false, &draw);
    let attachment = NSTextAttachment::initWithData_ofType(NSTextAttachment::alloc(), None, None);
    attachment.setImage(Some(&image));
    attachment.setBounds(NSRect::new(NSPoint::new(0., descender), size));
    NSAttributedString::attributedStringWithAttachment(&attachment)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_has_every_symbol() {
        for symbol in Symbol::ALL {
            assert!(image(symbol).is_some(), "{symbol:?}");
        }
    }

    #[test]
    fn a_title_is_never_wider_than_it_may_be() {
        let measure = measure();
        let width = |text: &str| {
            let text = perry_tray::menu_text::split(text, TWO_LINES, &*measure);
            let title = title(&text, 12., NSColor::labelColor());
            (title.size().width as f32, text.lines.len(), text.moves)
        };
        let (short, lines, moves) = width("Quit Perry");
        assert!(short > 30. && short < 100. && lines == 1 && !moves);
        let (two, lines, moves) = width("Connected to DESKTOP-4F7K2QX-OFFICE");
        assert!(two <= WIDTH && lines == 2 && !moves, "{two}");
        let (long, lines, moves) = width(&format!("Connected to {}", "DESKTOP".repeat(5)));
        assert!((long - WIDTH).abs() < 1. && lines == 2 && moves, "{long}");
    }
}
