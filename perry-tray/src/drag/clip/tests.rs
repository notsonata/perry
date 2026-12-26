use std::{
    cell::RefCell,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};

use super::{watcher::Monitor, *};

/// what is in a clipboard that only exists in a test
#[derive(Default)]
pub struct Fake {
    count: i64,
    kind: Option<Kind>,
    content: Option<Content>,
    pub files: Vec<PathBuf>,
    pub later: Option<Later>,
    /// how many calls fail as another program uses it
    pub busy: u32,
    pub denied: bool,
}

#[derive(Clone, Default)]
pub struct FakeBoard(Arc<Mutex<Fake>>);

impl FakeBoard {
    pub fn lock(&self) -> MutexGuard<'_, Fake> {
        self.0.lock().unwrap()
    }

    fn set(&self, kind: Kind, content: Option<Content>, files: Vec<PathBuf>) {
        let mut fake = self.lock();
        fake.count += 1;
        fake.kind = Some(kind);
        fake.content = content;
        fake.files = files;
        fake.later = None;
    }

    pub fn copy(&self, content: Content) {
        self.set(Kind::Copied, Some(content), vec![]);
    }

    pub fn copy_files(&self, files: Vec<PathBuf>) {
        self.set(Kind::Copied, None, files);
    }

    /// a short text, which is not the helper's business
    pub fn copy_text(&self) {
        self.set(Kind::Copied, None, vec![]);
    }

    /// put in by somebody who is not the user
    pub fn mark(&self, kind: Kind) {
        self.set(kind, None, vec![]);
    }

    pub fn kind(&self) -> Kind {
        self.lock().kind.unwrap_or(Kind::Empty)
    }

    /// what was put in from another device
    pub fn received(&self) -> Option<Content> {
        let fake = self.lock();
        fake.content
            .clone()
            .filter(|_| fake.kind == Some(Kind::Own))
    }
}

impl Board for FakeBoard {
    fn count(&mut self) -> i64 {
        self.lock().count
    }

    fn kind(&mut self) -> Result<Kind, Failed> {
        Ok(FakeBoard::kind(self))
    }

    fn may_read(&mut self) -> bool {
        !self.lock().denied
    }

    fn read(&mut self) -> Result<Found, Failed> {
        let mut fake = self.lock();
        assert!(!fake.denied);
        if fake.busy > 0 {
            fake.busy -= 1;
            return Err(Failed::Busy);
        }
        Ok(match (&fake.content, &fake.files[..]) {
            (Some(content), _) => Found::Content(content.clone()),
            (None, []) => Found::Nothing,
            (None, files) => Found::Files(files.to_vec()),
        })
    }

    fn put(&mut self, put: &Put) -> Result<(), Failed> {
        {
            let mut fake = self.lock();
            if fake.busy > 0 {
                fake.busy -= 1;
                return Err(Failed::Busy);
            }
        }
        match put {
            Put::Nothing => self.set(Kind::Own, None, vec![]),
            Put::Content(content) => self.set(Kind::Own, Some(content.clone()), vec![]),
            Put::Files(files) => self.set(Kind::Own, None, files.clone()),
            Put::Later(later) => {
                self.set(Kind::Own, None, vec![]);
                self.lock().later = Some(later.clone());
            }
        }
        Ok(())
    }
}

pub fn html(text: &str) -> Content {
    Content {
        text: Some(text.to_owned()),
        html: Some(format!("<b>{text}</b>")),
        ..Default::default()
    }
}

fn is_same(message: &Message) -> bool {
    Message::decode(&message.encode()).as_ref() == Some(message)
}

#[test]
fn messages_survive_the_round_trip() {
    for (drags, clips) in [(true, false), (false, true), (true, true), (false, false)] {
        assert!(is_same(&Message::Hello { drags, clips }));
    }
    assert!(is_same(&Message::Emptied { id: u64::MAX }));
    let all = Content {
        text: Some("ä\n".to_owned()),
        html: Some("<p>".to_owned()),
        rtf: Some(vec![1, 2, 255]),
        png: Some(vec![9; 70_000]),
    };
    for content in [html("a"), all] {
        let age = Duration::from_millis(1234);
        assert!(is_same(&Message::Copied {
            id: 7,
            age,
            content
        }));
    }
}

#[test]
fn messages_from_others_are_not_trusted() {
    let copied = Message::Copied {
        id: 7,
        age: Duration::ZERO,
        content: html("a"),
    };
    let bytes = copied.encode();
    // cut off anywhere, except between the parts
    let between = 17 + 5 + 1;
    for end in (0..bytes.len()).filter(|end| *end != between) {
        assert!(Message::decode(&bytes[..end]).is_none(), "{end}");
    }
    // a part of a later version is skipped
    let mut later = bytes.clone();
    later.extend([200, 0, 0, 0, 2, 1, 1]);
    assert!(Message::decode(&later) == Some(copied));
    // a length that is not there, no text, and nothing that is known
    let start = &bytes[..17];
    for rest in [
        &[TEXT, 255, 255, 255, 255, 1][..],
        &[TEXT, 0, 0, 0, 1, 255],
        &[200, 0, 0, 0, 0],
    ] {
        assert!(Message::decode(&[start, rest].concat()).is_none());
    }
    assert!(Message::decode(&[99, 1, 2]).is_none());
}

#[test]
fn only_what_the_service_does_not_share_is_sent() {
    let text = |text: &str| Some(text.to_owned());
    let image = || Some(vec![1]);
    let never = || panic!("not needed");
    assert!(Content::new(text("short"), None, None, never).is_none());
    assert!(Content::new(None, None, None, || None).is_none());
    assert!(Content::new(text(""), text(""), Some(vec![]), || None).is_none());

    let long = "x".repeat(TEXT_OF_SERVICE + 1);
    assert!(Content::new(Some(long), None, None, never).is_some());
    let content = Content::new(text("a\r\nb"), text("<b>"), None, never).unwrap();
    assert_eq!(content.text.as_deref(), Some("a\nb"));
    // an image next to nothing but a blank
    let content = Content::new(text(" \n"), None, None, image).unwrap();
    assert_eq!(content.png, image());

    let huge = || Some(vec![0; MAX_PART + 1]);
    assert!(Content::new(None, None, None, huge).is_none());
}

/// a monitor whose time is only what the test says
struct Watched {
    board: FakeBoard,
    monitor: Monitor<FakeBoard>,
    now: Instant,
    wall: SystemTime,
    told: RefCell<Vec<Event>>,
}

impl Watched {
    fn new() -> Self {
        let board = FakeBoard::default();
        Self {
            monitor: Monitor::new(board.clone()),
            board,
            now: Instant::now(),
            wall: SystemTime::now(),
            told: RefCell::default(),
        }
    }

    fn enabled() -> Self {
        let mut watched = Self::new();
        watched.watch(true, true);
        watched.pass(1);
        watched
    }

    fn request(&mut self, request: Request) {
        let tell = |event| self.told.borrow_mut().push(event);
        self.monitor.request(request, self.wall, &tell);
    }

    fn watch(&mut self, enabled: bool, wanted: bool) {
        self.request(Request::Watch { enabled, wanted });
    }

    fn put(&mut self, id: u64, copied: Option<SystemTime>, put: Put) {
        self.request(Request::Put { id, copied, put });
    }

    /// let this many seconds go by
    fn pass(&mut self, seconds: u64) {
        let until = self.now + Duration::from_secs(seconds);
        while self.now < until {
            let tell = |event| self.told.borrow_mut().push(event);
            let pause = self.monitor.step(self.now, self.wall, &tell);
            let pause = pause.unwrap_or(until - self.now);
            // also for steps that follow at once
            let pause = pause.max(Duration::from_millis(1));
            self.now += pause;
            self.wall += pause;
        }
    }

    fn told(&mut self) -> Vec<String> {
        let told = self.told.take().into_iter().map(|event| match event {
            Event::Put { id, done } => format!("put {id} {done}"),
            Event::Read { found, .. } => match found {
                Found::Empty => "empty".to_owned(),
                Found::Nothing => "nothing".to_owned(),
                Found::Files(files) => format!("{} files", files.len()),
                Found::Content(content) => content.text.unwrap_or_default(),
            },
        });
        told.collect()
    }
}

#[test]
fn what_is_copied_is_read_once() {
    let mut watched = Watched::new();
    watched.board.copy(html("before"));
    watched.watch(true, true);
    watched.pass(2);
    assert!(watched.told().is_empty(), "it was there before");
    watched.board.copy(html("a"));
    watched.pass(2);
    assert_eq!(watched.told(), ["a"]);
    watched.board.copy_files(vec!["x".into(), "y".into()]);
    watched.pass(2);
    watched.board.copy_text();
    watched.pass(2);
    watched.board.mark(Kind::Private);
    watched.pass(2);
    watched.board.mark(Kind::Empty);
    watched.pass(2);
    assert_eq!(watched.told(), ["2 files", "nothing", "nothing", "empty"]);
    // neither from the service nor from the helper
    watched.board.mark(Kind::Received);
    watched.pass(2);
    watched.board.mark(Kind::Own);
    watched.pass(2);
    assert!(watched.told().is_empty());

    watched.watch(false, true);
    watched.board.copy(html("b"));
    watched.pass(2);
    watched.watch(true, true);
    watched.pass(2);
    assert!(watched.told().is_empty(), "copied while it was off");
}

#[test]
fn it_is_read_when_somebody_wants_it() {
    let mut watched = Watched::new();
    watched.watch(true, false);
    watched.pass(1);
    let copied = watched.wall;
    watched.board.copy(html("a"));
    watched.pass(60);
    assert!(watched.told().is_empty());
    watched.watch(true, true);
    watched.pass(1);
    let Some(Event::Read { at, .. }) = watched.told.borrow_mut().pop() else {
        panic!("not read");
    };
    let late = at.duration_since(copied).unwrap();
    assert!(late < Duration::from_secs(1), "{late:?}");

    watched.request(Request::Again);
    watched.pass(1);
    assert_eq!(watched.told(), ["a"]);
    watched.board.mark(Kind::Received);
    watched.pass(1);
    watched.request(Request::Again);
    watched.pass(1);
    assert!(watched.told().is_empty(), "it is not there any more");
}

#[test]
fn reading_waits_for_other_programs_and_for_permission() {
    let mut watched = Watched::enabled();
    watched.board.lock().busy = 3;
    watched.board.copy(html("a"));
    watched.pass(2);
    assert_eq!(watched.told(), ["a"]);
    watched.board.lock().denied = true;
    watched.board.copy(html("b"));
    watched.pass(10);
    assert!(watched.told().is_empty());
    watched.board.lock().denied = false;
    watched.pass(1);
    assert_eq!(watched.told(), ["b"]);
    watched.board.lock().busy = 1000;
    watched.board.copy(html("c"));
    watched.pass(20);
    assert_eq!(watched.told(), ["nothing"], "given up");
}

#[test]
fn the_last_copy_wins() {
    let mut watched = Watched::enabled();
    watched.pass(5);
    let earlier = watched.wall;
    watched.pass(5);
    watched.board.copy(html("here"));
    // it has not even been noticed yet
    watched.put(1, Some(earlier), Put::Content(html("there")));
    watched.pass(1);
    assert_eq!(watched.told(), ["put 1 false", "here"]);
    let later = watched.wall;
    watched.board.lock().busy = 5;
    watched.put(2, Some(later), Put::Content(html("there")));
    watched.pass(1);
    assert_eq!(watched.told(), ["put 2 true"]);
    assert!(watched.board.received() == Some(html("there")));
    // from the service, which does not say when it was copied
    watched.board.mark(Kind::Received);
    watched.pass(1);
    watched.put(3, Some(watched.wall), Put::Files(vec!["x".into()]));
    watched.pass(1);
    assert_eq!(watched.told(), ["put 3 true"]);
    assert_eq!(watched.board.lock().files.len(), 1);
}

#[test]
fn files_only_come_where_they_are_waited_for() {
    let mut watched = Watched::enabled();
    watched.put(1, Some(watched.wall), Put::Nothing);
    watched.pass(1);
    watched.put(1, None, Put::Files(vec!["x".into()]));
    watched.pass(1);
    assert_eq!(watched.told(), ["put 1 true", "put 1 true"]);
    watched.put(2, None, Put::Files(vec!["y".into()]));
    watched.pass(1);
    assert_eq!(watched.told(), ["put 2 false"]);

    // something was copied meanwhile
    watched.put(3, Some(watched.wall), Put::Nothing);
    watched.pass(1);
    watched.board.copy(html("a"));
    watched.put(3, None, Put::Files(vec!["x".into()]));
    watched.pass(1);
    assert_eq!(watched.told(), ["put 3 true", "put 3 false", "a"]);
    assert_eq!(FakeBoard::kind(&watched.board), Kind::Copied);
}

#[test]
fn only_what_was_put_in_is_cleared() {
    let mut watched = Watched::enabled();
    watched.put(1, Some(watched.wall), Put::Content(html("a")));
    watched.pass(1);
    watched.request(Request::Clear(2));
    watched.pass(1);
    assert!(watched.board.received().is_some());
    watched.request(Request::Clear(1));
    watched.pass(1);
    assert!(watched.board.received().is_none());

    watched.put(1, Some(watched.wall), Put::Content(html("a")));
    watched.pass(1);
    watched.board.copy(html("mine"));
    watched.request(Request::Clear(1));
    watched.pass(1);
    assert_eq!(watched.told(), ["put 1 true", "put 1 true", "mine"]);
    assert_eq!(FakeBoard::kind(&watched.board), Kind::Copied);
    // nothing is left undone when it is switched off
    watched.board.lock().busy = 1000;
    watched.put(4, Some(watched.wall), Put::Nothing);
    watched.pass(1);
    watched.watch(false, false);
    assert_eq!(watched.told(), ["put 4 false"]);
}
