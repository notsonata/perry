//! Perry's virtual microphone (`perry-microphone`) as something that is installed for the whole
//! Mac: whether it is there, and installing or removing it, which macOS asks an administrator
//! about.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use objc2::{rc::Retained, runtime::AnyObject};
use objc2_foundation::{NSDictionary, NSString, NSURL};
use perry_tray::{control::Driver, paths};

use crate::media;

/// `scripts/macos/build-app.sh` puts it into the resources of the app.
const BUNDLE: &str = "Perry Microphone.driver";
/// where Core Audio looks for plug-ins
const FOLDER: &str = "/Library/Audio/Plug-Ins/HAL";

/// what is done as root
const SCRIPT: &str = include_str!("virtual_microphone.sh");
/// Asks for an administrator, and runs the script. Everything comes as an argument, and is quoted
/// here, so that no path is ever part of a program.
const ASK: &str = r#"on run {program, action, bundle, folder, reason}
    set all to "/bin/sh -c " & quoted form of program & " perry " & quoted form of action
    set all to all & " " & quoted form of bundle & " " & quoted form of folder
    do shell script all with prompt reason with administrator privileges
end run"#;

/// how long the sound system may take to come back with the new microphone, or without the old one
const LOADING: Duration = Duration::from_secs(20);
/// how often to look
const LOOK: Duration = Duration::from_millis(300);

/// Quick, and needs no special rights.
pub fn state() -> Driver {
    let shipped = shipped().and_then(|bundle| version(&bundle));
    compare(
        version(&Path::new(FOLDER).join(BUNDLE)).as_deref(),
        shipped.as_deref(),
    )
}

/// what can be done, with the version that is installed and the one in the app
fn compare(installed: Option<&str>, shipped: Option<&str>) -> Driver {
    match (installed, shipped) {
        // as when it was built with cargo only
        (_, None) => Driver::Unavailable,
        (None, Some(_)) => Driver::Missing,
        (installed, shipped) if installed == shipped => Driver::Installed,
        _ => Driver::Outdated,
    }
}

/// the one in this app
fn shipped() -> Option<PathBuf> {
    let app = paths::app_bundle(&std::env::current_exe().ok()?)?;
    Some(app.join("Contents/Resources").join(BUNDLE))
}

/// Of the bundle, if there is one. A damaged one has none that is right.
fn version(bundle: &Path) -> Option<String> {
    if !bundle.exists() {
        return None;
    }
    let file = bundle.join("Contents/Info.plist");
    let url = NSURL::from_file_path(file)?;
    // SAFETY: what is in it is only used after looking what it is
    #[allow(deprecated)]
    let info: Option<Retained<NSDictionary<NSString, AnyObject>>> =
        unsafe { NSDictionary::dictionaryWithContentsOfURL(&url) };
    let version = info
        .and_then(|info| info.objectForKey(&NSString::from_str("CFBundleVersion")))
        .and_then(|version| version.downcast::<NSString>().ok());
    Some(version.map_or_else(String::new, |version| version.to_string()))
}

/// Install or remove it. Blocks until the sound system has it, or has it no more: call it from a
/// thread of its own.
pub fn change(install: bool) -> Result<(), String> {
    let failed = |why: &str| failed(install, why);
    let bundle = shipped().unwrap_or_default();
    let wanted = version(&bundle);
    if install && wanted.is_none() {
        return Err(failed("it is not in this app"));
    }
    let chosen = media::chosen();
    let ran = command(install, SCRIPT, &bundle, Path::new(FOLDER))
        .output()
        .map_err(|e| failed(&e.to_string()))?;
    let said = String::from_utf8_lossy(&ran.stderr);
    log::info!(
        "installing the virtual microphone ({install}): {}, {}",
        ran.status,
        said.trim()
    );
    match outcome(ran.status.success(), &said) {
        Outcome::Done => {}
        Outcome::Declined => return Ok(()),
        Outcome::Failed(why) => return Err(failed(&why)),
    }
    let wanted = wanted.filter(|_| install);
    if is_soon(LOADING, move || media::version_that_runs() == wanted) {
        if let Some(chosen) = chosen.filter(|_| install) {
            // macOS may take a moment to choose
            thread::sleep(Duration::from_secs(1));
            if let Err(e) = media::choose_again(&chosen) {
                log::warn!("cannot choose the microphone from before again: {e}");
            }
        }
        Ok(())
    } else if install {
        Err(failed("macOS did not load it"))
    } else {
        Err(failed("restart this Mac to finish"))
    }
}

fn failed(install: bool, why: &str) -> String {
    let what = if install { "installed" } else { "removed" };
    format!("the virtual microphone could not be {what}: {why}")
}

fn command(install: bool, script: &str, bundle: &Path, folder: &Path) -> Command {
    let (action, reason) = match install {
        true => ("install", "Perry wants to install its virtual microphone."),
        false => ("remove", "Perry wants to remove its virtual microphone."),
    };
    let mut command = Command::new("/usr/bin/osascript");
    command
        .args(["-e", ASK, script, action])
        .args([bundle, folder])
        .arg(format!("{reason} All sound stops for a moment."));
    command
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    /// the user did not allow it, which is a decision and no error
    Declined,
    Failed(String),
}

/// `said`: the errors of `osascript`, which end with a number in brackets: what the script exited
/// with, or a negative one of the system.
fn outcome(is_success: bool, said: &str) -> Outcome {
    if is_success {
        return Outcome::Done;
    }
    let said = said.trim();
    let number = said
        .strip_suffix(')')
        .and_then(|said| said.rsplit_once('('));
    Outcome::Failed(match number.and_then(|(_, n)| n.parse::<i32>().ok()) {
        Some(-128) => return Outcome::Declined,
        Some(11) => "the one in this app is damaged".to_owned(),
        Some(12) => "it could not be moved into place".to_owned(),
        Some(13) => "restart this Mac to finish".to_owned(),
        Some(number) => format!("error {number}"),
        None => "macOS could not ask for permission".to_owned(),
    })
}

/// Looks on another thread, as Core Audio may not answer at all if something is wrong.
fn is_soon(at_most: Duration, mut is_so: impl FnMut() -> bool + Send + 'static) -> bool {
    let (say, happened) = mpsc::channel();
    let end = Instant::now() + at_most;
    thread::spawn(move || {
        while Instant::now() < end {
            if is_so() {
                let _ = say.send(());
                return;
            }
            thread::sleep(LOOK);
        }
    });
    happened.recv_timeout(at_most).is_ok()
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        process::Output,
    };

    use super::*;

    #[test]
    fn another_version_has_to_be_replaced() {
        assert_eq!(compare(None, None), Driver::Unavailable);
        assert_eq!(compare(Some("1"), None), Driver::Unavailable);
        assert_eq!(compare(None, Some("1")), Driver::Missing);
        assert_eq!(compare(Some("1"), Some("2")), Driver::Outdated);
        assert_eq!(compare(Some("3"), Some("2")), Driver::Outdated);
        assert_eq!(compare(Some(""), Some("2")), Driver::Outdated);
        assert_eq!(compare(Some("2"), Some("2")), Driver::Installed);
    }

    #[test]
    fn a_no_is_not_an_error() {
        assert_eq!(outcome(true, ""), Outcome::Done);
        let no = "0:259: execution error: User canceled. (-128)\n";
        assert_eq!(outcome(false, no), Outcome::Declined);
        for said in [
            "0:259: execution error: The command exited with a non-zero status. (11)",
            "0:259: execution error: mv: no (really) (12)",
            "execution error: killall: no process (13)",
            "execution error: The password was incorrect. (-60007)",
            "something else",
            "",
        ] {
            let Outcome::Failed(why) = outcome(false, said) else {
                panic!("{said}");
            };
            let text = failed(true, &why);
            assert!(text.len() <= 90, "the menu cuts longer errors: {text}");
            println!("{text}");
        }
        let restart = Outcome::Failed("restart this Mac to finish".to_owned());
        assert_eq!(outcome(false, "x (13)"), restart);
    }

    #[test]
    fn waiting_has_an_end() {
        let start = Instant::now();
        let mut looked = 0;
        assert!(is_soon(Duration::from_secs(10), move || {
            looked += 1;
            looked == 2
        }));
        let hangs = || {
            thread::sleep(Duration::from_secs(5));
            true
        };
        assert!(!is_soon(Duration::from_millis(100), hangs));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// The question itself is left out, so nobody is asked. What `osascript` would run as root is
    /// shown instead.
    #[test]
    fn paths_are_never_part_of_the_program() {
        let asks = " with prompt reason with administrator privileges";
        assert!(ASK.contains(asks));
        let shows = ASK.replace(asks, "");
        let bundle = Path::new("/tmp/a 'b' \"c\" $(id) `id` \\ ;é.driver");
        let folder = Path::new("/tmp/x'; echo no; '");
        let script = "printf '%s|' \"$0\" \"$@\"\n# it's \"quoted\"";
        let asked = command(true, script, bundle, folder);
        let mut shown = Command::new(asked.get_program());
        shown.args(asked.get_args().map(|argument| match argument {
            argument if argument == ASK => shows.as_ref(),
            argument => argument,
        }));
        let output = shown.output().unwrap();
        let expected = format!("perry|install|{}|{}|", bundle.display(), folder.display());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), expected);
    }

    /// a folder of plug-ins, and an app with one to install
    struct Mac(tempfile::TempDir);

    impl Mac {
        fn new() -> Self {
            let mac = Self(tempfile::tempdir().unwrap());
            mac.ship("1");
            mac
        }

        fn shipped(&self) -> PathBuf {
            self.0.path().join("it's an app.app").join(BUNDLE)
        }

        fn folder(&self) -> PathBuf {
            self.0.path().join("Plug-Ins/H A L")
        }

        fn installed(&self) -> PathBuf {
            self.folder().join(BUNDLE)
        }

        fn ship(&self, version: &str) {
            let bundle = self.shipped();
            let _ = fs::remove_dir_all(&bundle);
            fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
            let program = bundle.join("Contents/MacOS/PerryMicrophone");
            fs::copy("/usr/bin/true", &program).unwrap();
            let info = include_str!("../../../perry-microphone/Info.plist.in");
            let info = info.replace("@VERSION@", version);
            fs::write(bundle.join("Contents/Info.plist"), info).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o777)).unwrap();
            let mut sign = Command::new("/usr/bin/codesign");
            sign.args(["--force", "--sign", "-"]).arg(&bundle);
            assert!(sign.output().unwrap().status.success());
            let mut mark = Command::new("/usr/bin/xattr");
            mark.args(["-w", "com.apple.quarantine", "0081;0;test;"]);
            assert!(mark.arg(&program).status().unwrap().success());
        }

        /// As it is, but without the two things that only root can do. They are written down.
        fn run(&self, action: &str) -> Output {
            self.run_with(action, "")
        }

        fn run_with(&self, action: &str, before: &str) -> Output {
            let log = self.0.path().join("log");
            let script = SCRIPT.replace(
                "umask 022",
                &format!(
                    "umask 022\n\
                     chown() {{ printf 'chown %s\\n' \"$1 $2\" >>'{0}'; }}\n\
                     killall() {{ echo \"killall $*\" >>'{0}'; }}\n{before}",
                    log.display()
                ),
            );
            assert_ne!(script, SCRIPT);
            let mut command = Command::new("/bin/sh");
            command.args(["-c", &script, "perry", action]);
            command.args([self.shipped(), self.folder()]);
            command.output().unwrap()
        }

        fn log(&self) -> String {
            let file = self.0.path().join("log");
            let log = fs::read_to_string(&file).unwrap_or_default();
            let _ = fs::remove_file(file);
            log
        }

        fn files(&self) -> Vec<String> {
            let files = fs::read_dir(self.folder()).unwrap();
            files
                .map(|file| file.unwrap().file_name().into_string().unwrap())
                .collect()
        }
    }

    #[test]
    fn it_is_installed_replaced_and_removed() {
        let mac = Mac::new();
        assert_eq!(version(&mac.installed()), None);
        let ran = mac.run("install");
        assert!(ran.status.success(), "{ran:?}");
        assert_eq!(version(&mac.installed()).as_deref(), Some("1"));
        assert_eq!(mac.files(), [BUNDLE], "nothing else is left");
        let log = mac.log();
        assert!(log.starts_with("chown -R root:wheel\n"), "{log}");
        assert!(log.ends_with("killall coreaudiod\n"), "{log}");
        let program = mac.installed().join("Contents/MacOS/PerryMicrophone");
        let there = fs::metadata(&program).unwrap();
        assert_eq!(there.mode() & 0o7777, 0o755);
        assert_eq!(
            fs::metadata(mac.installed()).unwrap().mode() & 0o7777,
            0o755
        );
        let marks = Command::new("/usr/bin/xattr").arg(&program).output();
        let marks = String::from_utf8(marks.unwrap().stdout).unwrap();
        assert!(!marks.contains("quarantine"), "{marks}");

        // another version: another file, and the old one was not written to
        let old = fs::File::open(&program).unwrap();
        let before = old.metadata().unwrap();
        mac.ship("2");
        assert!(mac.run("install").status.success());
        assert_eq!(version(&mac.installed()).as_deref(), Some("2"));
        assert_ne!(fs::metadata(&program).unwrap().ino(), there.ino());
        assert_eq!(old.metadata().unwrap().mtime_nsec(), before.mtime_nsec());
        assert_eq!(mac.files(), [BUNDLE]);

        mac.log();
        assert!(mac.run("remove").status.success());
        assert!(mac.files().is_empty());
        assert_eq!(mac.log(), "killall coreaudiod\n");
        // when it is not there any more
        assert!(mac.run("remove").status.success());
    }

    #[test]
    fn nothing_outside_is_touched_through_a_link() {
        let mac = Mac::new();
        let outside = mac.0.path().join("outside");
        fs::write(&outside, "x").unwrap();
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", "com.apple.quarantine", "0081;0;test;"]);
        assert!(mark.arg(&outside).status().unwrap().success());
        let link = mac.shipped().join("Contents/link");
        std::os::unix::fs::symlink(&outside, link).unwrap();
        mac.run("install");
        assert!(mac.log().contains("chown"), "it has come past that");
        let marks = Command::new("/usr/bin/xattr").arg(&outside).output();
        let marks = String::from_utf8(marks.unwrap().stdout).unwrap();
        assert!(marks.contains("quarantine"), "it is still there");
    }

    #[test]
    fn a_damaged_one_does_not_replace_what_is_there() {
        let mac = Mac::new();
        assert!(mac.run("install").status.success());
        mac.log();
        mac.ship("2");
        let info = mac.shipped().join("Contents/Info.plist");
        let changed = fs::read_to_string(&info).unwrap().replace(">2<", ">3<");
        fs::write(info, changed).unwrap();
        assert_eq!(mac.run("install").status.code(), Some(11));
        assert_eq!(version(&mac.installed()).as_deref(), Some("1"));
        assert_eq!(mac.files(), [BUNDLE]);
        assert!(!mac.log().contains("killall"), "the sound goes on");
    }

    #[test]
    fn the_old_one_comes_back_if_the_new_one_cannot_be_moved() {
        let mac = Mac::new();
        assert!(mac.run("install").status.success());
        mac.ship("2");
        let fails = "mv() { case \"$1\" in */new) return 1 ;; esac; command mv \"$@\"; }\n";
        assert_eq!(mac.run_with("install", fails).status.code(), Some(12));
        assert_eq!(version(&mac.installed()).as_deref(), Some("1"));
        let fails = "killall() { return 1; }\n";
        assert_eq!(mac.run_with("install", fails).status.code(), Some(13));
        assert_eq!(version(&mac.installed()).as_deref(), Some("2"));
        assert_eq!(mac.files(), [BUNDLE]);
    }

    /// Core Audio is asked, but nothing is changed.
    #[test]
    #[ignore = "asks the sound system of this Mac"]
    fn what_is_installed_here_can_be_told() {
        println!("{:?}, runs: {:?}", state(), media::version_that_runs());
    }
}
