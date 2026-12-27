//! `regsvr32 perry_camera.dll`, elevated: copies the library to where the services of Windows
//! can read it but only administrators can change it, and registers the class.

use std::{
    ffi::{OsStr, OsString, c_void},
    fs, io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use camera_stream::local::VERSION;
use windows::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, HMODULE, WIN32_ERROR},
    Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW},
    System::{
        Com::CoTaskMemFree,
        LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleFileNameW, GetModuleHandleExW,
        },
        Registry::{
            HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegDeleteTreeW, RegSetKeyValueW,
        },
    },
    UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
};
use windows_core::{Error, HSTRING, PCWSTR, Result, w};

use crate::exports::CLASS;

fn key() -> String {
    format!(r"Software\Classes\CLSID\{{{CLASS:?}}}")
}

pub fn install() -> Result<()> {
    let this = this()?;
    let folder = folder()?;
    let file = folder.join(format!("perry_camera-{VERSION}.dll"));
    fs::create_dir_all(&folder)?;
    if this != file {
        let new = folder.join("perry_camera.new");
        fs::copy(&this, &new)?;
        remove(&file)?;
        fs::rename(&new, &file)?;
    }
    let key = key();
    let server = format!(r"{key}\InprocServer32");
    set_text(&key, PCWSTR::null(), "Perry camera")?;
    set_text(&server, PCWSTR::null(), &file.to_string_lossy())?;
    set_text(&server, w!("ThreadingModel"), "Both")?;
    // last, as Perry takes it for installed then
    set(&key, w!("Version"), REG_DWORD, &VERSION.to_le_bytes())?;
    // those of other versions are not used any more
    for other in files(&folder)? {
        if other != file {
            let _ = remove(&other);
        }
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let key = HSTRING::from(key());
    // SAFETY: the name outlives the call
    let removed = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &key) };
    if removed != ERROR_FILE_NOT_FOUND {
        removed.ok()?;
    }
    let folder = folder()?;
    for file in files(&folder)? {
        remove(&file)?;
    }
    // only if it is empty
    let _ = fs::remove_dir(&folder);
    Ok(())
}

/// every copy of this library there
fn files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let is_ours = |path: &PathBuf| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        name.starts_with("perry_camera")
    };
    let paths = entries.filter_map(|entry| Some(entry.ok()?.path()));
    Ok(paths.filter(is_ours).collect())
}

/// Delete it. One that is in use can only be renamed, and is deleted at the next start of
/// Windows. Never under its own name: by then a new one may be there.
fn remove(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {}
        _ => return Ok(()),
    }
    let is_old = |name: &OsStr| name.to_string_lossy().starts_with("old");
    if file.extension().is_some_and(is_old) {
        return remove_later(file);
    }
    for number in 0..100 {
        let old = file.with_extension(format!("old{number}"));
        if !old.exists() && fs::rename(file, &old).is_ok() {
            // one that stays does no harm
            let _ = remove_later(&old);
            return Ok(());
        }
    }
    Err(Error::from(io::Error::from(io::ErrorKind::ResourceBusy)))
}

fn remove_later(file: &Path) -> Result<()> {
    let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the path ends with a zero and outlives the call
    unsafe {
        MoveFileExW(
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    }
}

fn set_text(key: &str, name: PCWSTR, text: &str) -> Result<()> {
    let bytes: Vec<u8> = (text.encode_utf16().chain([0]))
        .flat_map(u16::to_le_bytes)
        .collect();
    set(key, name, REG_SZ, &bytes)
}

fn set(key: &str, name: PCWSTR, kind: REG_VALUE_TYPE, value: &[u8]) -> Result<()> {
    let key = HSTRING::from(key);
    let data = Some(value.as_ptr().cast::<c_void>());
    // SAFETY: everything outlives the call, and the size is that of the value
    let result: WIN32_ERROR = unsafe {
        let size = value.len() as u32;
        RegSetKeyValueW(HKEY_LOCAL_MACHINE, &key, name, kind.0, data, size)
    };
    result.ok()
}

/// where this library is
fn this() -> Result<PathBuf> {
    let mut module = HMODULE::default();
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let mut path = vec![0; 32 * 1024];
    // SAFETY: the address is in this library, and the path is writable
    let length = unsafe {
        GetModuleHandleExW(
            flags,
            PCWSTR(install as *const () as *const u16),
            &mut module,
        )?;
        GetModuleFileNameW(Some(module), &mut path)
    };
    match path.get(..length as usize) {
        Some(path) if length > 0 => Ok(OsString::from_wide(path).into()),
        _ => Err(Error::from_thread()),
    }
}

/// `%ProgramFiles%\Perry`, asked from Windows: the user can change the environment.
fn folder() -> Result<PathBuf> {
    // SAFETY: the text is freed once, after it was copied
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
        let folder = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.as_ptr().cast()));
        Ok(Path::new(&folder).join("Perry"))
    }
}
