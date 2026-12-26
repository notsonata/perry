use std::time::{Duration, Instant};

use crate::{FRAMES, Frame, PACKET, Packet, RATE, Source};

/// how much silence is sent before the stream ends
const SILENCE: u32 = 200;
/// A recording that is this far behind the clock has a gap: Windows, for one, records nothing
/// while nothing is played.
const GAP: Duration = Duration::from_millis(60);

/// Cuts recorded sound into packets.
pub struct Packer {
    source: Source,
    stream: u16,
    number: u32,
    frames: [Frame; FRAMES],
    filled: usize,
    /// packets of silence in a row; the stream is over from [`SILENCE`] on
    silent: u32,
    /// when what was recorded so far had been played
    until: Option<Instant>,
}

impl Packer {
    /// `stream`: the number of the first stream, best a random one, as the other device may
    /// still know one from before
    pub fn new(source: Source, stream: u16) -> Self {
        Self {
            source,
            stream,
            number: 0,
            frames: [[0; 2]; FRAMES],
            filled: 0,
            silent: SILENCE,
            until: None,
        }
    }

    /// whether there is anything to hear, or was a moment ago
    pub fn is_sounding(&self) -> bool {
        self.silent < SILENCE
    }

    /// `recorded` has just been recorded
    pub fn push(&mut self, recorded: &[Frame], now: Instant, mut send: impl FnMut(&Packet)) {
        let length = Duration::from_secs(recorded.len() as u64) / RATE;
        let until = self.until.map_or(now, |until| until + length);
        let behind = now.saturating_duration_since(until);
        self.until = Some(if behind > GAP {
            self.restart();
            now
        } else {
            // the clock of the recording may be a little slower or faster than this one
            (until + behind / 64).min(now + GAP)
        });
        for frame in recorded {
            self.frames[self.filled] = *frame;
            self.filled += 1;
            if self.filled == FRAMES {
                self.filled = 0;
                self.packet(&mut send);
            }
        }
    }

    fn restart(&mut self) {
        if self.is_sounding() {
            self.end();
        }
        self.filled = 0;
    }

    fn end(&mut self) {
        self.stream = self.stream.wrapping_add(1);
        self.number = 0;
        self.silent = SILENCE;
    }

    fn packet(&mut self, send: &mut impl FnMut(&Packet)) {
        // some programs play silence with noise of one bit
        let is_silent = self.frames.as_flattened().iter().all(|s| s.abs() <= 1);
        if !is_silent {
            self.silent = 0;
        } else if self.silent < SILENCE {
            self.silent += 1;
            if self.silent == SILENCE {
                return self.end();
            }
        } else {
            return;
        }
        send(&Packet {
            source: self.source,
            stream: self.stream,
            number: self.number,
            frames: self.frames,
        });
        self.number += 1;
    }
}

const _: () = assert!(PACKET.as_millis() as usize * RATE as usize / 1000 == FRAMES);

#[cfg(test)]
mod tests {
    use super::*;

    const SOUND: [Frame; 480] = [[1000, -1000]; 480];
    const NOTHING: [Frame; 480] = [[0, 1]; 480];
    const TEN: Duration = Duration::from_millis(10);

    struct Recording {
        packer: Packer,
        now: Instant,
        sent: Vec<(u16, u32)>,
    }

    impl Recording {
        fn new() -> Self {
            Self {
                packer: Packer::new(Source::Sound, u16::MAX),
                now: Instant::now(),
                sent: Vec::new(),
            }
        }

        fn record(&mut self, frames: &[Frame], times: u32) -> Vec<(u16, u32)> {
            for _ in 0..times {
                self.now += TEN;
                let sent = &mut self.sent;
                self.packer
                    .push(frames, self.now, |p| sent.push((p.stream, p.number)));
            }
            std::mem::take(&mut self.sent)
        }
    }

    #[test]
    fn sound_is_cut_into_packets() {
        let mut recording = Recording::new();
        let expected = [(u16::MAX, 0), (u16::MAX, 1), (u16::MAX, 2), (u16::MAX, 3)];
        assert_eq!(recording.record(&SOUND, 2), expected);
        // what does not fill a packet waits
        assert_eq!(recording.record(&SOUND[..200], 1), []);
        assert_eq!(recording.record(&SOUND[..40], 1), [(u16::MAX, 4)]);
    }

    #[test]
    fn silence_ends_the_stream_and_sound_begins_the_next_one() {
        let mut recording = Recording::new();
        assert_eq!(recording.record(&NOTHING, 5), []);
        assert!(!recording.packer.is_sounding());
        recording.record(&SOUND, 1);
        assert!(recording.packer.is_sounding());
        let silence = recording.record(&NOTHING, 300);
        assert_eq!(silence.len() as u32, SILENCE - 1, "a second, then nothing");
        assert!(!recording.packer.is_sounding());
        assert_eq!(recording.record(&SOUND, 1), [(0, 0), (0, 1)]);
        // a pause between words does not
        recording.record(&NOTHING, 50);
        assert_eq!(recording.record(&SOUND, 1), [(0, 102), (0, 103)]);
    }

    #[test]
    fn a_gap_in_the_recording_begins_a_new_stream() {
        let mut recording = Recording::new();
        recording.record(&SOUND, 3);
        // late, but nothing is missing
        recording.now += Duration::from_millis(40);
        assert_eq!(recording.record(&SOUND, 1)[0], (u16::MAX, 6));
        recording.now += Duration::from_millis(100);
        assert_eq!(recording.record(&SOUND, 1)[0], (0, 0));
    }

    #[test]
    fn a_faster_or_slower_clock_is_no_gap() {
        for off in [-1, 1] {
            let mut recording = Recording::new();
            for i in 0..100_000 {
                // 200 ppm
                if i % 5 == 0 {
                    recording.now = match off {
                        1 => recording.now + Duration::from_micros(10),
                        _ => recording.now - Duration::from_micros(10),
                    };
                }
                let sent = recording.record(&SOUND, 1);
                assert_eq!(sent.first(), Some(&(u16::MAX, i * 2)), "{off}");
            }
        }
    }
}
