//! the form in which texts are compared and sent

/// LF line endings, and no NUL, which would end the text in the Windows clipboard
pub(crate) fn normalize(text: &str) -> String {
    let mut text = text.replace("\r\n", "\n");
    text.retain(|c| c != '\0');
    text
}

/// the line endings Windows programs expect
#[cfg(any(windows, test))]
pub(crate) fn with_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings_survive_the_round_trip() {
        for text in ["", "a", "a\nb\n", "\n\n", "a\rb\n", "ä\n😀"] {
            assert_eq!(normalize(&with_crlf(text)), text);
        }
        assert_eq!(with_crlf("a\r\nb\nc"), "a\r\nb\r\nc");
        assert_eq!(normalize("a\r\nb\0c"), "a\nbc");
    }
}
