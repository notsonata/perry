//! With a network that is made up, and clocks that differ.

use std::{f64::consts::PI, time::Duration};

use super::*;
use crate::Source;

/// what the system asks for at once
const ASKED: usize = 512;
const LEVEL: f64 = 10_000.;
const HERTZ: f64 = 440.;

struct Random(u64);

impl Random {
    /// from 0 to 1
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

struct Simulation {
    zero: Instant,
    player: Player,
    /// how much faster the recording device is
    drift: f64,
    /// the time a packet takes, or `None` if it gets lost
    network: Box<dyn FnMut(u32) -> Option<f64>>,
    /// when the last one arrives: none overtakes another
    last: f64,
    level: Box<dyn Fn(f64) -> f64>,
    /// (when it arrives, packet)
    under_way: Vec<(f64, Packet)>,
    sent: u32,
    /// milliseconds
    now: f64,
    out: Vec<Sample>,
    report: Report,
    largest: Report,
}

impl Simulation {
    fn new(drift: f64, network: impl FnMut(u32) -> Option<f64> + 'static) -> Self {
        let zero = Instant::now();
        Self {
            zero,
            player: Player::new(zero),
            drift,
            network: Box::new(network),
            last: 0.,
            level: Box::new(|_| LEVEL),
            under_way: Vec::new(),
            sent: 0,
            now: 0.,
            out: Vec::new(),
            report: Report::default(),
            largest: Report::default(),
        }
    }

    fn run(&mut self, seconds: f64) -> &[Sample] {
        let end = self.now + seconds * 1000.;
        self.out.clear();
        self.largest = Report::default();
        while self.now < end {
            loop {
                // it is sent when it is complete
                let at = f64::from(self.sent + 1) * PACKET / (1. + self.drift);
                if at > self.now {
                    break;
                }
                let number = self.sent;
                let frames = std::array::from_fn(|i| {
                    let t = (number as usize * FRAMES + i) as f64 / f64::from(RATE);
                    let level = (self.level)(t);
                    [(level * (2. * PI * HERTZ * t).sin()).round() as i16; 2]
                });
                if let Some(takes) = (self.network)(number) {
                    let packet = Packet {
                        source: Source::Sound,
                        stream: 1,
                        number,
                        frames,
                    };
                    self.last = self.last.max(at + takes);
                    self.under_way.push((self.last, packet));
                }
                self.sent += 1;
            }
            self.under_way.sort_by(|a, b| a.0.total_cmp(&b.0));
            while self
                .under_way
                .first()
                .is_some_and(|(at, _)| *at <= self.now)
            {
                let (at, packet) = self.under_way.remove(0);
                self.player.receive(&packet, self.time(at));
            }
            let mut out = [[0.; 2]; ASKED];
            self.report = self.player.play(&mut out, self.time(self.now));
            self.largest.delay = self.largest.delay.max(self.report.delay);
            self.out.extend(out);
            self.now += ASKED as f64 * 1000. / f64::from(RATE);
        }
        &self.out
    }

    fn time(&self, ms: f64) -> Instant {
        self.zero + Duration::from_secs_f64(ms / 1000.)
    }
}

/// the largest step from one frame to the next, compared with that of the sound itself
fn roughness(out: &[Sample]) -> f64 {
    let largest = out
        .windows(2)
        .map(|w| f64::from((w[1][0] - w[0][0]).abs()))
        .fold(0., f64::max);
    largest / (LEVEL / 32768. * 2. * PI * HERTZ / f64::from(RATE))
}

fn loudness(out: &[Sample]) -> f64 {
    let sum: f64 = out.iter().map(|f| f64::from(f[0]).powi(2)).sum();
    (sum / out.len() as f64).sqrt() / (LEVEL / 32768. / 2f64.sqrt())
}

#[test]
fn an_even_network_gives_a_short_delay_whatever_the_clocks_do() {
    for drift in [-300e-6, 0., 300e-6] {
        let mut simulation = Simulation::new(drift, |_| Some(3.));
        simulation.run(25.);
        let roughness = roughness(simulation.run(60.));
        let Report {
            delay, lost, gaps, ..
        } = simulation.report;
        assert!(roughness < 1.02, "{drift}: {roughness}");
        assert!(delay < 25., "{drift}: {delay}");
        assert_eq!((lost, gaps), (0, 0), "{drift}");
    }
}

#[test]
fn an_uneven_network_is_not_heard() {
    let mut random = Random(7);
    // mostly fast, and now and then 60 ms later
    let mut simulation = Simulation::new(80e-6, move |number| {
        let slow = if number % 400 < 5 { 60. } else { 0. };
        Some(2. + 8. * random.next() + slow)
    });
    simulation.run(30.);
    let before = simulation.report;
    let out = simulation.run(60.);
    let (roughness, loudness) = (roughness(out), loudness(out));
    assert!(roughness < 1.02, "{roughness}");
    assert!((loudness - 1.).abs() < 0.01, "{loudness}");
    let after = simulation.report;
    assert_eq!((after.lost, after.gaps), (before.lost, before.gaps));
    assert!(simulation.largest.delay < 100., "{:?}", simulation.largest);
}

#[test]
fn the_delay_becomes_short_again() {
    let mut simulation = Simulation::new(0., |number| {
        Some(if number < 1000 && number % 100 == 0 {
            120.
        } else {
            2.
        })
    });
    simulation.run(5.);
    let high = simulation.report;
    assert!(high.delay > 100., "{high:?}");
    simulation.run(50.);
    let low = simulation.report;
    assert!(low.delay < 30., "{low:?}");
    assert_eq!((high.lost, high.gaps), (low.lost, low.gaps));
}

#[test]
fn lost_packets_leave_no_clicks() {
    let mut random = Random(3);
    let mut simulation = Simulation::new(0., move |_| (random.next() > 0.03).then_some(2.));
    simulation.run(5.);
    let out = simulation.run(20.);
    // a click would be 30 times as steep
    let (roughness, loudness) = (roughness(out), loudness(out));
    assert!(roughness < 6., "{roughness}");
    assert!(loudness > 0.95, "{loudness}");
    let Report { lost, gaps, .. } = simulation.report;
    assert!((90..210).contains(&lost), "{lost}");
    assert_eq!(gaps, 0);
}

#[test]
fn it_goes_on_after_the_network_was_away() {
    let mut simulation = Simulation::new(0., |number| match number {
        // everything of this second arrives at its end
        1000..1200 => Some(f64::from(1200 - number) * PACKET),
        // nothing of this one arrives
        3000..3200 => None,
        _ => Some(2.),
    });
    simulation.run(5.);
    let out = simulation.run(0.9);
    let quiet = &out[RATE as usize / 5..];
    assert!(quiet.iter().all(|f| f[0].abs() < 1e-6), "faded out");
    let out = simulation.run(9.);
    assert!(roughness(out) < 6.);
    // the slow second is remembered, but the delay stays within limits
    assert!(simulation.report.delay < 600., "{:?}", simulation.report);
    simulation.run(3.);
    let out = simulation.run(60.);
    assert!((loudness(out) - 1.).abs() < 0.01);
    let Report { delay, gaps, .. } = simulation.report;
    assert!(delay < 25., "{delay}");
    assert_eq!(gaps, 2);
}

#[test]
fn silence_is_used_to_catch_up() {
    let mut simulation = Simulation::new(0., |number| Some(if number == 200 { 150. } else { 2. }));
    // speech: a pause each second
    simulation.level = Box::new(|t| if t.fract() > 0.7 { 0. } else { LEVEL });
    simulation.run(2.);
    assert!(simulation.report.delay > 150., "{:?}", simulation.report);
    // the slow packet is forgotten after 20 s, and with the next pause the delay is short
    simulation.run(20.5);
    assert!(simulation.report.delay < 30., "{:?}", simulation.report);
}

#[test]
fn the_beginning_is_kept_and_a_new_stream_replaces_the_old_one() {
    let zero = Instant::now();
    let mut player = Player::new(zero);
    let at = |ms: u32| zero + Duration::from_millis(ms.into());
    let packet = |stream, number, sample| Packet {
        source: Source::Sound,
        stream,
        number,
        frames: [[sample; 2]; FRAMES],
    };
    // the output needs 70 ms to start
    for number in 0..14 {
        player.receive(&packet(u16::MAX, number, 8192), at(number * 5));
    }
    let mut out = [[0.; 2]; FRAMES];
    assert!(player.play(&mut out, at(70)).playing);
    assert_eq!(player.source.next, 2);

    player.receive(&packet(0, 0, -8192), at(75));
    // overtaken
    player.receive(&packet(u16::MAX, 14, 8192), at(76));
    assert!(!player.play(&mut out, at(76)).playing);
    for number in 1..12 {
        player.receive(&packet(0, number, -8192), at(75 + number * 5));
        player.play(&mut out, at(76 + number * 5));
    }
    assert!(
        (out[FRAMES - 1][0] + 0.25).abs() < 1e-3,
        "{:?}",
        out[FRAMES - 1]
    );
}

#[test]
fn nothing_strange_that_arrives_makes_it_panic() {
    let zero = Instant::now();
    let mut player = Player::new(zero);
    let mut random = Random(11);
    let mut out = [[0.; 2]; ASKED];
    let mut now = zero;
    for _ in 0..20_000 {
        let pick = |random: &mut Random, of: &[u32]| of[(random.next() * of.len() as f64) as usize];
        let packet = Packet {
            source: Source::Sound,
            stream: pick(&mut random, &[0, 1, 0x7FFF, 0x8000, 0xFFFF]) as u16,
            number: pick(
                &mut random,
                &[0, 1, 2, 500, 100_000, u32::MAX - 1, u32::MAX],
            ),
            frames: [[i16::MIN; 2]; FRAMES],
        };
        player.receive(&packet, now);
        if random.next() < 0.3 {
            player.play(&mut out, now);
            assert!(out.as_flattened().iter().all(|s| s.abs() < 2.));
        }
        now += Duration::from_micros((random.next() * 9000.) as u64);
    }
}
