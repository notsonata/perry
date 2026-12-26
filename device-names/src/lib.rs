//! What devices are called (ADR 0006).
//!
//! The certificate fingerprint is the identity of a device. Everything here is for people:
//! names are easy to imitate, so nothing may be decided by them.

mod computer;

use std::collections::HashMap;

pub use computer::computer;

/// longest name a device can give itself, in characters
pub const MAX_CHARS: usize = 32;

/// Longest name that is shown if the user has typed it here. The config file allows any.
const MAX_TYPED_CHARS: usize = 60;

const APPROVED_VIA: &str = "approved via Perry";

/// The description of a device that was allowed on this day, which is not a name.
pub fn approval_description(date: &str) -> String {
    format!("{APPROVED_VIA} {date}")
}

/// for a device that has not told its name (yet)
pub fn unnamed(fingerprint: &str) -> String {
    match short(fingerprint) {
        code if code.is_empty() => "Unknown device".to_owned(),
        code => format!("Device {code}"),
    }
}

/// Stands for a name in messages between devices: changing this makes them send their names
/// all the time.
pub fn digest(name: &str) -> u64 {
    hash(name.as_bytes())
}

/// FNV-1a, with the high bits mixed into the low ones
fn hash(bytes: &[u8]) -> u64 {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    hash ^ (hash >> 32)
}

/// A name as it may be saved, sent and shown, or `None` if nothing is left of it.
pub fn clean(name: &str) -> Option<String> {
    let name = printable(name);
    let name: String = name.chars().take(MAX_CHARS).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Without what is not visible or changes how the text around it looks, and with single
/// spaces.
fn printable(text: &str) -> String {
    let spaced = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c });
    let visible: String = spaced.filter(|c| !is_invisible(*c)).collect();
    visible
        .split(' ')
        .filter(|w| !w.is_empty())
        .fold(String::new(), |mut all, word| {
            if !all.is_empty() {
                all.push(' ');
            }
            all.push_str(word);
            all
        })
}

fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            // zero width, direction, invisible operators
            | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
            | '\u{2800}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1D173}'..='\u{1D17A}'
            // private use
            | '\u{E000}'..='\u{F8FF}'
            // tags and more variation selectors, and the private planes
            | '\u{E0000}'..='\u{10FFFF}')
}

/// The start of a fingerprint. What is no hex number is of no use here, and may be anything.
pub fn short(fingerprint: &str) -> String {
    let code = fingerprint.chars().take(11);
    code.filter(|c| c.is_ascii_hexdigit() || *c == ':')
        .collect()
}

/// What is known about the names of devices.
#[derive(Clone, Debug, Default)]
pub struct Names {
    /// the fingerprint of this device, once it is known
    pub own_fingerprint: Option<String>,
    /// what the user calls this device in Perry, instead of the name of the computer
    pub own: Option<String>,
    /// what this computer is called in the settings of its system
    pub computer: Option<String>,
    /// descriptions of the allowed devices, by fingerprint, as typed on this device
    pub typed: HashMap<String, String>,
    /// what the allowed devices call themselves, by fingerprint
    pub given: HashMap<String, String>,
}

impl Names {
    /// what this device is called
    pub fn this(&self) -> Option<String> {
        let own = self.own.as_deref().and_then(clean);
        own.or_else(|| self.own_computer())
            .or_else(|| self.own_fingerprint.as_deref().map(unnamed))
    }

    /// what this device is called unless the user has renamed it in Perry
    pub fn own_computer(&self) -> Option<String> {
        self.computer.as_deref().and_then(clean)
    }

    /// What another device is called here. If an allowed device or this one has the same
    /// name, something that tells it apart is added.
    pub fn of(&self, fingerprint: &str) -> String {
        let name = self.plain(fingerprint);
        let others = self.typed.keys().filter(|other| *other != fingerprint);
        let others = others.map(|other| self.plain(other));
        let taken: Vec<_> = others.chain(self.this()).collect();
        let is_taken = |name: &str| taken.iter().any(|other| is_same(other, name));
        match is_taken(&name) {
            true => format!("{name} ({})", short(fingerprint)),
            false => name,
        }
    }

    fn plain(&self, fingerprint: &str) -> String {
        let typed = self.typed.get(fingerprint).and_then(|t| typed_name(t));
        let given = || self.given.get(fingerprint).and_then(|name| clean(name));
        typed.or_else(given).unwrap_or_else(|| unnamed(fingerprint))
    }
}

fn is_same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// the name in the description of an allowed device, if there is one
fn typed_name(description: &str) -> Option<String> {
    let name = printable(description);
    if name.is_empty() || name.starts_with(APPROVED_VIA) {
        return None;
    }
    if name.chars().count() <= MAX_TYPED_CHARS {
        return Some(name);
    }
    let start: String = name.chars().take(MAX_TYPED_CHARS - 1).collect();
    Some(format!("{}…", start.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// what is sent must not change
    #[test]
    fn digests_stay_the_same() {
        assert_eq!(digest(""), 0xcbf2_9ce4_4fd0_bfc1);
        assert_eq!(digest("Brave Otter"), 0x5a32_6307_e980_442c);
    }

    #[test]
    fn names_are_cleaned() {
        let cleaned = |name: &str| clean(name).unwrap_or_default();
        assert_eq!(cleaned("  Studio\t Mac \n"), "Studio Mac");
        assert_eq!(cleaned("a\r\nb\u{2028}c\u{85}d"), "a b c d");
        assert_eq!(
            cleaned("\u{202E}evil\u{2066}\u{200B}\u{7}\u{1b}[0m"),
            "evil[0m"
        );
        assert_eq!(cleaned("Büro 工房 🦦"), "Büro 工房 🦦");
        assert_eq!(cleaned("<b>%s ../{}</b>"), "<b>%s ../{}</b>");
        for nothing in ["", " \n", "\u{200B}\u{FEFF}", "\u{3164}\u{E0041}"] {
            assert_eq!(clean(nothing), None, "{nothing:?}");
        }
        // characters, not bytes, and no space is left at the end
        assert_eq!(cleaned(&"ü".repeat(99)), "ü".repeat(MAX_CHARS));
        let long = format!("{} b", "a".repeat(MAX_CHARS - 1));
        assert_eq!(cleaned(&long), "a".repeat(MAX_CHARS - 1));
        // what was cleaned once stays as it is
        assert_eq!(cleaned(&cleaned(&long)), cleaned(&long));
    }

    const A: &str = "a4:07:5d:c2:88";
    const B: &str = "d8:33:6a:f5:0b";
    const OWN: &str = "3e:91:0c:d4:7a";

    fn names(typed: &[(&str, &str)], given: &[(&str, &str)]) -> Names {
        let map = |list: &[(&str, &str)]| {
            let list = list
                .iter()
                .map(|(fp, n)| ((*fp).to_owned(), (*n).to_owned()));
            list.collect()
        };
        Names {
            own_fingerprint: Some(OWN.to_owned()),
            own: None,
            computer: Some("Workshop".to_owned()),
            typed: map(typed),
            given: map(given),
        }
    }

    #[test]
    fn what_was_typed_here_comes_first() {
        let approved = approval_description("2026-12-16");
        assert_eq!(names(&[], &[]).of(A), unnamed(A));
        assert_eq!(names(&[(A, &approved)], &[]).of(A), unnamed(A));
        assert_eq!(names(&[(A, " ")], &[(A, "Studio")]).of(A), "Studio");
        assert_eq!(names(&[(A, &approved)], &[(A, "Studio")]).of(A), "Studio");
        assert_eq!(names(&[(A, "Desk")], &[(A, "Studio")]).of(A), "Desk");
        let long = names(&[(A, &"x".repeat(500))], &[]).of(A);
        assert_eq!(long.chars().count(), MAX_TYPED_CHARS);
        assert_eq!(names(&[(A, "a\u{202E}\nb")], &[]).of(A), "a b");
    }

    #[test]
    fn devices_with_the_same_name_are_told_apart() {
        let mut names = names(&[(A, ""), (B, "")], &[(A, "Studio"), (B, "studio")]);
        assert_eq!(names.of(A), "Studio (a4:07:5d:c2)");
        assert_eq!(names.of(B), "studio (d8:33:6a:f5)");

        // the name of this device is taken as well
        names.given.remove(B);
        assert_eq!(names.of(A), "Studio");
        names.own = Some("Studio".to_owned());
        assert_eq!(names.of(A), "Studio (a4:07:5d:c2)");
        assert_eq!(names.this().unwrap(), "Studio");
        names.given.insert(A.to_owned(), "Workshop".to_owned());
        assert_eq!(names.of(A), "Workshop");
        names.own = None;
        assert_eq!(names.of(A), "Workshop (a4:07:5d:c2)");
    }

    #[test]
    fn this_device_is_called_what_the_computer_is_called() {
        let mut names = names(&[], &[]);
        assert_eq!(names.this().as_deref(), Some("Workshop"));
        names.own = Some("\n".to_owned());
        assert_eq!(names.this().as_deref(), Some("Workshop"));
        names.own = Some("Studio".to_owned());
        assert_eq!(names.this().as_deref(), Some("Studio"));
        assert_eq!(names.own_computer().as_deref(), Some("Workshop"));
        (names.own, names.computer) = (None, None);
        assert_eq!(names.this().as_deref(), Some("Device 3e:91:0c:d4"));
        assert_eq!(Names::default().this(), None);
    }

    #[test]
    fn short_codes() {
        assert_eq!(short("aa:bb:cc:dd:ee:ff"), "aa:bb:cc:dd");
        assert_eq!(short("x\n\u{202E}é"), "");
        assert_eq!(unnamed("aa:bb:cc:dd:ee:ff"), "Device aa:bb:cc:dd");
        assert_eq!(unnamed("x"), "Unknown device");
    }
}
