//! The tray's own log, a file in the log folder that is mirrored to stderr for
//! development, and the size of both log files.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

pub const TRAY_LOG: &str = "perry.log";
pub const DAEMON_LOG: &str = "lan-mouse.log";

/// A log file that has grown beyond this is moved to its [`older`] one, of which this
/// much is kept.
const LIMIT: u64 = 5 * 1024 * 1024;

/// How often the sizes are looked at. Even detailed logs grow by far less than
/// [`LIMIT`] in that time.
const CHECK: Duration = Duration::from_secs(10);

/// open a log file the way all its writers do
pub fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// `lan-mouse.log` => `lan-mouse.old.log`
fn older(path: &Path) -> PathBuf {
    path.with_extension("old.log")
}

/// Keep the log files small, now and on a thread of its own from then on.
///
/// The service writes to its file through a handle it inherited, and so does the settings
/// window, so the file cannot be exchanged for a new one: they would go on writing to the
/// old one. Instead its content is copied and the file emptied in place. All writers
/// append, so on both systems their next line goes to the start of the emptied file. They
/// notice nothing and never wait, whether this thread or all of Perry hangs or is gone.
///
/// The price: a line written in the instant between the last look at the size and the
/// emptying is lost, at most once per [`LIMIT`].
pub fn limit_sizes(paths: Vec<PathBuf>) -> io::Result<()> {
    let mut failing = vec![false; paths.len()];
    let mut check = move || {
        check_sizes(&paths, LIMIT, &mut failing, |path, e| {
            log::error!("cannot shorten {}: {e}", path.display());
        });
    };
    check();
    thread::Builder::new()
        .name("log-size".into())
        .spawn(move || {
            loop {
                thread::sleep(CHECK);
                check();
            }
        })?;
    Ok(())
}

/// Rotate what is too large. A file that cannot be is reported once, until it can be, or
/// the log would grow by the complaints about its size. `failing`: one flag per file.
fn check_sizes(
    paths: &[PathBuf],
    limit: u64,
    failing: &mut [bool],
    mut report: impl FnMut(&Path, &io::Error),
) {
    for (path, failing) in paths.iter().zip(failing) {
        match rotate(path, limit) {
            Ok(_) => *failing = false,
            Err(e) if !*failing => {
                *failing = true;
                report(path, &e);
            }
            Err(_) => {}
        }
    }
}

/// Move the content of `path` to its older file if it is larger than `limit`; returns
/// whether it was.
fn rotate(path: &Path, limit: u64) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.len() > limit => {}
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    }
    let mut log = OpenOptions::new().read(true).write(true).open(path)?;
    let mut copy = File::create(older(path))?;
    // a file from before there was a limit can be huge: only its end is kept
    let size = log.metadata()?.len();
    let mut copied = size.saturating_sub(limit + limit / 4);
    log.seek(SeekFrom::Start(copied))?;
    loop {
        copied += io::copy(&mut (&mut log).take(limit), &mut copy)?;
        if log.metadata()?.len() <= copied {
            break;
        }
    }
    log.set_len(0)?;
    Ok(true)
}

struct Tee(Option<File>);

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // logging is best effort, there is nowhere to report its failure
        if let Some(file) = &mut self.0 {
            let _ = file.write_all(buf);
        }
        let _ = io::stderr().write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.0 {
            let _ = file.flush();
        }
        Ok(())
    }
}

/// The log filter of the app and of the window: `PERRY_LOG_LEVEL`, or `default`.
pub fn builder(default: &str) -> env_logger::Builder {
    builder_from(env_logger::Env::default().filter_or("PERRY_LOG_LEVEL", default))
}

fn builder_from(env: env_logger::Env) -> env_logger::Builder {
    let mut builder = env_logger::Builder::from_env(env);
    // it logs whole requests, with names and addresses, at `debug`
    builder.filter_module("lan_mouse_ipc", log::LevelFilter::Warn);
    builder
}

/// log level is `info` unless `PERRY_LOG_LEVEL` says otherwise
pub fn init(dir: &Path) {
    let file = fs::create_dir_all(dir).and_then(|()| open(&dir.join(TRAY_LOG)));
    let (file, error) = match file {
        Ok(file) => (Some(file), None),
        Err(e) => (None, Some(e)),
    };
    builder("info")
        .target(env_logger::Target::Pipe(Box::new(Tee(file))))
        .init();
    if let Some(e) = error {
        log::error!("cannot write logs to {}: {e}", dir.display());
    }
    // there is no console on Windows, so panics must end up in the file
    std::panic::set_hook(Box::new(|panic| log::error!("{panic}")));
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::{
        process::{Command, Stdio},
        time::Instant,
    };

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("perry-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_large_log_is_moved_and_its_writers_go_on_at_the_start() {
        let dir = temp_dir("rotate");
        let path = dir.join("service.log");
        assert!(!rotate(&path, 100).unwrap(), "nothing there yet");
        let mut writer = open(&path).unwrap();
        writer.write_all(&[b'a'; 100]).unwrap();
        assert!(!rotate(&path, 100).unwrap(), "not too large");
        writer.write_all(b"b\n").unwrap();
        assert!(rotate(&path, 100).unwrap());
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(fs::metadata(older(&path)).unwrap().len(), 102);

        // through the handle from before
        writer.write_all(b"next\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"next\n");
        // only one older file is kept
        writer.write_all(&[b'c'; 100]).unwrap();
        assert!(rotate(&path, 100).unwrap());
        assert!(fs::read(older(&path)).unwrap().starts_with(b"next\n"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_the_end_of_a_huge_log_is_kept() {
        let dir = temp_dir("rotate-huge");
        let path = dir.join("service.log");
        let mut content = vec![b'x'; 10_000];
        content.extend(b"end");
        fs::write(&path, content).unwrap();
        assert!(rotate(&path, 100).unwrap());
        let kept = fs::read(older(&path)).unwrap();
        assert_eq!(kept.len(), 125);
        assert!(kept.ends_with(b"end"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_shortened_is_reported_once_each() {
        let dir = temp_dir("rotate-failing");
        let paths: Vec<_> = ["a.log", "b.log", "c.log"]
            .map(|name| dir.join(name))
            .into();
        for path in &paths {
            fs::write(path, [b'x'; 10]).unwrap();
        }
        // where the older file would go
        for path in &paths[..2] {
            fs::create_dir(older(path)).unwrap();
        }
        let mut failing = vec![false; paths.len()];
        let mut reported = Vec::new();
        for _ in 0..3 {
            check_sizes(&paths, 5, &mut failing, |path, _| {
                reported.push(path.to_owned())
            });
            // the third one is shortened at the first look, and has nothing to say
            fs::write(&paths[2], [b'x'; 10]).unwrap();
        }
        assert_eq!(reported, paths[..2]);

        // when it works again and fails again, it is said again
        fs::remove_dir(older(&paths[0])).unwrap();
        check_sizes(&paths, 5, &mut failing, |_, _| panic!("works now"));
        fs::remove_file(older(&paths[0])).unwrap();
        fs::create_dir(older(&paths[0])).unwrap();
        fs::write(&paths[0], [b'x'; 10]).unwrap();
        check_sizes(&paths, 5, &mut failing, |path, _| {
            reported.push(path.to_owned())
        });
        assert_eq!(reported.len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_logs_do_not_hold_what_the_ipc_crate_says() {
        use log::{Level, Record};

        let env = env_logger::Env::new().filter_or("PERRY_TEST_NO_SUCH_VARIABLE", "debug");
        let logger = builder_from(env).build();
        let record = |target| {
            let args = format_args!("x");
            logger.matches(
                &Record::builder()
                    .target(target)
                    .level(Level::Debug)
                    .args(args)
                    .build(),
            )
        };
        assert!(record("perry::supervisor"));
        assert!(!record("lan_mouse_ipc"));
        assert!(!record("lan_mouse_ipc::listen"));
    }

    #[test]
    fn older_files_keep_their_extension() {
        let older = older(Path::new("logs/lan-mouse.log"));
        assert_eq!(older, Path::new("logs/lan-mouse.old.log"));
    }

    /// as the service does it
    #[cfg(unix)]
    #[test]
    fn a_child_keeps_writing_to_the_emptied_file() {
        let dir = temp_dir("rotate-child");
        let path = dir.join("service.log");
        let log = open(&path).unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "echo first; read line; echo second"])
            .stdin(Stdio::piped())
            .stdout(log)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while fs::metadata(&path).unwrap().len() == 0 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(rotate(&path, 1).unwrap());
        child.stdin.take().unwrap().write_all(b"\n").unwrap();
        child.wait().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second\n");
        fs::remove_dir_all(&dir).unwrap();
    }
}
