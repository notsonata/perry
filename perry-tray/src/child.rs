//! The processes of its own program that the app starts: the settings window and the helper
//! for files. They exchange one JSON value per line over stdin and stdout, and end when stdin
//! does.
//!
//! A child is never waited for on the calling thread: one thread reads what it says and
//! another writes to it.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde::{Serialize, de::DeserializeOwned};

use crate::logging;

/// how long a child gets to end by itself
pub const GRACE: Duration = Duration::from_secs(1);
/// longer than any message
pub const LINE_LIMIT: u64 = 64 * 1024;

/// this program in another role; what it prints as errors goes to `app_log`
pub fn command(role: &str, app_log: &Path) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg(role);
    match logging::open(app_log) {
        Ok(log) => command.stderr(log),
        Err(e) => {
            log::error!("cannot open {}: {e}", app_log.display());
            command.stderr(Stdio::null())
        }
    };
    // own process group: Ctrl+C in a terminal reaches only the app, which ends its children
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    Ok(command)
}

/// What a child has yet to be told. It decides what of it is replaced by something newer.
pub trait Pending: Default + Send + 'static {
    type Message: Serialize;
    fn next(&mut self) -> Option<Self::Message>;
}

struct Outbox<P> {
    /// and whether the child's input is to be closed
    pending: Mutex<(P, bool)>,
    changed: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<P: Pending> Outbox<P> {
    fn put(&self, change: impl FnOnce(&mut (P, bool))) {
        change(&mut lock(&self.pending));
        self.changed.notify_one();
    }

    /// `None` once closed
    fn next(&self) -> Option<P::Message> {
        let mut pending = lock(&self.pending);
        loop {
            if pending.1 {
                return None;
            }
            if let Some(message) = pending.0.next() {
                return Some(message);
            }
            pending = self
                .changed
                .wait(pending)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

pub struct Process<P> {
    /// for the log
    name: &'static str,
    child: Child,
    outbox: Arc<Outbox<P>>,
}

impl<P: Pending> Process<P> {
    /// `report` is called from another thread: with every message, and with `None` once the
    /// child has ended.
    pub fn start<M: DeserializeOwned>(
        name: &'static str,
        mut command: Command,
        first: P,
        report: impl Fn(Option<M>) + Send + 'static,
    ) -> io::Result<Self> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn()?;
        log::info!("started {name} (pid {})", child.id());
        let outbox = Arc::new(Outbox {
            pending: Mutex::new((first, false)),
            changed: Condvar::new(),
        });
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            unreachable!("both are piped");
        };
        let writing = outbox.clone();
        let reader = move || {
            read(name, BufReader::new(stdout), |message| {
                report(Some(message))
            });
            report(None);
        };
        let threads = thread::Builder::new()
            .name("child-writer".into())
            .spawn(move || write(name, stdin, &writing))
            .and_then(|_| {
                thread::Builder::new()
                    .name("child-reader".into())
                    .spawn(reader)
            });
        if let Err(e) = threads {
            outbox.put(|(_, closed)| *closed = true);
            end(name, child, Duration::ZERO);
            return Err(e);
        }
        Ok(Self {
            name,
            child,
            outbox,
        })
    }

    pub fn tell(&self, change: impl FnOnce(&mut P)) {
        self.outbox.put(|(pending, _)| change(pending));
    }

    /// `true` may come before its end is reported
    pub fn has_ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    #[cfg(windows)]
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Ask it to end, by closing its input, and see to it that it does. Does not wait; the
    /// thread that is returned does, for [`GRACE`] at most.
    pub fn close(self) -> Option<JoinHandle<()>> {
        let Self {
            name,
            child,
            outbox,
        } = self;
        outbox.put(|(_, closed)| *closed = true);
        let shared = Arc::new(Mutex::new(Some(child)));
        let child = shared.clone();
        let spawned = thread::Builder::new()
            .name("child-end".into())
            .spawn(move || {
                lock(&child)
                    .take()
                    .map_or((), |child| end(name, child, GRACE))
            });
        spawned
            .inspect_err(|e| {
                log::error!("cannot wait for {name}: {e}");
                if let Some(child) = lock(&shared).take() {
                    end(name, child, Duration::ZERO);
                }
            })
            .ok()
    }
}

/// Returning closes the child's input, which ends it.
fn write<P: Pending>(name: &str, mut stdin: impl Write, outbox: &Outbox<P>) {
    while let Some(message) = outbox.next() {
        let mut line = match serde_json::to_vec(&message) {
            Ok(line) => line,
            Err(e) => {
                log::error!("cannot tell {name}: {e}");
                continue;
            }
        };
        line.push(b'\n');
        // an error means that it has ended, which the reader reports
        if stdin.write_all(&line).and_then(|()| stdin.flush()).is_err() {
            return;
        }
    }
}

/// Hand on every message until the child ends. What cannot be read is skipped, and not
/// quoted in the log, as it may contain anything.
pub fn read<M: DeserializeOwned>(name: &str, mut stdout: impl BufRead, mut report: impl FnMut(M)) {
    let mut line = Vec::new();
    // in the rest of a line that is too long
    let mut skipping = false;
    loop {
        line.clear();
        match (&mut stdout).take(LINE_LIMIT).read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) => return log::warn!("cannot read from {name}: {e}"),
        }
        let complete = line.ends_with(b"\n");
        let skip = std::mem::replace(&mut skipping, !complete);
        if skip {
            continue;
        }
        match serde_json::from_slice(&line) {
            Ok(message) => report(message),
            Err(_) => log::warn!("skipping an unreadable line of {name}"),
        }
    }
}

/// wait for the end of the child, and kill it after `grace`
fn end(name: &str, mut child: Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return log::info!("{name} has ended: {status}"),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                log::error!("cannot wait for {name}: {e}");
                break;
            }
        }
    }
    log::warn!("{name} does not end, killing it");
    if let Err(e) = child.kill().and_then(|()| child.wait()) {
        log::error!("cannot kill {name}: {e}");
    }
}
