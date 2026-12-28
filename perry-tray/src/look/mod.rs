//! What `muda` does not do for the items of the menu: a symbol in front of each, two lines, and
//! texts that move sideways. The items stay native ones, so highlighting, keys and check marks
//! are those of the system.

use std::time::Duration;

use perry_tray::{
    menu::{Entry, Symbol},
    menu_text::{self, Text},
};
use tray_icon::menu::Menu;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos as system;
#[cfg(windows)]
use windows as system;

/// how often a moving text is drawn
pub const FRAME: Duration = Duration::from_millis(33);

/// `entries` as this system can show them
pub fn prepared(entries: Vec<Entry>) -> Vec<Entry> {
    match system::TWO_LINES {
        true => entries,
        false => perry_tray::menu::in_single_lines(entries, &*system::measure()),
    }
}

/// Which item: its index, or that of a submenu and the index in there.
type Path = Vec<usize>;

pub struct Look {
    native: system::Native,
    moving: Vec<Moving>,
    /// how long the menu has been open
    open: Duration,
}

struct Moving {
    path: Path,
    text: Text,
    width: f32,
}

impl Moving {
    fn shift(&self, open: Duration) -> f32 {
        menu_text::shift(open, self.width)
    }
}

impl Look {
    /// `menu` has the items of `entries`, and lives at least as long as this.
    pub fn new(menu: &Menu, entries: &[Entry]) -> Self {
        let mut look = Self {
            native: system::Native::new(menu),
            moving: vec![],
            open: Duration::ZERO,
        };
        look.dress(entries);
        look
    }

    /// after the texts were set
    pub fn dress(&mut self, entries: &[Entry]) {
        self.moving.clear();
        self.native.prepare();
        let measure = system::measure();
        self.dress_level(entries, &[], &*measure);
    }

    fn dress_level(&mut self, entries: &[Entry], above: &[usize], measure: &dyn Fn(&str) -> f32) {
        for (i, entry) in entries.iter().enumerate() {
            let path = [above, &[i]].concat();
            let (symbol, label): (Option<Symbol>, _) = match entry {
                Entry::Item { symbol, label, .. } => (*symbol, label),
                Entry::Check { symbol, label, .. } | Entry::Submenu { symbol, label, .. } => {
                    (Some(*symbol), label)
                }
                Entry::Separator => continue,
            };
            let text = menu_text::split(label, system::TWO_LINES, measure);
            self.native.set_symbol(&path, symbol);
            let width = text.lines.last().map_or(0., |line| measure(line));
            let moving = Moving { path, text, width };
            let shift = moving.shift(self.open);
            self.native.set_text(&moving.path, &moving.text, shift);
            if let Entry::Submenu { entries, .. } = entry {
                self.dress_level(entries, &moving.path, measure);
            }
            if moving.text.moves {
                self.moving.push(moving);
            }
        }
    }

    /// something has to be drawn again while the menu is open
    pub fn moves(&self) -> bool {
        !self.moving.is_empty()
    }

    pub fn set_open(&mut self, open: Duration) {
        self.open = open;
        for moving in &self.moving {
            let shift = moving.shift(open);
            self.native.set_text(&moving.path, &moving.text, shift);
        }
    }
}
