//! The command line in Windows' `Run` registry key, which starts Perry at login. The
//! registry itself is in the binary's `windows::run_key`.

/// The value that starts `exe`: quoted, as Windows would otherwise cut it at a space.
pub fn command(exe: &str) -> String {
    format!("\"{exe}\"")
}

/// Whether `value` starts exactly `exe`, with or without arguments. Another copy of
/// Perry does not count.
pub fn starts(value: &str, exe: &str) -> bool {
    let value = value.trim();
    let program = match value.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or_default(),
        None => value,
    };
    // Windows paths ignore case
    !program.is_empty() && program.to_lowercase() == exe.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\Some One\AppData\Local\Programs\Perry\perry.exe";

    #[test]
    fn the_path_is_quoted() {
        assert_eq!(
            command(EXE),
            r#""C:\Users\Some One\AppData\Local\Programs\Perry\perry.exe""#
        );
        assert!(starts(&command(EXE), EXE));
    }

    #[test]
    fn only_this_program_counts() {
        assert!(starts(&command(EXE).to_uppercase(), EXE));
        assert!(starts(&format!("{} --quiet", command(EXE)), EXE));
        assert!(starts(EXE, EXE), "unquoted, as somebody may have typed it");
        for other in [
            "",
            "\"\"",
            r#""C:\Perry\perry.exe""#,
            r#""C:\Users\Some One\AppData\Local\Programs\Perry\perry.exe.old""#,
            r"C:\Users\Some",
        ] {
            assert!(!starts(other, EXE), "{other}");
        }
    }
}
