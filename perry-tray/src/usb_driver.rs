//! The driver that Perry's own virtual microphone on Windows needs: usbip-win2, which is signed,
//! open source (BSD-2-Clause), and connects USB devices that are made of software. It comes as
//! an installer, which Perry's setup downloads. Only decisions live here; the Windows calls are
//! in `windows/usb_driver.rs`.

use crate::{control::Driver, firewall, uac_helper::Ran};

/// The one whose requests are known. Each version has its own, so another one is of no use.
pub const VERSION: &str = "0.9.8.1";
/// Next to `perry.exe`. `scripts/windows/setup.ps1` puts it there, with the same hash.
/// <https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1>
pub const INSTALLER: &str = "USBip-0.9.8.1-x64.exe";
pub const SHA_256: [u8; 32] = [
    0x38, 0xca, 0xd6, 0xd4, 0x43, 0x2b, 0x52, 0xd5, 0xbb, 0x94, 0x09, 0xd9, 0xad, 0x03, 0xb7, 0x2f,
    0xdf, 0xfc, 0x4a, 0xda, 0x4c, 0xd3, 0xa4, 0x8f, 0xbe, 0xca, 0x1a, 0x27, 0x52, 0xa8, 0x51, 0x8a,
];

/// where Windows lists it, in `HKEY_LOCAL_MACHINE`
pub const APP: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{199505b0-b93d-4521-a8c7-897818e0205a}_is1";
/// Which version Perry has installed, if it was Perry. Only administrators can change it.
pub const MARK: &str = r"SOFTWARE\Perry";
pub const MARK_NAME: &str = "UsbDriver";

/// what is there
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Found<'a> {
    /// the version that is installed
    pub installed: Option<&'a str>,
    /// the one that Perry has installed
    pub by_perry: Option<&'a str>,
    /// [`INSTALLER`]
    pub installer: bool,
}

impl Found<'_> {
    fn is_perrys(&self) -> bool {
        self.installed.is_some() && self.installed == self.by_perry
    }

    /// One of another version that somebody else has installed stays as it is, as programs that
    /// need it would stop working.
    pub fn state(&self) -> Driver {
        match self.installed {
            Some(VERSION) => Driver::Installed,
            None if self.installer => Driver::Missing,
            Some(_) if self.installer && self.is_perrys() => Driver::Outdated,
            _ => Driver::Unavailable,
        }
    }

    /// Why it has to stay. `others`: whether anything but Perry uses it, if that is known
    pub fn stays(&self, others: Option<bool>) -> Result<(), String> {
        if !self.is_perrys() {
            return Err("Perry did not install the driver. Remove USBip in Settings, Apps".into());
        }
        match others {
            Some(false) => Ok(()),
            Some(true) => Err("the driver stays, as another program uses USBip as well".into()),
            None => Err("the driver stays, as it cannot be told whether others use it".into()),
        }
    }
}

/// `ERROR_CANCELLED`: the user answered the Windows prompt with "No"
const ERROR_CANCELLED: u32 = 1223;
/// exit codes of the scripts below
const FAILED: u32 = 100;
const CHANGED: u32 = 101;
/// added to the exit code of the program that they run
const ITS_OWN: u32 = 200;

/// Why it did not work. `Ok(false)` if the user did not allow it, which is a decision.
pub fn outcome(install: bool, ran: Ran) -> Result<bool, String> {
    let why = match ran {
        Ran::Exited(0) => return Ok(true),
        Ran::WindowsError(ERROR_CANCELLED) => return Ok(false),
        Ran::Exited(CHANGED) => "its installer was changed".to_owned(),
        Ran::Exited(FAILED) => "Windows refused it".to_owned(),
        Ran::Exited(code) if code > ITS_OWN => format!("its setup says {}", code - ITS_OWN),
        Ran::Exited(code) => format!("exit code {code}"),
        Ran::WindowsError(code) => format!("Windows error {code}"),
    };
    let what = if install { "installed" } else { "removed" };
    Err(format!("the microphone could not be {what}: {why}"))
}

/// A text for PowerShell, which ends one at any of these quotes unless there are two.
fn literal(text: &str) -> String {
    let mut literal = "'".to_owned();
    for c in text.chars() {
        literal.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            literal.push(c);
        }
    }
    literal + "'"
}

/// Silently, without its window and what is for developers. The runtime library of Microsoft is
/// for the program with which it installs the driver.
const INSTALL: &str = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /NOICONS /LOG /TYPE=compact \
                       /COMPONENTS=\"main,client\" /TASKS=\"vcredist\"";
const REMOVE: &str = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART";

/// What an administrator allows: install the driver, and let other devices connect to Perry.
///
/// The installer is where every program of the user could change it. So it is copied to where
/// none can, and only that copy is checked and run.
pub fn install(installer: &str, perry: &str) -> String {
    let hash: String = SHA_256.iter().map(|b| format!("{b:02X}")).collect();
    script(&[
        "$folder = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Perry'",
        "New-Item -ItemType Directory -Force $folder | Out-Null",
        &format!("$copy = Join-Path $folder '{INSTALLER}'"),
        &format!(
            "Copy-Item -LiteralPath {} -Destination $copy -Force",
            literal(installer)
        ),
        &format!(
            "try {{ if ((Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash -ne '{hash}') \
             {{ exit {CHANGED} }}; {} }} \
             finally {{ Remove-Item -LiteralPath $copy -Force -ErrorAction SilentlyContinue }}",
            run("$copy", INSTALL)
        ),
        &format!("$mark = 'HKLM:\\{MARK}'"),
        "if (-not (Test-Path $mark)) { New-Item $mark | Out-Null }",
        &format!("Set-ItemProperty $mark -Name '{MARK_NAME}' -Value '{VERSION}'"),
        &firewall::allow(&literal(perry)),
    ])
}

/// The rule of the firewall stays: other devices have use for it as well.
pub fn remove() -> String {
    script(&[
        &format!("$program = (Get-ItemProperty 'HKLM:\\{APP}').UninstallString.Trim([char]34)"),
        &run("$program", REMOVE),
        &format!("Remove-ItemProperty 'HKLM:\\{MARK}' -Name '{MARK_NAME}'"),
    ])
}

fn run(program: &str, arguments: &str) -> String {
    format!(
        "$p = Start-Process -FilePath {program} -ArgumentList '{arguments}' -Wait -PassThru; \
         if ($p.ExitCode -ne 0) {{ exit ({ITS_OWN} + $p.ExitCode) }}"
    )
}

/// Modules are only taken from where Windows has its own, as the user can have others.
fn script(commands: &[&str]) -> String {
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
    fn only_a_version_that_is_known_is_used() {
        let found = |installed, by_perry, installer| Found {
            installed,
            by_perry,
            installer,
        };
        for (found, state) in [
            (found(None, None, false), Driver::Unavailable),
            (found(None, None, true), Driver::Missing),
            // removed in Settings
            (found(None, Some(VERSION), true), Driver::Missing),
            // whoever did it
            (found(Some(VERSION), None, false), Driver::Installed),
            (found(Some(VERSION), Some(VERSION), true), Driver::Installed),
            // an old one of Perry
            (
                found(Some("0.9.7.0"), Some("0.9.7.0"), true),
                Driver::Outdated,
            ),
            (
                found(Some("0.9.7.0"), Some("0.9.7.0"), false),
                Driver::Unavailable,
            ),
            // that of somebody else, older or newer
            (found(Some("0.9.7.0"), None, true), Driver::Unavailable),
            (
                found(Some("0.9.9.0"), Some(VERSION), true),
                Driver::Unavailable,
            ),
        ] {
            assert_eq!(found.state(), state, "{found:?}");
        }
    }

    #[test]
    fn it_is_removed_only_if_nobody_else_needs_it() {
        let ours = Found {
            installed: Some(VERSION),
            by_perry: Some(VERSION),
            installer: true,
        };
        assert_eq!(ours.stays(Some(false)), Ok(()));
        let theirs = Found {
            by_perry: None,
            ..ours
        };
        let updated = Found {
            installed: Some("0.9.9.0"),
            ..ours
        };
        for why in [
            ours.stays(Some(true)),
            ours.stays(None),
            theirs.stays(Some(false)),
            updated.stays(Some(false)),
            Found::default().stays(Some(false)),
        ] {
            assert!(why.unwrap_err().len() <= 90, "the menu cuts longer errors");
        }
    }

    #[test]
    fn a_no_is_not_an_error() {
        assert_eq!(outcome(true, Ran::Exited(0)), Ok(true));
        assert_eq!(outcome(true, Ran::WindowsError(1223)), Ok(false));
        for (code, why) in [
            (100, "refused"),
            (101, "changed"),
            (201, "its setup says 1"),
            (1, "exit code 1"),
        ] {
            let failed = outcome(true, Ran::Exited(code)).unwrap_err();
            assert!(
                failed.contains("installed: ") && failed.contains(why),
                "{failed}"
            );
            assert!(failed.len() <= 90, "{failed}");
        }
        let failed = outcome(false, Ran::WindowsError(5)).unwrap_err();
        assert!(failed.contains("removed: Windows error 5"), "{failed}");
    }

    #[test]
    fn a_path_stays_a_text() {
        assert_eq!(literal(r"C:\A b"), r"'C:\A b'");
        assert_eq!(literal("O'N; exit"), "'O''N; exit'");
        assert_eq!(literal("O\u{2019}N"), "'O\u{2019}\u{2019}N'");
    }

    #[test]
    fn the_copy_is_checked_before_it_runs() {
        let script = install(r"C:\P\USBip.exe", r"C:\P\perry.exe");
        println!("{script}");
        let at = |text: &str| script.find(text).unwrap_or_else(|| panic!("{text}"));
        assert!(at("Copy-Item") < at("Get-FileHash"));
        assert!(
            at("38CAD6D4432B52D5BB9409D9AD03B72FDFFC4ADA4CD3A48FBECA1A2752A8518A")
                < at("Start-Process -FilePath $copy")
        );
        assert!(at("Start-Process") < at("Set-ItemProperty $mark"));
        assert!(at("Set-ItemProperty") < at("New-NetFirewallRule"));
        assert!(script.contains(r"-Program 'C:\P\perry.exe'"));
        assert!(script.contains("-RemoteAddress LocalSubnet"));
        // what is where others can change it is only read
        assert_eq!(script.matches(r"C:\P\USBip.exe").count(), 1);
        println!("{}", remove());
        // all that Windows takes
        assert!(arguments(&script).len() < 32_000);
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
