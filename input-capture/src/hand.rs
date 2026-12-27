//! What the hands on the mouse buttons do: which buttons they hold, whether something is pushed
//! against an edge with them, and whether the pointer may cross with it (Perry, ADR 0008).
//!
//! Pure, so that it is tested on every system. The backends tell it about every button, also
//! while something is captured. There are two hands ([`Holder`]): the user's here, and that of a
//! peer whose input is emulated here. Only one of them alone can drag something to a peer. What
//! Perry's file helper injects (`input_event::FILE_HELPER_MARK`) is neither.

use std::collections::HashSet;

use input_event::BTN_LEFT;

use crate::{CaptureEvent, Holder, Position};

/// The pointer is still at the edge if it is at most this many points or pixels away from it. A
/// hand that pushes is not steady.
pub(crate) const EDGE: i32 = 20;

#[derive(Debug, Default)]
pub(crate) struct Hand {
    /// the buttons that are down by the user's hand, whatever the system believes
    own: HashSet<u32>,
    /// those that are down for a peer
    emulated: HashSet<u32>,
    /// whose left button the file helper released for the system
    taken: Option<Holder>,
    /// the edge the pointer has been at since a push was reported
    at: Option<Position>,
    /// where a push was reported for the button that is still down
    reported: Option<Position>,
    /// the own left button is to be reported
    watched: bool,
    /// what was reported about it last
    told: Option<bool>,
}

impl Hand {
    fn held(&self, holder: Holder) -> &HashSet<u32> {
        match holder {
            Holder::Own => &self.own,
            Holder::Peer => &self.emulated,
        }
    }

    /// A button went down or up. Returns the edge a push was reported at if that is over now.
    pub(crate) fn button(&mut self, holder: Holder, button: u32, down: bool) -> Option<Position> {
        let held = match holder {
            Holder::Own => &mut self.own,
            Holder::Peer => &mut self.emulated,
        };
        if down {
            held.insert(button);
        } else {
            held.remove(&button);
        }
        if button != BTN_LEFT {
            return None;
        }
        self.taken.take_if(|taken| *taken == holder);
        self.at = None;
        self.reported.take()
    }

    /// To be asked before [`Self::button`], while something is captured. Whether this is the
    /// release of what the pointer crossed with for a peer. The system has seen a release
    /// already, and the peer is where the pointer is now: it must not get it as input.
    pub(crate) fn is_spent(&self, holder: Holder, button: u32, down: bool) -> bool {
        holder == Holder::Peer && self.taken == Some(holder) && button == BTN_LEFT && !down
    }

    /// The file helper released the left button. Whoever holds it still does.
    pub(crate) fn released_by_helper(&mut self) {
        self.taken = [Holder::Own, Holder::Peer]
            .into_iter()
            .find(|&holder| self.held(holder).contains(&BTN_LEFT));
    }

    /// Who holds the left button, if it is down and no other: those would stay held here if the
    /// pointer crossed. Nobody if both hands hold something.
    fn dragging(&self) -> Option<Holder> {
        let (holder, held) = match (self.own.is_empty(), self.emulated.is_empty()) {
            (false, true) => (Holder::Own, &self.own),
            (true, false) => (Holder::Peer, &self.emulated),
            _ => return None,
        };
        (held.len() == 1 && held.contains(&BTN_LEFT)).then_some(holder)
    }

    /// whether anybody holds a button
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn holds_any(&self) -> bool {
        !self.own.is_empty() || !self.emulated.is_empty()
    }

    pub(crate) fn drags(&self) -> bool {
        self.dragging().is_some()
    }

    /// Whether the pointer may cross as it does without a button. The system believes that none
    /// is down once the file helper has released it, but then only [`Self::cross`] counts.
    pub(crate) fn may_cross(&self) -> bool {
        self.taken.is_none()
    }

    /// The pointer moved. `pushed`: the edge with a peer it was moved against, `is_near`: whether
    /// it is still at an edge. Returns the edge and who pushes if that is to be reported.
    pub(crate) fn moved(
        &mut self,
        pushed: Option<Position>,
        is_near: impl FnOnce(Position) -> bool,
    ) -> Option<(Position, CaptureEvent)> {
        let holder = self.dragging().filter(|_| self.taken.is_none())?;
        if self.at.is_some_and(|at| pushed != Some(at) && !is_near(at)) {
            self.at = None;
        }
        if pushed.is_none() || self.at.is_some() {
            return None;
        }
        self.at = pushed;
        self.reported = pushed;
        pushed.map(|pos| (pos, CaptureEvent::Pushed(holder)))
    }

    /// Whether the pointer may cross with what was dragged: it is still held, and for the
    /// system nothing is held any more. The release then belongs to the peer.
    pub(crate) fn cross(&self) -> bool {
        self.taken.is_some() && self.taken == self.dragging()
    }

    /// Report the own left button from now on, or not any more.
    pub(crate) fn watch(&mut self, watch: bool) {
        self.watched = watch;
        self.told = None;
    }

    /// What to report about the own left button, if anything. To be asked after everything that
    /// may have changed it, and after a capture has ended: nothing is reported during one,
    /// because a press that is injected then would be captured.
    pub(crate) fn report(&mut self, captured: bool) -> Option<CaptureEvent> {
        if !self.watched || captured {
            return None;
        }
        let holds = Some(self.own.contains(&BTN_LEFT));
        (std::mem::replace(&mut self.told, holds) != holds).then_some(CaptureEvent::Holds(holds))
    }

    /// Events may have been missed. Returns the edge of a push that is over, and what to report
    /// about the own left button.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn forget(&mut self) -> (Option<Position>, Option<CaptureEvent>) {
        let before = std::mem::take(self);
        self.watched = before.watched;
        // nothing is known, so there is nothing to add until the next press
        self.told = before.watched.then_some(false);
        let unknown = before.watched.then_some(CaptureEvent::Holds(None));
        (before.reported, unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::BTN_RIGHT;

    const OWN: Holder = Holder::Own;
    const PEER: Holder = Holder::Peer;

    const EDGE: Option<Position> = Some(Position::Right);

    fn pushed_by(holder: Holder) -> Option<(Position, CaptureEvent)> {
        Some((Position::Right, CaptureEvent::Pushed(holder)))
    }

    fn dragging(holder: Holder) -> Hand {
        let mut hand = Hand::default();
        assert_eq!(hand.button(holder, BTN_LEFT, true), None);
        hand
    }

    #[test]
    fn a_push_is_reported_once_until_the_edge_is_left() {
        for holder in [OWN, PEER] {
            let mut hand = dragging(holder);
            assert_eq!(hand.moved(None, |_| false), None);
            assert_eq!(hand.moved(EDGE, |_| true), pushed_by(holder));
            assert_eq!(hand.moved(EDGE, |_| true), None);
            // along the edge and a little away from it
            assert_eq!(hand.moved(None, |_| true), None);
            assert_eq!(hand.moved(EDGE, |_| true), None);
            // away and back
            assert_eq!(hand.moved(None, |_| false), None);
            assert_eq!(hand.moved(EDGE, |_| true), pushed_by(holder));
            // the next drag
            assert_eq!(hand.button(holder, BTN_LEFT, false), EDGE);
            assert_eq!(hand.button(holder, BTN_LEFT, true), None);
            assert_eq!(hand.moved(EDGE, |_| true), pushed_by(holder));
        }
    }

    #[test]
    fn letting_go_is_reported_also_away_from_the_edge_and_once() {
        for holder in [OWN, PEER] {
            let mut hand = dragging(holder);
            assert_eq!(hand.moved(EDGE, |_| true), pushed_by(holder));
            assert_eq!(hand.moved(None, |_| false), None);
            assert_eq!(hand.button(holder, BTN_LEFT, false), EDGE);
            assert_eq!(hand.button(holder, BTN_LEFT, false), None);
        }
    }

    #[test]
    fn only_the_left_button_alone_drags() {
        for holder in [OWN, PEER] {
            let mut hand = Hand::default();
            assert_eq!(hand.moved(EDGE, |_| true), None);
            hand.button(holder, BTN_RIGHT, true);
            assert_eq!(hand.moved(EDGE, |_| true), None);
            hand.button(holder, BTN_LEFT, true);
            assert_eq!(hand.moved(EDGE, |_| true), None);
            hand.button(holder, BTN_RIGHT, false);
            assert_eq!(hand.moved(EDGE, |_| true), pushed_by(holder));
        }
    }

    #[test]
    fn the_pointer_crosses_only_with_what_the_helper_took_and_the_user_holds() {
        for holder in [OWN, PEER] {
            let mut hand = dragging(holder);
            hand.moved(EDGE, |_| true);
            // the system still drags it
            assert!(hand.may_cross() && !hand.cross());
            hand.released_by_helper();
            assert!(!hand.may_cross() && hand.cross());
            assert_eq!(hand.moved(None, |_| false), None);
            assert_eq!(hand.moved(EDGE, |_| true), None, "it is taken already");
            hand.button(holder, BTN_RIGHT, true);
            assert!(!hand.cross());
            hand.button(holder, BTN_RIGHT, false);
            assert_eq!(hand.button(holder, BTN_LEFT, false), EDGE);
            assert!(hand.may_cross() && !hand.cross());
            // a release by the helper that comes late does not matter
            hand.released_by_helper();
            assert!(hand.may_cross() && !hand.cross());
        }
    }

    #[test]
    fn two_hands_together_drag_nothing() {
        for (holder, other) in [(OWN, PEER), (PEER, OWN)] {
            for button in [BTN_LEFT, BTN_RIGHT] {
                let mut hand = dragging(holder);
                assert_eq!(hand.button(other, button, true), None);
                assert_eq!(hand.moved(EDGE, |_| true), None);
                hand.button(other, button, false);
                assert_eq!(hand.moved(EDGE, |_| true), pushed_by(holder));
                // after the file helper took it over
                hand.released_by_helper();
                let over = hand.button(other, button, true);
                assert_eq!(over, EDGE.filter(|_| button == BTN_LEFT));
                assert!(!hand.cross() && !hand.may_cross());
                hand.button(other, button, false);
                assert!(!hand.may_cross());
                hand.button(holder, BTN_LEFT, false);
                assert!(hand.may_cross());
            }
        }
    }

    #[test]
    fn only_the_release_that_was_left_behind_is_spent() {
        let mut hand = dragging(PEER);
        assert!(!hand.is_spent(PEER, BTN_LEFT, false), "the system waits");
        hand.released_by_helper();
        assert!(!hand.is_spent(PEER, BTN_RIGHT, false));
        assert!(!hand.is_spent(PEER, BTN_LEFT, true));
        assert!(!hand.is_spent(OWN, BTN_LEFT, false));
        assert!(hand.is_spent(PEER, BTN_LEFT, false));
        hand.button(PEER, BTN_LEFT, false);
        assert!(!hand.is_spent(PEER, BTN_LEFT, false), "only once");
        // the release of the own hand is for the peer
        let mut hand = dragging(OWN);
        hand.released_by_helper();
        assert!(!hand.is_spent(OWN, BTN_LEFT, false));
    }

    #[test]
    fn the_own_button_is_reported_once_the_capture_is_given_up() {
        let holds = |holds| Some(CaptureEvent::Holds(Some(holds)));
        let mut hand = dragging(OWN);
        assert_eq!(hand.report(false), None, "nobody asked");
        hand.watch(true);
        assert_eq!(hand.report(true), None);
        assert_eq!(hand.report(false), holds(true));
        assert_eq!(hand.report(false), None);
        // what is injected then, and other buttons, change nothing
        hand.button(PEER, BTN_LEFT, true);
        hand.button(OWN, BTN_RIGHT, true);
        assert_eq!(hand.report(false), None);
        hand.button(OWN, BTN_LEFT, false);
        assert_eq!(hand.report(false), holds(false));
        hand.watch(false);
        hand.button(OWN, BTN_LEFT, true);
        assert_eq!(hand.report(false), None);
        // asked again, it is told again
        hand.watch(true);
        assert_eq!(hand.report(false), holds(true));
        hand.watch(true);
        assert_eq!(hand.report(false), holds(true));
    }

    #[test]
    fn after_missed_events_the_own_button_is_unknown() {
        let mut hand = dragging(OWN);
        assert_eq!(hand.moved(EDGE, |_| true), pushed_by(OWN));
        assert_eq!(hand.forget(), (EDGE, None));
        hand.button(OWN, BTN_LEFT, true);
        hand.watch(true);
        hand.report(false);
        assert_eq!(hand.forget(), (None, Some(CaptureEvent::Holds(None))));
        hand.button(OWN, BTN_LEFT, false);
        assert_eq!(hand.report(false), None);
    }
}
