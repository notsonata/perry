//! The messages, see the crate documentation. Pure, except for reading from a stream.

use peer_link::quinn::{self, RecvStream, VarInt};

/// the first byte of a stream
pub(crate) const OFFER: u8 = 1;
pub(crate) const PULL: u8 = 2;
/// see [`Session::send`](crate::Session::send)
pub(crate) const MESSAGE: u8 = 3;
/// like [`OFFER`], of files that were copied
pub(crate) const COPIED: u8 = 4;

/// from the sender of the files, after [`OFFER`]
pub(crate) const ENTRIES: u8 = 1;
pub(crate) const ITEMS_LISTED: u8 = 2;
pub(crate) const ALL_LISTED: u8 = 3;

/// from the receiver of the files, on the stream of the offer
pub(crate) const DROPPED: u8 = 1;
pub(crate) const DONE: u8 = 2;

/// from the receiver of the files, on the stream of a pull
pub(crate) const RECEIVED: u8 = 0;

const FOLDER: u8 = 1;
const EXECUTABLE: u8 = 2;

/// In bytes of UTF-8. No system has names this long.
pub(crate) const MAX_WIRE_NAME: usize = 1024;
/// of the entries in one message
pub(crate) const MAX_BLOCK: usize = 256 * 1024;

/// With which codes streams are reset or stopped. A stream that is dropped has code 0.
pub(crate) mod code {
    pub(crate) const CANCELLED: u32 = 0;
    pub(crate) const REFUSED: u32 = 1;
    pub(crate) const EXPIRED: u32 = 2;
    pub(crate) const PROTOCOL: u32 = 3;
    pub(crate) const BUSY: u32 = 4;
    pub(crate) const FAILED: u32 = 5;

    // only for a pull
    pub(crate) const NOT_DROPPED: u32 = 16;
    pub(crate) const NO_SUCH_FILE: u32 = 17;
    pub(crate) const ALREADY_SENT: u32 = 18;
    pub(crate) const UNREADABLE: u32 = 19;
    pub(crate) const CHANGED: u32 = 20;
}

pub(crate) fn varint(code: u32) -> VarInt {
    VarInt::from_u32(code)
}

/// as it is sent, with the name not cleaned yet
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WireEntry {
    pub(crate) parent: Option<u32>,
    pub(crate) folder: bool,
    pub(crate) executable: bool,
    pub(crate) size: u64,
    /// milliseconds since 1970
    pub(crate) modified: u64,
    pub(crate) name: String,
}

impl WireEntry {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        debug_assert!(self.name.len() <= MAX_WIRE_NAME);
        let flags = u8::from(self.folder) * FOLDER + u8::from(self.executable) * EXECUTABLE;
        out.push(flags);
        out.extend(self.parent.map_or(0, |parent| parent + 1).to_be_bytes());
        out.extend(self.size.to_be_bytes());
        out.extend(self.modified.to_be_bytes());
        out.extend((self.name.len() as u16).to_be_bytes());
        out.extend(self.name.as_bytes());
    }
}

/// Anything that does not follow the protocol.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Malformed;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8], Malformed> {
        let (bytes, rest) = self.0.split_at_checked(count).ok_or(Malformed)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Malformed> {
        self.bytes(N)?.try_into().map_err(|_| Malformed)
    }
}

pub(crate) fn decode_entries(block: &[u8]) -> Result<Vec<WireEntry>, Malformed> {
    let mut reader = Reader(block);
    let mut entries = Vec::new();
    while !reader.0.is_empty() {
        let [flags] = reader.array()?;
        if flags & !(FOLDER | EXECUTABLE) != 0 {
            return Err(Malformed);
        }
        let parent = u32::from_be_bytes(reader.array()?);
        let size = u64::from_be_bytes(reader.array()?);
        let modified = u64::from_be_bytes(reader.array()?);
        let length = usize::from(u16::from_be_bytes(reader.array()?));
        if length > MAX_WIRE_NAME {
            return Err(Malformed);
        }
        let name = std::str::from_utf8(reader.bytes(length)?).map_err(|_| Malformed)?;
        entries.push(WireEntry {
            parent: parent.checked_sub(1),
            folder: flags & FOLDER != 0,
            executable: flags & EXECUTABLE != 0,
            size,
            modified,
            name: name.to_owned(),
        });
    }
    Ok(entries)
}

#[derive(Debug)]
pub(crate) enum ReadError {
    /// the peer ended the stream with this code
    Reset(u32),
    /// not what should come, or nothing more
    Malformed,
    ConnectionLost(quinn::ConnectionError),
}

impl From<Malformed> for ReadError {
    fn from(_: Malformed) -> Self {
        Self::Malformed
    }
}

impl From<quinn::ReadError> for ReadError {
    fn from(e: quinn::ReadError) -> Self {
        match e {
            quinn::ReadError::Reset(code) => {
                Self::Reset(u32::try_from(code.into_inner()).unwrap_or(code::CANCELLED))
            }
            quinn::ReadError::ConnectionLost(e) => Self::ConnectionLost(e),
            _ => Self::Malformed,
        }
    }
}

pub(crate) async fn read_array<const N: usize>(
    stream: &mut RecvStream,
) -> Result<[u8; N], ReadError> {
    let mut bytes = [0; N];
    read_exact(stream, &mut bytes).await?;
    Ok(bytes)
}

async fn read_exact(stream: &mut RecvStream, bytes: &mut [u8]) -> Result<(), ReadError> {
    match stream.read_exact(bytes).await {
        Ok(()) => Ok(()),
        Err(quinn::ReadExactError::FinishedEarly(_)) => Err(ReadError::Malformed),
        Err(quinn::ReadExactError::ReadError(e)) => Err(e.into()),
    }
}

pub(crate) enum Listing {
    Entries(Vec<WireEntry>),
    ItemsListed,
    AllListed { left_out: u32 },
}

pub(crate) async fn read_listing(stream: &mut RecvStream) -> Result<Listing, ReadError> {
    let [kind] = read_array(stream).await?;
    match kind {
        ENTRIES => {
            let length = u32::from_be_bytes(read_array(stream).await?) as usize;
            if length > MAX_BLOCK {
                return Err(ReadError::Malformed);
            }
            let mut block = vec![0; length];
            read_exact(stream, &mut block).await?;
            Ok(Listing::Entries(decode_entries(&block)?))
        }
        ITEMS_LISTED => Ok(Listing::ItemsListed),
        ALL_LISTED => Ok(Listing::AllListed {
            left_out: u32::from_be_bytes(read_array(stream).await?),
        }),
        _ => Err(ReadError::Malformed),
    }
}

/// In blocks that are not too long.
pub(crate) fn encode_entries(entries: &[WireEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut block = Vec::new();
    let mut flush = |block: &mut Vec<u8>| {
        if !block.is_empty() {
            out.push(ENTRIES);
            out.extend((block.len() as u32).to_be_bytes());
            out.append(block);
        }
    };
    for entry in entries {
        entry.encode(&mut block);
        if block.len() > MAX_BLOCK - 2 * MAX_WIRE_NAME {
            flush(&mut block);
        }
    }
    flush(&mut block);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<WireEntry> {
        vec![
            WireEntry {
                parent: None,
                folder: true,
                executable: false,
                size: 0,
                modified: 1_700_000_000_000,
                name: "Ordner".into(),
            },
            WireEntry {
                parent: Some(0),
                folder: false,
                executable: true,
                size: u64::MAX,
                modified: 0,
                name: String::new(),
            },
        ]
    }

    fn block(entries: &[WireEntry]) -> Vec<u8> {
        let mut block = Vec::new();
        entries.iter().for_each(|e| e.encode(&mut block));
        block
    }

    #[test]
    fn entries_survive_the_way() {
        assert_eq!(decode_entries(&block(&entries())), Ok(entries()));
        assert_eq!(decode_entries(&[]), Ok(vec![]));
    }

    #[test]
    fn cut_or_changed_blocks_do_no_harm() {
        let one = block(&entries()[..1]);
        for length in 1..one.len() {
            assert_eq!(decode_entries(&one[..length]), Err(Malformed));
        }
        let all = block(&entries());
        for position in 0..all.len() {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut changed = all.clone();
                changed[position] = value;
                let _ = decode_entries(&changed);
            }
        }
    }

    #[test]
    fn invalid_names_and_flags_are_refused() {
        let mut entry = block(&entries()[..1]);
        *entry.last_mut().unwrap() = 0xff;
        assert_eq!(decode_entries(&entry), Err(Malformed));
        let mut entry = block(&entries()[..1]);
        entry[0] = 4;
        assert_eq!(decode_entries(&entry), Err(Malformed));
        let mut long = entries().remove(0);
        long.name = "x".repeat(MAX_WIRE_NAME);
        let mut block = block(&[long]);
        assert!(decode_entries(&block).is_ok());
        block.push(b'x');
        block[21..23].copy_from_slice(&(MAX_WIRE_NAME as u16 + 1).to_be_bytes());
        assert_eq!(decode_entries(&block), Err(Malformed));
    }

    #[test]
    fn many_entries_are_split_into_blocks() {
        let entry = WireEntry {
            name: "n".repeat(MAX_WIRE_NAME),
            ..entries().remove(1)
        };
        let encoded = encode_entries(&vec![entry; 1000]);
        let (mut rest, mut count) = (&encoded[..], 0);
        while !rest.is_empty() {
            assert_eq!(rest[0], ENTRIES);
            let length = u32::from_be_bytes(rest[1..5].try_into().unwrap()) as usize;
            assert!(length <= MAX_BLOCK);
            count += decode_entries(&rest[5..5 + length]).unwrap().len();
            rest = &rest[5 + length..];
        }
        assert_eq!(count, 1000);
    }
}
