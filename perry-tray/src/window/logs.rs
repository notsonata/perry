//! Reading and filtering the log files. A thread follows the file that is shown, so
//! that a slow disk does not stop the window.

use std::{
    collections::VecDeque,
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime},
};

/// read at most this much from the end of a file
const TAIL: u64 = 1024 * 1024;

/// keep at most this many lines
const MAX_LINES: usize = 20_000;

/// how often to look for new lines
const INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq, Eq)]
pub enum Update {
    /// The file's end, from the start of a line. Replaces everything.
    Reset(String),
    /// more complete lines
    Append(String),
    Missing,
    Failed(String),
}

/// follows one file
#[derive(Debug)]
struct Tail {
    path: PathBuf,
    /// up to where it was read, and which file that was
    position: Option<(u64, FileId)>,
    /// the beginning of a line whose end is not written yet
    partial: Vec<u8>,
    /// the last problem that was reported, to report it once
    problem: Option<Update>,
}

type FileId = (u64, Option<SystemTime>);

/// tells a new file at the same path from the old one
fn file_id(file: &File, metadata: &Metadata) -> FileId {
    #[cfg(unix)]
    let index = {
        let _ = file;
        std::os::unix::fs::MetadataExt::ino(metadata)
    };
    // the creation time is not enough: Windows gives a file that is created again soon
    // after it was removed the old one's
    #[cfg(windows)]
    let index = {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        // SAFETY: plain data, for which all zeroes is valid
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: an open file and a valid pointer; on failure the index stays 0
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)
    };
    (index, metadata.created().ok())
}

impl Tail {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            position: None,
            partial: Vec::new(),
            problem: None,
        }
    }

    fn poll(&mut self) -> Option<Update> {
        let problem = match self.read() {
            Ok(update) => {
                self.problem = None;
                return update;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Update::Missing,
            Err(e) => Update::Failed(e.to_string()),
        };
        self.position = None;
        if self.problem.as_ref() == Some(&problem) {
            return None;
        }
        self.problem = Some(match &problem {
            Update::Failed(e) => Update::Failed(e.clone()),
            _ => Update::Missing,
        });
        Some(problem)
    }

    fn read(&mut self) -> io::Result<Option<Update>> {
        // not kept open, which would be in the way of rotating it on Windows
        let mut file = File::open(&self.path)?;
        let metadata = file.metadata()?;
        let (len, id) = (metadata.len(), file_id(&file, &metadata));
        let known = self
            .position
            .filter(|(at, old)| *old == id && *at <= len && len - at <= TAIL);
        let start = known.map_or(len.saturating_sub(TAIL), |(at, _)| at);
        if known.is_some() && start == len {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(len - start).read_to_end(&mut bytes)?;
        self.position = Some((start + bytes.len() as u64, id));
        if known.is_none() {
            self.partial.clear();
            if start > 0 {
                // it starts in the middle of a line
                let first = bytes.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
                bytes.drain(..first);
            }
        }
        self.partial.append(&mut bytes);
        let complete = self.partial.iter().rposition(|b| *b == b'\n');
        let rest = self.partial.split_off(complete.map_or(0, |i| i + 1));
        let lines = std::mem::replace(&mut self.partial, rest);
        let lines = String::from_utf8_lossy(&lines).into_owned();
        Ok(match known {
            None => Some(Update::Reset(lines)),
            Some(_) => (!lines.is_empty()).then_some(Update::Append(lines)),
        })
    }
}

/// the thread that follows a file
pub struct Reader(mpsc::Sender<Option<PathBuf>>);

impl Reader {
    /// `send` returns `false` once nobody is listening anymore.
    pub fn spawn(send: impl Fn(PathBuf, Update) -> bool + Send + 'static) -> io::Result<Self> {
        let (watch, watched) = mpsc::channel::<Option<PathBuf>>();
        thread::Builder::new().name("logs".into()).spawn(move || {
            let mut tail: Option<Tail> = None;
            loop {
                let next = match &tail {
                    Some(_) => watched.recv_timeout(INTERVAL),
                    None => watched.recv().map_err(Into::into),
                };
                match next {
                    Ok(path) => tail = path.map(Tail::new),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                if let Some(tail) = &mut tail {
                    if let Some(update) = tail.poll() {
                        if !send(tail.path.clone(), update) {
                            return;
                        }
                    }
                }
            }
        })?;
        Ok(Self(watch))
    }

    /// follow this file from now on, or none
    pub fn watch(&self, path: Option<&Path>) {
        let _ = self.0.send(path.map(Path::to_owned));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "ERROR" => Self::Error,
            "WARN" => Self::Warn,
            "INFO" => Self::Info,
            "DEBUG" => Self::Debug,
            "TRACE" => Self::Trace,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::Warn => "Warning",
            Self::Info => "Info",
            Self::Debug => "Debug",
            Self::Trace => "Trace",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// local time, empty if the line has none of its own
    pub time: String,
    pub level: Level,
    /// what is left of the line without time and level
    pub text: String,
    /// the whole line as it is in the file, without colours
    pub raw: String,
}

/// Seconds to add to this time (seconds since 1970) for the local time.
pub type UtcOffset = fn(i64) -> i64;

/// `[2026-01-31T08:00:00Z INFO  lan_mouse::service] text`; anything else belongs to the
/// line before
fn parse_line(raw: &str, previous: Level, offset: UtcOffset) -> Line {
    let raw = strip_ansi(raw.trim_end());
    let parsed = raw.strip_prefix('[').and_then(|rest| {
        let (head, text) = rest.split_once("] ")?;
        let mut head = head.split_whitespace();
        let time = unix_time(head.next()?)?;
        let level = Level::parse(head.next()?)?;
        Some((clock(time + offset(time)), level, text.to_owned()))
    });
    match parsed {
        Some((time, level, text)) => Line {
            time,
            level,
            text,
            raw,
        },
        None => Line {
            time: String::new(),
            level: previous,
            text: raw.clone(),
            raw,
        },
    }
}

/// seconds since 1970 of `2026-01-31T08:00:00Z`, with or without fractions
fn unix_time(text: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if !text.ends_with('Z')
        || separators
            .iter()
            .any(|(i, c)| text.as_bytes().get(*i) != Some(c))
    {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    // Howard Hinnant's `days_from_civil`
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + number(11..13)? * 3600 + number(14..16)? * 60 + number(17..19)?)
}

/// the time of day
fn clock(time: i64) -> String {
    let t = time.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// without terminal control sequences and other control characters
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.next_if_eq(&'[').is_some() {
                    // parameters, then one final character
                    while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
                } else {
                    chars.next();
                }
            }
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// what the file shown consists of
#[derive(Debug, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Loading,
    Ready,
    Missing,
    Failed(String),
}

/// the lines of one file and which of them pass the filter
pub struct Log {
    pub source: Source,
    lines: VecDeque<Line>,
    shown: Vec<usize>,
    /// show this level and worse ones
    level: Level,
    /// lower case
    search: String,
    offset: UtcOffset,
    /// characters of the longest line
    widest: usize,
}

impl Log {
    pub fn new(offset: UtcOffset) -> Self {
        Self {
            source: Source::Loading,
            lines: VecDeque::new(),
            shown: Vec::new(),
            level: Level::Trace,
            search: String::new(),
            offset,
            widest: 0,
        }
    }

    /// another file is going to be shown; the filter stays
    pub fn clear(&mut self) {
        self.source = Source::Loading;
        self.lines.clear();
        self.filter();
    }

    pub fn update(&mut self, update: Update) {
        let lines = match update {
            Update::Reset(lines) => {
                self.lines.clear();
                lines
            }
            Update::Append(lines) => lines,
            Update::Missing => {
                self.clear();
                self.source = Source::Missing;
                return;
            }
            Update::Failed(e) => {
                self.clear();
                self.source = Source::Failed(e);
                return;
            }
        };
        self.source = Source::Ready;
        for raw in lines.lines() {
            let previous = self.lines.back().map_or(Level::Info, |l| l.level);
            let line = parse_line(raw, previous, self.offset);
            self.lines.push_back(line);
        }
        let surplus = self.lines.len().saturating_sub(MAX_LINES);
        self.lines.drain(..surplus);
        self.filter();
    }

    pub fn set_filter(&mut self, level: Level, search: &str) {
        let search = search.trim().to_lowercase();
        if (level, &search) != (self.level, &self.search) {
            self.level = level;
            self.search = search;
            self.filter();
        }
    }

    pub fn level(&self) -> Level {
        self.level
    }

    fn filter(&mut self) {
        let passes = |line: &Line| {
            line.level <= self.level
                && (self.search.is_empty() || line.raw.to_lowercase().contains(&self.search))
        };
        let lines = self.lines.iter().enumerate();
        self.shown = lines.filter(|(_, l)| passes(l)).map(|(i, _)| i).collect();
        let widths = self
            .shown
            .iter()
            .map(|i| self.lines[*i].text.chars().count());
        self.widest = widths.max().unwrap_or(0);
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// how many lines pass the filter
    pub fn count(&self) -> usize {
        self.shown.len()
    }

    /// the `index`th of them
    pub fn line(&self, index: usize) -> Option<&Line> {
        self.lines.get(*self.shown.get(index)?)
    }

    pub fn widest(&self) -> usize {
        self.widest
    }

    /// all lines that pass the filter, as they are in the file
    pub fn text(&self) -> String {
        let lines = self.shown.iter().map(|i| self.lines[*i].raw.as_str());
        lines.flat_map(|l| [l, "\n"]).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicU32, Ordering},
    };

    use super::*;

    /// a directory of its own for each test
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let n = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("perry-logs-{}-{n}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn log(&self) -> PathBuf {
            self.0.join("a.log")
        }

        fn append(&self, text: &str) {
            let mut options = fs::OpenOptions::new();
            let mut file = options.create(true).append(true).open(self.log()).unwrap();
            file.write_all(text.as_bytes()).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn reset(text: &str) -> Option<Update> {
        Some(Update::Reset(text.to_owned()))
    }

    fn append(text: &str) -> Option<Update> {
        Some(Update::Append(text.to_owned()))
    }

    #[test]
    fn follows_a_growing_file() {
        let dir = Dir::new();
        let mut tail = Tail::new(dir.log());
        assert_eq!(tail.poll(), Some(Update::Missing));
        assert_eq!(tail.poll(), None);
        dir.append("one\ntw");
        assert_eq!(tail.poll(), reset("one\n"));
        assert_eq!(tail.poll(), None);
        dir.append("o");
        assert_eq!(tail.poll(), None);
        dir.append("\nthree\n");
        assert_eq!(tail.poll(), append("two\nthree\n"));
    }

    #[test]
    fn survives_rotation_and_truncation() {
        let dir = Dir::new();
        let mut tail = Tail::new(dir.log());
        dir.append("one\ntwo\n");
        tail.poll();
        // the new file is longer than the old one was
        fs::rename(dir.log(), dir.0.join("a.log.1")).unwrap();
        dir.append("a new file\nthat is longer\n");
        assert_eq!(tail.poll(), reset("a new file\nthat is longer\n"));
        fs::write(dir.log(), "short\n").unwrap();
        assert_eq!(tail.poll(), reset("short\n"));
        fs::remove_file(dir.log()).unwrap();
        assert_eq!(tail.poll(), Some(Update::Missing));
        dir.append("back\n");
        assert_eq!(tail.poll(), reset("back\n"));
    }

    #[test]
    fn reads_only_the_end_of_a_large_file() {
        let dir = Dir::new();
        let line = format!("{}\n", "x".repeat(99));
        dir.append(&line.repeat(2 * TAIL as usize / 100));
        let mut tail = Tail::new(dir.log());
        let Some(Update::Reset(text)) = tail.poll() else {
            panic!("no text");
        };
        assert!(text.len() as u64 <= TAIL && text.len() as u64 > TAIL - 200);
        assert!(text.starts_with(&line));
        // a burst that is larger than the limit starts over
        dir.append(&line.repeat(2 * TAIL as usize / 100));
        assert!(matches!(tail.poll(), Some(Update::Reset(_))));
    }

    #[test]
    fn the_thread_reports_only_the_watched_file() {
        let dir = Dir::new();
        dir.append("one\n");
        let (tx, rx) = mpsc::channel();
        let reader = Reader::spawn(move |path, update| tx.send((path, update)).is_ok()).unwrap();
        reader.watch(Some(&dir.log()));
        let received = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(Some(received), reset("one\n").map(|u| (dir.log(), u)));
    }

    fn two_hours(_: i64) -> i64 {
        7200
    }

    #[test]
    fn lines_are_taken_apart() {
        let raw = "\u{1b}[90m[\u{1b}[0m2026-01-31T22:59:58Z \u{1b}[33mWARN \u{1b}[0m lan_mouse::service] text";
        let line = parse_line(raw, Level::Info, two_hours);
        assert_eq!(line.time, "00:59:58");
        assert_eq!(line.level, Level::Warn);
        assert_eq!(line.text, "text");
        assert_eq!(
            line.raw,
            "[2026-01-31T22:59:58Z WARN  lan_mouse::service] text"
        );
        // continued lines keep the level of the first
        let line = parse_line("  at [src/main.rs] x\r", Level::Error, two_hours);
        assert_eq!((line.level, line.time.as_str()), (Level::Error, ""));
        assert_eq!(line.text, "  at [src/main.rs] x");
    }

    #[test]
    fn times() {
        assert_eq!(unix_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_time("2024-02-29T12:34:56.789Z"), Some(1_709_210_096));
        assert_eq!(unix_time("2000-03-01T00:00:00Z"), Some(951_868_800));
        for text in ["", "12:00:00", "2024-02-29 12:34:56Z", "ünïcödé-T:Z"] {
            assert_eq!(unix_time(text), None, "{text}");
        }
    }

    fn log() -> Log {
        let mut log = Log::new(two_hours);
        log.update(Update::Reset(
            "[2026-01-31T08:00:00Z INFO  a] Alpha\n\
             [2026-01-31T08:00:01Z ERROR a] Beta\n\
             more about beta\n\
             [2026-01-31T08:00:02Z DEBUG a] alphabet\n"
                .to_owned(),
        ));
        log
    }

    #[test]
    fn the_filter_takes_level_and_text() {
        let mut log = log();
        let texts = |log: &Log| -> Vec<String> {
            let lines = (0..log.count()).map(|i| log.line(i).unwrap());
            lines.map(|l| l.text.clone()).collect()
        };
        assert_eq!(log.count(), 4);
        log.set_filter(Level::Info, "");
        assert_eq!(texts(&log), ["Alpha", "Beta", "more about beta"]);
        log.set_filter(Level::Trace, " ALPHA");
        assert_eq!(texts(&log), ["Alpha", "alphabet"]);
        assert_eq!(log.widest(), 8);
        // it also applies to new lines
        log.update(Update::Append(
            "[2026-01-31T08:00:03Z INFO a] no\nalpha\n".into(),
        ));
        assert_eq!(texts(&log), ["Alpha", "alphabet", "alpha"]);
        assert!(log.text().ends_with("alphabet\nalpha\n"));
    }

    #[test]
    fn old_lines_are_dropped() {
        let mut log = Log::new(two_hours);
        log.update(Update::Append("x\n".repeat(MAX_LINES)));
        log.update(Update::Append("last\n".to_owned()));
        assert_eq!(log.count(), MAX_LINES);
        assert_eq!(log.line(MAX_LINES - 1).unwrap().text, "last");
        log.update(Update::Missing);
        assert!(log.is_empty() && log.source == Source::Missing);
    }
}
