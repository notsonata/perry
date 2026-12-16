//! A timer that is precise to about a millisecond on Windows, where tokio's follows the system
//! tick of 15.6 ms.
//!
//! The standard library's `sleep` uses a high-resolution waitable timer there, which raises
//! nothing for the rest of the system. It blocks, so it runs on a thread of its own, which only
//! ever sleeps: what is due is done by the task that waits. Without a request the thread waits
//! for one and uses no CPU.

use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use tokio::sync::oneshot;

struct Request {
    at: Instant,
    done: oneshot::Sender<()>,
}

/// The thread ends when the last clone is dropped. It serves one request after the other, so
/// only one task should use it.
#[derive(Clone)]
pub(crate) struct Timer {
    requests: mpsc::Sender<Request>,
}

impl Timer {
    pub(crate) fn new() -> Self {
        let (requests, pending) = mpsc::channel::<Request>();
        let thread = thread::Builder::new()
            .name("playout-timer".into())
            .spawn(move || {
                for Request { at, done } in pending {
                    thread::sleep(at.saturating_duration_since(Instant::now()));
                    // whoever asked may be gone
                    let _ = done.send(());
                }
            });
        if let Err(e) = thread {
            log::warn!("no thread for the playout timer: {e}");
        }
        Self { requests }
    }

    pub(crate) async fn sleep_until(&self, at: Instant) {
        let (done, wait) = oneshot::channel();
        if self.requests.send(Request { at, done }).is_err() || wait.await.is_err() {
            // without the thread, the less precise timer has to do
            tokio::time::sleep_until(at.into()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn it_waits_at_least_until_the_time_asked_for() {
        let timer = Timer::new();
        for ms in [0, 1, 8, 3] {
            let at = Instant::now() + Duration::from_millis(ms);
            timer.sleep_until(at).await;
            assert!(Instant::now() >= at);
        }
        // a time that has passed is no wait
        timer.sleep_until(Instant::now()).await;
    }

    #[tokio::test]
    async fn without_its_thread_it_still_waits() {
        let (requests, _) = mpsc::channel();
        let timer = Timer { requests };
        let at = Instant::now() + Duration::from_millis(3);
        timer.sleep_until(at).await;
        assert!(Instant::now() >= at);
    }
}
