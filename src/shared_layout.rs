//! How the devices stand is set on one of them, and all others take it over.
//!
//! Without that, a third device would have to be entered on the second one by hand before the
//! pointer could go on to it from there.
//!
//! # Wire format
//!
//! Over the connections that carry the input, big endian:
//!
//! ```text
//! 0xF5, version u8, 0, time u64         this is how old my arrangement is
//! 0xF5, version u8, 1, time u64         send me yours
//! 0xF5, version u8, 2, time u64, JSON   here it is
//! ```
//!
//! `time` is when the user last changed it, in milliseconds since 1970, or one more than that of
//! the arrangement they changed: the latest one wins. The first message goes along with every
//! ping and its answer, so that nothing has to be repeated, and a device that was off hears of
//! it later. Older versions skip it like every short message they do not know, and only those
//! that asked for it get the long one.
//!
//! A device finds itself in the list by its certificate and counts the cells from there.
//! Devices that are not in the list stay as they are. One that is new here is added, so that the
//! pointer can go there; whether it may control this computer is still asked.
//!
//! Only allowed devices are heard and told. They can control this computer anyway.

use lan_mouse_ipc::{
    Cell, ClientConfig, ClientHandle, ClientState,
    layout::{HERE, Layout, free_near},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell as StdCell, RefCell},
    collections::{BTreeSet, HashMap},
    net::IpAddr,
};

const KIND: u8 = 0xF5;
const VERSION: u8 = 1;

const ANNOUNCED: u8 = 0;
const WANTED: u8 = 1;
const ARRANGEMENT: u8 = 2;

const HEADER_SIZE: usize = 11;
const _: () = assert!(HEADER_SIZE <= lan_mouse_proto::MAX_EVENT_SIZE);

/// fits one packet
const MAX_DATAGRAM_SIZE: usize = 1100;
const _: () = assert!(MAX_DATAGRAM_SIZE < input_stream::RECEIVE_BUFFER_SIZE);

/// more do not fit, and more are not believed
const MAX_DEVICES: usize = 32;
/// how many addresses of a device are passed on
const MAX_IPS: usize = 4;
const MAX_HOSTNAME: usize = 253;

/// the arrangement of this device, and what it has heard of those of the others
#[derive(Default)]
pub(crate) struct SharedLayout {
    /// 0: the user has not arranged anything
    time: StdCell<u64>,
    /// ready to be sent
    own: RefCell<Option<Vec<u8>>>,
    /// the last one that was received of each device, by fingerprint, whatever became of it
    seen: RefCell<HashMap<String, u64>>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    /// not a message of this module
    NotOurs,
    Nothing,
    Send(Vec<u8>),
    Received(Arrangement),
}

/// how another device says that they stand
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Arrangement {
    pub(crate) time: u64,
    pub(crate) devices: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(crate) fingerprint: String,
    /// `None` if it is not used
    pub(crate) cell: Option<Cell>,
    pub(crate) hostname: Option<String>,
    pub(crate) ips: Vec<IpAddr>,
    pub(crate) port: u16,
}

/// with names of its own, so that other versions are understood whatever changes here
#[derive(Deserialize, Serialize)]
struct Wire {
    devices: Vec<WireEntry>,
}

#[derive(Deserialize, Serialize)]
struct WireEntry {
    /// fingerprint without the colons
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<(i32, i32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ips: Vec<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
}

impl SharedLayout {
    /// Tell the others from now on. `own`: this device, by its fingerprint.
    pub(crate) fn set_own(
        &self,
        time: u64,
        own: &str,
        clients: &[(ClientHandle, ClientConfig, ClientState)],
    ) {
        self.time.set(time);
        let datagram = (time > 0).then(|| encode(time, entries(own, clients)));
        *self.own.borrow_mut() = datagram.flatten();
    }

    pub(crate) fn announcement(&self) -> Option<Vec<u8>> {
        let own = self.own.borrow();
        own.as_ref().map(|_| header(ANNOUNCED, self.time.get()))
    }

    /// `datagram` came from the device with this fingerprint.
    pub(crate) fn received(&self, datagram: &[u8], fingerprint: &str, is_allowed: bool) -> Outcome {
        let [KIND, version, message, rest @ ..] = datagram else {
            return match datagram.first() {
                Some(&KIND) => Outcome::Nothing,
                _ => Outcome::NotOurs,
            };
        };
        let Some((time, text)) = rest.split_first_chunk() else {
            return Outcome::Nothing;
        };
        let time = u64::from_be_bytes(*time);
        // the config file has no larger numbers
        if !is_allowed || *version < VERSION || i64::try_from(time).is_err() {
            return Outcome::Nothing;
        }
        let mut seen = self.seen.borrow_mut();
        let is_new = time > self.time.get() && seen.get(fingerprint).is_none_or(|s| *s < time);
        match *message {
            ANNOUNCED if is_new => Outcome::Send(header(WANTED, time)),
            WANTED => self
                .own
                .borrow()
                .clone()
                .map_or(Outcome::Nothing, Outcome::Send),
            ARRANGEMENT if is_new => {
                seen.insert(fingerprint.to_owned(), time);
                match decode(text) {
                    Some(devices) => Outcome::Received(Arrangement { time, devices }),
                    None => {
                        log::warn!("ignoring an invalid arrangement of the devices");
                        Outcome::Nothing
                    }
                }
            }
            _ => Outcome::Nothing,
        }
    }
}

fn header(message: u8, time: u64) -> Vec<u8> {
    let mut out = vec![KIND, VERSION, message];
    out.extend(time.to_be_bytes());
    out
}

/// This device and those it knows for certain.
fn entries(own: &str, clients: &[(ClientHandle, ClientConfig, ClientState)]) -> Vec<Entry> {
    let own = Entry {
        fingerprint: own.to_owned(),
        cell: Some(HERE),
        hostname: None,
        ips: vec![],
        port: lan_mouse_ipc::DEFAULT_PORT,
    };
    let others = clients.iter().filter_map(|(_, config, state)| {
        let current = state.active_addr.map(|addr| addr.ip());
        let ips = current.into_iter().chain(config.fix_ips.iter().copied());
        // nobody else can use those
        let ips = ips.filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
        let ips: BTreeSet<_> = ips.collect();
        Some(Entry {
            fingerprint: state.fingerprint.clone()?,
            cell: state.active.then(|| config.cell()),
            hostname: config.hostname.clone().filter(|host| !host.is_empty()),
            ips: ips.into_iter().take(MAX_IPS).collect(),
            port: config.port,
        })
    });
    [own].into_iter().chain(others).collect()
}

/// `None` if there are too many.
fn encode(time: u64, mut devices: Vec<Entry>) -> Option<Vec<u8>> {
    // those that are used matter most
    devices.sort_by_key(|device| device.cell.is_none());
    let mut devices: Vec<_> = devices.into_iter().map(WireEntry::from).collect();
    loop {
        let mut out = header(ARRANGEMENT, time);
        let wire = Wire { devices };
        out.extend(serde_json::to_vec(&wire).expect("plain data"));
        devices = wire.devices;
        if out.len() <= MAX_DATAGRAM_SIZE && devices.len() <= MAX_DEVICES {
            return Some(out);
        }
        // Without an address it can still be found, see `crate::search`.
        let has_address = |d: &&mut WireEntry| d.host.is_some() || !d.ips.is_empty();
        if let Some(device) = devices.iter_mut().rev().find(has_address) {
            (device.host, device.ips) = (None, vec![]);
        } else if devices.last().is_some_and(|d| d.at.is_none()) {
            devices.pop();
        } else {
            log::warn!("too many devices to tell the others how they stand");
            return None;
        }
    }
}

fn decode(text: &[u8]) -> Option<Vec<Entry>> {
    let wire = serde_json::from_slice::<Wire>(text).ok()?;
    if wire.devices.len() > MAX_DEVICES {
        return None;
    }
    wire.devices.into_iter().map(Entry::from_wire).collect()
}

impl From<Entry> for WireEntry {
    fn from(entry: Entry) -> Self {
        Self {
            id: entry.fingerprint.replace(':', ""),
            at: entry.cell.map(|cell| (cell.x, cell.y)),
            host: entry.hostname,
            ips: entry.ips,
            port: (entry.port != lan_mouse_ipc::DEFAULT_PORT).then_some(entry.port),
        }
    }
}

impl Entry {
    fn from_wire(wire: WireEntry) -> Option<Self> {
        let id = wire.id.to_ascii_lowercase();
        let is_valid = id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit());
        let is_host = |host: &String| {
            let is_plain = |c: char| c.is_alphanumeric() || "-._".contains(c);
            (1..=MAX_HOSTNAME).contains(&host.len()) && host.chars().all(is_plain)
        };
        let cell = match wire.at {
            Some((x, y)) => Some(Cell::new(x, y).from(HERE)?),
            None => None,
        };
        is_valid.then(|| {
            let bytes = (0..32).map(|i| &id[2 * i..2 * i + 2]);
            Self {
                fingerprint: bytes.collect::<Vec<_>>().join(":"),
                cell,
                hostname: wire.host.filter(is_host),
                ips: wire.ips.into_iter().take(MAX_IPS).collect(),
                port: wire.port.unwrap_or(lan_mouse_ipc::DEFAULT_PORT),
            }
        })
    }
}

/// what an arrangement comes to on this device
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Merged {
    /// the clients that are used from now on
    pub(crate) layout: Layout<ClientHandle>,
    /// devices that are not known here yet
    pub(crate) new: Vec<(Cell, Entry)>,
}

/// `own` and `sender` are fingerprints. `None` if this device has no place in it: whoever sent
/// it does not use this device, and how the others stand is none of its business.
pub(crate) fn merge(
    own: &str,
    sender: &str,
    clients: &[(ClientHandle, ClientConfig, ClientState)],
    devices: &[Entry],
) -> Option<Merged> {
    let origin = devices.iter().find(|d| d.fingerprint == own)?.cell?;
    let mut merged = Merged::default();
    let mut known = BTreeSet::new();
    for device in devices.iter().filter(|d| d.fingerprint != own) {
        let client = client_of(clients, device).filter(|(handle, ..)| known.insert(*handle));
        let cell = device.cell.and_then(|cell| cell.from(origin));
        // Whether this device controls the one that sent it was decided here.
        let is_used = client.is_some_and(|(_, _, state)| state.active);
        if device.fingerprint == sender && !is_used {
            continue;
        }
        match (client, cell) {
            (Some((handle, ..)), Some(cell)) => drop(merged.layout.insert(*handle, cell)),
            (None, Some(cell)) => merged.new.push((cell, device.clone())),
            (_, None) => {}
        }
    }
    // The others know nothing of these. They make room.
    let others = clients
        .iter()
        .filter(|(handle, _, state)| state.active && !known.contains(handle));
    for (handle, config, _) in others {
        let mut taken: Layout<(Option<ClientHandle>, usize)> = Layout::new();
        let cells = merged.layout.iter().map(|(h, cell)| ((Some(*h), 0), *cell));
        taken.extend(cells);
        let new = merged.new.iter().enumerate();
        taken.extend(new.map(|(i, (cell, _))| ((None, i), *cell)));
        let cell = free_near(&taken, config.cell());
        merged.layout.insert(*handle, cell);
    }
    Some(merged)
}

type Client = (ClientHandle, ClientConfig, ClientState);

/// By the certificate, or by the address as long as that is not known.
fn client_of<'a>(clients: &'a [Client], device: &Entry) -> Option<&'a Client> {
    let is_it =
        |(_, _, state): &&Client| state.fingerprint.as_deref() == Some(device.fingerprint.as_str());
    let has_address = |(_, config, state): &&Client| {
        let same_host = config.hostname.is_some() && config.hostname == device.hostname;
        let same_ip = device.ips.iter().any(|ip| state.ips.contains(ip));
        state.fingerprint.is_none() && config.port == device.port && (same_host || same_ip)
    };
    let mut all = clients.iter();
    all.find(is_it).or_else(|| clients.iter().find(has_address))
}

#[cfg(test)]
#[path = "shared_layout_tests.rs"]
mod tests;
