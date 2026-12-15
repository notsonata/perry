use crate::wire::{Acknowledgement, CHUNK_SIZE, Chunk, chunk_count};
use std::time::{Duration, SystemTime};

/// The receiving side of the transfers over one connection. Holds at most one unfinished
/// text.
#[derive(Default)]
pub(crate) struct Receiver {
    /// the newest transfer
    current: Option<Incoming>,
}

struct Incoming {
    transfer: u32,
    total: usize,
    /// when the text was copied, by the local clock
    copied: SystemTime,
    /// freed once the text is complete
    data: Vec<u8>,
    arrived: Vec<bool>,
    missing: usize,
}

/// a complete text
pub(crate) struct Received {
    pub(crate) text: String,
    pub(crate) copied: SystemTime,
}

impl Receiver {
    /// Adds a chunk. Returns the text if it is the last one missing.
    pub(crate) fn chunk(&mut self, chunk: Chunk, wall: SystemTime) -> Option<Received> {
        let is_newer = |incoming: &Incoming| {
            let ahead = chunk.transfer.wrapping_sub(incoming.transfer);
            (1..=u32::MAX / 2).contains(&ahead)
        };
        if self.current.as_ref().is_none_or(is_newer) {
            let count = chunk_count(chunk.total);
            let age = Duration::from_millis(chunk.age.into());
            self.current = Some(Incoming {
                transfer: chunk.transfer,
                total: chunk.total,
                copied: wall.checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH),
                data: vec![0; chunk.total],
                arrived: vec![false; count],
                missing: count,
            });
        }
        let incoming = self
            .current
            .as_mut()
            .filter(|i| i.transfer == chunk.transfer && i.total == chunk.total)?;
        if std::mem::replace(&mut incoming.arrived[chunk.index], true) {
            return None;
        }
        let start = chunk.index * CHUNK_SIZE;
        incoming.data[start..start + chunk.data.len()].copy_from_slice(chunk.data);
        incoming.missing -= 1;
        if incoming.missing > 0 {
            return None;
        }
        match String::from_utf8(std::mem::take(&mut incoming.data)) {
            Ok(text) => Some(Received {
                text,
                copied: incoming.copied,
            }),
            Err(_) => {
                log::debug!("ignoring {} bytes that are not UTF-8", incoming.total);
                None
            }
        }
    }

    /// what has arrived of the newest transfer
    pub(crate) fn acknowledgement(&self) -> Option<Acknowledgement> {
        let incoming = self.current.as_ref()?;
        let arrived = &incoming.arrived;
        let next = arrived.iter().position(|a| !a).unwrap_or(arrived.len());
        let mask = arrived
            .iter()
            .skip(next + 1)
            .take(u32::BITS as usize)
            .enumerate()
            .fold(0, |mask, (i, &arrived)| mask | u32::from(arrived) << i);
        Some(Acknowledgement {
            transfer: incoming.transfer,
            next,
            mask,
        })
    }
}
