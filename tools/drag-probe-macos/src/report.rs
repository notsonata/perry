//! Times, log lines and the block of results.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, OnceLock},
    time::Instant,
};

static START: OnceLock<Instant> = OnceLock::new();
/// when something happened for the first time, in ms
static MARKS: Mutex<BTreeMap<&'static str, f64>> = Mutex::new(BTreeMap::new());
static ANSWERS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Lock, also after a panic elsewhere: the clean-up must always work.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn now() -> f64 {
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.
}

pub fn log(text: impl AsRef<str>) {
    println!("{:9.1} ms  {}", now(), text.as_ref());
}

/// Remember when `name` happened first, without a line on the terminal (for callbacks that must
/// not wait). Returns whether it was the first time.
pub fn mark_quietly(name: &'static str) -> bool {
    let time = now();
    let mut marks = lock(&MARKS);
    let first = !marks.contains_key(name);
    marks.entry(name).or_insert(time);
    first
}

pub fn mark(name: &'static str) {
    if mark_quietly(name) {
        log(name);
    }
}

pub fn marked(name: &str) -> Option<f64> {
    lock(&MARKS).get(name).copied()
}

/// The time from one mark to another.
pub fn between(from: &str, to: &str) -> String {
    match (marked(from), marked(to)) {
        (Some(from), Some(to)) => format!("{:.1} ms", to - from),
        (None, _) => format!("not measured ({from}: never)"),
        (_, None) => format!("NEVER ({to})"),
    }
}

pub fn answer(question: impl Into<String>, answer: impl Into<String>) {
    lock(&ANSWERS).push((question.into(), answer.into()));
}

pub fn print_results(title: &str, by_eye: &[&str]) {
    println!("\n======== RESULTS, copy from here ========");
    println!("{title}");
    for (question, answer) in lock(&ANSWERS).iter() {
        println!("- {question}: {answer}");
    }
    if !by_eye.is_empty() {
        println!("Please fill in what you saw:");
        for question in by_eye {
            println!("- {question} ->");
        }
    }
    println!("======== to here ========");
}
