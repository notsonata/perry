//! The tray's own log: a file in the log folder, mirrored to stderr for
//! development.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
};

pub const TRAY_LOG: &str = "perry.log";
pub const DAEMON_LOG: &str = "lan-mouse.log";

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

/// log level is `info` unless `PERRY_LOG_LEVEL` says otherwise
pub fn init(dir: &Path) {
    let file = fs::create_dir_all(dir).and_then(|()| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(TRAY_LOG))
    });
    let (file, error) = match file {
        Ok(file) => (Some(file), None),
        Err(e) => (None, Some(e)),
    };
    let env = env_logger::Env::default().filter_or("PERRY_LOG_LEVEL", "info");
    env_logger::Builder::from_env(env)
        .target(env_logger::Target::Pipe(Box::new(Tee(file))))
        .init();
    if let Some(e) = error {
        log::error!("cannot write logs to {}: {e}", dir.display());
    }
    // there is no console on Windows, so panics must end up in the file
    std::panic::set_hook(Box::new(|panic| log::error!("{panic}")));
}
