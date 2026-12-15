//! `install` and `uninstall`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use perry_input_helper::win::{Context, Failure, Result, wide};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Services::{
    SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS,
};
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::PCWSTR;

use super::scm::{Manager, Service};
use super::{current_exe, failure, is_elevated, status};

const EXE_NAME: &str = "perry-input-helper.exe";
/// How long a file may stay in use after the service has stopped.
const FILE_TIMEOUT: Duration = Duration::from_secs(10);

/// The installed files.
struct Files {
    dir: PathBuf,
    exe: PathBuf,
    /// the new program before it takes its place
    new: PathBuf,
    /// the previous program until the new one runs
    old: PathBuf,
    /// a program that uninstalled itself, until the next restart
    removed: PathBuf,
}

impl Files {
    fn locate() -> Result<Self> {
        let dir = program_files()?.join("Perry");
        let with = |suffix: &str| dir.join(format!("{EXE_NAME}{suffix}"));
        Ok(Self {
            exe: with(""),
            new: with(".new"),
            old: with(".old"),
            removed: with(".removed"),
            dir,
        })
    }
}

/// Asked from Windows, because the environment can be changed by the user.
fn program_files() -> Result<PathBuf> {
    // SAFETY: the returned string is NUL-terminated, copied, and freed once.
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)
            .api("SHGetKnownFolderPath")?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0.cast_const().cast()));
        text.map(PathBuf::from)
            .api("reading the path of Program Files")
    }
}

/// What `install` has changed so far.
#[derive(Default)]
struct Progress {
    /// the service that was there before
    existing: Option<Service>,
    created: Option<Service>,
    /// the new program is in place
    placed: bool,
    /// the previous program was set aside
    set_aside: bool,
}

pub fn install() -> Result<()> {
    let source = current_exe()?;
    require_elevation(&source, "install")?;
    println!(
        "Installs a Windows service that passes input from your paired Mac to UAC prompts and \
         administrator windows."
    );
    println!(
        "Security: the paired Mac, and any program that can control Perry or runs under your \
         Windows account, can use it to answer UAC prompts and so get administrator rights."
    );
    let files = Files::locate()?;
    let mut progress = Progress::default();
    let unchecked = match try_install(&source, &files, &mut progress) {
        Ok(unchecked) => unchecked,
        Err(e) => return failure(format!("{e}\n{}", undo(&files, progress))),
    };
    let _ = fs::remove_file(&files.old);
    match unchecked {
        None => println!("Installed and running: {}", files.exe.display()),
        Some(why) => println!(
            "Installed: {}\nThe service runs, but the helper could not be checked: {why}. Quit \
             Perry, then run `status` at the PC as the signed-in user.",
            files.exe.display()
        ),
    }
    Ok(())
}

/// Returns the reason if the agent could not be checked.
fn try_install(
    source: &Path,
    files: &Files,
    progress: &mut Progress,
) -> Result<Option<&'static str>> {
    let manager = Manager::open(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    progress.existing = manager.service(SERVICE_ALL_ACCESS)?;
    if let Some(service) = &progress.existing {
        service.stop_and_wait()?;
    }
    if !same_file(source, &files.exe) {
        place(source, files, progress)?;
    }
    if let Some(service) = &progress.existing {
        service.reconfigure(&files.exe)?;
    } else {
        progress.created = Some(manager.create(&files.exe)?);
    }
    for service in progress.existing.iter().chain(&progress.created) {
        service.set_details()?;
        service.start_and_wait()?;
    }
    status::wait_for_agent()
}

fn place(source: &Path, files: &Files, progress: &mut Progress) -> Result<()> {
    fs::create_dir_all(&files.dir).api("creating the program folder")?;
    fs::copy(source, &files.new).api("copying the program")?;
    wait_until_unused(&files.exe)?;
    if files.exe.exists() {
        remove_if_there(&files.old)?;
        fs::rename(&files.exe, &files.old).api("setting the previous program aside")?;
        progress.set_aside = true;
    }
    fs::rename(&files.new, &files.exe).api("putting the program in place")?;
    progress.placed = true;
    Ok(())
}

/// Return to the state before `install` as far as possible and describe the result.
fn undo(files: &Files, progress: Progress) -> String {
    let mut left = vec![];
    let mut attempt = |what: &str, result: Result<()>| {
        if let Err(Failure(e)) = result {
            left.push(format!("{what}: {e}"));
        }
    };
    if let Some(service) = &progress.created {
        attempt(
            "the service PerryInputHelper is still registered",
            service.stop_and_wait().and_then(|()| service.delete()),
        );
    } else if let Some(service) = &progress.existing {
        attempt("the service is still running", service.stop_and_wait());
    }
    let exe = files.exe.display();
    let restored = (|| {
        remove_if_there(&files.new)?;
        if progress.placed {
            wait_until_unused(&files.exe)?;
            remove_if_there(&files.exe)?;
        }
        if progress.set_aside {
            fs::rename(&files.old, &files.exe).api("restoring the previous program")?;
        }
        Ok(())
    })();
    attempt(&format!("check the files next to {exe}"), restored);
    if let Some(service) = &progress.existing {
        attempt(
            "the previous service is installed but not running",
            service.start_and_wait(),
        );
    } else {
        // only goes if it is empty
        let _ = fs::remove_dir(&files.dir);
    }
    match (left.is_empty(), progress.existing.is_some()) {
        (true, true) => "The previous version was restored and is running.".into(),
        (true, false) => "Nothing was installed.".into(),
        (false, _) => format!("Not everything could be undone:\n  {}", left.join("\n  ")),
    }
}

pub fn uninstall() -> Result<()> {
    let this = current_exe()?;
    require_elevation(&this, "uninstall")?;
    let files = Files::locate()?;
    let manager = Manager::open(SC_MANAGER_CONNECT)?;
    match manager.service(SERVICE_ALL_ACCESS)? {
        Some(service) => {
            service.stop_and_wait()?;
            service.delete()?;
            println!("Service removed.");
        }
        None => println!("The service is not installed."),
    }
    remove_if_there(&files.new)?;
    remove_if_there(&files.old)?;
    // a problem with this one must not keep the rest from being removed
    let leftover = remove_leftover(&files.removed);
    if same_file(&this, &files.exe) {
        // a running program cannot be deleted, but renamed: the name is free for a new
        // installation before the restart
        fs::rename(&files.exe, &files.removed).api("renaming the program")?;
        delete_at_restart(&files.removed)?;
        delete_at_restart(&files.dir)?;
        println!(
            "This program is still in use; Windows deletes {} at the next restart.",
            files.removed.display()
        );
        return leftover;
    }
    wait_until_unused(&files.exe)?;
    remove_if_there(&files.exe)?;
    match fs::remove_dir(&files.dir) {
        Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => println!(
            "Program removed; {} contains other files and was kept.",
            files.dir.display()
        ),
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(e).api("removing the program folder");
        }
        _ => println!("No files left."),
    }
    leftover
}

/// The program of an earlier uninstall, which may still be running.
fn remove_leftover(path: &Path) -> Result<()> {
    if remove_if_there(path).is_err() {
        delete_at_restart(path)?;
        println!("Windows deletes {} at the next restart.", path.display());
    }
    Ok(())
}

fn delete_at_restart(path: &Path) -> Result<()> {
    let path = wide(path);
    // SAFETY: the path is NUL-terminated; a null target means delete.
    unsafe {
        MoveFileExW(
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    }
    .api("MoveFileExW")
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).api(&format!("deleting {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Wait until no process runs the program: Windows does not open a running program for
/// writing. That covers the service and any agent, also one whose service crashed.
fn wait_until_unused(exe: &Path) -> Result<()> {
    let deadline = Instant::now() + FILE_TIMEOUT;
    loop {
        match fs::OpenOptions::new().write(true).open(exe) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) if Instant::now() >= deadline => {
                return Err(e).api(&format!("waiting until {} is unused", exe.display()));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn require_elevation(exe: &Path, command: &str) -> Result<()> {
    if is_elevated()? {
        return Ok(());
    }
    failure(format!(
        "`{command}` needs administrator rights. Run this in PowerShell:\n\n  {}\n",
        elevated_command(&exe.display().to_string(), command)
    ))
}

/// A PowerShell command that runs `exe command` in an elevated window that stays open.
fn elevated_command(exe: &str, command: &str) -> String {
    // quoted once for the inner command and once more for the argument that carries it
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let inner = format!("& {} {command}", quote(exe));
    format!(
        "Start-Process powershell -Verb RunAs -ArgumentList '-NoExit','-Command',{}",
        quote(&inner)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_elevated_command_is_quoted_twice() {
        assert_eq!(
            elevated_command(r"C:\a b\x.exe", "install"),
            "Start-Process powershell -Verb RunAs -ArgumentList '-NoExit','-Command',\
             '& ''C:\\a b\\x.exe'' install'"
        );
    }
}
