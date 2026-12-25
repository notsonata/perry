//! Sender and receiver over a simulated link. Every run is seeded and deterministic.

use input_event::{BTN_LEFT, Event, KeyboardEvent, PointerEvent};
use input_stream::{
    Acknowledgement, CAPABILITY, MAX_FRAME_SIZE, Message, Receiver, Sender, StreamEvent,
};
use lan_mouse_proto::Position;
use std::time::{Duration, Instant};

const MS: Duration = Duration::from_millis(1);

/// xorshift
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 8
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn percent(&mut self, p: u64) -> bool {
        self.below(100) < p
    }
}

/// one direction of a bad link: 30% loss, bursts of losses, duplicates, reordering
#[derive(Default)]
struct Link {
    in_flight: Vec<(Instant, Vec<u8>)>,
    blackout: Option<Instant>,
}

impl Link {
    fn send(&mut self, data: Vec<u8>, now: Instant, rng: &mut Rng) {
        if rng.percent(1) {
            self.blackout = Some(now + MS * rng.below(150) as u32);
        }
        if self.blackout.is_some_and(|until| now < until) || rng.percent(30) {
            return;
        }
        for _ in 0..if rng.percent(15) { 2 } else { 1 } {
            let longest = if rng.percent(20) { 60 } else { 4 };
            let delay = 1 + rng.below(longest);
            self.in_flight.push((now + MS * delay as u32, data.clone()));
        }
    }

    fn arrived(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let (arrived, rest) = self.in_flight.drain(..).partition(|(at, _)| *at <= now);
        self.in_flight = rest;
        arrived.into_iter().map(|(_, data)| data).collect()
    }
}

fn key(key: u32, state: u8) -> Event {
    Event::Keyboard(KeyboardEvent::Key {
        time: 7,
        key,
        state,
    })
}

fn button(state: u32) -> Event {
    Event::Pointer(PointerEvent::Button {
        time: 8,
        button: BTN_LEFT,
        state,
    })
}

fn modifiers(depressed: u32) -> Event {
    Event::Keyboard(KeyboardEvent::Modifiers {
        depressed,
        latched: 1,
        locked: 2,
        group: 3,
    })
}

fn motion(dx: f64, dy: f64) -> Event {
    Event::Pointer(PointerEvent::Motion { time: 0, dx, dy })
}

fn axis(axis: u8, value: f64) -> Event {
    Event::Pointer(PointerEvent::Axis {
        time: 0,
        axis,
        value,
    })
}

fn wheel(axis: u8, value: i32) -> Event {
    Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value })
}

/// What one side has seen: discrete events together with the totals at their moment.
/// The inputs are multiples of 1/8, so sums are exact.
#[derive(Debug, Default, PartialEq)]
struct Record {
    discrete: Vec<(String, [f64; 6])>,
    totals: [f64; 6],
}

impl Record {
    fn input(&mut self, event: Event) {
        match event {
            Event::Pointer(PointerEvent::Motion { dx, dy, .. }) => {
                self.totals[0] += dx;
                self.totals[1] += dy;
            }
            Event::Pointer(PointerEvent::Axis { axis, value, .. }) => {
                self.totals[2 + axis as usize] += value
            }
            Event::Pointer(PointerEvent::AxisDiscrete120 { axis, value }) => {
                self.totals[4 + axis as usize] += f64::from(value)
            }
            event => self.discrete(format!("{event:?}")),
        }
    }

    fn discrete(&mut self, event: String) {
        self.discrete.push((event, self.totals));
    }

    fn apply(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::Input(event) => self.input(event),
            StreamEvent::Enter(position) => {
                self.totals = Default::default();
                self.discrete(format!("enter {position}"));
            }
            StreamEvent::Drag { drag, yours } => self.discrete(drag_of(drag, yours)),
            StreamEvent::Leave => self.discrete("leave".to_owned()),
        }
    }
}

fn drag_of(drag: u64, yours: bool) -> String {
    format!("drag {drag} {yours}")
}

fn random_event(rng: &mut Rng) -> Event {
    let eighths = |rng: &mut Rng| (rng.below(801) as f64 - 400.) / 8.;
    match rng.below(10) {
        0..=3 => motion(eighths(rng), eighths(rng)),
        4 => axis(rng.below(2) as u8, eighths(rng)),
        5 => wheel(rng.below(2) as u8, rng.below(481) as i32 - 240),
        6 => button(rng.below(2) as u32),
        7 => modifiers(rng.below(100) as u32),
        _ => key(rng.below(200) as u32, rng.below(2) as u8),
    }
}

struct Simulation {
    rng: Rng,
    now: Instant,
    there: Link,
    back: Link,
    receiver: Receiver,
    received: Record,
}

impl Simulation {
    fn new(seed: u64) -> Self {
        Self {
            rng: Rng::new(seed),
            now: Instant::now(),
            there: Default::default(),
            back: Default::default(),
            receiver: Default::default(),
            received: Default::default(),
        }
    }

    /// one millisecond passes; returns whether the epoch was accepted
    fn step(&mut self, sender: &mut Sender) -> bool {
        if let Some(frame) = sender.frame(self.now) {
            assert!(frame.len() <= MAX_FRAME_SIZE);
            self.there.send(frame, self.now, &mut self.rng);
        }
        self.now += MS;
        for frame in self.there.arrived(self.now) {
            assert_eq!(Message::decode(&frame), Some(Message::Frame(&frame)));
            let received = self.receiver.frame(&frame, self.now).expect("valid");
            assert_eq!(received.repeat_leave, None);
            for event in received.events {
                self.received.apply(event);
            }
            if let Some(ack) = received.acknowledgement {
                let data = ack.encode().to_vec();
                self.back.send(data, self.now, &mut self.rng);
            }
        }
        let mut accepted = false;
        for data in self.back.arrived(self.now) {
            let Some(Message::Acknowledgement(ack)) = Message::decode(&data) else {
                panic!("not an acknowledgement")
            };
            accepted |= sender.acknowledged(ack);
        }
        accepted
    }
}

#[test]
fn everything_arrives_once_and_in_order_over_a_bad_link() {
    for seed in 0..200 {
        let mut sim = Simulation::new(seed);
        let mut sent = Record::default();
        for epoch in 1..4 {
            let mut sender = Sender::begin(epoch, Position::Left);
            sent.apply(StreamEvent::Enter(Position::Left));
            if epoch > 1 {
                let (drag, yours) = (sim.rng.next(), epoch == 2);
                sender.drag(drag, yours);
                sent.apply(StreamEvent::Drag { drag, yours });
            }
            let mut accepted = 0;
            for _ in 0..300 {
                // several events at once now and then
                let count = if sim.rng.percent(3) {
                    sim.rng.below(200)
                } else {
                    sim.rng.below(3)
                };
                for _ in 0..count {
                    let event = random_event(&mut sim.rng);
                    sent.input(event);
                    sender.push(event);
                }
                accepted += usize::from(sim.step(&mut sender));
            }
            sender.leave();
            sent.apply(StreamEvent::Leave);
            for _ in 0..4000 {
                accepted += usize::from(sim.step(&mut sender));
            }
            assert!(sender.is_finished() && !sender.has_failed(), "seed {seed}");
            assert_eq!(accepted, 1);
            assert_eq!(sender.next_deadline(), None);
            assert_eq!(sender.frame(sim.now + MS * 1000), None);
            assert_eq!(sent, sim.received, "seed {seed}");
        }
    }
}

#[test]
fn an_abandoned_epoch_never_mixes_with_the_next() {
    for seed in 0..200 {
        let mut sim = Simulation::new(seed);
        let mut last = Record::default();
        for epoch in 1..20u32 {
            // re-entry right after leaving: the old epoch is given up at any point
            let mut sender = Sender::begin(epoch, Position::Top);
            last = Record::default();
            last.apply(StreamEvent::Enter(Position::Top));
            for i in 0..sim.rng.below(40) as u32 {
                let event = key(epoch * 1000 + i, 1);
                sender.push(event);
                last.input(event);
                sim.step(&mut sender);
            }
            if sim.rng.percent(50) {
                sender.leave();
                last.apply(StreamEvent::Leave);
            }
            if epoch == 19 {
                for _ in 0..4000 {
                    sim.step(&mut sender);
                }
            }
        }
        let received = &sim.received.discrete;
        let starts = (0..received.len())
            .filter(|&i| received[i].0.starts_with("enter"))
            .collect::<Vec<_>>();
        let start = *starts.last().unwrap();
        assert_eq!(received[start..], last.discrete, "seed {seed}");
        // each epoch before is a prefix of what was sent, ended by a leave
        for i in &starts[1..] {
            assert_eq!(received[i - 1].0, "leave", "seed {seed}");
        }
        assert_eq!(
            received.iter().filter(|e| e.0 == "leave").count(),
            starts.len() - usize::from(received.last().unwrap().0 != "leave")
        );
    }
}

/// a sender whose epoch the receiver has accepted
fn connected(now: Instant) -> (Sender, Receiver) {
    let mut sender = Sender::begin(1, Position::Left);
    let mut receiver = Receiver::default();
    let frame = sender.frame(now).expect("enter");
    let received = receiver.frame(&frame, now).unwrap();
    assert!(matches!(received.events[..], [StreamEvent::Enter(_)]));
    assert!(!sender.is_accepted());
    assert!(sender.acknowledged(received.acknowledgement.unwrap()));
    assert!(sender.is_accepted());
    (sender, receiver)
}

/// the times in ms at which frames are sent if nothing is acknowledged
fn transmissions(sender: &mut Sender, start: Instant, until: u32) -> Vec<u32> {
    (0..until)
        .filter(|&ms| sender.frame(start + MS * ms).is_some())
        .collect()
}

#[test]
fn repetitions_slow_down_and_stop_after_the_acknowledgement() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected(now);
    assert_eq!(sender.next_deadline(), None);
    sender.push(key(30, 1));
    assert_eq!(
        transmissions(&mut sender, now, 500),
        [0, 20, 60, 140, 240, 340, 440]
    );
    let later = now + MS * 540;
    assert_eq!(sender.next_deadline(), Some(later));
    let frame = sender.frame(later).expect("repetition");
    let ack = receiver.frame(&frame, later).unwrap().acknowledgement;
    assert!(!sender.acknowledged(ack.unwrap()), "accepted only once");
    assert_eq!(sender.next_deadline(), None);
    assert_eq!(sender.frame(later + MS * 1000), None);
}

#[test]
fn the_last_movement_is_repeated_until_confirmed() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected(now);
    sender.push(motion(3., 0.));
    sender.frame(now).expect("lost");
    sender.push(motion(4., 1.));
    // all of these are lost
    assert_eq!(
        transmissions(&mut sender, now, 500),
        [0, 20, 60, 140, 240, 340, 440]
    );
    let later = now + MS * 540;
    let frame = sender.frame(later).expect("repetition");
    let received = receiver.frame(&frame, later).unwrap();
    assert!(matches!(
        received.events[..],
        [StreamEvent::Input(Event::Pointer(PointerEvent::Motion { dx, dy, .. }))] if dx == 7. && dy == 1.
    ));
    // the confirmation is lost: asked for again, but not applied again
    let later = later + MS * 100;
    let frame = sender.frame(later).expect("repetition");
    let received = receiver.frame(&frame, later).unwrap();
    assert!(received.events.is_empty());
    assert!(!sender.acknowledged(received.acknowledgement.unwrap()));
    assert_eq!(sender.next_deadline(), None);
    assert_eq!(sender.frame(later + MS * 1000), None);
}

#[test]
fn only_repetitions_of_movement_are_confirmed() {
    let start = Instant::now();
    let (mut sender, mut receiver) = connected(start);
    // longer than it takes to give up, at the pace of a trackpad
    let mut now = start;
    for _ in 0..1000 {
        now += MS * 8;
        sender.push(motion(1., 0.));
        sender.push(axis(0, 1.));
        let received = receiver.frame(&sender.frame(now).unwrap(), now).unwrap();
        assert_eq!(received.events.len(), 2);
        assert_eq!(received.acknowledgement, None);
        assert_eq!(sender.frame(now + MS * 7), None);
    }
    // a confirmation of earlier totals does not count for the current ones
    let frame = sender.frame(now + MS * 20).expect("repetition");
    let ack = receiver.frame(&frame, now).unwrap().acknowledgement;
    sender.push(motion(1., 0.));
    sender.acknowledged(ack.unwrap());
    assert!(sender.frame(now + MS * 21).is_some());
    sender.acknowledged(ack.unwrap());
    assert!(sender.next_deadline().is_some());
    let frame = sender.frame(now + MS * 41).expect("repetition");
    let received = receiver.frame(&frame, now).unwrap();
    sender.acknowledged(received.acknowledgement.unwrap());
    assert_eq!(sender.next_deadline(), None);
}

#[test]
fn unconfirmed_movement_is_given_up() {
    let now = Instant::now();
    let (mut sender, _) = connected(now);
    sender.push(motion(1., 0.));
    let sent = transmissions(&mut sender, now, 20_000);
    assert!((4800..5100).contains(sent.last().unwrap()));
    assert!(sender.has_failed());
}

#[test]
fn the_leave_message_is_repeated_to_an_idle_peer() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected(now);
    assert_eq!(receiver.next_deadline(), None);
    receiver.close(now);
    let mut repeated = vec![];
    for ms in 0..10_000 {
        let due = receiver
            .next_deadline()
            .is_some_and(|at| at <= now + MS * ms);
        let epoch = receiver.repeat_leave(now + MS * ms);
        assert_eq!(epoch, due.then_some(1));
        repeated.extend(epoch.map(|_| ms));
    }
    assert_eq!(repeated[..5], [50, 150, 350, 600, 850]);
    assert!((3700..4000).contains(repeated.last().unwrap()));
    assert_eq!(receiver.next_deadline(), None);

    // it stops as soon as the peer complies, or enters again
    receiver.close(now);
    assert!(receiver.next_deadline().is_some());
    sender.leave();
    receiver.frame(&sender.frame(now).unwrap(), now).unwrap();
    assert_eq!(receiver.next_deadline(), None);
    for epoch in 2..4 {
        let frame = Sender::begin(epoch, Position::Left).frame(now).unwrap();
        receiver.frame(&frame, now).unwrap();
        assert_eq!(receiver.next_deadline(), None);
        receiver.close(now);
        assert!(receiver.next_deadline().is_some());
    }
}

/// Every transmission of the last movement until a given time is lost, and nothing follows
/// that could make up for it.
#[test]
fn the_last_movement_arrives_after_an_outage() {
    for seed in 0..200 {
        let mut sim = Simulation::new(seed);
        let mut sender = Sender::begin(1, Position::Left);
        for _ in 0..1000 {
            sim.step(&mut sender);
        }
        sender.push(motion(3., 4.));
        sender.push(wheel(0, 120));
        sim.there.blackout = Some(sim.now + MS * 300);
        for _ in 0..3000 {
            sim.step(&mut sender);
        }
        assert_eq!(sim.received.totals, [3., 4., 0., 0., 120., 0.], "{seed}");
        assert!(!sender.has_failed());
        assert_eq!(sender.next_deadline(), None);
    }
}

#[test]
fn an_unresponsive_peer_is_given_up() {
    let now = Instant::now();
    let mut sender = Sender::begin(1, Position::Left);
    let sent = transmissions(&mut sender, now, 20_000);
    assert!((4800..5000).contains(sent.last().unwrap()));
    assert!(sender.has_failed() && !sender.is_finished());
    sender.push(key(30, 1));
    sender.leave();
    assert!(sender.is_finished());
    assert_eq!(sender.frame(now + MS * 30_000), None);

    // without the passage of time, the number of kept events is the limit
    let mut sender = Sender::begin(2, Position::Left);
    (0..100_000).for_each(|_| sender.push(key(30, 1)));
    assert!(sender.has_failed());
}

#[test]
fn input_of_a_closed_epoch_is_confirmed_but_not_applied() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected(now);
    assert_eq!(receiver.close(now), Some(1));
    // in flight when control was handed back
    sender.push(key(30, 1));
    sender.push(motion(5., 5.));
    let received = receiver.frame(&sender.frame(now).unwrap(), now).unwrap();
    assert!(received.events.is_empty());
    assert_eq!(received.repeat_leave, None, "too early");
    assert!(received.acknowledgement.is_some());

    // the leave message was lost: repeated, but not for every frame
    let mut repeated = 0;
    for ms in 0..1000 {
        let now = now + MS * ms;
        sender.push(motion(1., 0.));
        let received = receiver.frame(&sender.frame(now).unwrap(), now).unwrap();
        assert!(received.events.is_empty());
        if let Some(epoch) = received.repeat_leave {
            assert_eq!(epoch, sender.epoch());
            repeated += 1;
        }
    }
    assert!((15..=20).contains(&repeated), "{repeated}");

    // the peer complies
    let now = now + MS * 2000;
    sender.push(key(30, 0));
    sender.leave();
    let frame = sender.frame(now).unwrap();
    let received = receiver.frame(&frame, now).unwrap();
    assert!(matches!(received.events[..], [StreamEvent::Leave]));
    assert_eq!(received.repeat_leave, None);
    sender.acknowledged(received.acknowledgement.unwrap());
    assert!(sender.is_finished());

    // the next epoch is open again
    let mut sender = Sender::begin(2, Position::Left);
    sender.push(key(31, 1));
    let received = receiver.frame(&sender.frame(now).unwrap(), now).unwrap();
    assert!(matches!(
        received.events[..],
        [StreamEvent::Enter(_), StreamEvent::Input(_)]
    ));
}

#[test]
fn epoch_numbers_may_wrap_around() {
    let now = Instant::now();
    let mut receiver = Receiver::default();
    for (epoch, accepted) in [(u32::MAX, true), (1, true), (u32::MAX, false)] {
        let frame = Sender::begin(epoch, Position::Left).frame(now).unwrap();
        let received = receiver.frame(&frame, now).unwrap();
        assert_eq!(!received.events.is_empty(), accepted);
        // also confirmed if superseded, so that it is not repeated
        let ack = Acknowledgement {
            epoch,
            next: 1,
            sequence: 0,
        };
        assert_eq!(received.acknowledgement, Some(ack));
    }
}

#[test]
fn acknowledgements_of_something_else_are_ignored() {
    let now = Instant::now();
    let mut sender = Sender::begin(5, Position::Left);
    sender.push(key(30, 1));
    let ack = |epoch, next, sequence| Acknowledgement {
        epoch,
        next,
        sequence,
    };
    assert!(!sender.acknowledged(ack(5, 1, 0)));
    sender.frame(now);
    for (epoch, next) in [(4, 1), (6, 1), (5, 0), (5, 3), (5, u32::MAX)] {
        assert!(!sender.acknowledged(ack(epoch, next, 0)));
    }
    // a frame that was never sent
    assert!(!sender.acknowledged(ack(5, 2, 1)));
    assert!(sender.acknowledged(ack(5, 2, 0)));
}

#[test]
fn non_finite_input_is_not_sent() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected(now);
    sender.push(motion(f64::NAN, f64::INFINITY));
    sender.push(axis(0, f64::NEG_INFINITY));
    sender.push(axis(9, 1.));
    sender.push(wheel(9, 1));
    assert_eq!(sender.frame(now), None);
    // absurd, but still understood by the receiver
    sender.push(motion(f64::MAX, -f64::MAX));
    sender.push(wheel(0, i32::MIN));
    let frame = sender.frame(now).unwrap();
    assert_eq!(receiver.frame(&frame, now).unwrap().events.len(), 2);
    sender.push(wheel(0, i32::MAX));
    sender.push(wheel(0, i32::MAX));
    let frame = sender.frame(now).unwrap();
    assert_eq!(receiver.frame(&frame, now).unwrap().events.len(), 1);
}

#[test]
fn truncated_frames_are_ignored() {
    let now = Instant::now();
    let mut sender = Sender::begin(1, Position::Left);
    for event in [key(30, 1), motion(1., 2.), button(1), wheel(1, 120)] {
        sender.push(event);
    }
    let frame = sender.frame(now).unwrap();
    let mut receiver = Receiver::default();
    for length in 0..frame.len() {
        assert!(receiver.frame(&frame[..length], now).is_err(), "{length}");
    }
    let longer = [&frame[..], &[0]].concat();
    assert!(receiver.frame(&longer, now).is_err());
    // none of them left a trace
    // enter, key, motion, button, wheel
    assert_eq!(receiver.frame(&frame, now).unwrap().events.len(), 5);
}

#[test]
fn absurd_totals_are_rejected() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected(now);
    sender.push(motion(1.5, 0.));
    let frame = sender.frame(now).unwrap();
    let at = frame.len() - 8;
    for value in [f64::NAN, f64::INFINITY, -1e300, 1e10] {
        let mut frame = frame.clone();
        frame[at..].copy_from_slice(&value.to_be_bytes());
        assert!(receiver.frame(&frame, now).is_err(), "{value}");
    }
    assert_eq!(receiver.frame(&frame, now).unwrap().events.len(), 1);
}

#[test]
fn records_of_unknown_kinds_are_skipped() {
    let now = Instant::now();
    let mut sender = Sender::begin(1, Position::Left);
    sender.push(key(30, 1));
    sender.push(key(31, 1));
    let mut frame = sender.frame(now).unwrap();
    // header, then Enter with a one byte payload
    let kind = 15 + 4;
    assert_eq!(frame[kind..kind + 2], [2, 9], "the first key");
    frame[kind] = 5;
    let mut receiver = Receiver::default();
    let received = receiver.frame(&frame, now).unwrap();
    assert!(matches!(
        received.events[..],
        [
            StreamEvent::Enter(_),
            StreamEvent::Input(Event::Keyboard(KeyboardEvent::Key { key: 31, .. }))
        ]
    ));
    assert_eq!(received.acknowledgement.unwrap().next, 3);
}

#[test]
fn garbage_never_panics() {
    let now = Instant::now();
    let mut rng = Rng::new(42);
    for _ in 0..200_000 {
        let longest = if rng.percent(5) { 1500 } else { 60 };
        let length = rng.below(longest) as usize;
        let mut data = (0..length).map(|_| rng.next() as u8).collect::<Vec<_>>();
        if let (true, Some(first)) = (rng.percent(90), data.first_mut()) {
            *first = 0xF0 + rng.below(3) as u8;
        }
        let _ = Message::decode(&data);
        let _ = Receiver::default().frame(&data, now);
    }

    // valid frames with some changed bytes reach further into the code
    let (mut sender, mut receiver) = connected(now);
    for i in 0..200_000 {
        sender.push(random_event(&mut rng));
        let Some(mut frame) = sender.frame(now + MS * i) else {
            continue;
        };
        if i % 50 == 0 {
            sender = Sender::begin(2 + i / 50, Position::Right);
        }
        for _ in 0..1 + rng.below(3) {
            let at = rng.below(frame.len() as u64) as usize;
            frame[at] = [0, 1, 0x7F, 0xFF, rng.next() as u8][rng.below(5) as usize];
        }
        if let Ok(received) = receiver.frame(&frame, now) {
            assert!(received.events.len() <= 5 * 256);
            if let Some(ack) = received.acknowledgement {
                sender.acknowledged(ack);
            }
        }
        if i % 1000 == 0 {
            receiver = Receiver::default();
        }
    }
}

fn scroll_at(time: u32, axis: u8, value: f64) -> Event {
    Event::Pointer(PointerEvent::Axis { time, axis, value })
}

/// a sender and a receiver that both know the times, after the first frame
fn connected_with_times(now: Instant) -> (Sender, Receiver) {
    let Some(Message::Capability(version)) = Message::decode(&CAPABILITY) else {
        panic!("not a capability")
    };
    let mut sender = Sender::begin(1, Position::Left).for_version(version);
    let mut receiver = Receiver::default();
    let received = receiver.frame(&sender.frame(now).unwrap(), now).unwrap();
    sender.acknowledged(received.acknowledgement.unwrap());
    (sender, receiver)
}

fn inputs(receiver: &mut Receiver, frame: &[u8], now: Instant) -> Vec<Event> {
    let received = receiver.frame(frame, now).expect("valid");
    let input = |event| match event {
        StreamEvent::Input(event) => event,
        other => panic!("{other:?}"),
    };
    received.events.into_iter().map(input).collect()
}

#[test]
fn the_time_of_the_scrolling_arrives_with_the_distance() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected_with_times(now);
    sender.push(scroll_at(1000, 0, 2.));
    sender.push(scroll_at(1000, 1, -1.));
    let frame = sender.frame(now).unwrap();
    let wanted = [scroll_at(1000, 0, 2.), scroll_at(1000, 1, -1.)];
    assert_eq!(inputs(&mut receiver, &frame, now), wanted);

    // a lost frame: the distance of both, up to the time of the last one
    sender.push(scroll_at(1008, 0, 3.));
    sender.frame(now).expect("lost");
    sender.push(scroll_at(1017, 0, 4.));
    let frame = sender.frame(now).unwrap();
    assert_eq!(inputs(&mut receiver, &frame, now), [scroll_at(1017, 0, 7.)]);

    // a click carries the time of the scrolling before it, and not of what follows
    sender.push(scroll_at(1025, 0, 1.));
    sender.push(button(1));
    sender.push(scroll_at(1033, 0, 1.));
    let frame = sender.frame(now).unwrap();
    let wanted = [scroll_at(1025, 0, 1.), button(1), scroll_at(1033, 0, 1.)];
    assert_eq!(inputs(&mut receiver, &frame, now), wanted);

    // movement does not repeat it, and the clock wraps around
    sender.push(motion(1., 1.));
    let frame = sender.frame(now).unwrap();
    assert_eq!(inputs(&mut receiver, &frame, now), [motion(1., 1.)]);
    sender.push(scroll_at(u32::MAX, 0, 1.));
    sender.push(button(0));
    sender.push(scroll_at(3, 0, 1.));
    let frame = sender.frame(now).unwrap();
    let wanted = [scroll_at(u32::MAX, 0, 1.), button(0), scroll_at(3, 0, 1.)];
    let events = inputs(&mut receiver, &frame, now);
    assert_eq!(events[events.len() - 3..], wanted);
}

fn moved_at(time: u32, dx: f64) -> Event {
    Event::Pointer(PointerEvent::Motion { time, dx, dy: 1. })
}

#[test]
fn the_time_of_the_movement_arrives_with_the_distance() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected_with_times(now);
    // a lost frame, and two events captured together: one movement up to the last time
    sender.push(moved_at(1000, 2.));
    sender.frame(now).expect("lost");
    sender.push(moved_at(1008, 3.));
    sender.push(moved_at(1016, 4.));
    let frame = sender.frame(now).unwrap();
    let wanted = Event::Pointer(PointerEvent::Motion {
        time: 1016,
        dx: 9.,
        dy: 3.,
    });
    assert_eq!(inputs(&mut receiver, &frame, now), [wanted]);

    // a click in between keeps the times apart, and scrolling has its own
    sender.push(moved_at(u32::MAX, 1.));
    sender.push(button(1));
    sender.push(moved_at(7, 1.));
    sender.push(scroll_at(9, 0, 1.));
    let frame = sender.frame(now).unwrap();
    let wanted = [
        moved_at(u32::MAX, 1.),
        button(1),
        moved_at(7, 1.),
        scroll_at(9, 0, 1.),
    ];
    assert_eq!(inputs(&mut receiver, &frame, now), wanted);
    // the repetition moves nothing
    let later = now + MS * 20;
    let frame = sender.frame(later).expect("repetition");
    assert_eq!(inputs(&mut receiver, &frame, later), []);
}

/// What versions 1 and 2 do with a frame: they reject unknown bits in the masks of the totals.
fn unknown_bits(frame: &[u8], known: u8) -> bool {
    let mut at = 15;
    let totals = |at: &mut usize| {
        let mask = frame[*at];
        *at += 1;
        let sizes = [8, 8, 8, 8, 4, 4, 4, 4];
        *at += (0..8)
            .filter(|bit| mask & 1 << bit != 0)
            .map(|bit| sizes[bit])
            .sum::<usize>();
        mask & !known != 0
    };
    let mut unknown = false;
    for _ in 0..frame[13] {
        let length = usize::from(frame[at + 1]);
        at += 2;
        unknown |= totals(&mut at);
        at += length;
    }
    if frame[14] & 1 != 0 {
        unknown |= totals(&mut at);
    }
    assert_eq!(at, frame.len());
    unknown
}

#[test]
fn no_version_gets_a_frame_that_it_rejects() {
    let now = Instant::now();
    for (version, known, scroll, motion) in [
        (1, 0x3F, 0, 0),
        (2, 0x7F, 5, 0),
        (3, 0xFF, 5, 6),
        (4, 0xFF, 5, 6),
    ] {
        let mut sender = Sender::begin(1, Position::Left).for_version(version);
        for event in [scroll_at(5, 0, 1.), moved_at(6, 1.), button(1)] {
            sender.push(event);
        }
        let frame = sender.frame(now).unwrap();
        assert!(!unknown_bits(&frame, known), "version {version}");
        let received = Receiver::default().frame(&frame, now).unwrap();
        let events: Vec<Event> = received
            .events
            .into_iter()
            .filter_map(|event| match event {
                StreamEvent::Input(event) => Some(event),
                _ => None,
            })
            .collect();
        let wanted = [moved_at(motion, 1.), scroll_at(scroll, 0, 1.), button(1)];
        assert_eq!(events, wanted, "version {version}");
    }
}

#[test]
fn the_first_version_never_gets_a_time() {
    let now = Instant::now();
    let mut old = Sender::begin(1, Position::Left).for_version(1);
    let mut unknown = Sender::begin(1, Position::Left);
    let mut reference = Sender::begin(1, Position::Left).for_version(u8::MAX);
    for (time, event) in [(5, 1.), (13, 2.), (21, -4.)] {
        for sender in [&mut old, &mut unknown] {
            sender.push(scroll_at(time, 0, event));
            sender.push(button(1));
        }
        // the frames of version 1 are those without any time
        reference.push(scroll_at(0, 0, event));
        reference.push(button(1));
        let frame = old.frame(now).unwrap();
        assert_eq!(unknown.frame(now).unwrap(), frame);
        assert_eq!(reference.frame(now).unwrap(), frame);
    }
    // and this is how they are received
    old.push(scroll_at(29, 0, 8.));
    let frame = old.frame(now).unwrap();
    let mut receiver = Receiver::default();
    let received = receiver.frame(&frame, now).unwrap();
    assert!(matches!(
        received.events.last(),
        Some(StreamEvent::Input(Event::Pointer(PointerEvent::Axis { time: 0, value, .. }))) if *value == 8.
    ));
}

#[test]
fn announcements_of_all_versions_are_understood() {
    assert_eq!(CAPABILITY, [0xF2, 3]);
    assert_eq!(Message::decode(&[0xF2, 0]), None);
    assert_eq!(Message::decode(&[0xF2]), None);
    for version in [1, 2, 3, 4, u8::MAX] {
        assert_eq!(
            Message::decode(&[0xF2, version]),
            Some(Message::Capability(version))
        );
    }
}

#[test]
fn frames_with_times_stay_below_the_size_limit() {
    let now = Instant::now();
    let (mut sender, mut receiver) = connected_with_times(now);
    for i in 1..500 {
        sender.push(moved_at(i, 1.));
        sender.push(scroll_at(i, 0, 1.));
        sender.push(scroll_at(i, 1, 1.));
        sender.push(wheel(0, 1));
        sender.push(wheel(1, 1));
        sender.push(modifiers(i));
    }
    let mut events = 0;
    while sender.next_deadline().is_some() || events == 0 {
        let frame = sender.frame(now + MS * 10_000).expect("more");
        assert!(frame.len() <= MAX_FRAME_SIZE);
        let received = receiver.frame(&frame, now).unwrap();
        events += received.events.len();
        sender.acknowledged(received.acknowledgement.unwrap());
    }
    assert_eq!(events, 499 * 6);
}

#[test]
fn a_drag_arrives_once_and_right_after_the_enter() {
    for yours in [false, true] {
        let now = Instant::now();
        let mut sender = Sender::begin(1, Position::Left).for_version(CAPABILITY[1]);
        sender.drag(0xFEDC_BA98_7654_3210, yours);
        let mut receiver = Receiver::default();
        let frame = sender.frame(now).unwrap();
        // kind, length, no totals, payload
        let record = [
            7,
            9,
            0,
            0xFE,
            0xDC,
            0xBA,
            0x98,
            0x76,
            0x54,
            0x32,
            0x10,
            yours.into(),
        ];
        let at = (frame.windows(record.len())).position(|bytes| bytes == record);
        let holder = at.expect("no record") + record.len() - 1;
        let events = receiver.frame(&frame, now).unwrap().events;
        let [
            StreamEvent::Enter(_),
            StreamEvent::Drag {
                drag: 0xFEDC_BA98_7654_3210,
                yours: received,
            },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        assert_eq!(received, yours);
        let again = sender.frame(now + Duration::from_secs(1)).unwrap();
        assert!(receiver.frame(&again, now).unwrap().events.is_empty());
        let mut unknown = frame;
        unknown[holder] = 2;
        assert!(Receiver::default().frame(&unknown, now).is_err());
    }
}
