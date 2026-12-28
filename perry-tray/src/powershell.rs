//! Scripts for PowerShell that are run with the rights of an administrator.

/// the exit code of a [`script`] that failed
pub const FAILED: u32 = 100;

/// A text for PowerShell, which ends one at any of these quotes unless there are two.
pub fn literal(text: &str) -> String {
    let mut literal = "'".to_owned();
    for c in text.chars() {
        literal.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            literal.push(c);
        }
    }
    literal + "'"
}

/// Modules are only taken from where Windows has its own, as the user can have others.
pub fn script(commands: &[&str]) -> String {
    let commands = commands.join("; ");
    format!(
        "$ErrorActionPreference = 'Stop'; $env:PSModulePath = \"$PSHOME\\Modules\"; \
         try {{ {commands}; exit 0 }} catch {{ exit {FAILED} }}"
    )
}

/// For `powershell.exe`. The script is a part of what is allowed, and not in a file, which
/// another program could change while the question is open.
pub fn arguments(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "-NoProfile -NonInteractive -EncodedCommand {}",
        base64(&bytes)
    )
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let all = (0..3).fold(0_usize, |all, i| {
            all << 8 | usize::from(part.get(i).copied().unwrap_or(0))
        });
        for i in 0..4 {
            text.push(match i <= part.len() {
                true => DIGITS[all >> (18 - 6 * i) & 63].into(),
                false => '=',
            });
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_stays_a_text() {
        assert_eq!(literal(r"C:\A b"), r"'C:\A b'");
        assert_eq!(literal("O'N; exit"), "'O''N; exit'");
        assert_eq!(literal("O\u{2019}N"), "'O\u{2019}\u{2019}N'");
    }

    #[test]
    fn powershell_can_read_the_script() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (&[0xff, 0xef, 0xbe], "/+++"),
        ] {
            assert_eq!(base64(bytes), text);
        }
        assert!(arguments("exit").ends_with(" ZQB4AGkAdAA="));
    }
}
