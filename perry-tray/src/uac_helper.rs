//! "Allow input on UAC prompts": installing and removing `perry-input-helper`
//! from the tray (ADR 0002). Only decisions and texts live here, so that they
//! are tested on every platform; the Windows calls are in `windows/uac.rs`.

use std::path::{Path, PathBuf};

use crate::state::UacHelper;

/// the helper's program, shipped next to `perry.exe`
pub const HELPER_EXE: &str = "perry-input-helper.exe";

/// the helper's subcommands that the tray runs
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Install,
    Uninstall,
}

impl Command {
    /// the command line argument
    pub fn arg(self) -> &'static str {
        match self {
            Command::Install => "install",
            Command::Uninstall => "uninstall",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Command::Install => "install",
            Command::Uninstall => "removal",
        }
    }
}

/// the helper that ships next to the tray executable
pub fn beside(current_exe: &Path) -> PathBuf {
    current_exe.with_file_name(HELPER_EXE)
}

/// What the menu shows, given what the service control manager says and whether
/// the program is next to the tray. `None` hides the item: there is nothing to
/// remove and nothing to install.
pub fn visible(service: UacHelper, beside_exists: bool) -> Option<UacHelper> {
    (service.installed || beside_exists).then_some(service)
}

/// The program to run elevated: the copy that ships with the tray if it is there.
/// Installing with it also updates an installed copy, and removing with it
/// finishes at once. Otherwise the installed copy (`%ProgramFiles%\Perry\...`),
/// which can repair the service, and finishes its removal at the next restart.
pub fn choose_program(
    beside: &Path,
    installed: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    [Some(beside), installed]
        .into_iter()
        .flatten()
        .find(|path| exists(path))
        .map(Path::to_owned)
}

/// the box that has to be answered with "Yes" before anything is started
pub struct Confirmation {
    pub title: &'static str,
    pub text: String,
}

pub fn confirmation(command: Command) -> Confirmation {
    const FOOTER: &str = "Yes = continue.\nNo or Cancel = do nothing.";
    match command {
        Command::Install => Confirmation {
            title: "Allow input on UAC prompts?",
            text: format!(
                "This installs a small Windows service, so that the computer you share your \
                 mouse and keyboard with can also use UAC prompts and administrator windows on \
                 this PC.\n\n\
                 The risk: that computer, any program running under your Windows account, and \
                 other users of this PC could then click Yes on a UAC prompt and get \
                 administrator rights. Do not turn this on for a PC that is shared with people \
                 you do not trust.\n\n\
                 Windows asks for your permission next. This first time it needs this PC's own \
                 mouse; input from the other computer does not reach that prompt yet.\n\n\
                 {FOOTER}"
            ),
        },
        Command::Uninstall => Confirmation {
            title: "Stop allowing input on UAC prompts?",
            text: format!(
                "This removes the Windows service. Input from the other computer then stops \
                 working on UAC prompts and administrator windows.\n\n\
                 Windows asks for your permission next.\n\n\
                 {FOOTER}"
            ),
        },
    }
}

/// How the elevated program went, as far as Windows told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ran {
    /// it ran to its end with this exit code
    Exited(u32),
    /// it could not be started or followed: the Windows error code
    WindowsError(u32),
}

/// `ERROR_CANCELLED`: the user answered the Windows prompt with "No"
pub const ERROR_CANCELLED: u32 = 1223;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// the user said no, to our box or to Windows': nothing is shown
    Declined,
    Failed(String),
}

pub fn outcome(command: Command, ran: Ran) -> Outcome {
    let why = match ran {
        Ran::Exited(0) => return Outcome::Done,
        Ran::WindowsError(ERROR_CANCELLED) => return Outcome::Declined,
        Ran::Exited(code) => format!("exit code {code}"),
        Ran::WindowsError(code) => format!("Windows error {code}"),
    };
    // short enough for the menu
    Outcome::Failed(format!(
        "the UAC helper {} failed ({why}); see the log",
        command.noun()
    ))
}

/// For the log, after a failure: the program ran hidden, so its message was lost.
pub fn failure_hint(command: Command, program: &Path) -> String {
    // PowerShell takes the typographic ones for single quotes too; doubled, they are text
    let mut path = String::new();
    for c in program.display().to_string().chars() {
        path.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            path.push(c);
        }
    }
    format!(
        "to see why it failed, run in an administrator PowerShell: & '{path}' {}",
        command.arg()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BESIDE: &str = r"C:\Perry\perry-input-helper.exe";
    const INSTALLED: &str = r"C:\Program Files\Perry\perry-input-helper.exe";

    fn exists_only<'a>(present: &'a [&str]) -> impl Fn(&Path) -> bool + 'a {
        move |path| present.iter().any(|p| Path::new(p) == path)
    }

    fn state(installed: bool, running: bool) -> UacHelper {
        UacHelper { installed, running }
    }

    #[test]
    fn the_item_is_hidden_without_a_service_and_without_the_program() {
        assert_eq!(visible(state(false, false), false), None);
        assert_eq!(
            visible(state(false, false), true),
            Some(state(false, false))
        );
        // a service stays removable when the program is gone from the folder
        assert_eq!(visible(state(true, true), false), Some(state(true, true)));
        assert_eq!(visible(state(true, false), false), Some(state(true, false)));
    }

    #[test]
    fn the_program_is_found_next_to_the_tray() {
        assert_eq!(
            beside(Path::new("/apps/perry.exe")),
            Path::new("/apps/perry-input-helper.exe")
        );
    }

    #[test]
    fn the_copy_next_to_the_tray_is_preferred() {
        let beside = Path::new(BESIDE);
        let installed = Some(Path::new(INSTALLED));
        for (there, expected) in [
            (&[BESIDE, INSTALLED][..], Some(BESIDE)),
            (&[BESIDE], Some(BESIDE)),
            // still repairs or removes the service
            (&[INSTALLED], Some(INSTALLED)),
            (&[], None),
        ] {
            assert_eq!(
                choose_program(beside, installed, exists_only(there)).as_deref(),
                expected.map(Path::new)
            );
        }
        // the location of Program Files could not be asked
        assert_eq!(
            choose_program(beside, None, exists_only(&[INSTALLED])),
            None
        );
    }

    #[test]
    fn the_commands_are_the_helpers_subcommands() {
        assert_eq!(Command::Install.arg(), "install");
        assert_eq!(Command::Uninstall.arg(), "uninstall");
    }

    #[test]
    fn the_install_box_names_what_and_why_it_is_risky() {
        let Confirmation { title, text } = confirmation(Command::Install);
        assert!(title.contains("UAC"));
        for part in [
            "UAC prompts and administrator windows",
            "that computer",
            "any program running under your Windows account",
            "other users of this PC",
            "click Yes on a UAC prompt",
            "administrator rights",
            "do not trust",
            "Windows asks for your permission next",
            "this PC's own mouse",
            "No or Cancel = do nothing",
        ] {
            assert!(text.contains(part), "missing: {part}");
        }
    }

    #[test]
    fn the_remove_box_says_what_stops() {
        let text = confirmation(Command::Uninstall).text;
        assert!(text.contains("removes the Windows service"));
        assert!(text.contains("No or Cancel = do nothing"));
    }

    #[test]
    fn exit_code_zero_is_done() {
        for command in [Command::Install, Command::Uninstall] {
            assert_eq!(outcome(command, Ran::Exited(0)), Outcome::Done);
        }
    }

    #[test]
    fn declining_the_windows_prompt_is_not_an_error() {
        assert_eq!(
            outcome(Command::Install, Ran::WindowsError(1223)),
            Outcome::Declined
        );
        // an exit code of the same number is the helper's own
        assert!(matches!(
            outcome(Command::Install, Ran::Exited(1223)),
            Outcome::Failed(_)
        ));
    }

    #[test]
    fn a_failure_names_the_step_and_the_code() {
        for (command, ran, parts) in [
            (
                Command::Uninstall,
                Ran::Exited(1),
                ["removal", "exit code 1"],
            ),
            (
                Command::Install,
                Ran::WindowsError(u32::MAX),
                ["install", "Windows error 4294967295"],
            ),
        ] {
            let Outcome::Failed(message) = outcome(command, ran) else {
                panic!("expected a failure");
            };
            for part in parts {
                assert!(message.contains(part), "{message}");
            }
            // the menu cuts longer errors
            assert!(message.len() <= 90, "{message}");
        }
    }

    #[test]
    fn the_hint_is_a_complete_quoted_command() {
        for (program, quoted) in [
            (r"C:\O'Hara\p.exe", r"& 'C:\O''Hara\p.exe' uninstall"),
            (r"C:\O’Hara\p.exe", r"& 'C:\O’’Hara\p.exe' uninstall"),
        ] {
            let hint = failure_hint(Command::Uninstall, Path::new(program));
            assert!(hint.ends_with(quoted), "{hint}");
        }
    }
}
