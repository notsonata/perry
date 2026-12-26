use super::{Access, FROM_HELPER, MAX_UNITS, ReadText, SystemClipboard, WriteError};
use crate::text::{normalize, with_crlf};
use clipboard_win::{
    Clipboard,
    formats::{CF_HDROP, CF_UNICODETEXT},
    options::NoClear,
    raw,
};

/// attempts to open the clipboard, 5 ms apart; the caller tries again later
const ATTEMPTS: usize = 5;

/// Windows keeps texts with these set to 0 out of the clipboard history and does not upload
/// them. A received text may be a password whose mark was lost on the way here.
const KEEP_OUT: [&str; 2] = ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"];
/// tells our own texts from those that others have marked like this
const WRITTEN_HERE: &str = "io.github.notsonata.perry.received";

pub(super) struct General;

pub(super) fn system() -> Option<General> {
    Some(General)
}

impl SystemClipboard for General {
    fn change_count(&mut self) -> i64 {
        sequence_number()
    }

    fn access(&mut self) -> Access {
        Access::Allowed
    }

    fn read_text(&mut self) -> ReadText {
        // nobody can change it while it is open, so the marks belong to the text
        let Ok(_open) = Clipboard::new_attempts(ATTEMPTS) else {
            return ReadText::Busy;
        };
        if is_private() {
            return ReadText::Private;
        }
        // `None` is also what an empty clipboard returns when the thread's last error is
        // not 0, which `count_formats` does not reset
        if raw::count_formats().is_none_or(|count| count == 0) {
            return ReadText::Empty;
        }
        // files, and all that comes from the helper for them, are its business
        let is_for_helper = raw::is_format_avail(CF_HDROP)
            || raw::register_format(FROM_HELPER)
                .is_some_and(|format| raw::is_format_avail(format.get()));
        if is_for_helper || !raw::is_format_avail(CF_UNICODETEXT) {
            return ReadText::Other;
        }
        match raw::size(CF_UNICODETEXT) {
            Some(size) if size.get() / size_of::<u16>() > MAX_UNITS + 1 => {
                return ReadText::TooLong;
            }
            Some(_) => {}
            None => return ReadText::Refused,
        }
        let mut text = vec![];
        match raw::get_string(&mut text) {
            Ok(_) => match String::from_utf8(text) {
                Ok(text) if text.is_empty() => ReadText::Empty,
                Ok(text) => ReadText::Text(text),
                Err(_) => ReadText::Refused,
            },
            Err(_) => ReadText::Refused,
        }
    }

    fn write_text(&mut self, text: &str) -> Result<i64, WriteError> {
        let text = with_crlf(text);
        let _open = Clipboard::new_attempts(ATTEMPTS).map_err(|_| WriteError::Busy)?;
        // A text never exists without its marks, which a program that comes between the
        // calls would otherwise copy from: empty, mark, then the text. Better no text
        // than one that ends up where it should not.
        raw::empty().map_err(|_| WriteError::Failed)?;
        let marked = KEEP_OUT.into_iter().chain([WRITTEN_HERE]).all(|name| {
            raw::register_format(name)
                .is_some_and(|format| raw::set_without_clear(format.get(), &[0; 4]).is_ok())
        });
        if !marked || raw::set_string_with(&text, NoClear).is_err() {
            let _ = raw::empty();
            return Err(WriteError::Failed);
        }
        // The count is not used to tell our text from another here: the mark does. Windows
        // may count a change after the fact, which is noticed as one that is not a copy.
        Ok(sequence_number())
    }

    fn clear_text(&mut self, text: &str, _: i64) -> Result<bool, WriteError> {
        // Open, so that nothing can be swapped in between the check and `empty`. The mark
        // tells what was written here from the same text that the user copied; a program
        // that replaces the content removes it. The change count is no use: Windows may
        // count a change for the text we wrote after the fact.
        let _open = Clipboard::new_attempts(ATTEMPTS).map_err(|_| WriteError::Busy)?;
        let written_here = raw::register_format(WRITTEN_HERE)
            .is_some_and(|format| raw::is_format_avail(format.get()));
        if !written_here || !raw::is_format_avail(CF_UNICODETEXT) {
            return Ok(false);
        }
        let mut current = vec![];
        let is_same = raw::get_string(&mut current).is_ok()
            && String::from_utf8(current).is_ok_and(|current| normalize(&current) == text);
        if !is_same {
            return Ok(false);
        }
        raw::empty().map_err(|_| WriteError::Failed)?;
        Ok(true)
    }
}

fn sequence_number() -> i64 {
    // none without access to the window station; then nothing ever changes
    raw::seq_num().map_or(0, |count| count.get().into())
}

/// The clipboard has to be open. The formats are documented under "Cloud Clipboard and
/// Clipboard History Formats".
fn is_private() -> bool {
    let format = |name| {
        raw::register_format(name)
            .map(|format| format.get())
            .filter(|&format| raw::is_format_avail(format))
    };
    if format("ExcludeClipboardContentFromMonitorProcessing").is_some() {
        return true;
    }
    if format(WRITTEN_HERE).is_some() {
        return false;
    }
    format("CanIncludeInClipboardHistory").is_some_and(|format| {
        let mut value = vec![];
        // a `DWORD`; when in doubt, it is private
        raw::get_vec(format, &mut value).is_err() || value.iter().take(4).all(|&byte| byte == 0)
    })
}
