//! Output pipeline, built so that no input or framework callback ever blocks.
//!
//! Callbacks `try_send` into a bounded queue; what does not fit is counted. A
//! writer thread writes each record to the JSONL trace first and then hands the
//! stdout line to a separate printer thread, so a stalled (or paused) terminal
//! cannot stall the trace.

use std::{
    fs::File,
    io::{self, BufWriter, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::tap::type_name;

/// Records waiting for the writer thread.
const QUEUE_CAPACITY: usize = 8192;
/// Per-event stdout lines are skipped while this many lines wait to be printed.
const STDOUT_BACKLOG: usize = 4096;

/// What the active tap reports: small, `Copy`, formatted by the writer.
#[derive(Clone, Copy, Debug)]
pub enum ActiveNote {
    Dropped {
        ms: f64,
        event_type: u32,
        event_timestamp: u64,
    },
    ReEnabled {
        ms: f64,
        /// `CGEventTapIsEnabled` after the re-enable
        ok: bool,
    },
    DisabledByUserInput {
        ms: f64,
    },
}

enum Msg {
    Record {
        text: String,
        json: Option<Value>,
        /// one per event or frame, as opposed to reports and warnings
        per_event: bool,
    },
    Active(ActiveNote),
    Shutdown,
}

#[derive(Clone)]
pub struct Log {
    tx: SyncSender<Msg>,
    start: Instant,
    lost: Arc<AtomicU64>,
}

/// The receiving end of the shutdown handshake.
pub struct Writer {
    trace_done: Receiver<bool>,
    stdout_done: Receiver<()>,
}

#[derive(Debug)]
pub struct Finished {
    /// `None`: the trace was not closed in time (or the writer panicked)
    pub trace_ok: Option<bool>,
    pub stdout_drained: bool,
}

impl Log {
    /// `quiet` keeps per-event and per-frame lines off stdout.
    pub fn spawn(jsonl: Option<File>, quiet: bool) -> (Self, Writer) {
        Self::spawn_to(jsonl, quiet, io::stdout(), QUEUE_CAPACITY)
    }

    fn spawn_to<W: Write + Send + 'static>(
        jsonl: Option<File>,
        quiet: bool,
        out: W,
        capacity: usize,
    ) -> (Self, Writer) {
        let (tx, rx) = mpsc::sync_channel(capacity);
        let (line_tx, line_rx) = mpsc::channel();
        let (trace_tx, trace_done) = mpsc::channel();
        let (stdout_tx, stdout_done) = mpsc::channel();
        let backlog = Arc::new(AtomicUsize::new(0));
        let printer = Printer {
            tx: line_tx,
            backlog: backlog.clone(),
            quiet,
            skipped: 0,
        };
        thread::spawn(move || {
            print_loop(line_rx, &backlog, out);
            let _ = stdout_tx.send(());
        });
        thread::spawn(move || {
            write_loop(rx, jsonl.map(BufWriter::new), printer, trace_tx);
        });
        let log = Log {
            tx,
            start: Instant::now(),
            lost: Default::default(),
        };
        let writer = Writer {
            trace_done,
            stdout_done,
        };
        (log, writer)
    }

    /// Monotonic milliseconds since the probe started.
    pub fn ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    /// Records that did not fit in the queue, so are missing from all output.
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }

    fn try_send(&self, msg: Msg) {
        if self.tx.try_send(msg).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// From a callback: one event or frame. Never blocks.
    pub fn event(&self, text: String, json: Value) {
        self.try_send(Msg::Record {
            text,
            json: Some(json),
            per_event: true,
        });
    }

    /// From a callback: a warning or summary. Never blocks.
    pub fn notice(&self, text: String, json: Value) {
        self.try_send(Msg::Record {
            text,
            json: Some(json),
            per_event: false,
        });
    }

    /// From the active tap's callback. Never blocks or allocates.
    pub fn active(&self, note: ActiveNote) {
        self.try_send(Msg::Active(note));
    }

    /// Startup and exit reports. May wait for room: not for use in callbacks.
    pub fn record(&self, text: String, json: Value) {
        let _ = self.tx.send(Msg::Record {
            text,
            json: Some(json),
            per_event: false,
        });
    }

    /// Like [`Log::record`], on stdout only.
    pub fn line(&self, text: impl Into<String>) {
        let _ = self.tx.send(Msg::Record {
            text: text.into(),
            json: None,
            per_event: false,
        });
    }
}

impl Writer {
    /// Drain the queue, close the trace and finish printing, waiting at most
    /// `timeout` in total. Call after every callback has been removed.
    pub fn finish(self, log: &Log, timeout: Duration) -> Finished {
        let end = Instant::now() + timeout;
        let left = || end.saturating_duration_since(Instant::now());
        while let Err(TrySendError::Full(_)) = log.tx.try_send(Msg::Shutdown) {
            if left().is_zero() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let trace_ok = self.trace_done.recv_timeout(left()).ok();
        let stdout_drained = !matches!(
            self.stdout_done.recv_timeout(left()),
            Err(RecvTimeoutError::Timeout)
        );
        Finished {
            trace_ok,
            stdout_drained,
        }
    }
}

struct Printer {
    tx: Sender<String>,
    backlog: Arc<AtomicUsize>,
    quiet: bool,
    skipped: u64,
}

impl Printer {
    fn print(&mut self, text: String, per_event: bool) {
        if per_event {
            if self.quiet {
                return;
            }
            if self.backlog.load(Ordering::Relaxed) >= STDOUT_BACKLOG {
                self.skipped += 1;
                return;
            }
        }
        self.backlog.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(text);
    }
}

fn print_loop(rx: Receiver<String>, backlog: &AtomicUsize, mut out: impl Write) {
    for text in rx {
        // a closed pipe must not take the probe down
        let _ = writeln!(out, "{text}");
        backlog.fetch_sub(1, Ordering::Relaxed);
    }
    let _ = out.flush();
}

struct Trace {
    file: Option<BufWriter<File>>,
    ok: bool,
}

impl Trace {
    fn write(&mut self, json: &Value, printer: &mut Printer) {
        let result = self.file.as_mut().map(|file| writeln!(file, "{json}"));
        self.check(result, "writing", printer);
    }

    fn flush(&mut self, printer: &mut Printer) {
        let result = self.file.as_mut().map(Write::flush);
        self.check(result, "flushing", printer);
    }

    fn check(&mut self, result: Option<io::Result<()>>, action: &str, printer: &mut Printer) {
        if let Some(Err(e)) = result {
            printer.print(format!("{action} the JSONL trace failed: {e}"), false);
            self.ok = false;
            self.file = None;
        }
    }
}

fn describe_active(note: ActiveNote) -> (String, Value, bool) {
    match note {
        ActiveNote::Dropped {
            ms,
            event_type,
            event_timestamp,
        } => {
            let name = type_name(event_type);
            (
                format!("{ms:10.1} active tap DROPPED {event_type:>3} {name} ts={event_timestamp}"),
                json!({
                    "source": "tap_drop", "ms": ms, "type": event_type, "name": name,
                    "event_timestamp": event_timestamp,
                }),
                true,
            )
        }
        ActiveNote::ReEnabled { ms, ok } => (
            if ok {
                format!("{ms:10.1} active tap disabled by timeout, re-enabled")
            } else {
                format!(
                    "{ms:10.1} active tap disabled by timeout, re-enable FAILED, nothing more is dropped"
                )
            },
            json!({"source": "meta", "ms": ms, "tap": "disabled_by_timeout", "active": true, "reenabled": ok}),
            false,
        ),
        ActiveNote::DisabledByUserInput { ms } => (
            format!("{ms:10.1} active tap disabled by user input, nothing more is dropped"),
            json!({"source": "meta", "ms": ms, "tap": "disabled_by_user_input", "active": true}),
            false,
        ),
    }
}

fn write_loop(
    rx: Receiver<Msg>,
    file: Option<BufWriter<File>>,
    mut printer: Printer,
    done: Sender<bool>,
) {
    let mut trace = Trace { file, ok: true };
    'outer: while let Ok(first) = rx.recv() {
        // drain whatever is queued, then flush once
        for msg in std::iter::once(first).chain(rx.try_iter()) {
            let (text, json, per_event) = match msg {
                Msg::Record {
                    text,
                    json,
                    per_event,
                } => (text, json, per_event),
                Msg::Active(note) => {
                    let (text, json, per_event) = describe_active(note);
                    (text, Some(json), per_event)
                }
                Msg::Shutdown => break 'outer,
            };
            if let Some(json) = json {
                trace.write(&json, &mut printer);
            }
            printer.print(text, per_event);
        }
        trace.flush(&mut printer);
    }
    if printer.skipped > 0 {
        let skipped = printer.skipped;
        trace.write(
            &json!({"source": "log_totals", "stdout_lines_skipped": skipped}),
            &mut printer,
        );
        printer.print(
            format!("stdout was too slow: {skipped} per-event lines not printed"),
            false,
        );
    }
    trace.flush(&mut printer);
    // close the file before reporting that it is complete
    trace.file = None;
    let _ = done.send(trace.ok);
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, sync::Mutex};

    use super::*;

    fn temp(name: &str) -> (PathBuf, File) {
        let path =
            std::env::temp_dir().join(format!("gesture-probe-{name}-{}.jsonl", std::process::id()));
        let file = File::create(&path).unwrap();
        (path, file)
    }

    /// A terminal that never accepts a byte until `release` is dropped.
    struct Stalled {
        release: Receiver<()>,
    }

    impl Write for Stalled {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.release.recv();
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn stalled_stdout_does_not_stall_the_trace_or_hang_shutdown() {
        let (path, file) = temp("stalled");
        let (release, blocked) = mpsc::channel();
        let (log, writer) = Log::spawn_to(Some(file), false, Stalled { release: blocked }, 20_000);
        for n in 0..10_000 {
            log.event(format!("event {n}"), json!({"n": n}));
        }
        let finished = writer.finish(&log, Duration::from_millis(500));
        assert_eq!(finished.trace_ok, Some(true));
        assert!(!finished.stdout_drained);
        assert_eq!(log.lost(), 0);
        let trace = fs::read_to_string(&path).unwrap();
        let records: Vec<Value> = trace
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            records.iter().filter(|r| r.get("n").is_some()).count(),
            10_000
        );
        assert!(records.last().unwrap()["stdout_lines_skipped"].as_u64() > Some(0));
        drop(release);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn quiet_suppresses_only_per_event_lines() {
        let (path, file) = temp("quiet");
        let out = Captured::default();
        let (log, writer) = Log::spawn_to(Some(file), true, out.clone(), 16);
        log.event("per-event".into(), json!({"a": 1}));
        log.active(ActiveNote::Dropped {
            ms: 1.0,
            event_type: 22,
            event_timestamp: 2,
        });
        log.notice("a warning".into(), json!({"b": 2}));
        log.line("a report");
        let finished = writer.finish(&log, Duration::from_secs(2));
        assert!(finished.stdout_drained);
        assert_eq!(
            String::from_utf8(out.0.lock().unwrap().clone()).unwrap(),
            "a warning\na report\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 3);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_full_queue_is_counted_instead_of_blocking() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let log = Log {
            tx,
            start: Instant::now(),
            lost: Default::default(),
        };
        for _ in 0..3 {
            log.event(String::new(), Value::Null);
        }
        assert_eq!(log.lost(), 2);
    }
}
