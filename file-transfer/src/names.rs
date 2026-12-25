//! Names from another device, made safe to use here.
//!
//! The result is the same on every system, so that a file that came from the other computer
//! can go back to it, and nobody has to know which rules apply where.

use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

/// In bytes of UTF-8. Systems allow 255 bytes or UTF-16 units; the rest is for " (2)".
pub(crate) const MAX_NAME: usize = 240;
/// longer "extensions" are not kept when a name is shortened
const MAX_EXTENSION: usize = 20;
/// of the folders that this crate creates for a while, see `staging`
pub(crate) const STAGING_PREFIX: &str = ".perry-incoming-";

/// Makes one component of a path out of whatever the peer, or another program, sent. Never empty, and the same
/// again if applied twice.
pub fn clean(name: &str) -> String {
    // Composed characters, as Windows expects them. This comes first because it can change
    // characters.
    let name: String = name
        .nfc()
        .map(|c| if is_forbidden(c) { '_' } else { c })
        .collect();
    // Windows drops dots and spaces at the end, which would give another name. This is also
    // what makes "." and ".." harmless.
    let name = name.trim_end_matches(['.', ' ']);
    let mut name = if name.is_empty() { "_" } else { name }.to_owned();
    let lower = name.to_ascii_lowercase();
    if is_reserved(&name) || lower.starts_with(STAGING_PREFIX) {
        name.insert(0, '_');
    }
    shorten(name)
}

fn is_forbidden(c: char) -> bool {
    matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        || c.is_control()
        // line and paragraph separator
        || matches!(c, '\u{2028}' | '\u{2029}')
        // change the direction of the text: "gpj.exe" could be shown as "exe.jpg"
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        // invisible; the joiners U+200C and U+200D are needed in some scripts
        || matches!(c, '\u{200b}' | '\u{2060}' | '\u{feff}')
}

/// Devices on Windows, in every folder and with any extension.
fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    let number = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    let mut number = number.unwrap_or_default().chars();
    matches!(
        (number.next(), number.next()),
        (Some('0'..='9' | '¹' | '²' | '³'), None)
    )
}

/// Keeps the extension, because it decides what opens the file.
fn shorten(name: String) -> String {
    if name.len() <= MAX_NAME {
        return name;
    }
    let (stem, extension) = split(&name);
    let extension = if extension.len() <= MAX_EXTENSION {
        extension
    } else {
        ""
    };
    let mut end = (MAX_NAME - extension.len()).min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let short = format!("{}{extension}", &stem[..end]);
    // without an extension, the cut may have left a space at the end
    let trimmed = short.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() { "_" } else { trimmed }.to_owned()
}

/// "name" and ".ext"; a dot at the beginning is no extension
fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// "name.ext", "name (2).ext", "name (3).ext", ... Folders have no extension.
pub(crate) fn numbered(name: &str, folder: bool, number: usize) -> String {
    if number < 2 {
        return name.to_owned();
    }
    let (stem, extension) = if folder { (name, "") } else { split(name) };
    format!("{stem} ({number}){extension}")
}

/// Equal for names that some file system takes for the same. May also be equal for others.
fn key(name: &str) -> String {
    name.nfd()
        // ignored by HFS+
        .filter(|c| !matches!(c, '\u{200c}' | '\u{200d}'))
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .nfd()
        .collect()
}

/// The names that are taken in each folder of an offer.
#[derive(Default)]
pub(crate) struct Names {
    taken: HashSet<(Option<u32>, String)>,
    /// The next number to try, so that many equal names do not take quadratic time.
    next: HashMap<(Option<u32>, String), usize>,
}

impl Names {
    /// cleans the name, and numbers it if there is already such a name in `parent`
    pub(crate) fn add(&mut self, parent: Option<u32>, name: &str, folder: bool) -> String {
        let name = clean(name);
        let first = (parent, key(&name));
        if self.taken.insert(first.clone()) {
            return name;
        }
        let number = self.next.entry(first).or_insert(2);
        loop {
            let other = numbered(&name, folder, *number);
            *number += 1;
            if self.taken.insert((parent, key(&other))) {
                return other;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_stay() {
        for name in [
            "photo.jpg",
            ".gitignore",
            "Größe 10 €.txt",
            "naïve",
            "日本語.txt",
            "a..b",
            " leading",
            "com.txt",
            "COM10",
            "console",
            "👩‍💻.png",
            "e-mail (2).eml",
        ] {
            assert_eq!(clean(name), name);
        }
    }

    #[test]
    fn nothing_leads_out_of_the_folder() {
        assert_eq!(clean(""), "_");
        assert_eq!(clean("."), "_");
        assert_eq!(clean(".."), "_");
        assert_eq!(clean("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(clean("..\\..\\x"), ".._.._x");
        assert_eq!(clean("/etc"), "_etc");
        assert_eq!(clean("C:\\x"), "C__x");
        assert_eq!(clean("C:"), "C_");
        assert_eq!(clean("\\\\?\\C:"), "____C_");
    }

    #[test]
    fn no_streams_or_wildcards() {
        assert_eq!(clean("a.txt:Zone.Identifier"), "a.txt_Zone.Identifier");
        assert_eq!(clean("a::$DATA"), "a__$DATA");
        assert_eq!(clean("a*b?c\"d<e>f|g"), "a_b_c_d_e_f_g");
    }

    #[test]
    fn no_devices() {
        for (name, cleaned) in [
            ("CON", "_CON"),
            ("con", "_con"),
            ("aux.txt", "_aux.txt"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("nul .txt", "_nul .txt"),
            ("com1", "_com1"),
            ("LPT9.log", "_LPT9.log"),
            ("COM¹", "_COM¹"),
            ("CONIN$", "_CONIN$"),
            ("CON.", "_CON"),
            ("CON ", "_CON"),
        ] {
            assert_eq!(clean(name), cleaned);
        }
    }

    #[test]
    fn no_dots_and_spaces_at_the_end() {
        assert_eq!(clean("a.txt. . ."), "a.txt");
        assert_eq!(clean("a "), "a");
        assert_eq!(clean(" . "), "_");
        assert_eq!(clean("..."), "_");
    }

    #[test]
    fn nothing_invisible() {
        assert_eq!(clean("a\0b\nc\x1bd\x7f\u{85}"), "a_b_c_d__");
        assert_eq!(clean("photo\u{202e}gpj.exe"), "photo_gpj.exe");
        assert_eq!(clean("\u{2066}a\u{2069}\u{200f}"), "_a__");
        assert_eq!(clean("a\u{200b}\u{feff}b"), "a__b");
    }

    #[test]
    fn composed_characters() {
        assert_eq!(clean("u\u{308}"), "ü");
        // composing first does not let a forbidden one through
        assert_eq!(clean("<\u{338}"), "≮");
    }

    #[test]
    fn long_names_keep_their_extension() {
        let long = format!("{}.jpeg", "ä".repeat(500));
        let cleaned = clean(&long);
        assert!(cleaned.len() <= MAX_NAME && cleaned.len() > MAX_NAME - 3);
        assert!(cleaned.ends_with("ä.jpeg"));

        let cleaned = clean(&format!("a.{}", "x".repeat(500)));
        assert_eq!(cleaned, "a");
        assert_eq!(clean(&"x".repeat(500)).len(), MAX_NAME);
        let spaces = format!("{} {}", "x".repeat(MAX_NAME - 1), "y".repeat(50));
        assert_eq!(clean(&spaces), "x".repeat(MAX_NAME - 1));
    }

    #[test]
    fn our_own_folders_cannot_be_imitated() {
        assert_eq!(clean(".perry-incoming-00"), "_.perry-incoming-00");
        assert_eq!(clean(".Perry-Incoming-00"), "_.Perry-Incoming-00");
    }

    #[test]
    fn numbers_go_before_the_extension() {
        assert_eq!(numbered("a.txt", false, 1), "a.txt");
        assert_eq!(numbered("a.txt", false, 2), "a (2).txt");
        assert_eq!(numbered("a.b", true, 2), "a.b (2)");
        assert_eq!(numbered(".profile", false, 3), ".profile (3)");
    }

    #[test]
    fn equal_names_are_numbered() {
        let mut names = Names::default();
        assert_eq!(names.add(None, "a.txt", false), "a.txt");
        assert_eq!(names.add(None, "A.TXT", false), "A (2).TXT");
        assert_eq!(names.add(None, "a (2).txt", false), "a (2) (2).txt");
        assert_eq!(names.add(None, "a.txt", true), "a.txt (3)");
        assert_eq!(names.add(None, "a.txt", false), "a (4).txt");
        // equal only after cleaning
        assert_eq!(names.add(None, "a.txt. ", false), "a (5).txt");
        assert_eq!(names.add(None, "x:", false), "x_");
        assert_eq!(names.add(None, "x?", false), "x_ (2)");
        // composed or not, and special cases of letters
        assert_eq!(names.add(None, "ü", false), "ü");
        assert_eq!(names.add(None, "U\u{308}", false), "Ü (2)");
        assert_eq!(names.add(None, "straße", false), "straße");
        assert_eq!(names.add(None, "STRASSE", false), "STRASSE (2)");
        // another folder
        assert_eq!(names.add(Some(1), "a.txt", false), "a.txt");
    }

    #[test]
    fn many_equal_names_are_fast() {
        let mut names = Names::default();
        for _ in 0..50_000 {
            names.add(None, "same", false);
        }
        assert_eq!(names.add(None, "same", false), "same (50001)");
    }

    /// Random names out of troublesome parts: everything above has to hold for all of them.
    #[test]
    fn rules_hold_for_any_name() {
        const PARTS: &[&str] = &[
            "a",
            "B",
            ".",
            "..",
            " ",
            "/",
            "\\",
            ":",
            "CON",
            "nul",
            "com1",
            "\0",
            "\n",
            "\u{202e}",
            "\u{200d}",
            "u",
            "\u{308}",
            "ß",
            "ﬃ",
            "İ",
            "\u{344}",
            "é",
            "日本",
            "👩‍💻",
            "<",
            "\u{338}",
            "~1",
            ".txt",
            "$",
            "lpt",
            "³",
            ".perry-incoming-",
            "\u{feff}",
            "%",
            "-",
        ];
        let long = "long".repeat(60);
        // xorshift: the same names in every run
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let mut names = Names::default();
        let mut keys = HashSet::new();
        for _ in 0..50_000 {
            let mut name = String::new();
            for _ in 0..random(9) {
                match random(PARTS.len() + 1) {
                    i if i < PARTS.len() => name.push_str(PARTS[i]),
                    _ => name.push_str(&long),
                }
            }
            let cleaned = clean(&name);
            assert!(!cleaned.is_empty() && cleaned.len() <= MAX_NAME, "{name:?}");
            assert!(!cleaned.chars().any(is_forbidden), "{name:?}");
            assert!(!cleaned.ends_with(['.', ' ']), "{name:?}");
            assert!(!is_reserved(&cleaned), "{name:?}");
            assert!(!cleaned.starts_with(STAGING_PREFIX), "{name:?}");
            assert_eq!(clean(&cleaned), cleaned, "{name:?}");
            let mut components = std::path::Path::new(&cleaned).components();
            assert!(
                matches!(components.next(), Some(std::path::Component::Normal(c)) if c == &*cleaned)
            );
            assert!(components.next().is_none());

            let unique = names.add(None, &name, false);
            assert!(unique.len() <= 255, "{name:?}");
            assert!(!unique.chars().any(is_forbidden) && !is_reserved(&unique));
            assert!(keys.insert(key(&unique)), "{name:?}");
        }
    }
}
