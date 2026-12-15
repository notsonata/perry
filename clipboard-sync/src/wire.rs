//! encoding and decoding of chunks, acknowledgements and the announcement

// message types, next to those of the input stream (0xF0..) and far away from upstream's
const CHUNK: u8 = 0xF8;
const ACKNOWLEDGEMENT: u8 = 0xF9;
const ANNOUNCEMENT: u8 = 0xFA;

const VERSION: u8 = 1;
const FLAG_WELCOME: u8 = 1;
/// understands a chunk of 0 bytes as "empty the clipboard"; the previous build ignores it
const FLAG_CLEAR: u8 = 2;

/// longest text that is sent or accepted, in bytes
pub const MAX_TEXT_SIZE: usize = 1 << 20;

pub(crate) const CHUNK_SIZE: usize = 1100;
const CHUNK_HEADER_SIZE: usize = 1 + 3 * 4 + 2;

/// upper bound for the size of every datagram of this crate
pub const MAX_DATAGRAM_SIZE: usize = CHUNK_HEADER_SIZE + CHUNK_SIZE;

/// datagram that tells the peer whether texts are welcome
pub type Announcement = [u8; 3];

pub(crate) fn announcement(welcome: bool) -> Announcement {
    let flags = if welcome {
        FLAG_WELCOME | FLAG_CLEAR
    } else {
        0
    };
    [ANNOUNCEMENT, VERSION, flags]
}

/// number of chunks of a text of `total` bytes; the empty text, which clears, has one
pub(crate) fn chunk_count(total: usize) -> usize {
    total.div_ceil(CHUNK_SIZE).max(1)
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) enum Message<'a> {
    Chunk(Chunk<'a>),
    Acknowledgement(Acknowledgement),
    Announcement {
        welcome: bool,
        /// empty chunks are understood
        clear: bool,
    },
    /// of a type of this crate, but not valid
    Invalid,
}

impl<'a> Message<'a> {
    /// `None` if the datagram is none of this crate's
    pub(crate) fn decode(datagram: &'a [u8]) -> Option<Self> {
        let (kind, data) = datagram.split_first()?;
        let message = match *kind {
            CHUNK => Chunk::decode(data).map(Self::Chunk),
            ACKNOWLEDGEMENT => Acknowledgement::decode(data).map(Self::Acknowledgement),
            ANNOUNCEMENT => match *data {
                // newer versions are announced only by peers that still understand this one
                [version, flags, ..] if version >= VERSION => Some(Self::Announcement {
                    welcome: flags & FLAG_WELCOME != 0,
                    clear: flags & FLAG_CLEAR != 0,
                }),
                _ => None,
            },
            _ => return None,
        };
        Some(message.unwrap_or(Self::Invalid))
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct Chunk<'a> {
    pub(crate) transfer: u32,
    /// size of the whole text, at most [`MAX_TEXT_SIZE`]; 0 asks to empty the clipboard
    pub(crate) total: usize,
    /// milliseconds since the text was copied
    pub(crate) age: u32,
    /// valid for `total`, and `data` has the size that belongs to it
    pub(crate) index: usize,
    pub(crate) data: &'a [u8],
}

impl<'a> Chunk<'a> {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(CHUNK_HEADER_SIZE + self.data.len());
        out.push(CHUNK);
        out.extend(self.transfer.to_be_bytes());
        out.extend((self.total as u32).to_be_bytes());
        out.extend(self.age.to_be_bytes());
        out.extend((self.index as u16).to_be_bytes());
        out.extend(self.data);
        out
    }

    fn decode(data: &'a [u8]) -> Option<Self> {
        let (transfer, data) = u32(data)?;
        let (total, data) = u32(data)?;
        let (age, data) = u32(data)?;
        let (index, data) = data.split_first_chunk()?;
        let (total, index) = (total as usize, usize::from(u16::from_be_bytes(*index)));
        // The previous build only accepts 1.., so it drops what clears: no answer, and the
        // connection goes on.
        if total > MAX_TEXT_SIZE || index >= chunk_count(total) {
            return None;
        }
        let size = (total - index * CHUNK_SIZE).min(CHUNK_SIZE);
        (data.len() == size).then_some(Self {
            transfer,
            total,
            age,
            index,
            data,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Acknowledgement {
    pub(crate) transfer: u32,
    /// every chunk before this one has arrived
    pub(crate) next: usize,
    /// bit `i`: chunk `next` + 1 + `i` has arrived as well
    pub(crate) mask: u32,
}

impl Acknowledgement {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = vec![ACKNOWLEDGEMENT];
        out.extend(self.transfer.to_be_bytes());
        out.extend((self.next as u16).to_be_bytes());
        out.extend(self.mask.to_be_bytes());
        out
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let (transfer, data) = u32(data)?;
        let (next, data) = data.split_first_chunk()?;
        let (mask, data) = u32(data)?;
        data.is_empty().then_some(Self {
            transfer,
            next: u16::from_be_bytes(*next).into(),
            mask,
        })
    }
}

fn u32(data: &[u8]) -> Option<(u32, &[u8])> {
    let (value, rest) = data.split_first_chunk()?;
    Some((u32::from_be_bytes(*value), rest))
}

// the index of the last chunk and the number of chunks fit
const _: () = assert!(MAX_TEXT_SIZE / CHUNK_SIZE < u16::MAX as usize);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_round_trip() {
        let chunk = Chunk {
            transfer: 7,
            total: CHUNK_SIZE + 3,
            age: 1234,
            index: 1,
            data: b"abc",
        };
        assert_eq!(
            Message::decode(&chunk.encode()),
            Some(Message::Chunk(chunk))
        );
        let ack = Acknowledgement {
            transfer: u32::MAX,
            next: 954,
            mask: 5,
        };
        let encoded = ack.encode();
        let decoded = Message::decode(&encoded);
        assert_eq!(decoded, Some(Message::Acknowledgement(ack)));
        for welcome in [false, true] {
            assert_eq!(
                Message::decode(&announcement(welcome)),
                Some(Message::Announcement {
                    welcome,
                    clear: welcome
                })
            );
        }
        // what the previous build announces
        assert_eq!(
            Message::decode(&[ANNOUNCEMENT, VERSION, FLAG_WELCOME]),
            Some(Message::Announcement {
                welcome: true,
                clear: false
            })
        );
    }

    #[test]
    fn a_clearing_is_an_empty_chunk_that_the_previous_build_drops() {
        let clearing = Chunk {
            transfer: 9,
            total: 0,
            age: 5,
            index: 0,
            data: &[],
        };
        let encoded = clearing.encode();
        assert_eq!(Message::decode(&encoded), Some(Message::Chunk(clearing)));
        assert_eq!(chunk_count(0), 1);
        // The previous build's rule was `(1..=MAX_TEXT_SIZE).contains(&total)`, and it
        // answered chunks that failed it with nothing.
        let total = u32::from_be_bytes(encoded[5..9].try_into().unwrap()) as usize;
        assert!(!(1..=MAX_TEXT_SIZE).contains(&total));
        assert!(encoded.len() <= MAX_DATAGRAM_SIZE);
    }

    #[test]
    fn invalid_chunks_are_refused() {
        let encode = |total, index, size| {
            Chunk {
                transfer: 1,
                total,
                age: 0,
                index,
                data: &vec![b'x'; size],
            }
            .encode()
        };
        for (total, index, size) in [
            (0, 1, 0),
            (0, 0, 1),
            (MAX_TEXT_SIZE + 1, 0, CHUNK_SIZE),
            (u32::MAX as usize, 0, CHUNK_SIZE),
            (10, 1, 10),
            (10, 0, 9),
            (10, 0, 11),
            (CHUNK_SIZE + 1, 0, CHUNK_SIZE - 1),
            (CHUNK_SIZE + 1, 1, CHUNK_SIZE),
        ] {
            let encoded = encode(total, index, size);
            let decoded = Message::decode(&encoded);
            assert_eq!(decoded, Some(Message::Invalid), "{total} {index} {size}");
        }
        let last = chunk_count(MAX_TEXT_SIZE) - 1;
        let size = MAX_TEXT_SIZE - last * CHUNK_SIZE;
        let encoded = encode(MAX_TEXT_SIZE, last, size);
        let decoded = Message::decode(&encoded);
        assert!(matches!(decoded, Some(Message::Chunk(_))));
    }

    #[test]
    fn other_messages_are_not_claimed() {
        assert_eq!(Message::decode(&[]), None);
        for kind in (0..CHUNK).chain(ANNOUNCEMENT + 1..=u8::MAX) {
            assert_eq!(Message::decode(&[kind, 1, 1]), None);
        }
    }
}
