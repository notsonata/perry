use super::{Access, ReadText, SystemClipboard, WriteError};

pub(super) enum Unsupported {}

pub(super) fn system() -> Option<Unsupported> {
    None
}

impl SystemClipboard for Unsupported {
    fn change_count(&mut self) -> i64 {
        match *self {}
    }

    fn access(&mut self) -> Access {
        match *self {}
    }

    fn read_text(&mut self) -> ReadText {
        match *self {}
    }

    fn write_text(&mut self, _: &str) -> Result<i64, WriteError> {
        match *self {}
    }

    fn clear_text(&mut self, _: &str, _: i64) -> Result<bool, WriteError> {
        match *self {}
    }
}
