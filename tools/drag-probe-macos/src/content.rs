//! The made-up files: names, sizes and the slow writing of their contents.

use std::{
    fs, io,
    io::Write,
    path::Path,
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

use clap::ValueEnum;
use objc2::rc::Retained;
use objc2_foundation::{
    NSProgress, NSProgressFileOperationKindReceiving, NSProgressKindFile, NSString, NSURL,
};

use crate::{
    report::{lock, log, mark},
    safety,
};

const MB: u64 = 1_000_000;
const RATE: u64 = 2 * MB;
const CHUNK: u64 = 64_000;

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Files {
    /// one file of 10 MB
    One,
    /// 10, 2 and 2 MB
    Several,
    /// a folder with three files of 3 MB
    Folder,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub files: Files,
    pub progress: bool,
    pub preallocate: bool,
}

pub static OPTIONS: OnceLock<Options> = OnceLock::new();
/// shared by all files, so that they come at `RATE` together
static LINE: Mutex<()> = Mutex::new(());
/// how many items are completely written
static WRITTEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn options() -> Options {
    *OPTIONS.get().expect("set at the start")
}

/// The names of what is dragged; they cannot exist yet, as they have our process number.
pub fn names() -> Vec<String> {
    let name = |rest: &str| format!("Perry probe {} {rest}", std::process::id());
    match options().files {
        Files::One => vec![name("video.txt")],
        Files::Several => vec![name("video.txt"), name("notes.txt"), name("data.bin")],
        Files::Folder => vec![name("folder")],
    }
}

pub fn uniform_type(name: &str) -> &'static str {
    match name {
        name if name.ends_with(".txt") => "public.plain-text",
        name if name.ends_with(".bin") => "public.data",
        _ => "public.folder",
    }
}

pub fn all_written() -> bool {
    lock(&WRITTEN).len() == names().len()
}

/// Write one promised item to the place the target chose.
pub fn write_item(name: &str, path: &Path) -> io::Result<()> {
    log(format!("content asked for: {name} -> {}", path.display()));
    mark("content asked for");
    let size = match uniform_type(name) {
        "public.folder" => 9 * MB,
        _ if name.ends_with("video.txt") => 10 * MB,
        _ => 2 * MB,
    };
    let progress = options().progress.then(|| publish(path, size));
    let mut done = 0;
    let mut advance = |bytes| {
        done += bytes;
        if let Some(progress) = &progress {
            progress.setCompletedUnitCount(done as i64);
        }
    };
    let result = if uniform_type(name) == "public.folder" {
        safety::create_folder(path).and_then(|()| {
            ["one.txt", "two.txt", "three.txt"]
                .iter()
                .try_for_each(|file| write_file(&path.join(file), 3 * MB, &mut advance))
        })
    } else {
        write_file(path, size, &mut advance)
    };
    if let Some(progress) = &progress {
        progress.unpublish();
    }
    match &result {
        Ok(()) => {
            log(format!("completely written: {name}"));
            lock(&WRITTEN).push(name.into());
            if all_written() {
                mark("everything written");
            }
        }
        Err(e) => log(format!("NOT completely written: {name}: {e}")),
    }
    result
}

fn publish(path: &Path, size: u64) -> Retained<NSProgress> {
    let progress = NSProgress::discreteProgressWithTotalUnitCount(size as i64);
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    // SAFETY: constants of the system.
    unsafe {
        progress.setKind(Some(NSProgressKindFile));
        progress.setFileOperationKind(Some(NSProgressFileOperationKindReceiving));
    }
    progress.setFileURL(Some(&url));
    progress.publish();
    progress
}

fn write_file(path: &Path, size: u64, advance: &mut dyn FnMut(u64)) -> io::Result<()> {
    let mut file: fs::File = safety::create_file(path)?;
    mark("first file created by the probe");
    if options().preallocate {
        file.set_len(size)?;
    }
    let text = b"made up by Perry's drag probe ..\n"
        .repeat(CHUNK as usize / 33 + 1)
        .into_boxed_slice();
    let mut left = size;
    while left > 0 {
        let chunk = left.min(CHUNK);
        {
            let _turn = lock(&LINE);
            thread::sleep(Duration::from_secs_f64(chunk as f64 / RATE as f64));
        }
        if safety::stopped() {
            return Err(io::Error::other("the probe is ending"));
        }
        file.write_all(&text[..chunk as usize])?;
        left -= chunk;
        advance(chunk);
    }
    Ok(())
}
