//! Plays the part of usbip-win2 0.9.8.1 and of the audio driver above it: requests of ten
//! packets, whose offsets follow each other, and three of them under way.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use usb_microphone::{Fill, Microphone, PRODUCT, PRODUCT_ID, VENDOR_ID, accept, serve};

const NAME: &str = "5045-1f2e3d4c5b6a7988";
const PACKETS: u32 = 10;
const PACKET: u32 = 192;
/// what the driver says instead of "none"
const NOT_ISOCHRONOUS: u32 = u32::MAX;
const ECONNRESET: i32 = -104;
const EPIPE: i32 = -32;
const ESHUTDOWN: i32 = -108;

/// the device, on a thread of its own
struct Server {
    port: u16,
    microphone: Arc<Microphone>,
    stop: Arc<AtomicBool>,
    running: Option<JoinHandle<Result<(), String>>>,
}

impl Server {
    fn new() -> Self {
        Self::for_drivers(|_| true)
    }

    fn for_drivers(is_driver: impl Fn(SocketAddr) -> bool + Send + 'static) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let microphone = Arc::new(Microphone::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, stopped) = (microphone.clone(), stop.clone());
        let running = thread::spawn(move || {
            let start = Instant::now();
            let stopped = || stopped.load(Ordering::Relaxed);
            let stream = accept(listener, NAME, &is_driver, &stopped).unwrap();
            let Some(stream) = stream else { return Ok(()) };
            serve(&stream, &shared, &|| start.elapsed(), &stopped).map_err(|e| e.to_string())
        });
        Self {
            port,
            microphone,
            stop,
            running: Some(running),
        }
    }

    fn end(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Relaxed);
        self.running.take().unwrap().join().unwrap()
    }

    fn is_used(&self) -> bool {
        self.microphone.is_used()
    }
}

struct Reply {
    kind: u32,
    id: u32,
    status: i32,
    first_frame: u32,
    /// offset, length, actual length, status
    packets: Vec<[u32; 4]>,
    data: Vec<u8>,
}

struct Driver {
    stream: TcpStream,
    device: u32,
    last: u32,
}

fn number(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().unwrap())
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    let limit = Some(Duration::from_secs(5));
    stream.set_read_timeout(limit).unwrap();
    stream.set_nodelay(true).unwrap();
    stream
}

fn ask_for(name: &str) -> Vec<u8> {
    let mut all = vec![0x01, 0x11, 0x80, 0x03, 0, 0, 0, 0];
    all.extend(name.as_bytes());
    all.resize(8 + 32, 0);
    all
}

impl Driver {
    /// `vhci_ioctl.cpp`: import the device, and check what it is
    fn attach(port: u16) -> Self {
        let mut stream = connect(port);
        stream.write_all(&ask_for(NAME)).unwrap();
        let mut reply = [0; 8 + 312];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(reply[..8], [0x01, 0x11, 0x00, 0x03, 0, 0, 0, 0]);
        let device = &reply[8..];
        assert_eq!(device[256..288], ask_for(NAME)[8..]);
        let (bus, place) = (number(&device[288..292]), number(&device[292..296]));
        assert_eq!(number(&device[296..300]), 2, "full speed");
        let ids = [300, 302].map(|at| u16::from_be_bytes([device[at], device[at + 1]]));
        assert_eq!(ids, [VENDOR_ID, PRODUCT_ID]);
        assert_eq!(device[311], 2, "interfaces");
        Self {
            stream,
            device: bus << 16 | place,
            last: 0,
        }
    }

    fn send(&mut self, numbers: [u32; 9], setup: [u8; 8], rest: &[u8]) -> u32 {
        self.last += 1;
        let [command, towards_computer, endpoint, more @ ..] = numbers;
        let mut all = Vec::new();
        for number in [command, self.last, self.device, towards_computer, endpoint]
            .into_iter()
            .chain(more.into_iter().take(5))
        {
            all.extend(number.to_be_bytes());
        }
        all.extend(setup);
        all.extend(rest);
        self.stream.write_all(&all).unwrap();
        self.last
    }

    fn reply(&mut self) -> Reply {
        let mut header = [0; 48];
        self.stream.read_exact(&mut header).unwrap();
        let at = |i: usize| number(&header[i * 4..i * 4 + 4]);
        assert_eq!([at(2), at(3), at(4)], [0; 3], "always zero in an answer");
        let is_answer = at(0) == 3;
        let mut reply = Reply {
            kind: at(0),
            id: at(1),
            status: at(5) as i32,
            first_frame: at(7),
            packets: Vec::new(),
            data: Vec::new(),
        };
        if is_answer {
            // the sound without gaps, and what belongs where
            reply.data.resize(at(6) as usize, 0);
            self.stream.read_exact(&mut reply.data).unwrap();
            for _ in 0..at(8) {
                let mut packet = [0; 16];
                self.stream.read_exact(&mut packet).unwrap();
                reply
                    .packets
                    .push([0, 4, 8, 12].map(|i| number(&packet[i..i + 4])));
            }
            let sum: u32 = reply.packets.iter().map(|p| p[2]).sum();
            assert!(reply.packets.is_empty() || sum == at(6));
        }
        reply
    }

    fn ask(&mut self, setup: [u8; 8]) -> Result<Vec<u8>, i32> {
        let length = u16::from_le_bytes([setup[6], setup[7]]).into();
        let towards_computer = (setup[0] >> 7).into();
        let numbers = [1, towards_computer, 0, 0, length, 0, NOT_ISOCHRONOUS, 0, 0];
        let id = self.send(numbers, setup, &[]);
        let reply = self.reply();
        assert_eq!((reply.kind, reply.id), (3, id));
        match reply.status {
            0 => Ok(reply.data),
            status => Err(status),
        }
    }

    fn set_streaming(&mut self, on: bool) {
        let setup = [0x01, 11, on.into(), 0, 1, 0, 0, 0];
        assert_eq!(self.ask(setup), Ok(Vec::new()));
    }

    fn start(&mut self) {
        assert_eq!(self.ask([0, 9, 1, 0, 0, 0, 0, 0]), Ok(Vec::new()));
        self.set_streaming(true);
    }

    /// `length`: of each packet
    fn ask_for_sound(&mut self, packets: u32, length: u32) -> u32 {
        let rest: Vec<u8> = (0..packets)
            .flat_map(|i| [i * length, length, 0, 0])
            .flat_map(u32::to_be_bytes)
            .collect();
        self.send(
            [1, 1, 1, 0, packets * length, 0, packets, 1, 0],
            [0; 8],
            &rest,
        )
    }

    fn unlink(&mut self, victim: u32) -> u32 {
        self.send([2, 0, 0, victim, 0, 0, 0, 0, 0], [0; 8], &[])
    }
}

/// a tone on the left, and on the right the number of each frame
fn numbered() -> Fill {
    let mut at = 0_u32;
    Box::new(move |out| {
        for frame in out {
            *frame = expected(at).map(|sample| f32::from(sample) / 32_768.);
            at += 1;
        }
    })
}

fn expected(at: u32) -> [i16; 2] {
    let tone = (at as f32 * 480. / 48_000. * std::f32::consts::TAU).sin() * 0.25;
    [(tone * 32_768.) as i16, (at % 32_768) as i16]
}

fn frames(data: &[u8]) -> impl Iterator<Item = [i16; 2]> + '_ {
    data.chunks(4)
        .map(|f| [[f[0], f[1]], [f[2], f[3]]].map(i16::from_le_bytes))
}

#[test]
fn the_device_can_be_explored() {
    let mut server = Server::new();
    let mut driver = Driver::attach(server.port);
    let device = driver.ask([0x80, 6, 0, 1, 0, 0, 18, 0]).unwrap();
    assert_eq!((device.len(), device[0]), (18, 18));
    // first only the start, to find out how long it is
    let start = driver.ask([0x80, 6, 0, 2, 0, 0, 9, 0]).unwrap();
    assert_eq!(start.len(), 9);
    let all = driver.ask([0x80, 6, 0, 2, 0, 0, 0xff, 0]).unwrap();
    assert_eq!(all.len(), u16::from_le_bytes([start[2], start[3]]).into());
    let name = driver.ask([0x80, 6, device[15], 3, 9, 4, 0xff, 0]).unwrap();
    let name: Vec<_> = (name[2..].chunks(2))
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(String::from_utf16(&name).unwrap(), PRODUCT);
    assert_eq!(driver.ask([0x80, 6, 0xee, 3, 0, 0, 18, 0]), Err(EPIPE));
    assert_eq!(driver.ask([0x80, 6, 0, 6, 0, 0, 10, 0]), Err(EPIPE));
    // without the setting there is no sound, but the packets come back
    driver.ask_for_sound(PACKETS, PACKET);
    let reply = driver.reply();
    assert_eq!((reply.status, reply.packets.len()), (EPIPE, 10));
    assert!(!server.is_used());
    assert_eq!(server.end(), Ok(()));
}

#[test]
fn sound_arrives_in_real_time_without_gaps_or_repeats() {
    let mut server = Server::new();
    let microphone = server.microphone.clone();
    let _playing = microphone.play(numbered());
    let mut driver = Driver::attach(server.port);
    driver.start();
    let mut ids: Vec<_> = (0..3)
        .map(|_| driver.ask_for_sound(PACKETS, PACKET))
        .collect();
    let (mut at, mut first, mut begun) = (0, None, None);
    let mut latest = 0_f64;
    for i in 0..1000 {
        let reply = driver.reply();
        assert_eq!((reply.id, reply.status), (ids.remove(0), 0));
        ids.push(driver.ask_for_sound(PACKETS, PACKET));
        // one after the other, on the clock of the device
        let first = *first.get_or_insert(reply.first_frame);
        assert_eq!(reply.first_frame, first + i * PACKETS);
        for (i, packet) in (0..).zip(&reply.packets) {
            assert_eq!(*packet, [i * PACKET, PACKET, PACKET, 0]);
        }
        for frame in frames(&reply.data) {
            assert_eq!(frame, expected(at), "frame {at}");
            at += 1;
        }
        let begun = *begun.get_or_insert(Instant::now());
        let late = begun.elapsed().as_secs_f64() * 1000. - f64::from(i * PACKETS);
        // the first one was late itself, by as much as others may seem early
        assert!(late > -25., "request {i} is {late} ms too early");
        latest = latest.max(late);
    }
    assert_eq!(at, 480_000);
    println!("at most {latest:.1} ms later than the first one");
    assert!(latest < 100., "{latest}");
    assert!(server.is_used());
    assert_eq!(server.end(), Ok(()));
    assert!(!server.is_used());
}

#[test]
fn requests_can_be_called_back() {
    let mut server = Server::new();
    let mut driver = Driver::attach(server.port);
    driver.start();
    let ids: Vec<_> = (0..4).map(|_| driver.ask_for_sound(500, PACKET)).collect();
    // not in their order
    for victim in [ids[2], ids[0], ids[3], ids[1]] {
        let id = driver.unlink(victim);
        let reply = driver.reply();
        assert_eq!((reply.kind, reply.id, reply.status), (4, id, ECONNRESET));
    }
    // too late: it was answered already, or never made
    let done = driver.ask_for_sound(1, PACKET);
    assert_eq!(driver.reply().id, done);
    for victim in [done, 12_345] {
        driver.unlink(victim);
        assert_eq!(driver.reply().status, 0);
    }
    assert_eq!(server.end(), Ok(()));
}

#[test]
fn a_program_can_stop_and_begin_anew() {
    let mut server = Server::new();
    let mut driver = Driver::attach(server.port);
    driver.start();
    assert!(!server.is_used(), "nothing was asked for");
    for _ in 0..3 {
        driver.ask_for_sound(PACKETS, PACKET);
        assert_eq!(driver.reply().status, 0);
        assert!(server.is_used());
        let waiting = driver.ask_for_sound(1000, PACKET);
        // what waits is given back first
        let setup = [0x01, 11, 0, 0, 1, 0, 0, 0];
        let id = driver.send([1, 0, 0, 0, 0, 0, NOT_ISOCHRONOUS, 0, 0], setup, &[]);
        let reply = driver.reply();
        assert_eq!((reply.id, reply.status), (waiting, ESHUTDOWN));
        assert_eq!(reply.packets.len(), 1000);
        assert_eq!(driver.reply().id, id);
        assert!(!server.is_used());
        driver.set_streaming(true);
    }
    // a driver that keeps the setting, but does not ask any more
    driver.ask_for_sound(PACKETS, PACKET);
    driver.reply();
    assert!(server.is_used());
    thread::sleep(Duration::from_millis(800));
    assert!(!server.is_used());
    // it goes on in time, and not with what was missed
    let before = Instant::now();
    for _ in 0..3 {
        driver.ask_for_sound(PACKETS, PACKET);
    }
    let first: Vec<_> = (0..3).map(|_| driver.reply().first_frame).collect();
    assert_eq!([first[1] - first[0], first[2] - first[1]], [PACKETS; 2]);
    assert!(before.elapsed() >= Duration::from_millis(29));
    assert_eq!(server.end(), Ok(()));
}

#[test]
fn who_plays_last_is_heard_and_then_nobody() {
    let mut server = Server::new();
    let microphone = server.microphone.clone();
    let mut driver = Driver::attach(server.port);
    driver.start();
    let mut hear = |length| {
        driver.ask_for_sound(2, length);
        let data = driver.reply().data;
        assert_eq!(data.len(), 2 * PACKET.min(length / 4 * 4) as usize);
        let first = frames(&data).next().unwrap();
        assert!(frames(&data).all(|frame| frame == first));
        first
    };
    let level = |level| -> Fill { Box::new(move |out| out.fill([level, -level])) };
    assert_eq!(hear(PACKET), [0, 0]);
    let first = microphone.play(level(0.5));
    assert_eq!(hear(PACKET), [16_384, -16_384]);
    let second = microphone.play(level(7.));
    drop(first);
    assert_eq!(hear(PACKET), [32_767, -32_768]);
    // more room than there is sound, less, and an odd one
    assert_eq!(hear(1000), [32_767, -32_768]);
    assert_eq!(hear(96), [32_767, -32_768]);
    assert_eq!(hear(99), [32_767, -32_768]);
    drop(second);
    assert_eq!(hear(PACKET), [0, 0]);
    assert_eq!(server.end(), Ok(()));
}

/// Whether the other side has closed it without a word.
fn is_turned_away(mut stream: TcpStream) -> bool {
    let mut byte = [0];
    !matches!(stream.read(&mut byte), Ok(1))
}

#[test]
fn only_the_driver_is_let_in_and_only_once() {
    let mut server = Server::for_drivers(|_| false);
    // another program, which even knows the name
    let mut other = connect(server.port);
    let _ = other.write_all(&ask_for(NAME));
    assert!(is_turned_away(other));
    assert_eq!(server.end(), Ok(()));

    // the driver, but sent here by somebody else
    let mut server = Server::new();
    for hello in [
        ask_for("1-1"),
        ask_for(&NAME[..NAME.len() - 1]),
        ask_for(&format!("{NAME}0")),
    ] {
        let mut stream = connect(server.port);
        stream.write_all(&hello).unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, [0x01, 0x11, 0x00, 0x03, 0, 0, 0, 4]);
    }
    // who asks which devices there are is not told the name
    let mut stream = connect(server.port);
    stream
        .write_all(&[0x01, 0x11, 0x80, 0x05, 0, 0, 0, 0])
        .unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    assert_eq!(reply, [0x01, 0x11, 0x00, 0x05, 0, 0, 0, 0, 0, 0, 0, 0]);
    // garbage, and one who leaves
    let mut stream = connect(server.port);
    stream.write_all(&[0xff; 8]).unwrap();
    assert!(is_turned_away(stream));
    drop(connect(server.port));

    let mut driver = Driver::attach(server.port);
    let second = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port));
    assert!(second.is_err(), "nobody listens any more");
    driver.start();
    assert_eq!(server.end(), Ok(()));
}

#[test]
fn garbage_only_ends_the_connection() {
    // no real randomness is needed, only something different each time
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..40 {
        let mut server = Server::new();
        let mut driver = Driver::attach(server.port);
        driver.start();
        driver.ask_for_sound(PACKETS, PACKET);
        let mut garbage: Vec<u8> = (0..4096).map(|_| random() as u8).collect();
        if round % 2 == 0 {
            // one that begins like a request
            garbage[..4].copy_from_slice(&[0, 0, 0, 1]);
            garbage[8..12].copy_from_slice(&driver.device.to_be_bytes());
            garbage[12..20].copy_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1]);
            garbage[24..26].fill(0);
            garbage[32..35].fill(0);
        }
        let _ = driver.stream.write_all(&garbage);
        let _ = driver.stream.shutdown(Shutdown::Write);
        let mut rest = Vec::new();
        let _ = driver.stream.read_to_end(&mut rest);
        assert!(server.running.take().unwrap().join().unwrap().is_err());
        assert!(!server.is_used());
    }
}

#[test]
fn too_many_requests_end_the_connection() {
    let mut server = Server::new();
    let mut driver = Driver::attach(server.port);
    driver.start();
    for _ in 0..257 {
        driver.ask_for_sound(1000, 1);
    }
    let ended = server.running.take().unwrap().join().unwrap();
    assert_eq!(ended, Err("too much is asked for".to_owned()));
}
