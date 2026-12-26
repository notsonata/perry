//! Plays the sound of another device, and passes on its microphone.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use peer_link::Connection;
use rtrb::{Producer, PushError, RingBuffer};
use sound_stream::{Packet, Player, Report, Source};
use tokio::time::{sleep, sleep_until};

use super::{
    outgoing::Last,
    system::{Fill, Running, System, Trouble},
};

/// After this long without sound, the output is closed: as long as it is open, the computer
/// does not go to sleep.
const CLOSE: Duration = Duration::from_secs(10);
/// how often the log says how well it goes
const TELL: Duration = Duration::from_secs(60);
/// packets that may wait for the output, which takes them every few milliseconds
const WAITING: usize = 256;

/// what the engine and the task share
#[derive(Default)]
pub struct Incoming {
    /// it is used here
    pub wanted: AtomicBool,
    pub last: Last,
}

/// what the player reports, from the thread that plays
#[derive(Default)]
struct Reported {
    /// in tenths of a millisecond
    delay: AtomicU64,
    jitter: AtomicU64,
    lost: AtomicU64,
    gaps: AtomicU64,
}

impl Reported {
    fn set(&self, report: &Report) {
        if report.playing {
            self.delay.store((report.delay * 10.) as u64, Relaxed);
        }
        self.jitter.store((report.jitter * 10.) as u64, Relaxed);
        self.lost.store(report.lost, Relaxed);
        self.gaps.store(report.gaps, Relaxed);
    }

    fn log(&self, what: &str) {
        let tenths = |value: &AtomicU64| value.load(Relaxed) as f64 / 10.;
        log::info!(
            "{what}: {} ms behind, packets are up to {} ms late, {} lost, {} gaps",
            tenths(&self.delay),
            tenths(&self.jitter),
            self.lost.load(Relaxed),
            self.gaps.load(Relaxed),
        );
    }
}

struct Output {
    packets: Producer<(Packet, Instant)>,
    reported: Arc<Reported>,
    told: Instant,
    /// when it is closed, if nothing arrives until then
    close: Instant,
    _running: Running,
}

impl Output {
    fn open(start: impl FnOnce(Fill) -> Running) -> Self {
        let (packets, mut arrived) = RingBuffer::<(Packet, Instant)>::new(WAITING);
        let reported = Arc::<Reported>::default();
        let report = reported.clone();
        let mut player = Player::new(Instant::now());
        let fill: Fill = Box::new(move |out| {
            while let Ok((packet, at)) = arrived.pop() {
                player.receive(&packet, at);
            }
            report.set(&player.play(out, Instant::now()));
        });
        Self {
            packets,
            reported,
            told: Instant::now(),
            close: Instant::now() + CLOSE,
            _running: start(fill),
        }
    }
}

/// one of the two that arrive
struct Channel<S> {
    /// for the log
    what: String,
    incoming: Arc<Incoming>,
    /// how to play it
    start: S,
    output: Option<Output>,
}

impl<S: Fn(Fill) -> Running> Channel<S> {
    fn new(what: String, incoming: Arc<Incoming>, start: S) -> Self {
        Self {
            what,
            incoming,
            start,
            output: None,
        }
    }

    fn receive(&mut self, packet: Packet) {
        if !self.incoming.wanted.load(Relaxed) {
            return;
        }
        let now = Instant::now();
        self.incoming.last.now();
        let output = (self.output).get_or_insert_with(|| Output::open(&self.start));
        output.close = now + CLOSE;
        // the output does not run (yet): what is late is of no use
        if let Err(PushError::Full(_)) = output.packets.push((packet, now)) {
            log::debug!("the output does not take the sound");
        }
        if output.told.elapsed() > TELL {
            output.told = now;
            output.reported.log(&self.what);
        }
    }

    fn close_after(&mut self, now: Instant) {
        if let Some(output) = self.output.take_if(|output| output.close <= now) {
            output.reported.log(&self.what);
        }
    }

    fn closes(&self) -> Option<Instant> {
        self.output.as_ref().map(|output| output.close)
    }
}

/// Play what this device sends, as long as it is wanted and connected: its sound for whoever
/// is here, its microphone for the programs. `trouble` makes one for each output.
pub async fn play(
    connection: Connection,
    [sound, microphone]: [Arc<Incoming>; 2],
    system: Arc<dyn System>,
    trouble: impl Fn(Source) -> Trouble,
) {
    let device = connection.fingerprint().short().to_string();
    let mut sound = Channel::new(format!("sound from {device}"), sound, |fill| {
        system.play(fill, trouble(Source::Sound))
    });
    let what = format!("microphone of {device}");
    let mut microphone = Channel::new(what, microphone, |fill| {
        system.speak(fill, trouble(Source::Microphone))
    });
    loop {
        let close = sound.closes().into_iter().chain(microphone.closes()).min();
        let received = tokio::select! {
            received = connection.quic().read_datagram() => received,
            () = sleep_until(close.unwrap_or_else(Instant::now).into()), if close.is_some() => {
                let now = Instant::now();
                sound.close_after(now);
                microphone.close_after(now);
                continue;
            }
        };
        let Ok(datagram) = received else {
            break;
        };
        match Packet::decode(&datagram) {
            Some(packet) if packet.source == Source::Sound => sound.receive(packet),
            Some(packet) => microphone.receive(packet),
            // of a newer version, perhaps
            None => {}
        }
    }
    // what has arrived is still played, and fades out
    sleep(Duration::from_millis(500)).await;
}
