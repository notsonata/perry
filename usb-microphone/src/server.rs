//! The connection of the driver.

use std::{
    collections::VecDeque,
    io::{self, BufReader, ErrorKind, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread,
    time::Duration,
};

use crate::{
    FRAME_BYTES, FRAMES, PACKET,
    device::{Device, Stall},
    pace::Pace,
    wire::{self, BUS_ID, Command, Control, HEADER, Hello, PACKET_HEADER, Packet, Sound},
};

/// Fills what is to be heard next, from 48 000 frames per second. Called where nothing may wait.
pub type Fill = Box<dyn FnMut(&mut [[f32; 2]]) + Send>;
/// The time since any moment, which never goes back. The driver is told in which millisecond of
/// it a part of the sound began, so it has to be the clock that the system uses for USB.
pub type Clock<'a> = &'a (dyn Fn() -> Duration + Sync);

/// how long the one who connects may take to say what it wants, and to take an answer
const PATIENCE: Duration = Duration::from_secs(2);
/// how often to look for a connection
const LOOK: Duration = Duration::from_millis(5);
/// Whatever else is asked waits at most this long while there is sound to be sent.
const NAP: Duration = Duration::from_millis(10);
/// how often to look whether it has to end while nothing happens
const IDLE: Duration = Duration::from_millis(100);
/// Without a request for this long, nobody listens any more, whatever the setting is.
const FORGOTTEN: Duration = Duration::from_millis(500);
/// how many requests may wait; drivers keep a few
const WAITING: usize = 256;
/// how many frames are asked for at once
const PART: usize = FRAMES * 10;

/// What the connection shares with the rest of the program.
#[derive(Default)]
pub struct Microphone {
    source: Mutex<Option<(u64, Fill)>>,
    /// how many sources there were
    sources: AtomicU64,
    used: AtomicBool,
}

impl Microphone {
    /// Whether a program listens to it right now.
    pub fn is_used(&self) -> bool {
        self.used.load(Ordering::Relaxed)
    }

    /// This is what is heard until the result is dropped, or somebody else plays.
    pub fn play(&self, fill: Fill) -> Playing<'_> {
        let id = self.sources.fetch_add(1, Ordering::Relaxed);
        self.change(|source| source.replace((id, fill)));
        Playing(self, id)
    }

    /// What was there before is dropped after the lock, which the sound waits for.
    fn change<T>(&self, change: impl FnOnce(&mut Option<(u64, Fill)>) -> T) {
        let before = change(&mut self.source.lock().unwrap_or_else(PoisonError::into_inner));
        drop(before);
    }

    fn fill(&self, sound: &mut [[f32; 2]]) {
        let mut source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *source {
            Some((_, fill)) => fill(sound),
            None => sound.fill([0.; 2]),
        }
    }
}

/// see [`Microphone::play`]
pub struct Playing<'a>(&'a Microphone, u64);

impl Drop for Playing<'_> {
    fn drop(&mut self) {
        self.0
            .change(|source| source.take_if(|(id, _)| *id == self.1));
    }
}

/// Wait for the driver to connect and to ask for the device with this name. Everyone else is
/// turned away: who is not the driver, before a byte is exchanged, and the driver, if it was
/// somebody else who sent it here.
///
/// `None`: it was `stopped`
pub fn accept(
    listener: TcpListener,
    name: &str,
    is_driver: &dyn Fn(SocketAddr) -> bool,
    stopped: &dyn Fn() -> bool,
) -> io::Result<Option<TcpStream>> {
    let mut wanted = [0; BUS_ID];
    match wanted.get_mut(..name.len()) {
        // a zero has to follow
        Some(start) if (1..BUS_ID).contains(&name.len()) => start.copy_from_slice(name.as_bytes()),
        _ => return Err(ErrorKind::InvalidInput.into()),
    }
    listener.set_nonblocking(true)?;
    while !stopped() {
        match listener.accept() {
            Ok((stream, from)) if is_driver(from) => {
                // the next one may be the right one
                if let Ok(true) = import(&stream, &wanted) {
                    return Ok(Some(stream));
                }
            }
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(LOOK),
            // it was gone before it was looked at
            Err(e) if e.kind() == ErrorKind::ConnectionReset => (),
            Err(e) if e.kind() == ErrorKind::ConnectionAborted => (),
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// returns whether the device is in use from now on
fn import(mut stream: &TcpStream, wanted: &[u8; BUS_ID]) -> io::Result<bool> {
    // on some systems it is as the listener was
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let (reply, is_wanted) = match wire::hello(&mut stream)? {
        Hello::List => (wire::list(), false),
        Hello::Import(name) if name == *wanted => (wire::imported(&name), true),
        Hello::Import(_) => (wire::not_there(), false),
    };
    stream.write_all(&reply)?;
    stream.set_read_timeout(None)?;
    Ok(is_wanted)
}

/// Be the device until the driver closes the connection or it is `stopped`.
pub fn serve(
    stream: &TcpStream,
    microphone: &Microphone,
    clock: Clock,
    stopped: &dyn Fn() -> bool,
) -> io::Result<()> {
    let (say, commands) = mpsc::sync_channel(WAITING);
    let (give_back, spares) = mpsc::sync_channel(WAITING);
    let incoming = stream.try_clone()?;
    // Not waited for: Windows does not wake it up when the connection is shut down here, but
    // only once the driver has closed it as well.
    thread::Builder::new()
        .name("asked by the driver".into())
        .spawn(move || read(incoming, &say, &spares))?;
    let _end = End(stream, microphone);
    let mut connection = Connection {
        stream,
        microphone,
        clock,
        device: Device::new(),
        pace: Pace::default(),
        waiting: VecDeque::with_capacity(WAITING),
        last: None,
        give_back,
        sound: [[0.; 2]; PART],
        reply: Vec::with_capacity(HEADER + wire::MAX_PACKETS * (PACKET + PACKET_HEADER)),
    };
    connection.run(commands, stopped)
}

struct End<'a>(&'a TcpStream, &'a Microphone);

impl Drop for End<'_> {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
        self.1.used.store(false, Ordering::Relaxed);
    }
}

/// Everything is read as it comes, so that the driver never waits for the sound.
fn read(stream: TcpStream, say: &SyncSender<io::Result<Command>>, spares: &Receiver<Vec<Packet>>) {
    let mut stream = BufReader::new(stream);
    loop {
        let command = wire::command(&mut stream, || spares.try_recv().unwrap_or_default());
        let is_over = command.is_err();
        if say.send(command).is_err() || is_over {
            return;
        }
    }
}

/// a request for sound
struct Waiting {
    sound: Sound,
    /// the milliseconds in which it is recorded
    first: u64,
    end: u64,
}

struct Connection<'a> {
    stream: &'a TcpStream,
    microphone: &'a Microphone,
    clock: Clock<'a>,
    device: Device,
    pace: Pace,
    /// in the order in which they end
    waiting: VecDeque<Waiting>,
    /// when sound was asked for
    last: Option<Duration>,
    /// lists that are not needed any more
    give_back: SyncSender<Vec<Packet>>,
    sound: [[f32; 2]; PART],
    reply: Vec<u8>,
}

impl Connection<'_> {
    fn run(
        &mut self,
        commands: Receiver<io::Result<Command>>,
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        while !stopped() {
            loop {
                match commands.try_recv() {
                    Ok(command) => self.answer(command?)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Err(ErrorKind::UnexpectedEof.into()),
                }
            }
            self.send_what_is_due()?;
            self.look_whether_it_is_used();
            match self.waiting.front() {
                // exact, unlike waiting for the next command
                Some(next) => {
                    let due = Duration::from_millis(next.end);
                    thread::sleep(due.saturating_sub((self.clock)()).min(NAP));
                }
                None => match commands.recv_timeout(IDLE) {
                    Ok(command) => self.answer(command?)?,
                    Err(RecvTimeoutError::Timeout) => (),
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(ErrorKind::UnexpectedEof.into());
                    }
                },
            }
        }
        Ok(())
    }

    fn look_whether_it_is_used(&self) {
        let is_recent = |last| (self.clock)().saturating_sub(last) < FORGOTTEN;
        let is_used = self.device.is_streaming() && self.last.is_some_and(is_recent);
        self.microphone.used.store(is_used, Ordering::Relaxed);
    }

    fn answer(&mut self, command: Command) -> io::Result<()> {
        match command {
            Command::Control(control) => self.control(&control),
            Command::Sound(sound) if self.device.is_streaming() => self.wait(sound),
            Command::Sound(sound) => self.refuse_sound(sound, wire::STALL),
            Command::Other { id } => self.refuse(id, wire::STALL),
            Command::Unlink { id, victim } => {
                let place = (self.waiting.iter()).position(|waiting| waiting.sound.id == victim);
                // otherwise it was answered meanwhile
                let status = if place.is_some() {
                    wire::RESET
                } else {
                    wire::OK
                };
                if let Some(waiting) = place.and_then(|place| self.waiting.remove(place)) {
                    self.recycle(waiting.sound);
                }
                wire::unlinked(&mut self.reply, id, status);
                self.send()
            }
        }
    }

    fn control(&mut self, control: &Control) -> io::Result<()> {
        let was_streaming = self.device.is_streaming();
        let answer = self.device.control(control.setup, &control.data);
        if was_streaming && !self.device.is_streaming() {
            self.pace.reset();
            self.last = None;
            // a program that begins anew is another one
            self.look_whether_it_is_used();
            while let Some(waiting) = self.waiting.pop_front() {
                self.refuse_sound(waiting.sound, wire::SHUT_DOWN)?;
            }
        }
        match answer {
            Ok(mut answer) => {
                let wanted = u16::from_le_bytes([control.setup[6], control.setup[7]]);
                answer.truncate(control.length.min(wanted.into()));
                // that everything was taken, if it was not a question
                let length = answer.len().max(control.data.len());
                wire::submitted(&mut self.reply, control.id, wire::OK, length, 0, 0);
                self.reply.extend(answer);
                self.send()
            }
            Err(Stall) => self.refuse(control.id, wire::STALL),
        }
    }

    fn wait(&mut self, sound: Sound) -> io::Result<()> {
        if self.waiting.len() == WAITING {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "too much is asked for",
            ));
        }
        let now = (self.clock)();
        self.last = Some(now);
        let first = self.pace.begin(now, sound.packets.len());
        let end = first + sound.packets.len() as u64;
        self.waiting.push_back(Waiting { sound, first, end });
        Ok(())
    }

    fn send_what_is_due(&mut self) -> io::Result<()> {
        let now = (self.clock)();
        let is_due = |waiting: &Waiting| Duration::from_millis(waiting.end) <= now;
        while self.waiting.front().is_some_and(is_due) {
            let Some(waiting) = self.waiting.pop_front() else {
                break;
            };
            self.record(&waiting);
            self.send()?;
            self.recycle(waiting.sound);
        }
        Ok(())
    }

    /// Answer a request with what is to be heard.
    fn record(&mut self, waiting: &Waiting) {
        let packets = &waiting.sound.packets;
        let gain = self.device.gain() * 32_768.;
        let size = |packet: &Packet| (packet.length as usize).min(PACKET) / FRAME_BYTES;
        let length = packets.iter().map(|p| size(p) * FRAME_BYTES).sum();
        wire::submitted(
            &mut self.reply,
            waiting.sound.id,
            wire::OK,
            length,
            // the driver counts with 32 bits as well
            waiting.first as u32,
            packets.len(),
        );
        for packets in packets.chunks(PART / FRAMES) {
            let sound = &mut self.sound[..packets.len() * FRAMES];
            self.microphone.fill(sound);
            // a millisecond stays one, even if there is not enough room for it
            for (packet, sound) in packets.iter().zip(sound.chunks(FRAMES)) {
                for sample in sound[..size(packet)].iter().flatten() {
                    // a cast stops at the largest number
                    self.reply.extend(((sample * gain) as i16).to_le_bytes());
                }
            }
        }
        for packet in packets {
            let length = size(packet) * FRAME_BYTES;
            wire::end_with_packet(&mut self.reply, *packet, length, wire::OK);
        }
    }

    /// The driver expects its packets back in any case.
    fn refuse_sound(&mut self, sound: Sound, why: i32) -> io::Result<()> {
        wire::submitted(&mut self.reply, sound.id, why, 0, 0, sound.packets.len());
        for packet in &sound.packets {
            wire::end_with_packet(&mut self.reply, *packet, 0, why);
        }
        self.recycle(sound);
        self.send()
    }

    fn refuse(&mut self, id: u32, why: i32) -> io::Result<()> {
        wire::submitted(&mut self.reply, id, why, 0, 0, 0);
        self.send()
    }

    fn recycle(&self, sound: Sound) {
        let _ = self.give_back.try_send(sound.packets);
    }

    fn send(&mut self) -> io::Result<()> {
        self.stream.write_all(&self.reply)
    }
}
