//! the clipboard of this computer

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(any(target_os = "macos", windows)))]
use unsupported as platform;
#[cfg(windows)]
use windows as platform;

/// whether the system lets this program read what others have copied
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    Allowed,
    /// reading may make the system ask the user
    Asks,
    Denied,
}

/// deliberately without `Debug`, like everything that carries clipboard content
pub enum ReadText {
    Text(String),
    /// no content at all, or an empty text
    Empty,
    /// something else than text, like an image or files, or from Perry's helper for files
    Other,
    /// marked as not for others
    Private,
    /// far beyond [`crate::MAX_TEXT_SIZE`]
    TooLong,
    /// there is a text, but the system or the user did not hand it out
    Refused,
    /// another program is using the clipboard
    Busy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteError {
    /// another program is using the clipboard
    Busy,
    Failed,
}

/// Every method may block for a while.
pub trait SystemClipboard: Send + 'static {
    /// Differs after every change. Does not touch the content.
    fn change_count(&mut self) -> i64;
    fn access(&mut self) -> Access;
    fn read_text(&mut self) -> ReadText;
    /// `text` has LF line endings. Returns [`Self::change_count`] as the write left it:
    /// what comes after is somebody else's change.
    fn write_text(&mut self, text: &str) -> Result<i64, WriteError>;
    /// Empties the clipboard if it still holds exactly `text` (LF line endings) as written
    /// by [`Self::write_text`], and returns whether it did. Never empties anything else,
    /// also not the same text that the user copied: `count` is what [`Self::write_text`]
    /// returned, for systems that cannot do better than to notice other changes.
    fn clear_text(&mut self, text: &str, count: i64) -> Result<bool, WriteError>;
}

/// The clipboard of this computer, `None` on systems that are not supported.
pub fn system() -> Option<impl SystemClipboard> {
    platform::system()
}

/// UTF-16 units above which a text is not even looked at. CRLF line endings take twice
/// the space they need on the way.
#[cfg(any(target_os = "macos", windows))]
const MAX_UNITS: usize = 2 * crate::MAX_TEXT_SIZE;

/// Marks what Perry's helper for files has put into the clipboard: more than a text, and from
/// another device. It is not sent from here.
#[cfg(any(target_os = "macos", windows))]
const FROM_HELPER: &str = "io.github.notsonata.perry.clip";
