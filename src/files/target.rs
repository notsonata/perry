//! A drag that arrives at this device. Sits between the input of the peers and the emulation,
//! and passes everything on at once unless there is a drag.
//!
//! Pure: the caller passes the time in, calls [`Target::tick`] at [`Target::next_deadline`], and
//! carries out what [`Target::take_output`] returns, in this order.
//!
//! | Stage | Until | Buttons and keys of the peer |
//! |---|---|---|
//! | `Arrived` | `DragReady`, at most [`READY`] | kept back |
//! | `Pressed`: the left button is down here | `DragRuns`, at most [`RUN`] | kept back |
//! | `Running` | the peer releases the left button | passed on |
//! | `Cancelling`: only once the button was pressed | `DragEnded`, at most [`CANCEL`] | wait |
//!
//! The button may also be held by this device's own user, who controlled the peer until the drag
//! came back from there. Then it is the same, except for the release:
//!
//! - The capture tells about the own button once it has given up, see [`Target::own_hand`].
//!   `Arrived` waits for that as well: before, the press would be captured.
//! - The system has seen the release when it is reported. Until the drag runs, it is kept back
//!   like that of a peer. Afterwards it has dropped by itself, and what is injected then only
//!   releases what was pressed here.
//! - The left button of the peer means nothing.
//!
//! In both cases:
//!
//! - Movement and scrolling never wait.
//! - **Nothing is dropped by accident:** except for the user's own release, the button goes up
//!   only after the file helper has ended the drag or had [`CANCEL`] to do so. Whatever else
//!   would release it (the end of the visit, other settings) waits as well.
//! - **Nothing stays held:** every stage but `Running` has a limit, and that ends with the visit.
//! - The peer's user may still hold a button whose press was dropped or that was released here.
//!   Its release is not passed on.

use input_emulation::PeerSettings;
use input_event::{BTN_LEFT, Event, KeyboardEvent, PointerEvent, scancode};
use std::{
    collections::HashSet,
    net::SocketAddr,
    time::{Duration, Instant},
};

/// for the helper to show its card
const READY: Duration = Duration::from_millis(500);
/// for the native drag to begin after the press
const RUN: Duration = Duration::from_millis(500);
/// for the helper to cancel the native drag
pub(crate) const CANCEL: Duration = Duration::from_millis(200);

/// what comes from the peers, in order
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Input {
    /// a visit begins
    Enter(SocketAddr),
    /// The pointer brings the files of this drag. `possible`: whether input can be emulated.
    Drag {
        addr: SocketAddr,
        drag: u64,
        /// this device's own user holds the button, not that of the peer
        yours: bool,
        possible: bool,
    },
    Event(SocketAddr, Event),
    End(SocketAddr, End),
    Settings(SocketAddr, Option<PeerSettings>),
}

/// how a visit ends
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum End {
    /// the peer has left
    Remove,
    /// control was taken back
    ReleaseKeys,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Output {
    /// For the emulation. Never [`Input::Drag`].
    Emulate(Input),
    /// for the file helper
    Arrived {
        addr: SocketAddr,
        drag: u64,
    },
    Cancelled {
        drag: u64,
    },
}

#[derive(Debug, Default)]
pub(crate) struct Target {
    /// the file helper is ready
    helper: bool,
    drag: Option<Drag>,
    /// visits without any input yet: only there a drag may begin
    fresh: HashSet<SocketAddr>,
    /// buttons whose release is not to be passed on
    swallow: HashSet<(SocketAddr, u32)>,
    /// what was last reported about the own left button during this drag
    own_hand: Option<bool>,
    out: Vec<Output>,
}

#[derive(Debug)]
struct Drag {
    id: u64,
    addr: SocketAddr,
    /// this device's own user holds the button
    yours: bool,
    /// the release of the left button has not arrived yet
    user_holds: bool,
    stage: Stage,
    /// Settings that came since the press. New ones release everything.
    settings: Option<Input>,
}

#[derive(Debug)]
enum Stage {
    Arrived {
        until: Instant,
        kept: Vec<Event>,
        /// the helper shows its card
        card: bool,
    },
    Pressed {
        until: Instant,
        kept: Vec<Event>,
    },
    Running,
    Cancelling {
        until: Instant,
        later: Vec<Input>,
    },
}

fn left_button(state: u32) -> Event {
    Event::Pointer(PointerEvent::Button {
        time: 0,
        button: BTN_LEFT,
        state,
    })
}

/// the button an event is about, and whether it goes down
fn button_of(event: &Event) -> Option<(u32, bool)> {
    match *event {
        Event::Pointer(PointerEvent::Button { button, state, .. }) => Some((button, state != 0)),
        _ => None,
    }
}

/// movement or scrolling
fn is_movement(event: &Event) -> bool {
    matches!(event, Event::Pointer(_)) && button_of(event).is_none()
}

fn is_escape_press(event: &Event) -> bool {
    const ESCAPE: u32 = scancode::Linux::KeyEsc as u32;
    matches!(event, Event::Keyboard(KeyboardEvent::Key { key: ESCAPE, state, .. }) if *state != 0)
}

impl Target {
    pub(crate) fn take_output(&mut self) -> Vec<Output> {
        if self.drag.is_none() {
            // only reported during a drag, so it is outdated by the next one
            self.own_hand = None;
        }
        std::mem::take(&mut self.out)
    }

    /// Whether a drag is under way. The pointer has to stay on this device meanwhile.
    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Whether there is one that this device's own user holds.
    pub(crate) fn is_own(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.yours)
    }

    /// when [`Self::tick`] has to be called
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        match self.drag.as_ref()?.stage {
            Stage::Arrived { until, .. }
            | Stage::Pressed { until, .. }
            | Stage::Cancelling { until, .. } => Some(until),
            Stage::Running => None,
        }
    }

    pub(crate) fn tick(&mut self, now: Instant) {
        if self.next_deadline().is_none_or(|until| until > now) {
            return;
        }
        match self.drag.as_ref().map(|drag| &drag.stage) {
            Some(Stage::Cancelling { .. }) => self.finish(now),
            _ => self.cancel(now),
        }
    }

    pub(crate) fn input(&mut self, input: Input, now: Instant) {
        if let Some(Stage::Cancelling { later, .. }) = self.drag.as_mut().map(|d| &mut d.stage) {
            if !matches!(&input, Input::Event(_, event) if is_movement(event)) {
                return later.push(input);
            }
        }
        match input {
            Input::Enter(addr) => {
                if self.is_drag_of(addr) {
                    // its end was not reported
                    self.input(Input::End(addr, End::ReleaseKeys), now);
                    return self.input(Input::Enter(addr), now);
                }
                self.fresh.insert(addr);
                self.swallow.retain(|(a, _)| *a != addr);
                self.emulate(input);
            }
            Input::Drag {
                addr,
                drag,
                yours,
                possible,
            } => {
                if !self.fresh.remove(&addr) {
                    log::debug!("ignoring a drag from {addr} in the middle of a visit");
                } else if !possible || !self.helper || self.is_dragging() {
                    log::info!("{addr} brings a drag, but it cannot be taken over");
                    self.swallow.insert((addr, BTN_LEFT));
                } else {
                    if yours {
                        // the peer pressed it for us and may still release it
                        self.swallow.insert((addr, BTN_LEFT));
                    }
                    self.drag = Some(Drag {
                        id: drag,
                        addr,
                        yours,
                        user_holds: true,
                        stage: Stage::Arrived {
                            until: now + READY,
                            kept: vec![],
                            card: false,
                        },
                        settings: None,
                    });
                    self.out.push(Output::Arrived { addr, drag });
                    self.own_hand(self.own_hand, now);
                }
            }
            Input::Event(addr, event) => {
                self.fresh.remove(&addr);
                self.event(addr, event, now);
            }
            Input::End(addr, _) => {
                self.fresh.remove(&addr);
                if self.is_drag_of(addr) {
                    self.cancel(now);
                    if self.is_dragging() {
                        // waits for the helper
                        return self.input(input, now);
                    }
                }
                self.swallow.retain(|(a, _)| *a != addr);
                self.emulate(input);
            }
            Input::Settings(addr, _) => match &mut self.drag {
                Some(Drag {
                    addr: dragging,
                    stage: Stage::Pressed { .. } | Stage::Running,
                    settings,
                    ..
                }) if *dragging == addr => *settings = Some(input),
                _ => self.emulate(input),
            },
        }
    }

    fn event(&mut self, addr: SocketAddr, event: Event, now: Instant) {
        if let Some((button, down)) = button_of(&event) {
            if self.swallow.remove(&(addr, button)) && !down {
                return;
            }
        }
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.addr == addr) else {
            return self.emulate(Input::Event(addr, event));
        };
        if is_movement(&event) {
            return self.emulate(Input::Event(addr, event));
        }
        if let (true, Some((BTN_LEFT, down))) = (drag.yours, button_of(&event)) {
            if down {
                self.swallow.insert((addr, BTN_LEFT));
            }
            return;
        }
        if is_escape_press(&event) {
            // Not passed on: on Windows it would not cancel the drag, but reach a program.
            return self.cancel(now);
        }
        let let_go = button_of(&event) == Some((BTN_LEFT, false));
        drag.user_holds &= !let_go;
        match &mut drag.stage {
            Stage::Arrived { kept, .. } | Stage::Pressed { kept, .. } => kept.push(event),
            // only movement gets here, see `input`
            Stage::Cancelling { .. } => {}
            Stage::Running => {
                self.emulate(Input::Event(addr, event));
                if let_go {
                    self.dropped();
                }
            }
        }
    }

    fn dropped(&mut self) {
        let settings = self.drag.take().and_then(|drag| drag.settings);
        settings.into_iter().for_each(|s| self.emulate(s));
    }

    /// The capture has nothing captured any more and tells whether the left button of this
    /// device's own mouse is down: at first, and whenever it changes. `None`: it cannot tell.
    /// To be reported while [`Self::is_dragging`].
    pub(crate) fn own_hand(&mut self, holds: Option<bool>, now: Instant) {
        let before = std::mem::replace(&mut self.own_hand, holds);
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.yours) else {
            return;
        };
        match holds {
            Some(true) => self.press(now),
            Some(false) => {
                drag.user_holds = false;
                match drag.stage {
                    // the user let go before the drag was here
                    Stage::Arrived { .. } if before != Some(true) => self.cancel(now),
                    Stage::Running => self.release(),
                    _ => {}
                }
            }
            // nothing told us yet
            None if before.is_none() && matches!(drag.stage, Stage::Arrived { .. }) => {}
            // the release would be missed
            None => self.cancel(now),
        }
    }

    /// The own hand has let go, and the native drag runs.
    fn release(&mut self) {
        if let Some(Drag { addr, .. }) = self.drag {
            self.emulate(Input::Event(addr, left_button(0)));
            self.dropped();
        }
    }

    pub(crate) fn set_helper(&mut self, ready: bool, now: Instant) {
        self.helper = ready;
        if !ready {
            // Its drag may end with it or not. It gets the same time as if it were there.
            self.cancel(now);
        }
    }

    /// the helper shows its card
    pub(crate) fn ready(&mut self, id: u64, now: Instant) {
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.id == id) else {
            return;
        };
        if let Stage::Arrived { card, .. } = &mut drag.stage {
            *card = true;
            self.press(now);
        }
    }

    /// Press the button once everything is ready for it.
    fn press(&mut self, now: Instant) {
        let Some(drag) = &mut self.drag else { return };
        // Whether it still holds does not matter: a release is kept back.
        let is_released = !drag.yours || self.own_hand.is_some();
        if let Stage::Arrived { kept, card, .. } = &mut drag.stage {
            if *card && is_released {
                let kept = std::mem::take(kept);
                let until = now + RUN;
                drag.stage = Stage::Pressed { until, kept };
                let addr = drag.addr;
                self.emulate(Input::Event(addr, left_button(1)));
            }
        }
    }

    /// the native drag has begun
    pub(crate) fn runs(&mut self, id: u64, now: Instant) {
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.id == id) else {
            return;
        };
        if let Stage::Pressed { kept, .. } = &mut drag.stage {
            let (addr, kept) = (drag.addr, std::mem::take(kept));
            let let_go = drag.yours && !drag.user_holds;
            drag.stage = Stage::Running;
            for event in kept {
                self.event(addr, event, now);
            }
            if let_go {
                self.release();
            }
        }
    }

    /// the native drag is over, or there will be none
    pub(crate) fn ended(&mut self, id: u64, now: Instant) {
        if self.drag.as_ref().is_some_and(|drag| drag.id == id) {
            self.finish(now);
        }
    }

    /// Give the drag up.
    pub(crate) fn cancel(&mut self, now: Instant) {
        let Some(drag) = &mut self.drag else { return };
        let is_pressed = match &mut drag.stage {
            Stage::Cancelling { .. } => return,
            Stage::Arrived { .. } => false,
            Stage::Pressed { .. } | Stage::Running => true,
        };
        self.out.push(Output::Cancelled { drag: drag.id });
        if !is_pressed {
            return self.finish(now);
        }
        let (addr, kept) = (drag.addr, drag.stage.take_kept());
        drag.stage = Stage::Cancelling {
            until: now + CANCEL,
            later: vec![],
        };
        self.drop_kept(addr, kept);
    }

    /// The emulation has ended and has released everything.
    pub(crate) fn emulation_lost(&mut self, now: Instant) {
        self.cancel(now);
        if self.is_dragging() {
            self.finish(now);
        }
    }

    /// The helper has nothing to do with it any more: release the button, then go on with what
    /// had to wait for that.
    fn finish(&mut self, now: Instant) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        let addr = drag.addr;
        self.drop_kept(addr, drag.stage.take_kept());
        if !matches!(drag.stage, Stage::Arrived { .. }) {
            self.emulate(Input::Event(addr, left_button(0)));
        }
        if drag.user_holds && !drag.yours {
            self.swallow.insert((addr, BTN_LEFT));
        }
        drag.settings.into_iter().for_each(|s| self.emulate(s));
        if let Stage::Cancelling { later, .. } = drag.stage {
            for input in later {
                self.input(input, now);
            }
        }
    }

    /// What was pressed meanwhile never was for this device. For keys the emulation ignores
    /// releases without a press itself.
    fn drop_kept(&mut self, addr: SocketAddr, kept: Vec<Event>) {
        for (button, down) in kept.iter().filter_map(button_of) {
            match down {
                true => self.swallow.insert((addr, button)),
                false => self.swallow.remove(&(addr, button)),
            };
        }
    }

    fn is_drag_of(&self, addr: SocketAddr) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.addr == addr)
    }

    fn emulate(&mut self, input: Input) {
        self.out.push(Output::Emulate(input));
    }
}

impl Stage {
    fn take_kept(&mut self) -> Vec<Event> {
        match self {
            Stage::Arrived { kept, .. } | Stage::Pressed { kept, .. } => std::mem::take(kept),
            Stage::Running | Stage::Cancelling { .. } => vec![],
        }
    }
}

#[cfg(test)]
mod tests;
