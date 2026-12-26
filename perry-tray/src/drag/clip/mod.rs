//! What is copied on one device and pasted on another, apart from short plain texts, which the
//! service shares (ADR 0004): formatted text, images, long texts and files (ADR 0012).
//!
//! - [`Content`] is everything but files, and [`Message`] what the helpers tell each other.
//! - [`Watcher`] follows the clipboard on a thread of its own, and puts into it what comes from
//!   others. `macos/` and `windows/` have the [`Board`] for it.
//! - [`html`] and [`picture`] translate what Windows keeps in another way.
//!
//! What is copied is never logged; the types that carry it have no `Debug`.

#[cfg_attr(not(windows), allow(dead_code))]
pub mod html;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod picture;
mod watcher;

#[cfg(test)]
pub mod tests;

use std::time::Duration;

#[cfg_attr(not(windows), allow(unused_imports))]
pub use watcher::Request;
pub use watcher::{Board, Event, Failed, Found, Kind, Later, Put, Watcher};

/// The service shares plain texts up to this size, in bytes; the same as its `MAX_TEXT_SIZE`.
pub const TEXT_OF_SERVICE: usize = 1_000_000;
/// in bytes; one that is larger is left out
pub const MAX_PART: usize = 60_000_000;

/// Marks what is put into the clipboard here. The service does not send that, either.
pub const MARK: &str = "io.github.notsonata.perry.clip";
/// the mark of texts that the service has received
pub const MARK_OF_SERVICE: &str = "io.github.notsonata.perry.received";

/// The same thing in several forms, of which the program that pastes takes the one it likes.
#[derive(Clone, Default, PartialEq)]
pub struct Content {
    /// with LF line endings
    pub text: Option<String>,
    pub html: Option<String>,
    pub rtf: Option<Vec<u8>>,
    pub png: Option<Vec<u8>>,
}

impl Content {
    /// `None` if there is nothing that has to be sent from here.
    ///
    /// Programs that copy text often add a picture of it, which nobody wants to paste, but which
    /// some would take. So `png` is only asked for if there is no text.
    pub fn new(
        text: Option<String>,
        html: Option<String>,
        rtf: Option<Vec<u8>>,
        png: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<Self> {
        let is_small = |size: usize| (1..=MAX_PART).contains(&size);
        let text = text.map(|text| text.replace("\r\n", "\n"));
        let text = text.filter(|text| is_small(text.len()));
        let has_text = text.as_ref().is_some_and(|text| !text.trim().is_empty());
        let png = if has_text { None } else { png() };
        let content = Self {
            text,
            html: html.filter(|html| is_small(html.len())),
            rtf: rtf.filter(|rtf| is_small(rtf.len())),
            png: png.filter(|png| is_small(png.len())),
        };
        let is_long = |text: &String| text.len() > TEXT_OF_SERVICE;
        let is_more = content.html.is_some() || content.rtf.is_some() || content.png.is_some();
        (is_more || content.text.as_ref().is_some_and(is_long)).then_some(content)
    }
}

/// see [`file_transfer::Session::send`]
#[derive(PartialEq)]
pub enum Message {
    /// First, and whenever it changes: what is welcome.
    Hello { drags: bool, clips: bool },
    /// this was copied
    Copied {
        /// of this copy, and no other one
        id: u64,
        /// how long ago
        age: Duration,
        content: Content,
    },
    /// the clipboard that held this copy was emptied
    Emptied { id: u64 },
}

const HELLO: u8 = 1;
const COPIED: u8 = 2;
const EMPTIED: u8 = 3;

const DRAGS: u8 = 1;
const CLIPS: u8 = 2;

const TEXT: u8 = 1;
const HTML: u8 = 2;
const RTF: u8 = 3;
const PNG: u8 = 4;

impl Message {
    /// ```text
    /// hello    1 u8, flags u8 (1: drags, 2: copies)
    /// copied   2 u8, id u64, age u64 (ms), any number of parts: kind u8, length u32, bytes
    /// emptied  3 u8, id u64
    /// ```
    /// Integers are big endian. Whoever does not know a message or a part skips it.
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Hello { drags, clips } => {
                vec![HELLO, u8::from(*drags) * DRAGS + u8::from(*clips) * CLIPS]
            }
            Self::Emptied { id } => [&[EMPTIED][..], &id.to_be_bytes()].concat(),
            Self::Copied { id, age, content } => {
                let age = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
                let mut bytes = vec![COPIED];
                bytes.extend(id.to_be_bytes());
                bytes.extend(age.to_be_bytes());
                let parts = [
                    (TEXT, content.text.as_ref().map(String::as_bytes)),
                    (HTML, content.html.as_ref().map(String::as_bytes)),
                    (RTF, content.rtf.as_deref()),
                    (PNG, content.png.as_deref()),
                ];
                for (kind, part) in parts {
                    if let Some(part) = part {
                        bytes.push(kind);
                        // at most `MAX_PART`
                        bytes.extend((part.len() as u32).to_be_bytes());
                        bytes.extend(part);
                    }
                }
                bytes
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (kind, mut rest) = bytes.split_first()?;
        let mut take = |count: usize| {
            let (taken, left) = rest.split_at_checked(count)?;
            rest = left;
            Some(taken)
        };
        let long = |bytes: &[u8]| Some(u64::from_be_bytes(bytes.try_into().ok()?));
        match *kind {
            HELLO => {
                let flags = take(1)?[0];
                Some(Self::Hello {
                    drags: flags & DRAGS != 0,
                    clips: flags & CLIPS != 0,
                })
            }
            EMPTIED => Some(Self::Emptied {
                id: long(take(8)?)?,
            }),
            COPIED => {
                let id = long(take(8)?)?;
                let age = Duration::from_millis(long(take(8)?)?);
                let mut content = Content::default();
                while let Some(kind) = take(1) {
                    let kind = kind[0];
                    let length = u32::from_be_bytes(take(4)?.try_into().ok()?);
                    let part = take(length as usize)?;
                    let string = || String::from_utf8(part.to_vec()).ok();
                    match kind {
                        TEXT => content.text = Some(string()?),
                        HTML => content.html = Some(string()?),
                        RTF => content.rtf = Some(part.to_vec()),
                        PNG => content.png = Some(part.to_vec()),
                        _ => {}
                    }
                }
                (content != Content::default()).then_some(Self::Copied { id, age, content })
            }
            _ => None,
        }
    }
}
