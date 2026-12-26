//! Plays the sound of another device.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use peer_link::Connection;
use rtrb::{Producer, PushError, RingBuffer};
use sound_stream::{Packet, Player, Report};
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
    /// the sound of that device is played here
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

    fn log(&self, device: &str) {
        let tenths = |value: &AtomicU64| value.load(Relaxed) as f64 / 10.;
        log::info!(
            "sound from {device}: {} ms behind, packets are up to {} ms late, {} lost, {} gaps",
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
    _running: Running,
}

impl Output {
    fn open(system: &dyn System, trouble: Trouble) -> Self {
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
            _running: system.play(fill, trouble),
        }
    }
}

/// Play what this device sends, as long as it is wanted and connected. `trouble` makes one
/// for each output.
pub async fn play(
    connection: Connection,
    incoming: Arc<Incoming>,
    system: Arc<dyn System>,
    trouble: impl Fn() -> Trouble,
) {
    let device = connection.fingerprint().short().to_string();
    let mut output: Option<Output> = None;
    let mut close = Instant::now();
    loop {
        let received = tokio::select! {
            received = connection.quic().read_datagram() => received,
            () = sleep_until(close.into()), if output.is_some() => {
                if let Some(output) = output.take() {
                    output.reported.log(&device);
                }
                continue;
            }
        };
        let Ok(datagram) = received else {
            break;
        };
        // of a newer version, perhaps
        let Some(packet) = Packet::decode(&datagram) else {
            continue;
        };
        if !incoming.wanted.load(Relaxed) {
            continue;
        }
        let now = Instant::now();
        close = now + CLOSE;
        incoming.last.now();
        let output = output.get_or_insert_with(|| Output::open(&*system, trouble()));
        // the output does not run (yet): what is late is of no use
        if let Err(PushError::Full(_)) = output.packets.push((packet, now)) {
            log::debug!("the output does not take the sound");
        }
        if output.told.elapsed() > TELL {
            output.told = now;
            output.reported.log(&device);
        }
    }
    // what has arrived is still played, and fades out
    sleep(Duration::from_millis(500)).await;
}
