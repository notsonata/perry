use super::*;
use std::{cell::RefCell, sync::mpsc};

/// a clipboard that counts how it is used
#[derive(Default)]
struct State {
    count: i64,
    text: String,
    private: bool,
    access: Option<Access>,
    busy: bool,
    reads: u32,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl Fake {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn copy(&self, text: &str) {
        let mut state = self.state();
        state.count += 1;
        state.text = text.to_owned();
    }
}

impl SystemClipboard for Fake {
    fn change_count(&mut self) -> i64 {
        self.state().count
    }

    fn access(&mut self) -> Access {
        self.state().access.unwrap_or(Access::Allowed)
    }

    fn read_text(&mut self) -> ReadText {
        let mut state = self.state();
        state.reads += 1;
        match (state.busy, state.private) {
            (true, _) => ReadText::Busy,
            (_, true) => ReadText::Private,
            _ if state.access == Some(Access::Asks) => ReadText::Refused,
            _ => ReadText::Text(state.text.clone()),
        }
    }

    fn write_text(&mut self, text: &str) -> Result<(), WriteError> {
        if self.state().busy {
            return Err(WriteError::Busy);
        }
        self.copy(&text.replace('\n', "\r\n"));
        Ok(())
    }
}

struct Test {
    clipboard: Fake,
    monitor: Monitor<Fake>,
    wanted: bool,
    now: Instant,
    wall: SystemTime,
    events: RefCell<Vec<String>>,
}

impl Test {
    fn new() -> Self {
        let clipboard = Fake::default();
        clipboard.copy("from before");
        let mut test = Self {
            monitor: Monitor::new(clipboard.clone()),
            clipboard,
            wanted: true,
            now: Instant::now(),
            wall: SystemTime::now(),
            events: Default::default(),
        };
        test.step(None);
        assert_eq!(test.events(), ["Allowed"]);
        test
    }

    fn step(&mut self, write: Option<&str>) {
        let report = |event| {
            self.events.borrow_mut().push(match event {
                Event::Copied { .. } => "copied".to_owned(),
                Event::Read { text, .. } => format!("read {text:?}"),
                Event::NotCopied => "not copied".to_owned(),
                Event::Access(access) => format!("{access:?}"),
            })
        };
        let write = write.map(Arc::from);
        let pause = self
            .monitor
            .step(self.wanted, write, self.now, self.wall, &report);
        self.now += pause;
        self.wall += pause;
    }

    fn run(&mut self, time: Duration) {
        let end = self.now + time;
        while self.now < end {
            self.step(None);
        }
    }

    fn events(&self) -> Vec<String> {
        self.events.take()
    }

    fn reads(&self) -> u32 {
        self.clipboard.state().reads
    }
}

const WHILE: Duration = Duration::from_secs(10);

#[test]
fn each_change_is_read_once_after_it_has_settled() {
    let mut test = Test::new();
    test.run(WHILE);
    assert_eq!(test.reads(), 0, "nothing was copied since the start");
    test.clipboard.copy("a");
    test.step(None);
    assert_eq!(test.events(), ["copied"]);
    assert_eq!(test.reads(), 0);
    test.run(WHILE);
    assert_eq!(test.events(), [r#"read Some("a")"#]);
    assert_eq!(test.reads(), 1);
}

#[test]
fn a_mark_that_follows_the_text_is_respected() {
    let mut test = Test::new();
    test.clipboard.copy("secret");
    test.step(None);
    test.clipboard.state().private = true;
    test.run(WHILE);
    assert_eq!(test.events(), ["copied", "read None"]);
    assert_eq!(test.reads(), 1);
}

#[test]
fn nothing_is_read_until_somebody_wants_it() {
    let mut test = Test::new();
    test.wanted = false;
    test.clipboard.copy("a");
    test.run(WHILE);
    test.clipboard.copy("b");
    test.run(WHILE);
    assert_eq!(test.events(), ["copied", "copied"]);
    assert_eq!(test.reads(), 0);
    test.wanted = true;
    test.run(WHILE);
    assert_eq!(test.events(), [r#"read Some("b")"#]);
    assert_eq!(test.reads(), 1);
}

#[test]
fn where_the_system_asks_each_copy_is_read_at_most_once() {
    let mut test = Test::new();
    test.clipboard.state().access = Some(Access::Asks);
    test.run(WHILE);
    assert_eq!(test.events(), ["Asks"]);
    for reads in 1..4 {
        test.clipboard.copy("a");
        // the user refuses
        test.run(WHILE);
        assert_eq!(test.events(), ["copied", "read None"]);
        assert_eq!(test.reads(), reads);
    }
    // nor is a text written from here read to recognize it
    test.step(Some("from the peer"));
    test.run(WHILE);
    assert_eq!(test.reads(), 3);
}

#[test]
fn without_access_nothing_is_read_until_it_is_granted() {
    let mut test = Test::new();
    test.clipboard.state().access = Some(Access::Denied);
    test.clipboard.copy("a");
    test.run(WHILE);
    assert_eq!(test.events(), ["copied", "Denied"]);
    assert_eq!(test.reads(), 0);
    // writing is still possible
    test.step(Some("b"));
    assert_eq!(test.clipboard.state().text, "b");
    test.clipboard.copy("c");
    test.run(WHILE);
    test.clipboard.state().access = None;
    test.run(WHILE);
    assert_eq!(test.events(), ["copied", "Allowed", r#"read Some("c")"#]);
    assert_eq!(test.reads(), 1);
}

#[test]
fn a_written_text_is_not_reported() {
    let mut test = Test::new();
    test.step(Some("a\nb"));
    test.run(WHILE);
    assert!(test.events().is_empty());
    // the system counts another change for it
    test.clipboard.state().count += 1;
    test.run(WHILE);
    assert_eq!(test.events(), ["copied", "not copied"]);
    // or just when the next text arrives
    test.clipboard.state().count += 1;
    test.step(Some("c"));
    test.run(WHILE);
    assert!(test.events().is_empty());
    assert_eq!(test.clipboard.state().text, "c");
}

#[test]
fn a_copy_that_was_not_noticed_yet_is_not_overwritten() {
    for access in [Access::Allowed, Access::Denied] {
        let mut test = Test::new();
        test.clipboard.state().access = Some(access);
        test.run(WHILE);
        test.events();
        test.clipboard.copy("mine");
        test.step(Some("from the peer"));
        test.run(WHILE);
        assert_eq!(test.clipboard.state().text, "mine");
        assert_eq!(test.events()[0], "copied");
    }
}

#[test]
fn a_busy_clipboard_is_tried_again_but_not_forever() {
    let mut test = Test::new();
    test.clipboard.state().busy = true;
    test.step(Some("a"));
    test.run(Duration::from_secs(1));
    test.clipboard.state().busy = false;
    test.run(WHILE);
    assert_eq!(test.clipboard.state().text, "a");

    test.clipboard.copy("b");
    test.clipboard.state().busy = true;
    test.run(Duration::from_secs(1));
    test.clipboard.state().busy = false;
    test.run(WHILE);
    assert_eq!(test.events(), ["copied", r#"read Some("b")"#]);

    test.clipboard.copy("c");
    test.clipboard.state().busy = true;
    test.run(WHILE);
    let reads = test.reads();
    test.run(WHILE);
    assert_eq!(test.reads(), reads);
    assert_eq!(test.events(), ["copied", "read None"]);
    test.step(Some("d"));
    test.run(WHILE);
    test.clipboard.state().busy = false;
    test.run(WHILE);
    assert_eq!(test.clipboard.state().text, "c");
}

/// the thread itself
#[test]
fn the_watcher_follows_its_switches_and_ends() {
    const TIMEOUT: Duration = Duration::from_secs(10);
    let clipboard = Fake::default();
    let (events_tx, events) = mpsc::channel();
    let watcher = Watcher::spawn(clipboard.clone(), move |event| {
        let _ = events_tx.send(event);
    })
    .unwrap();
    clipboard.copy("a");
    assert!(events.recv_timeout(2 * POLL).is_err(), "switched off");

    watcher.set_wanted(true);
    watcher.set_enabled(true);
    let next = || events.recv_timeout(TIMEOUT).unwrap();
    assert!(matches!(next(), Event::Access(Access::Allowed)));
    thread::sleep(POLL);
    clipboard.copy("b");
    assert!(matches!(next(), Event::Copied { .. }));
    assert!(matches!(next(), Event::Read { text: Some(text), .. } if text == "b"));

    watcher.write("c".into());
    let start = Instant::now();
    while clipboard.state().text != "c" {
        assert!(start.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(5));
    }
    drop(watcher);
    let end = events.recv_timeout(TIMEOUT);
    assert!(matches!(end, Err(mpsc::RecvTimeoutError::Disconnected)));
}
