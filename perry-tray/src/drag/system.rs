//! What the rest needs from the system: windows, the native drag, and progress on files.
//! `macos/` is the one for macOS. On Windows there is only [`unavailable`](super::unavailable)
//! until `tools/drag-probe-windows` is ported.

use std::path::{Path, PathBuf};

use super::flow::Drag;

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
    /// button as soon as the drag is over it: [`Event::Caught`]. Otherwise, and whenever
    /// something goes wrong, [`Event::NotCaught`], with the window gone and the drag left
    /// alone.
    Catch(Drag),
    /// Stop that, without an answer.
    LetGo(Drag),
    /// Show a card under the pointer that follows it: [`Event::CardShown`] once it is what a
    /// press would reach. It only takes a press after it was filled.
    Card { drag: Drag, title: String },
    /// What is dragged when the card is pressed. Then [`Event::Running`], any number of
    /// [`Event::Save`], and [`Event::Ended`].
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

pub enum Event {
    Caught { drag: Drag, paths: Vec<PathBuf> },
    NotCaught { drag: Drag },
    CardShown { drag: Drag },
    Running { drag: Drag },
    Ended { drag: Drag, dropped: bool },
    Save(Save),
}

/// The target wants the contents of an item at this place.
pub struct Save {
    pub drag: Drag,
    pub item: u32,
    pub path: PathBuf,
    pub done: Done,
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
