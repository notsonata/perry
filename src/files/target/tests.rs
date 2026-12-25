use super::*;
use input_event::BTN_RIGHT;

const MS: Duration = Duration::from_millis(1);
const A: u32 = scancode::Linux::KeyA as u32;
const ESC: u32 = scancode::Linux::KeyEsc as u32;
const DRAG: u64 = 7;

fn addr() -> SocketAddr {
    SocketAddr::from(([192, 168, 1, 7], 1000))
}

fn other() -> SocketAddr {
    SocketAddr::from(([192, 168, 1, 8], 1000))
}

fn key(key: u32, state: u8) -> Event {
    Event::Keyboard(KeyboardEvent::Key {
        time: 0,
        key,
        state,
    })
}

fn right(state: u32) -> Event {
    Event::Pointer(PointerEvent::Button {
        time: 0,
        button: BTN_RIGHT,
        state,
    })
}

fn motion() -> Event {
    Event::Pointer(PointerEvent::Motion {
        time: 0,
        dx: 1.,
        dy: 0.,
    })
}

fn emulated(event: Event) -> Output {
    Output::Emulate(Input::Event(addr(), event))
}

const CANCELLED: Output = Output::Cancelled { drag: DRAG };

fn end(how: End) -> Output {
    Output::Emulate(Input::End(addr(), how))
}

struct Test {
    target: Target,
    now: Instant,
}

impl Test {
    /// a ready helper, and a visit that has just begun
    fn new() -> Self {
        let mut test = Self {
            target: Target::default(),
            now: Instant::now(),
        };
        test.target.set_helper(true, test.now);
        test.input(Input::Enter(addr()));
        test
    }

    fn arrived() -> Self {
        let mut test = Self::new();
        let arrived = Output::Arrived {
            addr: addr(),
            drag: DRAG,
        };
        assert_eq!(test.drag(DRAG), [arrived]);
        test
    }

    fn pressed() -> Self {
        let mut test = Self::arrived();
        assert_eq!(test.ready(DRAG), [emulated(left_button(1))]);
        test
    }

    fn running() -> Self {
        let mut test = Self::pressed();
        assert_eq!(test.runs(DRAG), []);
        test
    }

    fn input(&mut self, input: Input) -> Vec<Output> {
        self.target.input(input, self.now);
        self.target.take_output()
    }

    fn drag(&mut self, drag: u64) -> Vec<Output> {
        self.drag_held(drag, false)
    }

    /// `yours`: the user of this device holds the button
    fn drag_held(&mut self, drag: u64, yours: bool) -> Vec<Output> {
        let addr = addr();
        self.input(Input::Drag {
            addr,
            drag,
            yours,
            possible: true,
        })
    }

    /// a drag held here has arrived, but the capture has not told about the button yet
    fn own() -> Self {
        let mut test = Self::new();
        assert_eq!(test.drag_held(DRAG, true).len(), 1);
        assert!(test.target.is_own());
        test
    }

    fn own_pressed() -> Self {
        let mut test = Self::own();
        assert_eq!(test.hand(Some(true)), []);
        assert_eq!(test.ready(DRAG), [emulated(left_button(1))]);
        test
    }

    fn own_running() -> Self {
        let mut test = Self::own_pressed();
        assert_eq!(test.runs(DRAG), []);
        test
    }

    /// what the capture says about the own left button
    fn hand(&mut self, holds: Option<bool>) -> Vec<Output> {
        self.target.own_hand(holds, self.now);
        self.target.take_output()
    }

    fn event(&mut self, event: Event) -> Vec<Output> {
        self.input(Input::Event(addr(), event))
    }

    fn leave(&mut self, how: End) -> Vec<Output> {
        self.input(Input::End(addr(), how))
    }

    fn ready(&mut self, drag: u64) -> Vec<Output> {
        self.target.ready(drag, self.now);
        self.target.take_output()
    }

    fn runs(&mut self, drag: u64) -> Vec<Output> {
        self.target.runs(drag, self.now);
        self.target.take_output()
    }

    fn ended(&mut self, drag: u64) -> Vec<Output> {
        self.target.ended(drag, self.now);
        self.target.take_output()
    }

    fn after(&mut self, time: Duration) -> Vec<Output> {
        self.now += time;
        self.target.tick(self.now);
        self.target.take_output()
    }
}

#[test]
fn without_a_drag_everything_passes() {
    let mut test = Test::new();
    for event in [motion(), left_button(1), key(ESC, 1), left_button(0)] {
        assert_eq!(test.event(event), [emulated(event)]);
    }
    assert_eq!(test.leave(End::Remove), [end(End::Remove)]);
    assert_eq!(test.target.next_deadline(), None);
}

#[test]
fn what_was_kept_back_is_passed_on_in_order_once_the_drag_runs() {
    let mut test = Test::arrived();
    assert_eq!(test.event(key(A, 1)), []);
    assert_eq!(test.event(motion()), [emulated(motion())]);
    test.now += 499 * MS;
    assert_eq!(test.ready(DRAG), [emulated(left_button(1))]);
    assert_eq!(test.event(key(A, 0)), []);
    assert_eq!(test.event(left_button(0)), []);
    assert_eq!(test.event(key(A, 1)), []);
    test.now += 499 * MS;
    let wanted = [key(A, 1), key(A, 0), left_button(0), key(A, 1)];
    assert_eq!(test.runs(DRAG), wanted.map(emulated));
    assert!(!test.target.is_dragging());
    assert_eq!(test.ended(DRAG), []);
}

#[test]
fn a_running_drag_ends_with_the_release_of_the_user() {
    let mut test = Test::running();
    assert_eq!(test.target.next_deadline(), None);
    assert_eq!(test.after(Duration::from_secs(60)), []);
    assert_eq!(test.event(right(1)), [emulated(right(1))]);
    assert_eq!(test.event(left_button(0)), [emulated(left_button(0))]);
    // usual clicks from now on
    for event in [left_button(1), left_button(0)] {
        assert_eq!(test.event(event), [emulated(event)]);
    }
}

#[test]
fn without_a_card_nothing_is_pressed() {
    let mut test = Test::arrived();
    assert_eq!(test.event(right(1)), []);
    assert_eq!(test.event(key(A, 1)), []);
    assert_eq!(test.after(499 * MS), []);
    assert_eq!(test.after(MS), [CANCELLED]);
    // too late
    assert_eq!(test.ready(DRAG), []);
    assert_eq!(test.runs(DRAG), []);
    assert_eq!(test.ended(DRAG), []);
    // releases without a press
    assert_eq!(test.event(right(0)), []);
    assert_eq!(test.event(left_button(0)), []);
    for event in [left_button(1), left_button(0), right(1), right(0)] {
        assert_eq!(test.event(event), [emulated(event)]);
    }
}

#[test]
fn a_press_without_a_drag_is_released_only_after_the_helper() {
    for answers in [true, false] {
        let mut test = Test::pressed();
        assert_eq!(test.event(key(A, 1)), []);
        assert_eq!(test.after(499 * MS), []);
        assert_eq!(test.after(MS), [CANCELLED]);
        assert_eq!(test.runs(DRAG), []);
        // the user goes on working
        assert_eq!(test.event(left_button(0)), []);
        assert_eq!(test.event(key(A, 1)), []);
        assert_eq!(test.event(motion()), [emulated(motion())]);
        assert_eq!(test.after(199 * MS), []);
        let rest = match answers {
            true => test.ended(DRAG),
            false => test.after(MS),
        };
        assert_eq!(rest, [left_button(0), key(A, 1)].map(emulated));
        assert!(!test.target.is_dragging());
    }
}

#[test]
fn escape_cancels_and_is_not_typed() {
    let mut test = Test::arrived();
    assert_eq!(test.event(key(ESC, 1)), [CANCELLED]);
    assert!(!test.target.is_dragging());
    for mut test in [Test::pressed(), Test::running()] {
        assert_eq!(test.event(key(ESC, 1)), [CANCELLED]);
        assert_eq!(test.ended(DRAG), [emulated(left_button(0))]);
        assert_eq!(test.event(left_button(0)), [], "it is up already");
        assert_eq!(test.event(left_button(1)), [emulated(left_button(1))]);
    }
}

#[test]
fn the_end_of_the_visit_waits_for_the_helper() {
    for how in [End::Remove, End::ReleaseKeys] {
        let mut test = Test::arrived();
        assert_eq!(test.leave(how), [CANCELLED, end(how)]);
        for mut test in [Test::pressed(), Test::running()] {
            assert_eq!(test.leave(how), [CANCELLED]);
            // the connection is gone as well
            let gone = Input::Settings(addr(), None);
            assert_eq!(test.input(gone.clone()), []);
            assert_eq!(test.after(199 * MS), []);
            let wanted = [emulated(left_button(0)), end(how), Output::Emulate(gone)];
            assert_eq!(test.after(MS), wanted);
            assert!(!test.target.is_dragging());
        }
    }
}

#[test]
fn the_next_visit_and_its_drag_wait_as_well() {
    let mut test = Test::running();
    assert_eq!(test.leave(End::Remove), [CANCELLED]);
    assert_eq!(test.input(Input::Enter(addr())), []);
    assert_eq!(test.drag(8), []);
    assert_eq!(test.event(left_button(0)), []);
    let enter = Output::Emulate(Input::Enter(addr()));
    let arrived = Output::Arrived {
        addr: addr(),
        drag: 8,
    };
    let wanted = [
        emulated(left_button(0)),
        end(End::Remove),
        enter,
        arrived.clone(),
    ];
    assert_eq!(test.ended(DRAG), wanted);
    // messages about the first one mean nothing now
    assert_eq!(test.ready(DRAG), []);
    assert_eq!(test.ended(DRAG), []);
    assert_eq!(test.ready(8), [emulated(left_button(1))]);
    assert_eq!(test.runs(8), [emulated(left_button(0))]);
}

#[test]
fn two_drags_in_a_row() {
    let mut test = Test::running();
    test.event(left_button(0));
    assert_eq!(test.leave(End::Remove), [end(End::Remove)]);
    test.input(Input::Enter(addr()));
    assert_eq!(test.drag(8).len(), 1);
    // the helper is done with the first one only now
    assert_eq!(test.ended(DRAG), []);
    assert_eq!(test.ready(8), [emulated(left_button(1))]);
}

#[test]
fn an_enter_without_an_end_ends_the_drag() {
    let mut test = Test::running();
    assert_eq!(test.input(Input::Enter(addr())), [CANCELLED]);
    let enter = Output::Emulate(Input::Enter(addr()));
    let wanted = [emulated(left_button(0)), end(End::ReleaseKeys), enter];
    assert_eq!(test.after(CANCEL), wanted);
    let mut test = Test::arrived();
    assert_eq!(test.input(Input::Enter(addr())).len(), 3);
    assert!(!test.target.is_dragging());
}

#[test]
fn a_helper_that_ends_the_drag_gets_the_button_released_at_once() {
    let mut test = Test::arrived();
    assert_eq!(test.ended(DRAG), []);
    assert_eq!(test.event(left_button(0)), []);
    for mut test in [Test::pressed(), Test::running()] {
        assert_eq!(test.ended(DRAG), [emulated(left_button(0))]);
        assert_eq!(test.event(left_button(0)), []);
    }
}

#[test]
fn a_helper_that_is_gone_gets_the_same_time() {
    let mut test = Test::arrived();
    test.target.set_helper(false, test.now);
    assert_eq!(test.target.take_output(), [CANCELLED]);
    assert!(!test.target.is_dragging());
    for mut test in [Test::pressed(), Test::running()] {
        test.target.set_helper(false, test.now);
        assert_eq!(test.target.take_output(), [CANCELLED]);
        assert_eq!(test.after(199 * MS), []);
        // again, while waiting
        test.target.set_helper(false, test.now);
        assert_eq!(test.after(MS), [emulated(left_button(0))]);
    }
}

#[test]
fn new_settings_wait_for_the_end_of_the_drag() {
    let settings = Input::Settings(addr(), Some(PeerSettings::default()));
    let latest = Input::Settings(addr(), Some(PeerSettings::new([], true, false)));
    let mut test = Test::running();
    assert_eq!(test.input(settings), []);
    assert_eq!(test.input(latest.clone()), []);
    // those of others do not
    let others = Input::Settings(other(), None);
    assert_eq!(test.input(others.clone()), [Output::Emulate(others)]);
    let wanted = [emulated(left_button(0)), Output::Emulate(latest.clone())];
    assert_eq!(test.event(left_button(0)), wanted);

    let mut test = Test::pressed();
    test.input(latest.clone());
    test.leave(End::Remove);
    let latest = Output::Emulate(latest);
    let wanted = [emulated(left_button(0)), latest, end(End::Remove)];
    assert_eq!(test.ended(DRAG), wanted);
}

#[test]
fn a_drag_that_cannot_go_on_here_drops_nothing() {
    let mut test = Test::new();
    test.target.set_helper(false, test.now);
    assert_eq!(test.drag(DRAG), []);
    assert_eq!(test.event(key(A, 1)), [emulated(key(A, 1))]);
    assert_eq!(test.event(left_button(0)), []);
    // while another device drags
    let mut test = Test::running();
    let others = |event| Input::Event(other(), event);
    test.input(Input::Enter(other()));
    let drag = Input::Drag {
        addr: other(),
        drag: 8,
        yours: false,
        possible: true,
    };
    assert_eq!(test.input(drag), []);
    let press = others(key(A, 1));
    assert_eq!(test.input(press.clone()), [Output::Emulate(press)]);
    assert_eq!(test.input(others(left_button(0))), []);
    assert_eq!(test.event(left_button(0)), [emulated(left_button(0))]);
}

#[test]
fn nonsense_is_ignored() {
    // not right after the start of a visit
    let mut test = Test::new();
    test.event(motion());
    assert_eq!(test.drag(DRAG), []);
    assert_eq!(test.event(left_button(1)), [emulated(left_button(1))]);
    assert_eq!(test.event(left_button(0)), [emulated(left_button(0))]);
    // twice
    let mut test = Test::arrived();
    assert_eq!(test.drag(8), []);
    assert_eq!(test.ready(8), []);
    assert_eq!(test.runs(DRAG), [], "not before the press");
    assert_eq!(test.ready(DRAG), [emulated(left_button(1))]);
    assert_eq!(test.ready(DRAG), []);
    // a press of what is held, which the emulation ignores
    test.runs(DRAG);
    assert_eq!(test.event(left_button(1)), [emulated(left_button(1))]);
    assert_eq!(test.event(left_button(0)), [emulated(left_button(0))]);
}

#[test]
fn the_end_of_the_emulation_ends_the_drag() {
    for mut test in [Test::arrived(), Test::pressed(), Test::running()] {
        test.target.emulation_lost(test.now);
        assert!(test.target.take_output().contains(&CANCELLED));
        assert!(!test.target.is_dragging());
        assert_eq!(test.event(left_button(0)), []);
    }
}

#[test]
fn the_own_hand_presses_only_once_the_capture_is_given_up() {
    // whatever comes first, the card or the capture
    let mut test = Test::own();
    assert_eq!(test.ready(DRAG), [], "it would be captured");
    assert_eq!(test.after(499 * MS), []);
    assert_eq!(test.hand(Some(true)), [emulated(left_button(1))]);
    assert_eq!(test.hand(Some(true)), []);
    assert_eq!(test.runs(DRAG), []);

    let mut test = Test::own_pressed();
    assert_eq!(test.runs(DRAG), []);
    // as long as the user likes, and movement of the peer does no harm
    assert_eq!(test.after(Duration::from_secs(60)), []);
    assert_eq!(test.event(motion()), [emulated(motion())]);
    assert_eq!(test.hand(Some(false)), [emulated(left_button(0))]);
    assert!(!test.target.is_dragging());
    assert_eq!(test.ended(DRAG), [], "released once");
}

#[test]
fn a_capture_that_says_nothing_presses_nothing() {
    let mut test = Test::own();
    assert_eq!(test.ready(DRAG), []);
    assert_eq!(test.after(500 * MS), [CANCELLED]);
    assert_eq!(test.hand(Some(true)), []);
    assert!(!test.target.is_dragging());
}

#[test]
fn an_own_hand_that_holds_nothing_any_more_drops_nothing() {
    for card_first in [false, true] {
        let mut test = Test::own();
        if card_first {
            assert_eq!(test.ready(DRAG), []);
        }
        assert_eq!(test.hand(Some(false)), [CANCELLED]);
        assert!(!test.target.is_dragging());
        assert_eq!(test.ready(DRAG), []);
        assert_eq!(test.runs(DRAG), []);
    }
}

#[test]
fn an_own_release_before_the_drag_runs_is_made_up_for() {
    // before the press
    let mut test = Test::own();
    assert_eq!(test.hand(Some(true)), []);
    assert_eq!(test.hand(Some(false)), []);
    assert_eq!(test.ready(DRAG), [emulated(left_button(1))]);
    assert_eq!(test.runs(DRAG), [emulated(left_button(0))]);
    assert!(!test.target.is_dragging());
    // after it, and with a key of the peer that has waited
    let mut test = Test::own_pressed();
    assert_eq!(test.event(key(A, 1)), []);
    assert_eq!(test.hand(Some(false)), []);
    let wanted = [key(A, 1), left_button(0)].map(emulated);
    assert_eq!(test.runs(DRAG), wanted);
    // it never runs: the helper has to end it first
    let mut test = Test::own_pressed();
    assert_eq!(test.hand(Some(false)), []);
    assert_eq!(test.after(500 * MS), [CANCELLED]);
    assert_eq!(test.after(199 * MS), []);
    assert_eq!(test.after(MS), [emulated(left_button(0))]);
}

#[test]
fn an_own_drag_is_cancelled_before_the_button_goes_up() {
    for mut test in [Test::own_pressed(), Test::own_running()] {
        assert_eq!(test.event(key(ESC, 1)), [CANCELLED]);
        // the system has seen this one, but the helper still needs the other
        assert_eq!(test.hand(Some(false)), []);
        assert_eq!(test.after(199 * MS), []);
        assert_eq!(test.ended(DRAG), [emulated(left_button(0))]);
        // the peer holds nothing: its next click is a usual one
        for event in [left_button(1), left_button(0)] {
            assert_eq!(test.event(event), [emulated(event)]);
        }
    }
    // the end of the visit, and a capture that has missed something
    for mut test in [Test::own_pressed(), Test::own_running()] {
        assert_eq!(test.leave(End::Remove), [CANCELLED]);
        let wanted = [emulated(left_button(0)), end(End::Remove)];
        assert_eq!(test.after(CANCEL), wanted);
    }
    for mut test in [Test::own_pressed(), Test::own_running()] {
        assert_eq!(test.hand(None), [CANCELLED]);
        assert_eq!(test.after(CANCEL), [emulated(left_button(0))]);
    }
}

#[test]
fn the_left_button_of_the_peer_means_nothing_to_an_own_drag() {
    // the release of what the peer has pressed for us
    let mut test = Test::own_running();
    assert_eq!(test.event(left_button(0)), []);
    assert!(test.target.is_dragging());
    // a click there, of which only the press comes in time
    assert_eq!(test.event(left_button(1)), []);
    assert_eq!(test.event(right(1)), [emulated(right(1))]);
    assert_eq!(test.hand(Some(false)), [emulated(left_button(0))]);
    assert_eq!(test.event(left_button(0)), []);
    assert_eq!(test.event(left_button(1)), [emulated(left_button(1))]);
}

#[test]
fn the_own_hand_does_not_matter_to_a_drag_of_the_peer() {
    let mut test = Test::arrived();
    assert_eq!(test.hand(Some(false)), []);
    assert_eq!(test.ready(DRAG), [emulated(left_button(1))]);
    assert_eq!(test.hand(Some(true)), []);
    assert_eq!(test.runs(DRAG), []);
    assert_eq!(test.hand(Some(false)), []);
    assert_eq!(test.hand(None), []);
    assert_eq!(test.event(left_button(0)), [emulated(left_button(0))]);
}

#[test]
fn an_own_drag_right_after_another_knows_the_hand_already() {
    // the pointer is held here all the time, so the capture does not tell it again
    for holds in [true, false] {
        let mut test = Test::own_running();
        assert_eq!(test.leave(End::Remove), [CANCELLED]);
        test.input(Input::Enter(addr()));
        assert_eq!(test.drag_held(8, true), []);
        if !holds {
            assert_eq!(test.hand(Some(false)), []);
        }
        let out = test.ended(DRAG);
        let cancelled = out.contains(&Output::Cancelled { drag: 8 });
        assert_eq!(cancelled, !holds);
        assert_eq!(test.ready(8).len(), usize::from(holds));
    }
    // after a pause nothing is known
    let mut test = Test::own_running();
    test.hand(Some(false));
    test.leave(End::Remove);
    test.input(Input::Enter(addr()));
    assert_eq!(test.drag_held(8, true).len(), 1);
    assert_eq!(test.ready(8), []);
    assert_eq!(test.hand(Some(true)), [emulated(left_button(1))]);
}

/// Anything in any order. The button never goes up by accident, and never stays down.
#[test]
fn whatever_happens_nothing_is_dropped_or_held() {
    let mut random = 1u64;
    let mut next = |below: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % below
    };
    let (mut pressed, mut own, mut dropped, mut cancelled) = (0, 0, 0, 0);
    for _ in 0..5000 {
        let mut test = Test::new();
        // is the button down here because of a drag, and since when was it to be cancelled
        let (mut down, mut cancel) = (None::<SocketAddr>, None::<Instant>);
        let mut drag = 0;
        // whether the capture has told about the own button during this drag
        let mut told = false;
        for step in 0..60 {
            let who = if next(5) == 0 { other() } else { addr() };
            // in the end everybody leaves
            let what = if step < 50 { next(19) } else { 99 };
            let id = if next(4) == 0 { drag ^ 1 } else { drag };
            let event = |event| Input::Event(who, event);
            let (mut ended, mut let_go) = (false, false);
            let out = match what {
                0 | 1 => test.input(Input::Enter(who)),
                2 | 3 => {
                    drag += 2;
                    test.input(Input::Drag {
                        addr: who,
                        drag,
                        yours: next(2) == 0,
                        possible: next(10) > 0,
                    })
                }
                4 | 5 => test.ready(id),
                17 | 18 => {
                    let hand = [Some(true), Some(false), None][next(5) as usize / 2];
                    told = hand.is_some();
                    let_go = test.target.is_own() && hand == Some(false);
                    test.hand(hand)
                }
                6 | 7 => {
                    // what was kept back may contain the release
                    let_go = true;
                    test.runs(id)
                }
                8 => {
                    ended = id == drag;
                    test.ended(id)
                }
                9 => test.input(event(key(A, next(2) as u8))),
                10 => {
                    let_go = true;
                    test.input(event(left_button(0)))
                }
                11 => test.input(event(left_button(1))),
                12 => test.input(event(motion())),
                13 if next(4) == 0 => test.input(event(key(ESC, 1))),
                14 if next(4) == 0 => {
                    test.target.set_helper(next(3) > 0, test.now);
                    test.target.take_output()
                }
                15 if next(4) == 0 => test.input(Input::Settings(who, None)),
                16 if next(2) == 0 => test.input(Input::End(who, End::Remove)),
                99 if step == 50 => test.input(Input::End(addr(), End::Remove)),
                99 if step == 51 => test.input(Input::End(other(), End::ReleaseKeys)),
                _ => test.after(Duration::from_millis(next(300))),
            };
            for output in out {
                match output {
                    Output::Arrived { .. } => {
                        assert_eq!(down, None);
                        cancel = None;
                    }
                    Output::Cancelled { .. } => {
                        cancel = Some(test.now);
                        cancelled += 1;
                    }
                    Output::Emulate(Input::Event(who, event)) => match button_of(&event) {
                        Some((BTN_LEFT, true))
                            if matches!(what, 4 | 5 | 17 | 18) && down.is_none() =>
                        {
                            assert!(told || !test.target.is_own(), "it would be captured");
                            down = Some(who);
                            own += u32::from(test.target.is_own());
                            pressed += 1;
                        }
                        Some((BTN_LEFT, false)) if down == Some(who) => {
                            let is_over = cancel.is_some_and(|at| test.now >= at + CANCEL) || ended;
                            assert!(is_over || let_go && cancel.is_none(), "dropped");
                            dropped += u32::from(!is_over);
                            down = None;
                        }
                        _ => {}
                    },
                    Output::Emulate(Input::End(who, _) | Input::Settings(who, _)) => {
                        assert_ne!(down, Some(who), "everything would be released");
                    }
                    Output::Emulate(_) => {}
                }
            }
            told &= test.target.is_dragging();
        }
        let rest = test.after(CANCEL);
        assert!(!test.target.is_dragging());
        if let Some(who) = down {
            let release = Output::Emulate(Input::Event(who, left_button(0)));
            assert!(rest.contains(&release), "held");
        }
    }
    // all of it has been tried
    assert!(
        pressed > 500 && own > 100 && dropped > 50 && cancelled > 500,
        "{pressed} {own} {dropped} {cancelled}"
    );
}
