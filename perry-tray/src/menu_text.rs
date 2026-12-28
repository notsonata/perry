//! Keeps the dropdown narrow: a long text gets two lines, and what does not fit into those moves
//! sideways while the menu is open.

use std::time::Duration;

/// how wide a text may be, in points (at 96 dpi: pixels)
pub const WIDTH: f32 = 190.;

/// between the end of a moving text and its next beginning
pub const GAP: f32 = 40.;
/// points in a second
const SPEED: f32 = 30.;
/// how long the beginning can be read before it moves
const REST: f32 = 1.5;

/// Stands for a space inside a name, which is only broken there if nothing else helps.
const NAME_SPACE: char = '\u{a0}';

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    /// one or two
    pub lines: Vec<String>,
    /// the last line is too long and has to move
    pub moves: bool,
}

/// a name that is to stay on one line
pub fn name(name: &str) -> String {
    name.replace(' ', NAME_SPACE.encode_utf8(&mut [0; 4]))
}

/// `measure` says how wide a text is
pub fn split(text: &str, two_lines: bool, measure: &dyn Fn(&str) -> f32) -> Text {
    let fits = |text: &str| measure(text) <= WIDTH;
    let of = |lines: &[&str], moves| Text {
        lines: lines.iter().map(|line| (*line).to_owned()).collect(),
        moves,
    };
    if fits(text) {
        return of(&[text], false);
    }
    if !two_lines {
        return of(&[text], true);
    }
    // the parts before and after each place where the text may be broken, the last place first
    let broken = |at: &[char]| {
        let places = text.char_indices().rev().filter(|(_, c)| at.contains(c));
        let parts = places.map(|(i, c)| {
            let after = i + c.len_utf8();
            let end = if c == '-' { after } else { i };
            (&text[..end], &text[after..])
        });
        let parts = parts.filter(|(first, rest)| !first.is_empty() && !rest.is_empty());
        parts.collect::<Vec<_>>()
    };
    let words = broken(&[' ']);
    let anywhere = broken(&[' ', NAME_SPACE, '-']);
    if let Some((first, rest)) = [&words, &anywhere]
        .into_iter()
        .find_map(|parts| parts.iter().find(|(first, rest)| fits(first) && fits(rest)))
    {
        return of(&[first, rest], false);
    }
    match words.iter().find(|(first, _)| fits(first)) {
        Some((first, rest)) => of(&[first, rest], true),
        None => of(&[text], true),
    }
}

/// How far a text of this width has moved to the left once the menu has been open for `open`.
/// It comes round again after its width and the [`GAP`].
pub fn shift(open: Duration, width: f32) -> f32 {
    let round = width + GAP;
    let time = open.as_secs_f32() % (REST + round / SPEED);
    ((time - REST) * SPEED).clamp(0., round)
}

/// The part of a line that is seen, in whole characters: for where nothing
/// smaller can be moved.
pub fn visible(line: &str, shift: f32, measure: &dyn Fn(&str) -> f32) -> String {
    let mut gap = " ".to_owned();
    // not for ever, if measuring fails
    while measure(&gap) < GAP && gap.len() < 100 {
        gap.push(' ');
    }
    let round = format!("{line}{gap}");
    // at its end, it begins again
    let starts = round.char_indices().map(|(i, _)| i).chain([round.len()]);
    let start = starts
        .take_while(|i| measure(&round[..*i]) <= shift)
        .last()
        .unwrap_or(0);
    let from_there = format!("{}{line}", &round[start..]);
    let ends = from_there.char_indices().map(|(i, c)| i + c.len_utf8());
    let end = ends
        .take_while(|i| measure(&from_there[..*i]) <= WIDTH)
        .last()
        .unwrap_or(0);
    from_there[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ten points for each character: 19 fit
    fn lines(text: &str) -> (Vec<String>, bool) {
        let text = split(text, true, &|text| text.chars().count() as f32 * 10.);
        (text.lines, text.moves)
    }

    fn assert_lines(text: &str, expected: &[&str], moves: bool) {
        let expected = expected.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(lines(text), (expected, moves), "{text}");
    }

    #[test]
    fn a_short_text_stays_on_its_line() {
        assert_lines("Settings…", &["Settings…"], false);
        assert_lines("", &[""], false);
        assert_lines("1234567890123456789", &["1234567890123456789"], false);
    }

    #[test]
    fn a_name_gets_a_line_of_its_own() {
        assert_lines(
            "Connected to DESKTOP-4F7K2QX",
            &["Connected to", "DESKTOP-4F7K2QX"],
            false,
        );
        let kim = name("Kim’s MacBook Air");
        assert_lines(
            &format!("Connected to {kim}"),
            &["Connected to", &kim],
            false,
        );
    }

    #[test]
    fn a_name_is_broken_only_if_that_makes_it_fit() {
        let long = name("Kim’s very old MacBook Air");
        assert_lines(
            &format!("Using {long}"),
            &[
                &name("Using Kim’s very").replacen('\u{a0}', " ", 1),
                &name("old MacBook Air"),
            ],
            false,
        );
        assert_lines(
            "office-computer-of-kim",
            &["office-computer-of-", "kim"],
            false,
        );
    }

    #[test]
    fn what_does_not_fit_into_two_lines_moves() {
        let long = "an-extraordinarily-long-name-of-a-pc";
        assert_lines(
            &format!("Connected to {long}"),
            &["Connected to", long],
            true,
        );
        let solid = "x".repeat(40);
        assert_lines(&solid, &[&solid], true);
        // a sentence fills its first line
        assert_lines(
            "one two three four five six seven eight nine ten",
            &["one two three four", "five six seven eight nine ten"],
            true,
        );
    }

    #[test]
    fn with_one_line_it_moves_at_once() {
        let text = split("Connected to somebody", false, &|text| {
            text.len() as f32 * 10.
        });
        assert_eq!(text.lines, ["Connected to somebody"]);
        assert!(text.moves);
    }

    #[test]
    fn it_rests_moves_and_comes_round() {
        let at = |seconds| shift(Duration::from_secs_f32(seconds), 260.);
        assert_eq!([at(0.), at(1.4)], [0., 0.]);
        assert!((at(2.5) - 30.).abs() < 0.01);
        // 300 points take ten seconds
        assert!((at(11.4) - 297.).abs() < 0.1);
        assert_eq!(at(11.6), 0.);
        assert!((at(14.) - 30.).abs() < 0.1);
    }

    #[test]
    fn a_long_text_moves_by_whole_characters() {
        let measure = |text: &str| text.chars().count() as f32 * 10.;
        let line = "an-extraordinarily-long-name";
        let at = |shift| visible(line, shift, &measure);
        assert_eq!(at(0.), "an-extraordinarily-");
        assert_eq!(at(9.), "an-extraordinarily-");
        assert_eq!(at(31.), "extraordinarily-lon");
        // four spaces before it begins again
        assert_eq!(at(240.), "name    an-extraord");
        assert_eq!(at(320.), at(0.));
    }
}
