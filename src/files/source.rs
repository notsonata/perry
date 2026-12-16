//! A drag that leaves this device: from the push against the edge until the user lets go.
//!
//! Pure, the caller passes the time in. [`crate::capture`] does what it says.

use input_capture::CaptureHandle;
use input_event::{BTN_LEFT, Event, PointerEvent};
use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    time::{Duration, Instant},
};

/// How long the file helper may take to take a drag over.
const TAKE: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub(crate) struct Source(Option<Drag>);

#[derive(Debug)]
struct Drag {
    id: u64,
    client: CaptureHandle,
    stage: Stage,
}

#[derive(Debug, PartialEq)]
enum Stage {
    /// the file helper was asked at this time
    Offered(Instant),
    /// it took the drag over, and the capture was asked to cross
    Crossing,
    /// meanwhile the capture was released: the pointer has to stay
    Aborted,
    /// the client was entered, and the user still holds the button
    Away,
}

/// what the capture of a client begins with
#[derive(Debug, PartialEq)]
pub(crate) enum Crossed {
    WithoutDrag,
    With(u64),
    /// it has to be released at once
    Aborted,
}

impl Source {
    /// The user pushes against the edge to `client`. Returns the number of the drag to ask the
    /// file helper about, unless it is still busy with the last one.
    pub(crate) fn pushed(&mut self, client: CaptureHandle, now: Instant) -> Option<u64> {
        let is_busy = self.0.as_ref().is_some_and(|drag| match drag.stage {
            Stage::Offered(at) => now.saturating_duration_since(at) < TAKE,
            _ => true,
        });
        if is_busy {
            return None;
        }
        // every `RandomState` is seeded by the system
        let id = RandomState::new().build_hasher().finish();
        self.0 = Some(Drag {
            id,
            client,
            stage: Stage::Offered(now),
        });
        Some(id)
    }

    /// The file helper has taken the drag over. Returns the client to cross to, or `None` if it
    /// is too late for that.
    pub(crate) fn take(&mut self, id: u64, now: Instant) -> Option<CaptureHandle> {
        let drag = self.0.as_mut().filter(|drag| drag.id == id)?;
        let Stage::Offered(at) = drag.stage else {
            return None;
        };
        if now.saturating_duration_since(at) >= TAKE {
            self.0 = None;
            return None;
        }
        drag.stage = Stage::Crossing;
        Some(drag.client)
    }

    /// It is none of files.
    pub(crate) fn leave(&mut self, id: u64) {
        self.0
            .take_if(|drag| drag.id == id && matches!(drag.stage, Stage::Offered(_)));
    }

    /// The user let go before the pointer crossed, or it cannot cross. Like the functions below,
    /// it returns the drag if the file helper has to be told that it is over.
    pub(crate) fn let_go(&mut self) -> Option<u64> {
        let drag = self.0.take_if(|drag| drag.stage != Stage::Away)?;
        (drag.stage == Stage::Crossing).then_some(drag.id)
    }

    /// The capture of `client` began.
    pub(crate) fn crossed(&mut self, client: CaptureHandle) -> Crossed {
        match &mut self.0 {
            Some(drag) if drag.client == client && drag.stage == Stage::Crossing => {
                drag.stage = Stage::Away;
                Crossed::With(drag.id)
            }
            Some(drag) if drag.stage == Stage::Aborted => {
                self.0 = None;
                Crossed::Aborted
            }
            _ => {
                self.0 = None;
                Crossed::WithoutDrag
            }
        }
    }

    /// This was sent to the client.
    pub(crate) fn sent(&mut self, event: &Event) {
        if let Event::Pointer(PointerEvent::Button {
            button: BTN_LEFT,
            state: 0,
            ..
        }) = event
        {
            self.0.take_if(|drag| drag.stage == Stage::Away);
        }
    }

    /// The capture was released.
    pub(crate) fn released(&mut self) -> Option<u64> {
        let drag = self.0.as_mut()?;
        let id = drag.id;
        match drag.stage {
            Stage::Crossing => drag.stage = Stage::Aborted,
            Stage::Away => self.0 = None,
            Stage::Offered(_) | Stage::Aborted => return None,
        }
        Some(id)
    }

    /// The capture starts anew, or `client` is gone: nothing more will be heard.
    pub(crate) fn reset(&mut self, client: Option<CaptureHandle>) -> Option<u64> {
        let is_meant = |drag: &mut Drag| client.is_none_or(|client| drag.client == client);
        let drag = self.0.take_if(is_meant)?;
        matches!(drag.stage, Stage::Crossing | Stage::Away).then_some(drag.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn left(state: u32) -> Event {
        Event::Pointer(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state,
        })
    }

    fn crossing(now: Instant) -> (Source, u64) {
        let mut source = Source::default();
        let id = source.pushed(1, now).unwrap();
        assert_eq!(source.take(id, now), Some(1));
        (source, id)
    }

    #[test]
    fn a_drag_goes_along_and_ends_with_the_release() {
        let now = Instant::now();
        let (mut source, id) = crossing(now);
        assert_eq!(source.pushed(1, now), None);
        assert_eq!(source.take(id, now), None, "only once");
        assert_eq!(source.crossed(1), Crossed::With(id));
        assert_eq!(source.let_go(), None);
        source.sent(&left(0));
        assert_eq!(source.released(), None);
        // the next one
        let next = source.pushed(1, now).unwrap();
        assert_ne!(next, id);
    }

    #[test]
    fn the_helper_has_two_seconds() {
        let now = Instant::now();
        let mut source = Source::default();
        let id = source.pushed(1, now).unwrap();
        assert_eq!(source.pushed(1, now + 1999 * MS), None);
        assert_eq!(source.take(id ^ 1, now), None);
        assert_eq!(source.take(id, now + 2000 * MS), None);
        let id = source.pushed(1, now).unwrap();
        let next = source.pushed(2, now + 2000 * MS).unwrap();
        assert_eq!(source.take(id, now + 2000 * MS), None);
        assert_eq!(source.take(next, now + 2001 * MS), Some(2));
    }

    #[test]
    fn what_is_left_or_let_go_is_forgotten() {
        let now = Instant::now();
        let mut source = Source::default();
        let id = source.pushed(1, now).unwrap();
        source.leave(id ^ 1);
        assert_eq!(source.pushed(1, now), None);
        source.leave(id);
        assert_eq!(source.take(id, now), None);
        let id = source.pushed(1, now).unwrap();
        assert_eq!(source.let_go(), None);
        assert_eq!(source.take(id, now), None);
        // after it was taken over, the helper has to know
        let (mut source, id) = crossing(now);
        source.leave(id);
        assert_eq!(source.let_go(), Some(id));
        assert_eq!(source.let_go(), None);
    }

    #[test]
    fn the_end_of_the_visit_ends_the_drag() {
        let now = Instant::now();
        let (mut source, id) = crossing(now);
        source.crossed(1);
        source.sent(&left(1));
        assert_eq!(source.released(), Some(id));
        assert_eq!(source.released(), None);
    }

    #[test]
    fn a_release_of_the_capture_overtakes_the_crossing() {
        let now = Instant::now();
        let (mut source, id) = crossing(now);
        assert_eq!(source.released(), Some(id));
        assert_eq!(source.released(), None);
        assert_eq!(source.crossed(1), Crossed::Aborted);
        assert_eq!(source.crossed(1), Crossed::WithoutDrag);
        // or the user let go
        let (mut source, _) = crossing(now);
        source.released();
        assert_eq!(source.let_go(), None);
        assert_eq!(source.crossed(1), Crossed::WithoutDrag);
    }

    #[test]
    fn a_client_that_is_gone_takes_its_drag_along() {
        let now = Instant::now();
        let (mut source, id) = crossing(now);
        assert_eq!(source.reset(Some(2)), None);
        assert_eq!(source.reset(Some(1)), Some(id));
        let offered = source.pushed(1, now).unwrap();
        assert_eq!(source.reset(None), None);
        assert_eq!(source.take(offered, now), None);
    }
}
