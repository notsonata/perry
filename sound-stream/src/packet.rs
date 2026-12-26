use crate::{FRAMES, Frame};

const KIND: u8 = 0x01;
const HEADER: usize = 8;

/// the size of a datagram
pub const PACKET_BYTES: usize = HEADER + FRAMES * 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub stream: u16,
    pub number: u32,
    pub frames: [Frame; FRAMES],
}

impl Packet {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(PACKET_BYTES);
        bytes.extend([KIND, 0]);
        bytes.extend(self.stream.to_le_bytes());
        bytes.extend(self.number.to_le_bytes());
        for sample in self.frames.as_flattened() {
            bytes.extend(sample.to_le_bytes());
        }
        bytes
    }

    /// `None` if it is something else
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let [KIND, _, s0, s1, n0, n1, n2, n3, sound @ ..] = bytes else {
            return None;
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
        let packet = Packet {
            stream: 0x0304,
            number: 0x0506_0708,
            frames,
        };
        let bytes = packet.encode();
        assert_eq!(bytes.len(), PACKET_BYTES);
        let start = [1, 0, 4, 3, 8, 7, 6, 5, 2, 1, 0xFE, 0xFF];
        assert_eq!(bytes[..12], start);
        assert_eq!(Packet::decode(&bytes), Some(packet));
        assert_eq!(Packet::decode(&bytes[1..]), None);
        assert_eq!(Packet::decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(Packet::decode(&[]), None);
    }
}
