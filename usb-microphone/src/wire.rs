//! USB/IP: how the driver asks, and how it is answered. All numbers are big-endian.

use std::io::{self, Read};

use crate::descriptors::{CONFIGURATION, DEVICE, PRODUCT_ID, VENDOR_ID, VERSION as DEVICE_VERSION};

const VERSION: u16 = 0x0111;
const ASKS_FOR_LIST: u16 = 0x8005;
const LIST: u16 = 0x0005;
const ASKS_TO_IMPORT: u16 = 0x8003;
const IMPORTED: u16 = 0x0003;
/// "there is no such device"
const NOT_THERE: u32 = 4;

/// how long the name of a device may be, including a zero at the end
pub const BUS_ID: usize = 32;
const PATH: usize = 256;
/// full speed, 12 Mbit/s
const SPEED: u32 = 2;
const BUS: u32 = 1;
const NUMBER: u32 = 1;
/// how the driver names the device afterwards
const DEVICE_ID: u32 = BUS << 16 | NUMBER;

pub const HEADER: usize = 48;
/// what follows the header for each packet
pub const PACKET_HEADER: usize = 16;
/// as many as the driver of Linux and usbip-win2 allow
pub const MAX_PACKETS: usize = 1024;
/// What may be sent to the device at once. The settings have two bytes.
const MAX_DATA: usize = 4096;
/// Far more than is needed. Nothing is reserved because of it.
const MAX_LENGTH: u32 = 1 << 24;

/// errors of Linux, which USB/IP uses everywhere
pub const OK: i32 = 0;
/// the device does not know this request
pub const STALL: i32 = -32;
/// it was called back
pub const RESET: i32 = -104;
/// the setting that has the endpoint was left
pub const SHUT_DOWN: i32 = -108;

/// what is asked first
#[derive(Debug, PartialEq)]
pub enum Hello {
    /// which devices there are
    List,
    /// use the device with this name from now on
    Import([u8; BUS_ID]),
}

pub fn hello(from: &mut impl Read) -> io::Result<Hello> {
    let mut start = [0; 8];
    from.read_exact(&mut start)?;
    if start[..2] != VERSION.to_be_bytes() {
        return Err(invalid("it is another version"));
    }
    match u16::from_be_bytes([start[2], start[3]]) {
        ASKS_FOR_LIST => Ok(Hello::List),
        ASKS_TO_IMPORT => {
            let mut name = [0; BUS_ID];
            from.read_exact(&mut name)?;
            Ok(Hello::Import(name))
        }
        _ => Err(invalid("it asks for something else")),
    }
}

/// Always an empty one: whoever asks has not been told the name.
pub fn list() -> Vec<u8> {
    let mut reply = start(LIST, 0);
    reply.extend([0; 4]);
    reply
}

pub fn not_there() -> Vec<u8> {
    start(IMPORTED, NOT_THERE)
}

pub fn imported(name: &[u8; BUS_ID]) -> Vec<u8> {
    let mut reply = start(IMPORTED, 0);
    let mut path = [0; PATH];
    let text = b"/perry/microphone";
    path[..text.len()].copy_from_slice(text);
    reply.extend(path);
    reply.extend(name);
    for number in [BUS, NUMBER, SPEED] {
        reply.extend(number.to_be_bytes());
    }
    for number in [VENDOR_ID, PRODUCT_ID, DEVICE_VERSION] {
        reply.extend(number.to_be_bytes());
    }
    // class, subclass and protocol; the configuration that is set; how many there are; interfaces
    reply.extend(&DEVICE[4..7]);
    reply.extend([0, DEVICE[17], CONFIGURATION[4]]);
    reply
}

fn start(code: u16, status: u32) -> Vec<u8> {
    let mut start = Vec::with_capacity(320);
    start.extend(VERSION.to_be_bytes());
    start.extend(code.to_be_bytes());
    start.extend(status.to_be_bytes());
    start
}

/// where a part of the sound belongs in the buffer of the one who asks
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Packet {
    pub offset: u32,
    pub length: u32,
}

#[derive(Debug, PartialEq)]
pub enum Command {
    Control(Control),
    Sound(Sound),
    /// a request that this device has no place for
    Other {
        id: u32,
    },
    /// call a request back
    Unlink {
        id: u32,
        victim: u32,
    },
}

/// for endpoint 0
#[derive(Debug, PartialEq)]
pub struct Control {
    pub id: u32,
    pub setup: [u8; 8],
    /// how much may be answered
    pub length: usize,
    /// what comes with it
    pub data: Vec<u8>,
}

/// for the endpoint that sends the sound
#[derive(Debug, Default, PartialEq)]
pub struct Sound {
    pub id: u32,
    pub packets: Vec<Packet>,
}

/// Read what is asked next. After an error it is not known where the next one begins.
///
/// `spare`: an old list to put the packets in, so that no memory is needed
pub fn command(from: &mut impl Read, spare: impl FnOnce() -> Vec<Packet>) -> io::Result<Command> {
    let mut header = [0; HEADER];
    from.read_exact(&mut header)?;
    let number = |i: usize| u32::from_be_bytes([0, 1, 2, 3].map(|n| header[i * 4 + n]));
    let (command, id, device, towards_computer, endpoint) =
        (number(0), number(1), number(2), number(3), number(4));
    match command {
        1 => (),
        2 => {
            return Ok(Command::Unlink {
                id,
                victim: number(5),
            });
        }
        _ => return Err(invalid("it is no command")),
    }
    if device != DEVICE_ID || towards_computer > 1 || endpoint > 15 {
        return Err(invalid("it is for another device"));
    }
    let (length, count) = (number(6), number(8));
    if length > MAX_LENGTH {
        return Err(invalid("it is too long"));
    }
    // whatever is not isochronous has none, which is written in either way
    let count = if count == u32::MAX { 0 } else { count as usize };
    if count > MAX_PACKETS {
        return Err(invalid("it has too many packets"));
    }
    let mut data = Vec::new();
    if towards_computer == 0 {
        if length as usize > MAX_DATA {
            return Err(invalid("it is too much"));
        }
        data.resize(length as usize, 0);
        from.read_exact(&mut data)?;
    }
    let mut packets = Vec::new();
    if count > 0 {
        packets = spare();
        packets.clear();
        for _ in 0..count {
            packets.push(packet(from, length)?);
        }
    }
    Ok(match (endpoint, towards_computer, count) {
        (0, _, 0) => Command::Control(Control {
            id,
            setup: [0, 1, 2, 3, 4, 5, 6, 7].map(|n| header[40 + n]),
            length: length as usize,
            data,
        }),
        (1, 1, 1..) => Command::Sound(Sound { id, packets }),
        _ => Command::Other { id },
    })
}

fn packet(from: &mut impl Read, all: u32) -> io::Result<Packet> {
    let mut bytes = [0; PACKET_HEADER];
    from.read_exact(&mut bytes)?;
    let number = |i: usize| u32::from_be_bytes([0, 1, 2, 3].map(|n| bytes[i + n]));
    let (offset, length) = (number(0), number(4));
    match offset.checked_add(length) {
        Some(end) if end <= all => Ok(Packet { offset, length }),
        _ => Err(invalid("a packet is outside of it")),
    }
}

/// Begin the answer to a request, in place of what was in `reply`.
pub fn submitted(
    reply: &mut Vec<u8>,
    id: u32,
    status: i32,
    length: usize,
    first_frame: u32,
    packets: usize,
) {
    reply.clear();
    for number in [3, id, 0, 0, 0] {
        reply.extend(u32::to_be_bytes(number));
    }
    reply.extend(status.to_be_bytes());
    // how many of them have failed: all or none
    let failed = if status == OK { 0 } else { packets as u32 };
    for number in [length as u32, first_frame, packets as u32, failed, 0, 0] {
        reply.extend(number.to_be_bytes());
    }
}

/// Follows the sound. `length`: what it really has
pub fn end_with_packet(reply: &mut Vec<u8>, packet: Packet, length: usize, status: i32) {
    let numbers = [packet.offset, packet.length, length as u32, status as u32];
    for number in numbers {
        reply.extend(number.to_be_bytes());
    }
}

pub fn unlinked(reply: &mut Vec<u8>, id: u32, status: i32) {
    reply.clear();
    for number in [4, id, 0, 0, 0] {
        reply.extend(u32::to_be_bytes(number));
    }
    reply.extend(status.to_be_bytes());
    reply.resize(HEADER, 0);
}

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(numbers: [u32; 10], rest: &[u8]) -> Vec<u8> {
        let mut all: Vec<_> = numbers.iter().flat_map(|n| n.to_be_bytes()).collect();
        all.extend([0; 8]);
        all.extend(rest);
        all
    }

    fn read(bytes: &[u8]) -> Result<Command, String> {
        command(&mut &*bytes, Vec::new).map_err(|e| e.to_string())
    }

    fn sound(length: u32, packets: &[[u32; 4]], count: u32) -> Vec<u8> {
        let rest: Vec<_> = (packets.iter().flatten())
            .flat_map(|n| n.to_be_bytes())
            .collect();
        request([1, 7, DEVICE_ID, 1, 1, 0, length, 0, count, 1], &rest)
    }

    #[test]
    fn a_request_for_sound_has_its_packets() {
        let bytes = sound(400, &[[0, 192, 0, 0], [192, 208, 0, 0]], 2);
        let expected = [(0, 192), (192, 208)].map(|(offset, length)| Packet { offset, length });
        let Ok(Command::Sound(sound)) = read(&bytes) else {
            panic!();
        };
        assert_eq!((sound.id, &sound.packets[..]), (7, &expected[..]));
    }

    #[test]
    fn what_is_not_possible_is_refused() {
        for bytes in [
            // no packets, too many, outside of the buffer, beyond every number
            sound(192, &[], 1),
            sound(192, &[], 1025),
            sound(192, &[], u32::MAX - 1),
            sound(192, &[[1, 192, 0, 0]], 1),
            sound(192, &[[u32::MAX, 192, 0, 0]], 1),
            // too long to be true
            request([1, 7, DEVICE_ID, 1, 0, 0, u32::MAX, 0, 0, 0], &[]),
            // much to be read, which never comes
            request([1, 7, DEVICE_ID, 0, 0, 0, 1 << 20, 0, 0, 0], &[]),
            request([1, 7, DEVICE_ID, 0, 0, 0, 4, 0, 0, 0], &[1, 2, 3]),
            // another device, endpoint, direction, command
            request([1, 7, 9, 1, 0, 0, 0, 0, 0, 0], &[]),
            request([1, 7, DEVICE_ID, 1, 16, 0, 0, 0, 0, 0], &[]),
            request([1, 7, DEVICE_ID, 2, 0, 0, 0, 0, 0, 0], &[]),
            request([5, 7, DEVICE_ID, 1, 0, 0, 0, 0, 0, 0], &[]),
            vec![0; 47],
            vec![0xff; 48],
        ] {
            assert!(read(&bytes).is_err(), "{bytes:?}");
        }
    }

    #[test]
    fn requests_without_a_place_are_known_as_such() {
        for (towards_computer, endpoint, count) in [(1, 1, 0), (0, 1, 0), (1, 2, u32::MAX)] {
            let numbers = [
                1,
                7,
                DEVICE_ID,
                towards_computer,
                endpoint,
                0,
                0,
                0,
                count,
                0,
            ];
            let read = read(&request(numbers, &[]));
            assert_eq!(read, Ok(Command::Other { id: 7 }));
        }
    }

    #[test]
    fn answers_are_as_long_as_the_driver_expects() {
        let mut reply = Vec::new();
        submitted(&mut reply, 1, OK, 0, 0, 0);
        assert_eq!(reply.len(), HEADER);
        unlinked(&mut reply, 1, RESET);
        assert_eq!(reply.len(), HEADER);
        assert_eq!(imported(&[0; BUS_ID]).len(), 8 + 312);
        assert_eq!(list().len(), 12);
    }
}
