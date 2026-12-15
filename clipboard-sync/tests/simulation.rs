//! Two or three machines, each with its clipboard, over a simulated network.

use clipboard_sync::{ConnectionId, Exchange, MAX_DATAGRAM_SIZE, MAX_TEXT_SIZE, Outcome};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

const MS: Duration = Duration::from_millis(1);

/// xorshift
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }

    fn percent(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

struct Machine {
    exchange: Exchange,
    authorized: Rc<RefCell<HashSet<String>>>,
    clipboard: String,
    /// the clipboard holds what was written here, not something copied since
    is_written: bool,
    /// texts that came from peers
    written: Vec<String>,
    /// how often a peer's clearing emptied the clipboard
    cleared: usize,
    /// datagrams sent, without announcements
    sent: usize,
}

impl Machine {
    /// what the daemon does with what the exchange decided
    fn carry_out(&mut self, outcome: Outcome, wall: SystemTime) {
        match outcome {
            Outcome::Write(text) => {
                self.clipboard = text.to_string();
                self.is_written = true;
                self.written.push(text.to_string());
                // the clipboard's change may be noticed
                self.exchange.copied(wall);
                self.exchange.read(Some(&text), wall);
            }
            Outcome::Clear(text) => {
                // The watcher only empties what it wrote and nobody copied since, even the
                // same text, which the exchange cannot tell from what was written. It
                // reports nothing.
                if self.is_written && self.clipboard == *text {
                    self.clipboard.clear();
                    self.cleared += 1;
                }
            }
            Outcome::Nothing => {}
            Outcome::NotOurs => panic!("not recognized"),
        }
    }

    fn new() -> Self {
        let authorized = Rc::new(RefCell::new(HashSet::new()));
        let keys = authorized.clone();
        Self {
            exchange: Exchange::new(true, move |peer| keys.borrow().contains(peer)),
            authorized,
            clipboard: String::new(),
            is_written: false,
            written: vec![],
            cleared: 0,
            sent: 0,
        }
    }
}

/// a connection between two machines; the ids are those of its two ends
struct Link {
    ends: [(usize, ConnectionId); 2],
    /// the second end does not understand clipboard messages
    old: bool,
    /// The second end announces what the previous build did: texts, but no clearings. It
    /// would drop them.
    previous: bool,
    up: bool,
}

struct Network {
    random: Random,
    loss: u64,
    start: Instant,
    now: Instant,
    wall: SystemTime,
    machines: Vec<Machine>,
    links: Vec<Link>,
    /// by arrival time: link, receiving end, datagram
    flying: BTreeMap<(Duration, u64), (usize, usize, Vec<u8>)>,
    count: u64,
    /// packets that are lost together
    burst: u64,
}

impl Network {
    fn new(machines: usize, loss: u64, seed: u64) -> Self {
        let now = Instant::now();
        Self {
            random: Random(seed * 2 + 1),
            loss,
            start: now,
            now,
            wall: SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
            machines: (0..machines).map(|_| Machine::new()).collect(),
            links: vec![],
            flying: BTreeMap::new(),
            count: 0,
            burst: 0,
        }
    }

    fn name(machine: usize) -> String {
        format!("machine {machine}")
    }

    fn connect(&mut self, a: usize, b: usize) -> usize {
        let mut end = |here: usize, there: usize| {
            let machine = &mut self.machines[here];
            machine.authorized.borrow_mut().insert(Self::name(there));
            (here, machine.exchange.opened(Self::name(there)))
        };
        let ends = [end(a, b), end(b, a)];
        let (old, previous, up) = (false, false, true);
        self.links.push(Link {
            ends,
            old,
            previous,
            up,
        });
        self.links.len() - 1
    }

    fn close(&mut self, link: usize) {
        self.links[link].up = false;
        for (machine, id) in self.links[link].ends {
            self.machines[machine].exchange.closed(id);
        }
    }

    fn send(&mut self, machine: usize, id: ConnectionId, datagram: Vec<u8>) {
        assert!(datagram.len() <= MAX_DATAGRAM_SIZE);
        let end = (machine, id);
        let link = self.links.iter().position(|l| l.ends.contains(&end));
        let link = link.expect("no such connection");
        let to = usize::from(self.links[link].ends[0] == end);
        if self.burst > 0 {
            self.burst -= 1;
            return;
        }
        if self.loss > 0 && self.random.percent(self.loss) {
            // sometimes the radio is away for a while
            if self.random.percent(10) {
                self.burst = self.random.below(10);
            }
            return;
        }
        let copies = if self.loss > 0 && self.random.percent(5) {
            2
        } else {
            1
        };
        for _ in 0..copies {
            let spread = if self.loss > 0 { 20 } else { 1 };
            let delay = Duration::from_millis(2 + self.random.below(spread));
            self.count += 1;
            let at = (self.now - self.start + delay, self.count);
            self.flying.insert(at, (link, to, datagram.clone()));
        }
    }

    fn step(&mut self) {
        let elapsed = (self.now - self.start).as_millis();
        for machine in 0..self.machines.len() {
            if elapsed.is_multiple_of(500) {
                let announcement = self.machines[machine].exchange.announcement();
                let links = self.links.iter().filter(|l| l.up).flat_map(|l| {
                    let ends = l.ends.iter().enumerate();
                    ends.filter(|(i, end)| end.0 == machine && !(l.old && *i == 1))
                        .map(|(i, end)| (end.1, l.previous && i == 1))
                });
                for (id, previous) in links.collect::<Vec<_>>() {
                    let mut announcement = announcement.to_vec();
                    if previous {
                        announcement[2] &= 1;
                    }
                    self.send(machine, id, announcement);
                }
            }
            let due = self.machines[machine].exchange.due(self.now, self.wall);
            self.machines[machine].sent += due.len();
            for (id, datagram) in due {
                self.send(machine, id, datagram);
            }
        }
        while let Some(entry) = self.flying.first_entry() {
            if entry.key().0 > self.now - self.start {
                break;
            }
            let (link, to, datagram) = entry.remove();
            if !self.links[link].up {
                continue;
            }
            let (machine, id) = self.links[link].ends[to];
            let machine = &mut self.machines[machine];
            let outcome = machine
                .exchange
                .received(id, &datagram, self.now, self.wall);
            machine.carry_out(outcome, self.wall);
        }
        self.now += MS;
        self.wall += MS;
    }

    fn run(&mut self, time: Duration) {
        let end = self.now + time;
        while self.now < end {
            self.step();
        }
    }

    fn copy(&mut self, machine: usize, text: &str) {
        let machine = &mut self.machines[machine];
        machine.clipboard = text.to_owned();
        machine.is_written = false;
        machine.exchange.copied(self.wall);
        machine.exchange.read(Some(text), self.wall);
    }

    /// the clipboard becomes empty
    fn empty(&mut self, machine: usize) {
        let machine = &mut self.machines[machine];
        machine.clipboard.clear();
        machine.is_written = false;
        machine.exchange.copied(self.wall);
        machine.exchange.emptied(self.wall);
    }

    /// something that is no text is copied
    fn copy_image(&mut self, machine: usize) {
        let machine = &mut self.machines[machine];
        machine.clipboard = "image".to_owned();
        machine.is_written = false;
        machine.exchange.copied(self.wall);
        machine.exchange.read(None, self.wall);
    }

    fn written(&self, machine: usize) -> &[String] {
        &self.machines[machine].written
    }
}

/// a pair that knows about each other
fn pair(loss: u64, seed: u64) -> Network {
    let mut network = Network::new(2, loss, seed);
    network.connect(0, 1);
    network.run(Duration::from_secs(2));
    network
}

fn long_text(size: usize, seed: u64) -> String {
    let mut random = Random(seed + 1);
    let mut text = String::with_capacity(size);
    while text.len() + 4 <= size {
        text.push(['a', '\n', 'ä', '€', '😀'][random.below(5) as usize]);
    }
    text.extend(std::iter::repeat_n('.', size - text.len()));
    text
}

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn texts_arrive_intact_and_once_over_a_bad_link() {
    for seed in 0..30 {
        let mut network = pair(30, seed);
        for (i, size) in [1, 1099, 1100, 1101, 50_000].into_iter().enumerate() {
            let text = long_text(size, seed);
            let from = i % 2;
            network.copy(from, &text);
            network.run(10 * SECOND);
            assert_eq!(network.written(1 - from).last(), Some(&text), "seed {seed}");
        }
        assert_eq!(network.written(0).len(), 2);
        assert_eq!(network.written(1).len(), 3);
    }
}

#[test]
fn the_longest_text_arrives_and_a_longer_one_is_not_sent() {
    let mut network = pair(5, 1);
    let text = long_text(MAX_TEXT_SIZE, 1);
    network.copy(0, &text);
    network.run(30 * SECOND);
    assert!(network.written(1) == [text]);

    let sent = network.machines[0].sent;
    network.copy(0, &long_text(MAX_TEXT_SIZE + 1, 2));
    network.run(5 * SECOND);
    assert_eq!(network.machines[0].sent, sent);
    assert_eq!(network.written(1).len(), 1);
}

#[test]
fn a_transfer_leaves_room_for_input() {
    let mut network = pair(0, 1);
    network.copy(0, &long_text(MAX_TEXT_SIZE, 1));
    let mut sent = 0;
    for _ in 0..500 {
        network.step();
        let now = network.machines[0].sent;
        assert!(now - sent <= 4, "{} datagrams at once", now - sent);
        sent = now;
    }
    network.run(5 * SECOND);
    assert_eq!(network.written(1).len(), 1);
    // without loss, nothing is sent twice
    assert_eq!(network.machines[0].sent, MAX_TEXT_SIZE.div_ceil(1100));
}

#[test]
fn a_newer_copy_replaces_a_transfer_in_progress() {
    for seed in 0..20 {
        let mut network = pair(30, seed);
        for i in 0..10 {
            network.copy(0, &long_text(200_000, i));
            network.run(50 * MS);
        }
        network.copy(0, "the last one");
        network.run(10 * SECOND);
        assert_eq!(network.machines[1].clipboard, "the last one");
        assert_eq!(network.written(1), ["the last one"]);
    }
}

#[test]
fn nothing_is_sent_back_or_twice() {
    let mut network = pair(0, 1);
    network.copy(0, "a");
    network.run(5 * SECOND);
    network.copy(0, "a");
    network.run(5 * SECOND);
    assert_eq!(network.written(1), ["a"]);
    assert!(network.written(0).is_empty());

    network.copy(1, "b");
    network.run(5 * SECOND);
    assert_eq!(network.written(0), ["b"]);
    assert_eq!(network.written(1), ["a"]);

    // the first text again is news now
    network.copy(0, "a");
    network.run(5 * SECOND);
    assert_eq!(network.written(1), ["a", "a"]);
    assert_eq!(network.written(0), ["b"]);
}

#[test]
fn line_endings_of_windows_stay_there() {
    let mut network = pair(0, 1);
    network.copy(0, "a\r\nb\r\n");
    network.run(SECOND);
    assert_eq!(network.written(1), ["a\nb\n"]);
}

#[test]
fn what_is_not_for_others_is_not_sent() {
    let mut network = pair(0, 1);
    let wall = network.wall;
    let exchange = &mut network.machines[0].exchange;
    exchange.copied(wall);
    exchange.read(None, wall);
    network.copy(0, "");
    network.run(5 * SECOND);
    assert_eq!(network.machines[0].sent, 0);

    // and it ends the transfer of what it replaced
    network.copy(0, &long_text(MAX_TEXT_SIZE, 1));
    network.run(50 * MS);
    let wall = network.wall;
    network.machines[0].exchange.read(None, wall);
    let sent = network.machines[0].sent;
    network.run(5 * SECOND);
    assert_eq!(network.machines[0].sent, sent);
    assert!(network.written(1).is_empty());
}

#[test]
fn without_a_peer_the_latest_text_waits() {
    let mut network = Network::new(2, 0, 1);
    network.copy(0, "a");
    network.copy(0, "b");
    network.run(60 * SECOND);
    assert!(!network.machines[0].exchange.has_recipient(network.now));
    let first = network.connect(0, 1);
    network.run(2 * SECOND);
    assert!(network.machines[0].exchange.has_recipient(network.now));
    assert_eq!(network.written(1), ["b"]);

    // it has it already
    network.close(first);
    assert!(!network.machines[0].exchange.has_recipient(network.now));
    network.connect(1, 0);
    network.run(5 * SECOND);
    assert_eq!(network.written(1), ["b"]);
    assert!(network.written(0).is_empty());
}

#[test]
fn the_last_copy_wins_after_both_sides_copied_alone() {
    for later in [0, 1] {
        let mut network = Network::new(2, 20, 3);
        network.copy(1 - later, "earlier");
        network.run(5 * SECOND);
        network.copy(later, "later");
        network.run(5 * SECOND);
        network.connect(0, 1);
        network.run(10 * SECOND);
        for machine in &network.machines {
            assert_eq!(machine.clipboard, "later");
        }
    }
}

#[test]
fn a_copy_that_was_not_read_yet_is_not_overwritten_by_an_older_text() {
    let mut network = Network::new(2, 0, 1);
    network.copy(0, "earlier");
    network.run(SECOND);
    let wall = network.wall;
    network.machines[1].exchange.copied(wall);
    network.run(SECOND);
    network.connect(0, 1);
    network.run(SECOND);
    assert!(network.written(1).is_empty());
    network.machines[1].exchange.read(Some("later"), wall);
    network.run(SECOND);
    assert_eq!(network.written(0), ["later"]);
}

#[test]
fn two_connections_to_a_peer_deliver_once() {
    for seed in 0..10 {
        let mut network = pair(20, seed);
        // it dials back
        let second = network.connect(1, 0);
        network.run(2 * SECOND);
        network.copy(0, "a");
        network.run(5 * SECOND);
        assert_eq!(network.written(1), ["a"]);

        // the one in use breaks in the middle
        let text = long_text(100_000, seed);
        network.copy(1, &text);
        network.run(30 * MS);
        network.close(second);
        network.run(10 * SECOND);
        assert!(network.written(0) == [text]);
    }
}

#[test]
fn a_dead_connection_is_replaced() {
    let mut network = pair(0, 1);
    let second = network.connect(0, 1);
    network.run(2 * SECOND);
    // gone without being closed
    network.links[second].up = false;
    network.copy(0, "a");
    network.run(20 * SECOND);
    assert_eq!(network.written(1), ["a"]);
}

#[test]
fn received_texts_are_not_passed_on() {
    let mut network = Network::new(3, 0, 1);
    network.connect(0, 1);
    network.connect(1, 2);
    network.run(2 * SECOND);
    network.copy(0, "a");
    network.run(5 * SECOND);
    assert_eq!(network.written(1), ["a"]);
    assert!(network.written(2).is_empty());
    network.copy(1, "b");
    network.run(5 * SECOND);
    assert_eq!(network.written(0), ["b"]);
    assert_eq!(network.written(2), ["b"]);
}

#[test]
fn a_peer_that_announces_nothing_gets_nothing() {
    let mut network = Network::new(2, 0, 1);
    let link = network.connect(0, 1);
    network.links[link].old = true;
    network.copy(0, "a");
    network.run(20 * SECOND);
    assert_eq!(network.machines[0].sent, 0);
    assert!(!network.machines[0].exchange.has_recipient(network.now));
}

#[test]
fn switching_off_ends_both_directions() {
    let mut network = pair(0, 1);
    let wall = network.wall;
    network.machines[1].exchange.set_enabled(false, wall);
    network.run(SECOND);
    network.copy(0, "a");
    network.copy(1, "b");
    network.run(5 * SECOND);
    assert_eq!(network.machines[0].sent + network.machines[1].sent, 0);
    assert!(!network.machines[0].exchange.has_recipient(network.now));

    // "a" may be older than "b", which nobody knows here, so it does not replace it
    let wall = network.wall;
    network.machines[1].exchange.set_enabled(true, wall);
    network.run(5 * SECOND);
    assert!(network.written(1).is_empty());
    assert!(network.written(0).is_empty());
    // copied again, it is news
    network.copy(0, "a");
    network.run(5 * SECOND);
    assert_eq!(network.written(1), ["a"]);
}

/// A peer may have something by now that was never sent here, like an image.
#[test]
fn the_same_text_copied_again_is_sent_again() {
    let mut network = pair(0, 1);
    network.copy(0, "a");
    network.run(5 * SECOND);
    let wall = network.wall;
    let exchange = &mut network.machines[1].exchange;
    exchange.copied(wall);
    exchange.read(None, wall);
    network.copy(0, "a");
    network.run(5 * SECOND);
    assert_eq!(network.written(1), ["a", "a"]);
}

#[test]
fn removing_the_approval_ends_it_at_once() {
    let mut network = pair(0, 1);
    network.copy(0, &long_text(MAX_TEXT_SIZE, 1));
    network.run(50 * MS);
    network.machines[0].authorized.borrow_mut().clear();
    let sent = network.machines[0].sent;
    network.copy(1, "b");
    network.run(5 * SECOND);
    assert_eq!(network.machines[0].sent, sent);
    assert!(network.written(0).is_empty());
    assert!(network.written(1).is_empty());
}

#[test]
fn garbage_is_harmless() {
    let mut network = pair(0, 1);
    let (_, id) = network.links[0].ends[1];
    let mut random = Random(99);
    for _ in 0..200_000 {
        let mut datagram = (0..random.below(40))
            .map(|_| random.below(256) as u8)
            .collect::<Vec<_>>();
        if let Some(kind) = datagram.first_mut() {
            *kind = 0xF8 + random.below(3) as u8;
        }
        let machine = &mut network.machines[1];
        let outcome = machine
            .exchange
            .received(id, &datagram, network.now, network.wall);
        assert!(!matches!(outcome, Outcome::Write(_)));
    }
    // not UTF-8, and a transfer number from the future
    let mut chunk = vec![0xF8, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0];
    chunk.extend([0xC3, 0x28]);
    let mut late = Network::new(2, 0, 1);
    late.connect(0, 1);
    let (_, id) = late.links[0].ends[1];
    let exchange = &mut late.machines[1].exchange;
    let outcome = exchange.received(id, &chunk, late.now, late.wall);
    assert!(matches!(outcome, Outcome::Nothing));
    late.copy(0, "x");
    late.copy(0, "y");
    late.run(5 * SECOND);
}

#[test]
fn an_emptied_clipboard_empties_the_peer_that_holds_the_text() {
    for seed in 0..20 {
        let mut network = pair(30, seed);
        for from in [0, 1] {
            let (to, text) = (1 - from, format!("secret {from}"));
            network.copy(from, &text);
            network.run(10 * SECOND);
            assert_eq!(network.machines[to].clipboard, text, "seed {seed}");
            network.empty(from);
            network.run(20 * SECOND);
            assert_eq!(network.machines[to].clipboard, "", "seed {seed}");
            assert_eq!(network.machines[to].cleared, 1);
        }
        // nothing was sent back, and the next text is news again
        assert_eq!(network.written(0).len() + network.written(1).len(), 2);
        network.copy(0, "secret 0");
        network.run(10 * SECOND);
        assert_eq!(network.machines[1].clipboard, "secret 0");
    }
}

#[test]
fn what_is_not_empty_does_not_empty_anything() {
    let mut network = pair(0, 1);
    network.copy(0, "secret");
    network.run(SECOND);
    // an image, a text that is too long or private: the peer keeps the text
    network.copy_image(0);
    network.empty(0);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].clipboard, "secret");

    network.copy(0, "secret");
    network.run(SECOND);
    let wall = network.wall;
    network.machines[0].exchange.copied(wall);
    network.machines[0].exchange.read(None, wall);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].clipboard, "secret");
    assert_eq!(network.machines[1].cleared, 0);
}

#[test]
fn what_the_user_copied_on_the_peer_is_never_emptied() {
    // another text, the same text, and a copy that was not read yet
    for copy in [Some("mine"), Some("secret"), None] {
        let mut network = pair(0, 1);
        network.copy(0, "secret");
        network.run(SECOND);
        network.empty(0);
        match copy {
            Some(text) => network.copy(1, text),
            None => {
                let wall = network.wall;
                network.machines[1].exchange.copied(wall);
            }
        }
        network.run(5 * SECOND);
        assert_eq!(network.machines[1].cleared, 0, "{copy:?}");
        if let Some(text) = copy {
            assert_eq!(network.machines[1].clipboard, text);
        }
    }
    // a text that two peers have sent is neither's to empty
    let mut network = Network::new(3, 0, 1);
    network.connect(0, 1);
    network.connect(2, 1);
    network.run(2 * SECOND);
    network.copy(0, "secret");
    network.run(SECOND);
    network.copy(2, "secret");
    network.run(SECOND);
    network.empty(0);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].cleared, 0);
    assert_eq!(network.machines[1].clipboard, "secret");
    network.empty(2);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].cleared, 0);
    assert_eq!(network.machines[1].clipboard, "secret");
}

#[test]
fn a_received_text_that_is_emptied_here_is_not_reported_to_the_sender() {
    let mut network = pair(0, 1);
    network.copy(0, "secret");
    network.run(SECOND);
    let sent = network.machines[1].sent;
    network.empty(1);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].sent, sent);
    assert_eq!(network.machines[0].clipboard, "secret");
    // and a clearing finds nothing to empty
    network.empty(0);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].cleared, 0);
    assert!(network.written(0).is_empty());
}

#[test]
fn a_peer_that_was_away_is_emptied_when_it_returns_if_that_still_applies() {
    let mut network = Network::new(2, 10, 5);
    let link = network.connect(0, 1);
    network.run(2 * SECOND);
    network.copy(0, "secret");
    network.run(10 * SECOND);
    network.close(link);
    network.empty(0);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].clipboard, "secret");
    network.connect(1, 0);
    network.run(20 * SECOND);
    assert_eq!(network.machines[1].clipboard, "");

    // something else was copied meanwhile: a text replaces it, an image does not
    for text in [Some("newer"), None] {
        let mut network = Network::new(2, 0, 1);
        let link = network.connect(0, 1);
        network.run(2 * SECOND);
        network.copy(0, "secret");
        network.run(SECOND);
        network.close(link);
        network.empty(0);
        match text {
            Some(text) => network.copy(0, text),
            None => network.copy_image(0),
        }
        network.run(SECOND);
        network.connect(0, 1);
        network.run(5 * SECOND);
        assert_eq!(network.machines[1].cleared, usize::from(text.is_none()));
        assert_eq!(network.machines[1].clipboard == "newer", text.is_some());
    }
}

#[test]
fn only_the_peers_that_hold_the_text_are_asked() {
    let mut network = Network::new(3, 0, 1);
    network.connect(0, 1);
    network.run(2 * SECOND);
    network.copy(0, "secret");
    network.run(SECOND);
    network.empty(0);
    network.connect(0, 2);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].cleared, 1);
    assert_eq!(network.machines[2].cleared, 0);
    assert!(network.written(2).is_empty());
}

#[test]
fn a_peer_that_cannot_clear_gets_no_clearing() {
    let mut network = Network::new(2, 0, 1);
    let link = network.connect(0, 1);
    network.links[link].previous = true;
    network.run(2 * SECOND);
    network.copy(0, "secret");
    network.run(SECOND);
    assert_eq!(network.machines[1].clipboard, "secret");
    let sent = network.machines[0].sent;
    network.empty(0);
    network.run(30 * SECOND);
    assert_eq!(network.machines[0].sent, sent);
    assert_eq!(network.machines[1].clipboard, "secret");
}

#[test]
fn switching_off_and_the_approval_end_a_clearing() {
    let mut network = Network::new(2, 0, 1);
    let link = network.connect(0, 1);
    network.run(2 * SECOND);
    network.copy(0, "secret");
    network.run(SECOND);
    network.close(link);
    network.empty(0);
    let wall = network.wall;
    network.machines[0].exchange.set_enabled(false, wall);
    network.machines[0].exchange.set_enabled(true, wall);
    network.connect(0, 1);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].cleared, 0);

    let mut network = Network::new(2, 0, 1);
    let link = network.connect(0, 1);
    network.run(2 * SECOND);
    network.copy(0, "secret");
    network.run(SECOND);
    network.close(link);
    network.empty(0);
    network.machines[0].authorized.borrow_mut().clear();
    network.run(SECOND);
    network.machines[0]
        .authorized
        .borrow_mut()
        .insert(Network::name(1));
    network.connect(0, 1);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].cleared, 0);
}

#[test]
fn a_peer_that_got_the_text_but_was_not_heard_from_is_emptied_too() {
    let mut network = Network::new(2, 0, 1);
    let link = network.connect(0, 1);
    network.run(2 * SECOND);
    network.copy(0, "secret");
    // the text has arrived, its acknowledgement is on the way
    while network.machines[1].clipboard != "secret" {
        network.step();
    }
    network.close(link);
    network.empty(0);
    network.connect(0, 1);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].clipboard, "");
    assert_eq!(network.machines[1].cleared, 1);

    // nor does it matter that an older text of the peer comes in during the transfer
    let mut network = Network::new(2, 0, 1);
    network.copy(1, "older");
    network.run(SECOND);
    network.copy(0, "secret");
    network.run(SECOND);
    network.connect(0, 1);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].clipboard, "secret");
    network.empty(0);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].clipboard, "");

    // one that never received it is not asked
    let mut network = Network::new(2, 0, 1);
    let link = network.connect(0, 1);
    network.run(2 * SECOND);
    network.close(link);
    network.copy(0, "secret");
    network.run(SECOND);
    network.empty(0);
    network.connect(0, 1);
    network.run(5 * SECOND);
    assert_eq!(network.machines[1].cleared, 0);
    assert!(network.written(1).is_empty());
}

/// The clipboard's change was counted after our write, so it is unread when the clearing
/// arrives, and is only then found to be our own text.
#[test]
fn a_clearing_that_arrives_during_an_unread_change_waits_for_it() {
    // what the clipboard holds in the end, whether we wrote it, whether it was read as a
    // copy of the user
    for (text, is_written, is_read) in [
        ("secret", true, false),
        // the same text, which the watcher tells from ours
        ("secret", false, false),
        ("mine", false, true),
    ] {
        let mut network = pair(0, 1);
        network.copy(0, "secret");
        network.run(SECOND);
        assert_eq!(network.machines[1].clipboard, "secret");
        let wall = network.wall;
        network.machines[1].exchange.copied(wall);
        network.empty(0);
        network.run(5 * SECOND);
        // acknowledged, but not carried out yet
        assert_eq!(network.machines[1].clipboard, "secret");
        let machine = &mut network.machines[1];
        machine.clipboard = text.to_owned();
        machine.is_written = is_written;
        if is_read {
            machine.exchange.read(Some(text), wall);
        }
        let outcome = machine.exchange.not_copied();
        machine.carry_out(outcome, wall);
        assert_eq!(machine.cleared, usize::from(is_written), "{text} {is_read}");
        assert_eq!(machine.clipboard.is_empty(), is_written);
        // and it is not repeated
        network.run(5 * SECOND);
        assert_eq!(network.machines[1].cleared, usize::from(is_written));
    }

    // a text from another peer, or an empty clipboard here, ends the wait as well
    let mut network = pair(0, 1);
    network.copy(0, "secret");
    network.run(SECOND);
    let wall = network.wall;
    network.machines[1].exchange.copied(wall);
    network.empty(0);
    network.run(5 * SECOND);
    network.machines[1].exchange.emptied(wall);
    let outcome = network.machines[1].exchange.not_copied();
    network.machines[1].carry_out(outcome, wall);
    assert_eq!(network.machines[1].cleared, 0);
}
