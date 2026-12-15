//! Event queue between the Windows low-level hook thread and the async consumer.
//!
//! Low-level hook callbacks run inside the input path of the whole desktop. Windows
//! removes a hook that takes longer than `LowLevelHooksTimeout`, so the callback must
//! never wait for the consumer. A bounded channel forces a choice between blocking
//! (hook gets removed) and dropping (a dropped key or button release leaves the key
//! stuck on the peer). This queue avoids both:
//!
//! * `push` takes a mutex that the consumer only holds for a few instructions, never
//!   across an `await`, and never allocates more than one `VecDeque` slot.
//! * Every event is kept, in order, except pointer motion. A motion event that follows
//!   another motion event for the same position with nothing in between is added into
//!   it (the deltas are summed), so a stalled consumer can only ever build up one motion
//!   event between two non-motion events. Key, button, scroll and `Begin` events are
//!   never merged or dropped, and relative order with motion is preserved, so a click
//!   still lands after the motion that preceded it.
//!
//! The queue only grows when the consumer stalls, and then only by human-rate key and
//! button events.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use futures::task::AtomicWaker;
use input_event::{Event, PointerEvent};

use super::{CaptureEvent, Position};

type Item = (Position, CaptureEvent);

struct Shared {
    queue: Mutex<VecDeque<Item>>,
    waker: AtomicWaker,
    /// the sender was dropped (hook thread exited)
    sender_gone: AtomicBool,
    /// the receiver was dropped
    receiver_gone: AtomicBool,
}

pub(crate) struct Sender(Arc<Shared>);

pub(crate) struct Receiver(Arc<Shared>);

pub(crate) fn channel() -> (Sender, Receiver) {
    let shared = Arc::new(Shared {
        queue: Mutex::new(VecDeque::new()),
        waker: AtomicWaker::new(),
        sender_gone: AtomicBool::new(false),
        receiver_gone: AtomicBool::new(false),
    });
    (Sender(Arc::clone(&shared)), Receiver(shared))
}

/// Merges `next` into `last` if both are pointer motion for the same position.
/// Returns whether `next` was absorbed.
fn merge_motion(last: &mut Item, next: &Item) -> bool {
    if last.0 != next.0 {
        return false;
    }
    match (&mut last.1, &next.1) {
        (
            CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { dx, dy, .. })),
            CaptureEvent::Input(Event::Pointer(PointerEvent::Motion {
                dx: ndx, dy: ndy, ..
            })),
        ) => {
            *dx += ndx;
            *dy += ndy;
            true
        }
        _ => false,
    }
}

impl Sender {
    /// Queue an event without ever blocking on the consumer.
    /// Returns `false` if the receiver is gone.
    pub(crate) fn send(&self, pos: Position, event: CaptureEvent) -> bool {
        if self.0.receiver_gone.load(Ordering::Acquire) {
            return false;
        }
        let item = (pos, event);
        {
            let mut queue = self.0.queue.lock().unwrap_or_else(|e| e.into_inner());
            let merged = queue
                .back_mut()
                .is_some_and(|last| merge_motion(last, &item));
            if !merged {
                queue.push_back(item);
            }
        }
        self.0.waker.wake();
        true
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.0.sender_gone.store(true, Ordering::Release);
        self.0.waker.wake();
    }
}

impl Receiver {
    pub(crate) fn poll_recv(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item>> {
        // register before checking so a concurrent `send` cannot be missed
        self.0.waker.register(cx.waker());
        let item = self
            .0
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        match item {
            Some(item) => Poll::Ready(Some(item)),
            // check after the empty read: events pushed before the sender dropped are
            // already in the queue, so empty + gone means finished
            None if self.0.sender_gone.load(Ordering::Acquire) => {
                let mut queue = self.0.queue.lock().unwrap_or_else(|e| e.into_inner());
                Poll::Ready(queue.pop_front())
            }
            None => Poll::Pending,
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.0.receiver_gone.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::task::noop_waker;
    use input_event::KeyboardEvent;

    fn motion(dx: f64, dy: f64) -> CaptureEvent {
        CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { time: 0, dx, dy }))
    }

    fn key(key: u32, state: u8) -> CaptureEvent {
        CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state,
        }))
    }

    fn button(button: u32, state: u32) -> CaptureEvent {
        CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
            time: 0,
            button,
            state,
        }))
    }

    fn drain(rx: &mut Receiver) -> Vec<Item> {
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut out = vec![];
        while let Poll::Ready(Some(item)) = Pin::new(&mut *rx).poll_recv(&mut cx) {
            out.push(item);
        }
        out
    }

    #[test]
    fn consecutive_motion_is_summed() {
        let (tx, mut rx) = channel();
        for _ in 0..1000 {
            assert!(tx.send(Position::Left, motion(1.0, -2.0)));
        }
        assert_eq!(
            drain(&mut rx),
            vec![(Position::Left, motion(1000.0, -2000.0))]
        );
    }

    #[test]
    fn releases_survive_a_motion_flood_and_order_is_kept() {
        let (tx, mut rx) = channel();
        let p = Position::Right;
        tx.send(p, CaptureEvent::Begin);
        tx.send(p, key(29, 1));
        for _ in 0..500 {
            tx.send(p, motion(1.0, 0.0));
        }
        tx.send(p, button(0x110, 1));
        for _ in 0..500 {
            tx.send(p, motion(0.0, 1.0));
        }
        tx.send(p, button(0x110, 0));
        tx.send(p, key(29, 0));
        let got = drain(&mut rx);
        assert_eq!(
            got,
            vec![
                (p, CaptureEvent::Begin),
                (p, key(29, 1)),
                (p, motion(500.0, 0.0)),
                (p, button(0x110, 1)),
                (p, motion(0.0, 500.0)),
                (p, button(0x110, 0)),
                (p, key(29, 0)),
            ]
        );
    }

    #[test]
    fn motion_for_different_positions_is_not_merged() {
        let (tx, mut rx) = channel();
        tx.send(Position::Left, motion(1.0, 1.0));
        tx.send(Position::Right, motion(1.0, 1.0));
        assert_eq!(drain(&mut rx).len(), 2);
    }

    #[test]
    fn identical_non_motion_events_are_never_merged() {
        let (tx, mut rx) = channel();
        for _ in 0..50 {
            tx.send(Position::Left, key(30, 0));
        }
        assert_eq!(drain(&mut rx).len(), 50);
    }

    #[test]
    fn stream_ends_after_sender_drop_once_drained() {
        let (tx, mut rx) = channel();
        tx.send(Position::Left, key(30, 0));
        drop(tx);
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(
            Pin::new(&mut rx).poll_recv(&mut cx),
            Poll::Ready(Some(_))
        ));
        assert!(matches!(
            Pin::new(&mut rx).poll_recv(&mut cx),
            Poll::Ready(None)
        ));
    }

    #[test]
    fn empty_open_queue_is_pending() {
        let (_tx, mut rx) = channel();
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut rx).poll_recv(&mut cx).is_pending());
    }

    #[test]
    fn send_reports_receiver_gone() {
        let (tx, rx) = channel();
        drop(rx);
        assert!(!tx.send(Position::Left, key(30, 0)));
    }
}
