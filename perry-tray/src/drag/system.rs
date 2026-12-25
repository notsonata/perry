//! What the rest needs from the system: windows, the native drag, and progress on files.
//! `macos/` and `windows/` have it.
//!
//! Contents go one of two ways after the drop, whichever the system knows. On macOS, the target
//! names a place for each item: [`Event::Save`]. On Windows, it wants to know about every file
//! and folder, and reads the files itself: [`Event::List`], [`Event::Open`] for each file, and
//! [`Event::Finished`]. Apps that want to have the files before the drop get copies of Perry's
//! own: [`Event::Locate`] on macOS, [`Event::Place`] on Windows.

use std::path::{Path, PathBuf};

use super::{contents::Listing, early::Folder, flow::Drag};

pub trait System: Send + Sync + 'static {
    /// Does not wait. What becomes of it is told with [`Event`]s.
    fn command(&self, command: Command);

    /// Show next to a file or folder that it is being filled; `cancel` is called when the
    /// user wants to stop that. `None`: the system has nothing of that kind.
    fn show_progress(
        &self,
        path: &Path,
        cancel: Box<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn Shown>>;
}

/// the progress of one file or folder, which is hidden when this is dropped
pub trait Shown: Send {
    fn set(&self, bytes: u64, total: u64);
}

pub enum Command {
    /// If files are being dragged, show our own window under the pointer, and release the
    /// button as soon as the drag is over it: [`Event::Caught`]. If the files have to be
    /// written first, [`Event::Receiving`] comes before that. Otherwise, and whenever
    /// something goes wrong, [`Event::NotCaught`], with the window gone and the drag left
    /// alone.
    Catch(Drag),
    /// Stop that, without an answer.
    LetGo(Drag),
    /// Show a card under the pointer that follows it: [`Event::CardShown`] once it is what a
    /// press would reach. It only takes a press after it was filled.
    Card { drag: Drag, title: String },
    /// What is dragged when the card is pressed. Then [`Event::Running`], any number of
    /// [`Event::Save`] or [`Event::Open`], and [`Event::Ended`]. A system that reads the
    /// contents sends [`Event::List`] at once, and [`Event::Finished`] after a drop.
    Fill { drag: Drag, items: Vec<Item> },
    /// Hide the card or cancel the native drag, and in any case answer with
    /// [`Event::Ended`]. With `release`, the button is released after that, if it is still
    /// held.
    Cancel { drag: Drag, release: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// safe to be used as a file name
    pub name: String,
    pub folder: bool,
}

/// The name on a card, and how many others there are, or the title as long as nothing is known.
pub fn lines(title: &str, items: &[Item]) -> (String, Option<String>) {
    match items {
        [] => (title.to_owned(), None),
        [item] => (item.name.clone(), None),
        [item, others @ ..] => (item.name.clone(), Some(format!("+{} more", others.len()))),
    }
}

pub enum Event {
    /// The button is released, and the program that the drag comes from writes the files, for
    /// at most [`RECEIVE`](super::catch::RECEIVE).
    Receiving {
        drag: Drag,
    },
    Caught {
        drag: Drag,
        paths: Vec<PathBuf>,
        /// where they are if they were only written for this drag
        folder: Option<Folder>,
    },
    NotCaught {
        drag: Drag,
    },
    CardShown {
        drag: Drag,
    },
    Running {
        drag: Drag,
    },
    Ended {
        drag: Drag,
        dropped: bool,
    },
    #[cfg_attr(windows, allow(dead_code))]
    Save(Save),
    #[cfg_attr(windows, allow(dead_code))]
    Locate(Locate),
    #[cfg_attr(not(windows), allow(dead_code))]
    Place(Place),
    #[cfg_attr(not(windows), allow(dead_code))]
    List(List),
    #[cfg_attr(not(windows), allow(dead_code))]
    Open(Open),
    /// The target of [`Event::Open`] is done with the drop and asks for nothing more. What it
    /// says about that only counts if it has not read everything.
    #[cfg_attr(not(windows), allow(dead_code))]
    Finished {
        drag: Drag,
        result: Result<(), Unsaved>,
    },
}

/// The system wants to know everything that is in the items. That can take as long as the
/// other device needs to look at its folders.
pub struct List {
    pub drag: Drag,
    /// Has to be called, from any thread, and must not wait.
    pub done: Box<dyn FnOnce(Result<Listing, Unsaved>) + Send>,
}

/// The target wants to read a file.
pub struct Open {
    pub drag: Drag,
    /// [`Listed::entry`](super::contents::Listed::entry)
    pub entry: u32,
    /// Has to be called, from any thread, and must not wait.
    pub done: Box<dyn FnOnce(Result<Contents, Unsaved>) + Send>,
}

/// Reads on, and waits for that, so it is not for threads of the network or of windows. Returns
/// 0 only at the end of a complete file. Dropping it before that gives the file up.
pub type Contents = Box<dyn FnMut(&mut [u8]) -> Result<usize, Unsaved> + Send>;

impl Event {
    /// One that nobody is left for: its sender must not wait for an answer.
    pub fn refuse(self) {
        match self {
            Self::Save(save) => (save.done)(Err(Unsaved::Cancelled)),
            Self::Locate(locate) => (locate.done)(None),
            Self::Place(place) => (place.done)(false),
            Self::List(list) => (list.done)(Err(Unsaved::Cancelled)),
            Self::Open(open) => (open.done)(Err(Unsaved::Cancelled)),
            _ => {}
        }
    }
}

/// The target wants the contents of an item at this place.
pub struct Save {
    pub drag: Drag,
    pub item: u32,
    pub path: PathBuf,
    pub done: Done,
}

/// An app under the pointer only takes files that are on the disk already, and asks where this
/// item is, before the drop or during it.
pub struct Locate {
    pub drag: Drag,
    pub item: u32,
    /// Has to be called, from any thread, and must not wait. `None`: it is nowhere, and the app
    /// has to do with what else there is.
    pub done: Box<dyn FnOnce(Option<PathBuf>) + Send>,
}

/// Like [`Locate`], for all items at once, and for an app that need not wait until it is dropped.
pub struct Place {
    pub drag: Drag,
    /// Is called with where the items will be, from any thread, and must not wait. Not if they
    /// are not copied.
    pub placed: Box<dyn FnOnce(Vec<PathBuf>) + Send>,
    /// Has to be called after that, in the same way: whether everything is there now.
    pub done: Box<dyn FnOnce(bool) + Send>,
}

/// Tells the target how it went. Has to be called, from any thread.
pub type Done = Box<dyn FnOnce(Result<(), Unsaved>) + Send>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsaved {
    /// wanted by one of the users, so there is nothing to complain about
    Cancelled,
    /// in words
    Failed(String),
}
