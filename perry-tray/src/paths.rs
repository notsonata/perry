//! File locations. `env` is injected so that every platform's logic is testable.

use std::path::{Path, PathBuf};

/// overrides the location of the daemon binary, for development
pub const DAEMON_BIN_ENV: &str = "PERRY_LAN_MOUSE_BIN";

/// The daemon's default config file. Mirrors `default_path` in the root crate's
/// `src/config.rs`, including that `HOME` must be set even if
/// `XDG_CONFIG_HOME` is.
pub fn config_file(windows: bool, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let path = if windows {
        let fallback = format!("{}/.config", env("USERPROFILE")?);
        let app_data = env("LOCALAPPDATA").unwrap_or(fallback);
        format!("{app_data}\\lan-mouse\\config.toml")
    } else {
        let fallback = format!("{}/.config", env("HOME")?);
        let config_home = env("XDG_CONFIG_HOME").unwrap_or(fallback);
        format!("{config_home}/lan-mouse/config.toml")
    };
    Some(PathBuf::from(path))
}

/// Where the tray and the daemon it spawns write their logs:
/// `~/Library/Logs/Perry` or `%LOCALAPPDATA%\Perry\logs`.
pub fn log_dir(windows: bool, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let path = if windows {
        format!("{}\\Perry\\logs", local_app_data(env)?)
    } else {
        format!("{}/Library/Logs/Perry", env("HOME")?)
    };
    Some(PathBuf::from(path))
}

/// the macOS single-instance lock:
/// `~/Library/Application Support/Perry/perry.lock`
pub fn lock_file(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    Some(PathBuf::from(format!(
        "{}/Library/Application Support/Perry/perry.lock",
        env("HOME")?
    )))
}

/// the macOS record of the daemon Perry launched:
/// `~/Library/Application Support/Perry/daemon.record`
pub fn daemon_record(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    Some(PathBuf::from(format!(
        "{}/Library/Application Support/Perry/daemon.record",
        env("HOME")?
    )))
}

/// what the app itself remembers ([`crate::settings`]):
/// `~/Library/Application Support/Perry/settings.json` or
/// `%LOCALAPPDATA%\Perry\settings.json`
pub fn settings_file(windows: bool, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let path = if windows {
        format!("{}\\Perry\\settings.json", local_app_data(env)?)
    } else {
        format!(
            "{}/Library/Application Support/Perry/settings.json",
            env("HOME")?
        )
    };
    Some(PathBuf::from(path))
}

/// Copies of files that were dragged here into apps that only take files on the disk:
/// `~/Library/Application Support/Perry/Dropped files` or `%LOCALAPPDATA%\Perry\Dropped files`
pub fn dropped_files(windows: bool, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    next_to_settings("Dropped files", windows, env)
}

/// Copies of files that were copied on another device, for pasting them here: `Copied files`,
/// in the same folder
pub fn copied_files(windows: bool, env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    next_to_settings("Copied files", windows, env)
}

/// Which virtual microphone is plugged in, for cleaning up after a crash:
/// `%LOCALAPPDATA%\Perry\virtual-microphone`
pub fn plugged_in(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    next_to_settings("virtual-microphone", true, env)
}

fn next_to_settings(
    name: &str,
    windows: bool,
    env: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let settings = settings_file(windows, env)?;
    let folder = settings.to_str()?.strip_suffix("settings.json")?;
    Some(PathBuf::from(format!("{folder}{name}")))
}

fn local_app_data(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    env("LOCALAPPDATA").or_else(|| env("USERPROFILE").map(|p| format!("{p}\\AppData\\Local")))
}

/// the `<name>.app` that `current_exe` is inside of (`Contents/MacOS/`), if any
pub fn app_bundle(current_exe: &Path) -> Option<PathBuf> {
    let named = |dir: &&Path, name: &str| dir.file_name().is_some_and(|n| n == name);
    let macos = current_exe.parent().filter(|d| named(d, "MacOS"))?;
    let contents = macos.parent().filter(|d| named(d, "Contents"))?;
    let bundle = contents
        .parent()
        .filter(|d| d.extension().is_some_and(|e| e == "app"))?;
    Some(bundle.to_owned())
}

/// `PERRY_LAN_MOUSE_BIN`, else `lan-mouse` next to the tray executable
pub fn daemon_binary(current_exe: &Path, env: impl Fn(&str) -> Option<String>) -> PathBuf {
    match env(DAEMON_BIN_ENV).filter(|p| !p.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => current_exe.with_file_name(format!("lan-mouse{}", std::env::consts::EXE_SUFFIX)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            vars.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    fn path(p: &str) -> Option<PathBuf> {
        Some(PathBuf::from(p))
    }

    #[test]
    fn unix_config_file() {
        assert_eq!(
            config_file(false, env(&[("HOME", "/Users/me")])),
            path("/Users/me/.config/lan-mouse/config.toml")
        );
        assert_eq!(
            config_file(
                false,
                env(&[("HOME", "/Users/me"), ("XDG_CONFIG_HOME", "/tmp/xdg")])
            ),
            path("/tmp/xdg/lan-mouse/config.toml")
        );
        assert_eq!(
            config_file(false, env(&[("XDG_CONFIG_HOME", "/tmp/xdg")])),
            None
        );
    }

    #[test]
    fn windows_config_file() {
        let vars = [
            ("USERPROFILE", "C:\\Users\\me"),
            ("LOCALAPPDATA", "C:\\Users\\me\\AppData\\Local"),
        ];
        assert_eq!(
            config_file(true, env(&vars)),
            path("C:\\Users\\me\\AppData\\Local\\lan-mouse\\config.toml")
        );
        assert_eq!(
            config_file(true, env(&vars[..1])),
            path("C:\\Users\\me/.config\\lan-mouse\\config.toml")
        );
    }

    #[test]
    fn log_dirs() {
        assert_eq!(
            log_dir(false, env(&[("HOME", "/Users/me")])),
            path("/Users/me/Library/Logs/Perry")
        );
        assert_eq!(
            log_dir(true, env(&[("LOCALAPPDATA", "C:\\L")])),
            path("C:\\L\\Perry\\logs")
        );
        assert_eq!(log_dir(false, env(&[])), None);
    }

    #[test]
    fn lock_file_is_in_application_support() {
        assert_eq!(
            lock_file(env(&[("HOME", "/Users/me")])),
            path("/Users/me/Library/Application Support/Perry/perry.lock")
        );
        assert_eq!(lock_file(env(&[])), None);
    }

    #[test]
    fn daemon_record_is_next_to_the_lock() {
        assert_eq!(
            daemon_record(env(&[("HOME", "/Users/me")])),
            path("/Users/me/Library/Application Support/Perry/daemon.record")
        );
        assert_eq!(daemon_record(env(&[])), None);
    }

    #[test]
    fn settings_files() {
        assert_eq!(
            settings_file(false, env(&[("HOME", "/Users/me")])),
            path("/Users/me/Library/Application Support/Perry/settings.json")
        );
        assert_eq!(
            settings_file(true, env(&[("LOCALAPPDATA", "C:\\L")])),
            path("C:\\L\\Perry\\settings.json")
        );
        assert_eq!(
            settings_file(true, env(&[("USERPROFILE", "C:\\me")])),
            path("C:\\me\\AppData\\Local\\Perry\\settings.json")
        );
        assert_eq!(settings_file(false, env(&[])), None);
    }

    #[test]
    fn app_bundle_needs_the_bundle_layout() {
        let bundle = |exe: &str| app_bundle(Path::new(exe));
        assert_eq!(
            bundle("/Applications/Perry.app/Contents/MacOS/perry"),
            path("/Applications/Perry.app")
        );
        for exe in [
            "/repo/target/debug/perry",
            "/Applications/Perry.app/Resources/MacOS/perry",
            "/Applications/Perry/Contents/MacOS/perry",
            "/Applications/Perry.app/Contents/perry",
            "perry",
        ] {
            assert_eq!(bundle(exe), None, "{exe}");
        }
    }

    #[test]
    fn daemon_binary_is_a_sibling_unless_overridden() {
        let exe = Path::new("/app/perry");
        let sibling = PathBuf::from(format!("/app/lan-mouse{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(daemon_binary(exe, env(&[])), sibling);
        assert_eq!(daemon_binary(exe, env(&[(DAEMON_BIN_ENV, "")])), sibling);
        assert_eq!(
            daemon_binary(exe, env(&[(DAEMON_BIN_ENV, "/dev/lan-mouse")])),
            PathBuf::from("/dev/lan-mouse")
        );
    }
}
