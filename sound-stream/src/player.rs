use std::time::Instant;

use crate::{
    FRAMES, Frame, Packet, RATE,
    resampler::{Block, Resampler, Sample},
};

/// in milliseconds, like all times here
const PACKET: f64 = FRAMES as f64 * 1000. / RATE as f64;

/// packets that are kept
const SLOTS: usize = 512;

/// for how long the slowest packets are remembered
const MEMORY: usize = 20;
const SECOND: f64 = 1000.;

/// how unevenly packets arrive until more is known
const ASSUMED: f64 = 20.;
/// for what is not measured, such as when exactly the system asks for sound
const RESERVE: f64 = 6.;
/// the delay it aims at
const DELAY: (f64, f64) = (20., 250.);

/// how much faster or slower it may play
const BEND: f64 = 0.005;
/// in which time it makes up for a delay that is wrong
const SETTLE: f64 = 2000.;
/// how long the delay is averaged
const AVERAGE: f64 = 300.;
/// more than this too late is not made up for by playing faster
const FAR: f64 = 300.;
/// in silence, more than this too late or early is corrected at once
const NEAR: f64 = 4.;
/// how much more than the delay is kept of the beginning, as the output may have to start
const BEGINNING: f64 = 80.;

/// in how many packets a sound that is missing fades out
const FADE: u32 = 4;
/// in how many frames it goes over to one that is there again
const JOIN: usize = 96;

/// Makes even sound of packets that arrive unevenly.
///
/// Packet `n` of a stream arrives at `start + n * 5 ms + x`, where `x` is between 0 for the
/// fastest and the unevenness (`jitter`) for the slowest. So that the slowest is there when it
/// is needed, everything is played that much after the fastest could have been. `start` and
/// the unevenness are measured. The clocks of the devices are not compared, and how long the
/// fastest took is not known, and not needed.
pub struct Player {
    source: Source,
    resampler: Resampler,
    /// how far behind the fastest packet it plays, averaged; `None` if that has to be found out
    delay: Option<f64>,
}

/// what is told of it
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Report {
    /// Sound was played that had arrived.
    pub playing: bool,
    /// milliseconds from the arrival of the fastest packets to when they are played
    pub delay: f64,
    /// milliseconds between the fastest and the slowest packets
    pub jitter: f64,
    /// packets that never came, or too late
    pub lost: u64,
    /// how often there was nothing left to play
    pub gaps: u64,
}

struct Source {
    zero: Instant,
    slots: Vec<Slot>,
    stream: Option<u16>,
    /// the next packet to play
    next: u32,
    /// the one after the last that arrived
    end: u32,
    playing: bool,
    /// the next packet does not go on where the last one ended
    joins: bool,
    arrivals: Arrivals,
    concealer: Concealer,
    lost: u64,
    gaps: u64,
}

#[derive(Clone)]
struct Slot {
    number: Option<u32>,
    frames: [Frame; FRAMES],
}

impl Player {
    pub fn new(now: Instant) -> Self {
        let empty = Slot {
            number: None,
            frames: [[0; 2]; FRAMES],
        };
        Self {
            source: Source {
                zero: now,
                slots: vec![empty; SLOTS],
                stream: None,
                next: 0,
                end: 0,
                playing: false,
                joins: true,
                arrivals: Arrivals::new(),
                concealer: Concealer::new(),
                lost: 0,
                gaps: 0,
            },
            resampler: Resampler::new(),
            delay: None,
        }
    }

    pub fn receive(&mut self, packet: &Packet, arrived: Instant) {
        self.source.receive(packet, arrived);
    }

    /// Fill `out` with what is to be heard from now on.
    pub fn play(&mut self, out: &mut [Sample], now: Instant) -> Report {
        let source = &mut self.source;
        let now = source.at(now);
        let length = out.len() as f64 * 1000. / f64::from(RATE);
        let jitter = source.arrivals.jitter(now);
        let aim = (jitter + length + RESERVE).clamp(DELAY.0, DELAY.1);
        if !source.playing {
            self.delay = None;
            source.begin(now, aim);
        }
        let mut step = 1.;
        // how much too late it is
        let mut excess = 0.;
        let mut delay = 0.;
        if source.playing {
            let buffered = self.resampler.buffered() * 1000. / f64::from(RATE);
            let current = source.behind(now, source.next) + buffered;
            delay = match self.delay {
                Some(average) => average + (current - average) * (length / AVERAGE).min(1.),
                None => current,
            };
            excess = delay - aim;
            if excess > FAR {
                let skipped = (excess / PACKET) as u32;
                source.next = source.next.saturating_add(skipped).min(source.end);
                source.joins = false;
                delay -= f64::from(skipped) * PACKET;
                excess = 0.;
            }
            step += (excess / SETTLE).clamp(-BEND, BEND);
        }
        let mut corrected = 0.;
        self.resampler.play(out, step, || {
            let (block, correction) = source.next_block(excess + corrected);
            corrected += correction;
            block
        });
        self.delay = source.playing.then_some(delay + corrected);
        Report {
            playing: source.playing,
            delay,
            jitter,
            lost: source.lost,
            gaps: source.gaps,
        }
    }
}

impl Source {
    fn at(&self, time: Instant) -> f64 {
        time.saturating_duration_since(self.zero).as_secs_f64() * 1000.
    }

    /// how long before `now` the packet would have arrived, if it was one of the fastest
    fn behind(&self, now: f64, number: u32) -> f64 {
        now - self.arrivals.fastest() - f64::from(number) * PACKET
    }

    fn slot(&mut self, number: u32) -> &mut Slot {
        &mut self.slots[number as usize % SLOTS]
    }

    fn has(&self, number: u32) -> bool {
        self.slots[number as usize % SLOTS].number == Some(number)
    }

    fn receive(&mut self, packet: &Packet, arrived: Instant) {
        let now = self.at(arrived);
        let Packet {
            stream,
            number,
            frames,
            ..
        } = packet;
        if self.stream != Some(*stream) {
            // one from the stream before that was overtaken
            if self
                .stream
                .is_some_and(|s| stream.wrapping_sub(s) > 1 << 15)
            {
                return;
            }
            self.stream = Some(*stream);
            self.arrivals.restart(now);
            self.slots.iter_mut().for_each(|slot| slot.number = None);
            self.playing = false;
            self.joins = false;
            self.next = *number;
            self.end = *number;
        }
        self.arrivals.add(now, now - f64::from(*number) * PACKET);
        // played already, or given up
        if self.playing && *number < self.next {
            return;
        }
        *self.slot(*number) = Slot {
            number: Some(*number),
            frames: *frames,
        };
        self.end = self.end.max(number.saturating_add(1));
        if !self.playing {
            self.next = self.next.min(*number);
        }
        self.next = self.next.max(self.end.saturating_sub(SLOTS as u32));
    }

    /// Start to play, if it is time for that.
    fn begin(&mut self, now: f64, aim: f64) {
        while self.next < self.end
            && (!self.has(self.next) || self.behind(now, self.next) > aim + BEGINNING)
        {
            self.next += 1;
        }
        self.playing = self.next < self.end && self.behind(now, self.next) >= aim;
    }

    /// The next 5 ms, and how much more (or less) of a delay there is after them. `excess`:
    /// how much more than wanted there is before.
    fn next_block(&mut self, excess: f64) -> (Block, f64) {
        if self.playing && self.next >= self.end {
            // It goes on with what is missing now, which is later than planned.
            self.playing = false;
            self.joins = false;
            self.gaps += u64::from(!self.concealer.is_silent());
        }
        if !self.playing {
            return (self.concealer.conceal(), 0.);
        }
        let mut correction = 0.;
        // in silence, nobody hears what is left out or put in
        if self.concealer.is_silent() {
            while excess + correction > NEAR
                && self.next + 1 < self.end
                && self.is_silence(self.next)
            {
                self.next += 1;
                correction -= PACKET;
            }
            if excess < -NEAR && self.is_silence(self.next) {
                return ([[0.; 2]; FRAMES], PACKET);
            }
        }
        let number = self.next;
        self.next += 1;
        if !self.has(number) {
            self.lost += 1;
            self.joins = false;
            return (self.concealer.conceal(), correction);
        }
        let joins = std::mem::replace(&mut self.joins, true);
        let frames = &self.slots[number as usize % SLOTS].frames;
        let block = frames.map(|frame| frame.map(|sample| f32::from(sample) / 32768.));
        (self.concealer.pass(block, joins), correction)
    }

    fn is_silence(&self, number: u32) -> bool {
        let slot = &self.slots[number as usize % SLOTS];
        slot.number == Some(number) && slot.frames.as_flattened().iter().all(|s| s.abs() <= 1)
    }
}

/// when packets arrive, compared with when they were recorded
struct Arrivals {
    /// of each of the last seconds: which, the fastest and the slowest
    seconds: [Option<(u64, f64, f64)>; MEMORY],
    /// how uneven it was in the stream before, and until when that counts
    before: (f64, f64),
}

impl Arrivals {
    fn new() -> Self {
        Self {
            seconds: [None; MEMORY],
            before: (ASSUMED, MEMORY as f64 * SECOND),
        }
    }

    /// another stream begins
    fn restart(&mut self, now: f64) {
        self.before = (self.jitter(now), now + MEMORY as f64 * SECOND);
        self.seconds = [None; MEMORY];
    }

    fn add(&mut self, now: f64, start: f64) {
        let second = (now / SECOND) as u64;
        let slot = &mut self.seconds[second as usize % MEMORY];
        *slot = match *slot {
            Some((s, fastest, slowest)) if s == second => {
                Some((s, fastest.min(start), slowest.max(start)))
            }
            _ => Some((second, start, start)),
        };
        for slot in &mut self.seconds {
            slot.take_if(|(s, ..)| *s + MEMORY as u64 <= second);
        }
    }

    /// when a packet with the number 0 would have arrived at the earliest
    fn fastest(&self) -> f64 {
        let seconds = self.seconds.iter().flatten();
        seconds.fold(f64::INFINITY, |min, (_, fastest, _)| min.min(*fastest))
    }

    fn jitter(&self, now: f64) -> f64 {
        let seconds = self.seconds.iter().flatten();
        let slowest = seconds.fold(f64::NEG_INFINITY, |max, (.., slowest)| max.max(*slowest));
        let measured = (slowest - self.fastest()).max(0.);
        match self.before {
            (before, until) if now < until => measured.max(before),
            _ => measured,
        }
    }
}

/// Fills in what is missing: the last sound backwards, forwards again and so on, which goes on
/// smoothly from where it ended, and fades out.
struct Concealer {
    last: Block,
    /// packets that were filled in since
    filled: u32,
}

impl Concealer {
    fn new() -> Self {
        Self {
            last: [[0.; 2]; FRAMES],
            filled: 0,
        }
    }

    fn is_silent(&self) -> bool {
        let limit = 1.5 / 32768.;
        self.filled >= FADE || self.last.as_flattened().iter().all(|s| s.abs() < limit)
    }

    fn conceal(&mut self) -> Block {
        self.last.reverse();
        let from = FADE.saturating_sub(self.filled) as f32 / FADE as f32;
        let to = FADE.saturating_sub(self.filled + 1) as f32 / FADE as f32;
        self.filled = (self.filled + 1).min(FADE);
        let mut block = self.last;
        for (i, frame) in block.iter_mut().enumerate() {
            let level = from + (to - from) * i as f32 / FRAMES as f32;
            *frame = frame.map(|sample| sample * level);
        }
        block
    }

    /// `joins`: it goes on where the last one ended
    fn pass(&mut self, mut block: Block, joins: bool) -> Block {
        let real = block;
        if !joins {
            let before = self.conceal();
            for (i, (frame, before)) in block.iter_mut().zip(before).take(JOIN).enumerate() {
                let new = i as f32 / JOIN as f32;
                for (sample, before) in frame.iter_mut().zip(before) {
                    *sample = *sample * new + before * (1. - new);
                }
            }
        }
        self.last = real;
        self.filled = 0;
        block
    }
}

#[cfg(test)]
#[path = "player_tests.rs"]
mod tests;
