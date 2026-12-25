//! What is typed on the other device must not end up in the log: the dummy backend is
//! what the Mac falls back to without the Accessibility permission. Its own test binary,
//! because the logger is global.

use input_emulation::{Backend, InputEmulation};
use input_event::{Event, KeyboardEvent};
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::sync::Mutex;

static RECORDS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());
static LOGGER: Capture = Capture;

struct Capture;

impl Log for Capture {
    fn enabled(&self, _: &Metadata) -> bool {
        true
    }

    fn log(&self, record: &Record) {
        let line = (record.level(), record.args().to_string());
        RECORDS.lock().unwrap().push(line);
    }

    fn flush(&self) {}
}

#[tokio::test]
async fn typed_keys_are_not_logged_above_trace() {
    log::set_logger(&LOGGER).unwrap();
    // `trace` is not asked for: nothing may show up at `debug` or above
    log::set_max_level(LevelFilter::Debug);

    let mut emulation = InputEmulation::new(Some(Backend::Dummy), Default::default())
        .await
        .unwrap();
    emulation.create(1).await;
    // KEY_A, pressed and released
    for state in [1, 0] {
        let key = Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: 30,
            state,
        });
        emulation.consume(key, 1).await.unwrap();
    }
    emulation.terminate().await;

    let records = RECORDS.lock().unwrap();
    let warnings = records.iter().filter(|(level, _)| *level == Level::Warn);
    assert_eq!(warnings.count(), 1, "{records:?}");
    for (level, line) in records.iter() {
        let lowercase = line.to_lowercase();
        assert!(
            !lowercase.contains("key") && !lowercase.contains("event:"),
            "{level}: {line}"
        );
    }
}
