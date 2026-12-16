//! What the user's hand does while nothing is captured: which buttons it holds, and whether it
//! pushes against an edge with something it drags (Perry, ADR 0008).
//!
//! Pure, so that it is tested on every system. The backends tell it about the buttons of this
//! computer's own mouse or trackpad. Neither input that is emulated for other devices nor that of
//! Perry's file helper (`input_event::FILE_HELPER_MARK`) counts: it is not the user's hand here
//! that will let go.

use std::collections::HashSet;

use input_event::BTN_LEFT;

use crate::Position;

/// The pointer is still at the edge if it is at most this many points or pixels away from it. A
/// hand that pushes is not steady.
pub(crate) const EDGE: i32 = 20;

#[derive(Debug, Default)]
pub(crate) struct Hand {
    /// the buttons that are down, whatever the system believes
    held: HashSet<u32>,
    /// the file helper released the left button for the system
    taken: bool,
    /// the edge the pointer has been at since a push was reported
    at: Option<Position>,
    /// where a push was reported for the button that is still down
    reported: Option<Position>,
}

impl Hand {
    /// A button went down or up. Returns the edge a push was reported at if that is over now.
    pub(crate) fn button(&mut self, button: u32, down: bool) -> Option<Position> {
        if down {
            self.held.insert(button);
        } else {
            self.held.remove(&button);
        }
        if button != BTN_LEFT {
            return None;
        }
        self.taken = false;
        self.at = None;
        self.reported.take()
    }

    /// The file helper released the left button. The user still holds it.
    pub(crate) fn released_by_helper(&mut self) {
        self.taken = self.held.contains(&BTN_LEFT);
    }

    /// Whether the left button is down and no other: those would stay held here if the pointer
    /// crossed.
    pub(crate) fn drags(&self) -> bool {
        self.held.len() == 1 && self.held.contains(&BTN_LEFT)
    }

    /// Whether the pointer may cross as it does without a button. The system believes that none
    /// is down once the file helper has released it, but then only [`Self::cross`] counts.
    pub(crate) fn may_cross(&self) -> bool {
        !self.taken
    }

    /// The pointer moved. `pushed`: the edge with a peer it was moved against, `is_near`: whether
    /// it is still at an edge. Returns the edge if the push is to be reported.
    pub(crate) fn moved(
        &mut self,
        pushed: Option<Position>,
        is_near: impl FnOnce(Position) -> bool,
    ) -> Option<Position> {
        if !self.drags() || self.taken {
            return None;
        }
        if self.at.is_some_and(|at| pushed != Some(at) && !is_near(at)) {
            self.at = None;
        }
        if pushed.is_none() || self.at.is_some() {
            return None;
        }
        self.at = pushed;
        self.reported = pushed;
        pushed
    }

    /// Whether the pointer may cross with what was dragged: the user still holds it, and for the
    /// system nothing is held any more. The release then belongs to the peer.
    pub(crate) fn cross(&self) -> bool {
        self.taken && self.drags()
    }

    /// events may have been missed
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn forget(&mut self) -> Option<Position> {
        let reported = self.reported;
        *self = Self::default();
        reported
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::BTN_RIGHT;

    const EDGE: Option<Position> = Some(Position::Right);

    fn dragging() -> Hand {
        let mut hand = Hand::default();
        assert_eq!(hand.button(BTN_LEFT, true), None);
        hand
    }

    #[test]
    fn a_push_is_reported_once_until_the_edge_is_left() {
        let mut hand = dragging();
        assert_eq!(hand.moved(None, |_| false), None);
        assert_eq!(hand.moved(EDGE, |_| true), EDGE);
        assert_eq!(hand.moved(EDGE, |_| true), None);
        // along the edge and a little away from it
        assert_eq!(hand.moved(None, |_| true), None);
        assert_eq!(hand.moved(EDGE, |_| true), None);
        // away and back
        assert_eq!(hand.moved(None, |_| false), None);
        assert_eq!(hand.moved(EDGE, |_| true), EDGE);
        // the next drag
        assert_eq!(hand.button(BTN_LEFT, false), EDGE);
        assert_eq!(hand.button(BTN_LEFT, true), None);
        assert_eq!(hand.moved(EDGE, |_| true), EDGE);
    }

    #[test]
    fn letting_go_is_reported_also_away_from_the_edge_and_once() {
        let mut hand = dragging();
        assert_eq!(hand.moved(EDGE, |_| true), EDGE);
        assert_eq!(hand.moved(None, |_| false), None);
        assert_eq!(hand.button(BTN_LEFT, false), EDGE);
        assert_eq!(hand.button(BTN_LEFT, false), None);
    }

    #[test]
    fn only_the_left_button_alone_drags() {
        let mut hand = Hand::default();
        assert_eq!(hand.moved(EDGE, |_| true), None);
        hand.button(BTN_RIGHT, true);
        assert_eq!(hand.moved(EDGE, |_| true), None);
        hand.button(BTN_LEFT, true);
        assert_eq!(hand.moved(EDGE, |_| true), None);
        hand.button(BTN_RIGHT, false);
        assert_eq!(hand.moved(EDGE, |_| true), EDGE);
    }

    #[test]
    fn the_pointer_crosses_only_with_what_the_helper_took_and_the_user_holds() {
        let mut hand = dragging();
        hand.moved(EDGE, |_| true);
        // the system still drags it
        assert!(hand.may_cross() && !hand.cross());
        hand.released_by_helper();
        assert!(!hand.may_cross() && hand.cross());
        assert_eq!(hand.moved(None, |_| false), None);
        assert_eq!(hand.moved(EDGE, |_| true), None, "it is taken already");
        hand.button(BTN_RIGHT, true);
        assert!(!hand.cross());
        hand.button(BTN_RIGHT, false);
        assert_eq!(hand.button(BTN_LEFT, false), EDGE);
        assert!(hand.may_cross() && !hand.cross());
        // a release by the helper that comes late does not matter
        hand.released_by_helper();
        assert!(hand.may_cross() && !hand.cross());
    }
}
