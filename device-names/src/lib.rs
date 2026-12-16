//! What devices are called (ADR 0006).
//!
//! The certificate fingerprint is the identity of a device. Everything here is for people:
//! names are easy to imitate, so nothing may be decided by them.

mod words;

use std::collections::HashMap;

use words::{ADJECTIVES, NOUNS};

/// longest name a device can give itself, in characters
pub const MAX_CHARS: usize = 32;

/// Longest name that is shown if the user has typed it here. The config file allows any.
const MAX_TYPED_CHARS: usize = 60;

const APPROVED_VIA: &str = "approved via Perry";

/// The description of a device that was allowed on this day, which is not a name.
pub fn approval_description(date: &str) -> String {
    format!("{APPROVED_VIA} {date}")
}

/// The two words that belong to a fingerprint. Everyone who knows it gets the same ones.
pub fn generated(fingerprint: &str) -> String {
    let byte = |group| u8::from_str_radix(group, 16).ok();
    let bytes: Option<Vec<u8>> = fingerprint.split(':').map(byte).collect();
    let hash = hash(&bytes.unwrap_or_else(|| fingerprint.as_bytes().to_vec()));
    let [.., a, b] = hash.to_be_bytes();
    format!("{} {}", ADJECTIVES[a as usize], NOUNS[b as usize])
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
    /// what the user calls this device, instead of the generated name
    pub own: Option<String>,
    /// descriptions of the allowed devices, by fingerprint, as typed on this device
    pub typed: HashMap<String, String>,
    /// what the allowed devices call themselves, by fingerprint
    pub given: HashMap<String, String>,
}

impl Names {
    /// what this device is called
    pub fn this(&self) -> Option<String> {
        let own = self.own.as_deref().and_then(clean);
        own.or_else(|| self.own_generated())
    }

    /// what this device is called unless the user has renamed it
    pub fn own_generated(&self) -> Option<String> {
        self.own_fingerprint.as_deref().map(generated)
    }

    /// What another device is called here. If an allowed device or this one has the same
    /// name, something that tells it apart is added.
    pub fn of(&self, fingerprint: &str) -> String {
        let name = self.plain(fingerprint);
        let others = self.typed.keys().filter(|other| *other != fingerprint);
        let others = others.map(|other| self.plain(other));
        let taken: Vec<_> = others.chain(self.this()).collect();
        let is_taken = |name: &str| taken.iter().any(|other| is_same(other, name));
        if !is_taken(&name) {
            return name;
        }
        let generated = generated(fingerprint);
        let apart = match is_same(&generated, &name) || is_taken(&generated) {
            true => short(fingerprint),
            false => generated,
        };
        format!("{name} ({apart})")
    }

    fn plain(&self, fingerprint: &str) -> String {
        let typed = self.typed.get(fingerprint).and_then(|t| typed_name(t));
        let given = || self.given.get(fingerprint).and_then(|name| clean(name));
        typed
            .or_else(given)
            .unwrap_or_else(|| generated(fingerprint))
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

    /// 32 bytes that start with `first`
    fn fingerprint(first: u16) -> String {
        let [a, b] = first.to_be_bytes();
        let rest = (2..32).map(|i| format!(":{i:02x}")).collect::<String>();
        format!("{a:02x}:{b:02x}{rest}")
    }

    /// If this fails, everybody's devices have got another name, on every machine with this
    /// version and not on the others. Don't change the lists or the hash.
    #[test]
    fn a_fingerprint_keeps_its_name() {
        let names = [0, 1, 0x3e91, 0xa407, 0xffff].map(|first| generated(&fingerprint(first)));
        assert_eq!(names, PINNED);
        // the bytes count, not how they are written
        let upper = fingerprint(0xa407).to_uppercase();
        assert_eq!(generated(&upper), names[3]);
        // not a fingerprint, but something can be shown
        assert!(generated("").contains(' ') && generated("x").contains(' '));
        // what is sent must not change either
        assert_eq!(digest(""), DIGEST_OF_NOTHING);
        assert_eq!(digest("Brave Otter"), DIGEST_OF_A_NAME);
    }

    const PINNED: [&str; 5] = [
        "Chirpy Tractor",
        "Stable Mandolin",
        "Verdant Falcon",
        "Organic Saturn",
        "Flowing Snowman",
    ];
    const DIGEST_OF_NOTHING: u64 = 0xcbf2_9ce4_4fd0_bfc1;
    const DIGEST_OF_A_NAME: u64 = 0x5a32_6307_e980_442c;

    fn distance(a: &str, b: &str) -> usize {
        let b: Vec<char> = b.chars().collect();
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, x) in a.chars().enumerate() {
            let mut last = std::mem::replace(&mut row[0], i + 1);
            for (j, y) in b.iter().enumerate() {
                let replaced = last + usize::from(x != *y);
                last = row[j + 1];
                row[j + 1] = replaced.min(last + 1).min(row[j] + 1);
            }
        }
        row[b.len()]
    }

    #[test]
    fn the_words_are_short_and_do_not_look_alike() {
        for words in [&ADJECTIVES, &NOUNS] {
            for (i, a) in words.iter().enumerate() {
                assert!((3..=9).contains(&a.len()), "{a}");
                let (first, rest) = a.split_at(1);
                assert!(first.chars().all(|c| c.is_ascii_uppercase()), "{a}");
                assert!(rest.chars().all(|c| c.is_ascii_lowercase()), "{a}");
                for b in &words[..i] {
                    let least = if a[..1] == b[..1] { 3 } else { 2 };
                    assert!(distance(a, b) >= least, "{a} {b}");
                    assert!(a[..3] != b[..3] || a.get(..4) != b.get(..4), "{a} {b}");
                }
            }
        }
        assert!(ADJECTIVES.iter().all(|word| !NOUNS.contains(word)));
    }

    #[test]
    fn all_words_are_used() {
        let names: Vec<_> = (0..20_000).map(|i| generated(&fingerprint(i))).collect();
        for (i, words) in [&ADJECTIVES, &NOUNS].into_iter().enumerate() {
            for word in words {
                let used = names.iter().filter(|n| n.split(' ').nth(i) == Some(word));
                assert!(used.count() > 20, "{word}");
            }
        }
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
            typed: map(typed),
            given: map(given),
        }
    }

    #[test]
    fn what_was_typed_here_comes_first() {
        let approved = approval_description("2026-12-16");
        assert_eq!(names(&[], &[]).of(A), generated(A));
        assert_eq!(names(&[(A, &approved)], &[]).of(A), generated(A));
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
        assert_eq!(names.of(A), format!("Studio ({})", generated(A)));
        assert_eq!(names.of(B), format!("studio ({})", generated(B)));

        // the name of this device is taken as well
        names.given.remove(B);
        assert_eq!(names.of(A), "Studio");
        names.own = Some("Studio".to_owned());
        assert_eq!(names.of(A), format!("Studio ({})", generated(A)));
        assert_eq!(names.this().unwrap(), "Studio");

        // one that calls itself what another is called
        names.given.insert(A.to_owned(), generated(B));
        assert_eq!(names.of(B), format!("{} (d8:33:6a:f5)", generated(B)));
        assert_eq!(names.of(A), format!("{} ({})", generated(B), generated(A)));
        // also if that other one is not allowed yet
        names.typed.remove(B);
        assert_eq!(names.of(B), format!("{} (d8:33:6a:f5)", generated(B)));
        assert_eq!(names.of(A), generated(B));
    }

    #[test]
    fn this_device_has_a_name_once_its_fingerprint_is_known() {
        let mut names = names(&[], &[]);
        assert_eq!(names.this(), Some(generated(OWN)));
        names.own = Some("\n".to_owned());
        assert_eq!(names.this(), Some(generated(OWN)));
        names.own = Some("Studio".to_owned());
        assert_eq!(names.this().as_deref(), Some("Studio"));
        assert_eq!(names.own_generated(), Some(generated(OWN)));
        assert_eq!(Names::default().this(), None);
    }

    #[test]
    fn short_codes() {
        assert_eq!(short("aa:bb:cc:dd:ee:ff"), "aa:bb:cc:dd");
        assert_eq!(short("x\n\u{202E}é"), "");
    }
}
