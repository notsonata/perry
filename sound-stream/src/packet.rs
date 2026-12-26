use crate::{FRAMES, Frame};

const HEADER: usize = 8;

/// the size of a datagram
pub const PACKET_BYTES: usize = HEADER + FRAMES * 4;

/// what was recorded
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// what the device plays
    Sound = 0x01,
    Microphone = 0x02,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub source: Source,
    pub stream: u16,
    pub number: u32,
    pub frames: [Frame; FRAMES],
}

impl Packet {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(PACKET_BYTES);
        bytes.extend([self.source as u8, 0]);
        bytes.extend(self.stream.to_le_bytes());
        bytes.extend(self.number.to_le_bytes());
        for sample in self.frames.as_flattened() {
            bytes.extend(sample.to_le_bytes());
        }
        bytes
    }

    /// `None` if it is something else
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let [kind, _, s0, s1, n0, n1, n2, n3, sound @ ..] = bytes else {
            return None;
        };
        let source = match kind {
            0x01 => Source::Sound,
            0x02 => Source::Microphone,
            _ => return None,
        };
        if sound.len() != FRAMES * 4 {
            return None;
        }
        let mut frames = [[0; 2]; FRAMES];
        for (frame, bytes) in frames.iter_mut().zip(sound.as_chunks::<4>().0) {
            *frame = [
                i16::from_le_bytes([bytes[0], bytes[1]]),
                i16::from_le_bytes([bytes[2], bytes[3]]),
            ];
        }
        Some(Self {
            source,
            stream: u16::from_le_bytes([*s0, *s1]),
            number: u32::from_le_bytes([*n0, *n1, *n2, *n3]),
            frames,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_are_as_described() {
        let mut frames = [[0; 2]; FRAMES];
        frames[0] = [0x0102, -2];
        let mut packet = Packet {
            source: Source::Sound,
            stream: 0x0304,
            number: 0x0506_0708,
            frames,
        };
        let bytes = packet.encode();
        assert_eq!(bytes.len(), PACKET_BYTES);
        let start = [1, 0, 4, 3, 8, 7, 6, 5, 2, 1, 0xFE, 0xFF];
        assert_eq!(bytes[..12], start);
        assert_eq!(Packet::decode(&bytes).as_ref(), Some(&packet));
        packet.source = Source::Microphone;
        let of_microphone = packet.encode();
        assert_eq!(of_microphone[0], 2);
        assert_eq!(of_microphone[1..], bytes[1..]);
        assert_eq!(Packet::decode(&of_microphone), Some(packet));
        assert_eq!(Packet::decode(&[&[3], &bytes[1..]].concat()), None);
        assert_eq!(Packet::decode(&bytes[1..]), None);
        assert_eq!(Packet::decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(Packet::decode(&[]), None);
    }
}
