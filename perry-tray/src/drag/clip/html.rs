//! The format in which Windows keeps formatted text ("HTML Format"): the same HTML with a header
//! that says where what was copied begins and ends, in bytes.

const START: &str = "<!--StartFragment-->";
const END: &str = "<!--EndFragment-->";

/// where a tag is, also if it is written in capitals
fn find(html: &str, tag: &str) -> Option<usize> {
    let (html, tag) = (html.as_bytes(), tag.as_bytes());
    html.windows(tag.len())
        .position(|part| part.eq_ignore_ascii_case(tag))
}

pub fn to_windows(html: &str) -> Vec<u8> {
    // the numbers always have ten digits, so the header is as long as any other
    let header = |[html, html_end, start, end]: [usize; 4]| {
        format!(
            "Version:0.9\r\nStartHTML:{html:010}\r\nEndHTML:{html_end:010}\r\n\
             StartFragment:{start:010}\r\nEndFragment:{end:010}\r\n"
        )
    };
    // what is in the body, if there is one, so that the rest stays outside
    let start = find(html, "<body").and_then(|at| Some(at + html[at..].find('>')? + 1));
    let start = start.unwrap_or(0);
    let end = find(&html[start..], "</body").map_or(html.len(), |at| start + at);
    let (before, inside, after) = (&html[..start], &html[start..end], &html[end..]);

    let begin = header([0; 4]).len();
    let fragment = begin + before.len() + START.len();
    let fragment_end = fragment + inside.len();
    let all = fragment_end + END.len() + after.len();
    let header = header([begin, all, fragment, fragment_end]);
    [&header, before, START, inside, END, after]
        .concat()
        .into_bytes()
}

/// `None` if it is not in this format
pub fn from_windows(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().rposition(|byte| *byte != 0)? + 1;
    let bytes = &bytes[..end];
    let header = &bytes[..bytes.iter().position(|byte| *byte == b'<')?];
    let header = String::from_utf8_lossy(header);
    let number = |name: &str| {
        let mut lines = header.lines().filter_map(|line| line.split_once(':'));
        let (_, number) = lines.find(|(key, _)| key.eq_ignore_ascii_case(name))?;
        number.trim().parse::<usize>().ok()
    };
    let part = |start: &str, end: &str| {
        let part = bytes.get(number(start)?..number(end)?.min(bytes.len()))?;
        (!part.is_empty()).then_some(part)
    };
    // All of it, as the styles of the text are outside of what was copied. Some leave it out.
    let html = part("StartHTML", "EndHTML").or_else(|| part("StartFragment", "EndFragment"))?;
    let html = String::from_utf8_lossy(html).into_owned();
    // Windows says that it is UTF-8, and others take a guess
    let mut beginning = html.len().min(2048);
    while !html.is_char_boundary(beginning) {
        beginning -= 1;
    }
    Some(match find(&html[..beginning], "charset") {
        Some(_) => html,
        None => format!("<meta charset=\"utf-8\">{html}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(text: &str, name: &str) -> usize {
        let at = text.find(name).unwrap() + name.len() + 1;
        text[at..at + 10].parse().unwrap()
    }

    #[test]
    fn what_was_copied_is_marked() {
        for (html, inside) in [
            ("<b>ä</b> b", "<b>ä</b> b"),
            (
                "<html><head><style>b {}</style></head><BODY class=\"a\">\r\n<b>日</b></BODY></html>",
                "\r\n<b>日</b>",
            ),
            ("<body", "<body"),
            ("", ""),
        ] {
            let bytes = to_windows(html);
            let text = String::from_utf8(bytes.clone()).unwrap();
            let (start, end) = (number(&text, "StartFragment"), number(&text, "EndFragment"));
            assert_eq!(&text[start..end], inside);
            assert!(text[..start].ends_with(START) && text[end..].starts_with(END));
            let (start, end) = (number(&text, "StartHTML"), number(&text, "EndHTML"));
            assert_eq!(end, bytes.len());
            assert_eq!(text[start..end].replace(START, "").replace(END, ""), html);
        }
    }

    #[test]
    fn there_and_back() {
        let html = "<html><body><p>ä 日本</p></body></html>";
        // with the zero that some add
        let mut bytes = to_windows(html);
        bytes.extend([0, 0]);
        let back = from_windows(&bytes).unwrap();
        let back = back.replace(START, "").replace(END, "");
        assert_eq!(back, format!("<meta charset=\"utf-8\">{html}"));
        let html = "<meta charset='utf-8'><b>a</b>";
        let back = from_windows(&to_windows(html)).unwrap();
        assert_eq!(back.replace(START, "").replace(END, ""), html);
    }

    #[test]
    fn what_other_programs_write() {
        // no numbers for the whole, and one that is too large
        let text = "Version:1.0\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:0000000094\r\n\
                    EndFragment:0000009999\r\nSource:x\r\n<b>charset</b>";
        let start = text.find('<').unwrap();
        let text = text.replace("0000000094", &format!("{start:010}"));
        assert_eq!(from_windows(text.as_bytes()).unwrap(), "<b>charset</b>");
        for broken in [
            &b""[..],
            b"\0\0",
            b"<b>no header</b>",
            b"StartHTML:0000000900\r\nEndHTML:0000000100\r\n<b>",
            b"StartHTML:5\r\n<b>",
        ] {
            assert_eq!(from_windows(broken), None);
        }
    }
}
