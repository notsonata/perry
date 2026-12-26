//! Two helpers that play each other's sound, over real connections on this computer. The sound
//! devices, the service and the app are played by the tests: nothing is recorded or heard.

use std::{
    f32::consts::PI,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, atomic::AtomicBool, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

use lan_mouse_ipc::{FrontendEvent, FrontendRequest, HelperPeer};
use peer_link::Identity;
use perry_tray::control::{FromMedia, Output, Place, SoundLink, SoundSettings, ToMedia};
use sound_stream::RATE;
use tokio::{
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    time::{sleep, timeout},
};

use super::{
    Event, Events,
    engine::{Engine, Options},
    system::{Fill, Heard, Running, System, Trouble, run},
};
use crate::helper::service;

const BLOCK: usize = 480;
const TEN: Duration = Duration::from_millis(10);

#[derive(Clone, Default)]
struct FakeSystem(Arc<Fake>);

#[derive(Default)]
struct Fake {
    recording: AtomicBool,
    playing: AtomicBool,
    broken: AtomicBool,
    /// not to be heard where it is recorded
    quiet: AtomicBool,
    quiet_is_for_all: AtomicBool,
    played: Mutex<Vec<f32>>,
}

/// sets it as long as this is there
struct Set(Arc<Fake>, fn(&Fake) -> &AtomicBool);

impl Set {
    fn new(fake: &Arc<Fake>, which: fn(&Fake) -> &AtomicBool) -> Self {
        assert!(!which(fake).swap(true, Relaxed), "only one at a time");
        Self(fake.clone(), which)
    }
}

impl Drop for Set {
    fn drop(&mut self) {
        (self.1)(&self.0).store(false, Relaxed);
    }
}

impl System for FakeSystem {
    /// a tone of 480 Hz
    fn record(&self, mut heard: Heard, quiet: Arc<AtomicBool>, trouble: Trouble) -> Running {
        let fake = self.0.clone();
        run("recording", trouble, move |control| {
            if fake.broken.load(Relaxed) {
                return Err("no device".to_owned());
            }
            let _set = Set::new(&fake, |fake| &fake.recording);
            control.works();
            let tone: Vec<_> = (0..BLOCK)
                .map(|i| [((i as f32 * 480. * 2. * PI / RATE as f32).sin() * 8192.) as i16; 2])
                .collect();
            let start = Instant::now();
            for block in 1.. {
                if control.stopped_within((TEN * block).saturating_sub(start.elapsed())) {
                    break;
                }
                heard(&tone);
                fake.quiet.store(quiet.load(Relaxed), Relaxed);
            }
            fake.quiet.store(false, Relaxed);
            Ok(())
        })
    }

    fn play(&self, mut fill: Fill, trouble: Trouble) -> Running {
        let fake = self.0.clone();
        run("playing", trouble, move |control| {
            let _set = Set::new(&fake, |fake| &fake.playing);
            control.works();
            let start = Instant::now();
            for block in 1.. {
                if control.stopped_within((TEN * block).saturating_sub(start.elapsed())) {
                    break;
                }
                let mut out = [[0.; 2]; BLOCK];
                fill(&mut out);
                fake.played.lock().unwrap().extend(out.map(|f| f[0]));
            }
            // it ends with silence
            fake.played.lock().unwrap().extend([0.; 4800]);
            Ok(())
        })
    }

    fn quiet_is_for_all(&self) -> bool {
        self.0.quiet_is_for_all.load(Relaxed)
    }
}

impl FakeSystem {
    /// the sound of the other device is played, as loud as it was recorded
    fn plays(&self) -> bool {
        (self.loudness() - 0.177).abs() < 0.01
    }

    fn is_silent(&self) -> bool {
        self.loudness() < 0.001
    }

    fn is(&self, which: fn(&Fake) -> &AtomicBool) -> bool {
        which(&self.0).load(Relaxed)
    }

    /// how loud the last 100 ms were, where a full tone is 0.177
    fn loudness(&self) -> f32 {
        let played = self.0.played.lock().unwrap();
        let last = &played[played.len().saturating_sub(4800)..];
        (last.iter().map(|s| s * s).sum::<f32>() / 4800.).sqrt()
    }
}

struct Device {
    fingerprint: String,
    events: Events,
    requests: UnboundedReceiver<FrontendRequest>,
    app: UnboundedReceiver<FromMedia>,
    links: Vec<SoundLink>,
    problem: Option<String>,
    /// for this device, on another one
    chosen: Option<Output>,
    system: FakeSystem,
    port: u16,
}

async fn until(what: &str, mut is_so: impl FnMut() -> bool) {
    let waiting = async {
        while !is_so() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(15), waiting).await.expect(what);
}

impl Device {
    fn start() -> Self {
        let certificate =
            webrtc_dtls::crypto::Certificate::generate_self_signed(["ignored".to_owned()]).unwrap();
        let certificate = certificate.serialize_pem();
        let identity = move || Identity::from_pem(&certificate).map_err(io::Error::other);
        let fingerprint = identity().unwrap().fingerprint().to_string();
        let (sender, receiver) = unbounded_channel();
        let events = Events(sender);
        let (say, app) = unbounded_channel();
        let system = FakeSystem::default();
        let options = Options {
            certificate: Box::new(identity),
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            announce: true,
            connect: Box::new(|_| Err(io::ErrorKind::Unsupported.into())),
        };
        let app_side = Box::new(move |message| {
            let _ = say.send(message);
        });
        let engine = Engine::new(options, Arc::new(system.clone()), app_side, events.clone());
        tokio::spawn(engine.run(receiver));
        Self {
            fingerprint,
            events,
            requests: unbounded_channel().1,
            app,
            links: Vec::new(),
            problem: None,
            chosen: None,
            system,
            port: 0,
        }
    }

    /// the service is there, and allows the other device
    async fn connect(&mut self, other: &str) {
        let (sender, requests) = unbounded_channel();
        self.requests = requests;
        self.events.send(Event::Service(service::Event::Connected {
            session: 1,
            requests: Box::new(move |request| sender.send(request).is_ok()),
        }));
        self.allow(&[other]);
        self.service(FrontendEvent::PublicKeyFingerprint(
            self.fingerprint.clone(),
        ));
        assert_eq!(self.requests.recv().await, Some(FrontendRequest::Sync));
        let Some(FrontendRequest::MediaReady(Some(port))) = self.requests.recv().await else {
            panic!("not ready");
        };
        self.port = port;
    }

    fn service(&self, event: FrontendEvent) {
        let event = Box::new(event);
        let event = service::Event::Said { session: 1, event };
        assert!(self.events.send(Event::Service(event)));
    }

    fn allow(&self, devices: &[&str]) {
        let allowed = devices.iter().map(|d| ((*d).to_owned(), "it".to_owned()));
        self.service(FrontendEvent::AuthorizedUpdated(allowed.collect()));
    }

    fn sees(&self, other: &Device) {
        self.service(FrontendEvent::MediaPeers(vec![HelperPeer {
            fingerprint: other.fingerprint.clone(),
            addr: [127, 0, 0, 1].into(),
            port: other.port,
            name: "it".to_owned(),
        }]));
    }

    fn play_on(&self, output: Output) {
        let settings = SoundSettings {
            shared: true,
            output,
        };
        self.events.send(Event::App(ToMedia::Sound(settings)));
    }

    fn choose(&self, other: &Device, on: Place) {
        let device = other.fingerprint.clone();
        self.events.send(Event::App(ToMedia::Choose { device, on }));
    }

    fn only(&self) -> Output {
        Output::Only(self.fingerprint.clone())
    }

    /// until the app is told that its only connection is like this
    async fn link(&mut self, what: &str, is_so: impl Fn(Option<&SoundLink>) -> bool) {
        let waiting = async {
            while !is_so(self.links.first()) {
                match self.app.recv().await.expect("runs") {
                    FromMedia::Sound(links) => self.links = links,
                    FromMedia::Problem(problem) => self.problem = problem,
                    FromMedia::Chosen(output) => self.chosen = Some(output),
                }
            }
        };
        timeout(Duration::from_secs(15), waiting).await.expect(what);
    }
}

async fn pair() -> (Device, Device) {
    let (mut pc, mut mac) = (Device::start(), Device::start());
    let (pc_is, mac_is) = (pc.fingerprint.clone(), mac.fingerprint.clone());
    pc.connect(&mac_is).await;
    mac.connect(&pc_is).await;
    // the app says this first
    pc.play_on(Output::Here);
    mac.play_on(Output::Here);
    // like the PC, whose firewall lets nobody in
    pc.sees(&mac);
    pc.link("connected", |link| link.is_some()).await;
    mac.link("connected", |link| link.is_some()).await;
    (pc, mac)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sound_is_played_where_it_is_chosen() {
    let (mut pc, mut mac) = pair().await;
    sleep(Duration::from_millis(100)).await;
    for device in [&pc, &mac] {
        assert!(!device.system.is(|s| &s.recording));
        assert!(!device.system.is(|s| &s.playing));
    }

    pc.play_on(Output::Everywhere);
    until("a full tone", || mac.system.plays()).await;
    pc.link("heard", |link| link.unwrap().heard_there).await;
    mac.link("heard", |link| {
        let link = link.unwrap();
        link.heard_here && link.output == Place::Everywhere
    })
    .await;
    assert!(!mac.system.is(|s| &s.recording));
    assert!(!pc.system.is(|s| &s.playing));
    assert!(!pc.system.is(|s| &s.quiet), "it is to be heard there too");

    pc.play_on(mac.only());
    until("not to be heard there", || pc.system.is(|s| &s.quiet)).await;
    mac.link("told", |link| link.unwrap().output == Place::Here)
        .await;
    assert!(mac.system.plays());

    for _ in 0..4 {
        pc.play_on(Output::Here);
        until("not recorded", || !pc.system.is(|s| &s.recording)).await;
        until("silence", || mac.system.is_silent()).await;
        pc.play_on(mac.only());
        until("a tone again", || mac.system.plays()).await;
    }
    pc.play_on(Output::Here);
    mac.link("not heard", |link| {
        let link = link.unwrap();
        !link.heard_here && link.output == Place::Itself
    })
    .await;
    // a device that is not there
    pc.play_on(Output::Only("aa:bb".to_owned()));
    mac.link("told", |link| link.unwrap().output == Place::Elsewhere)
        .await;
    sleep(Duration::from_millis(100)).await;
    assert!(!pc.system.is(|s| &s.recording));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sound_goes_both_ways_at_once() {
    let (pc, mac) = pair().await;
    // like Windows
    pc.system.0.quiet_is_for_all.store(true, Relaxed);
    pc.play_on(mac.only());
    mac.play_on(Output::Here);
    until("a tone", || mac.system.plays()).await;
    until("quiet", || pc.system.is(|s| &s.quiet)).await;
    mac.play_on(pc.only());
    until("a tone", || pc.system.plays() && mac.system.plays()).await;
    until("quiet", || mac.system.is(|s| &s.quiet)).await;
    // the sound of the Mac would not be heard either
    until("not quiet", || !pc.system.is(|s| &s.quiet)).await;
    mac.play_on(Output::Here);
    until("quiet", || pc.system.is(|s| &s.quiet)).await;
    assert!(!mac.system.is(|s| &s.quiet));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_can_be_chosen_on_the_other_device() {
    let (mut pc, mut mac) = pair().await;
    for (place, output) in [
        (Place::Here, mac.only()),
        (Place::Everywhere, Output::Everywhere),
        (Place::Itself, Output::Here),
    ] {
        mac.choose(&pc, place);
        mac.link("chosen", |link| link.unwrap().output == place)
            .await;
        let plays = place != Place::Itself;
        until("it is so", || {
            mac.system.plays() == plays && pc.system.is(|s| &s.recording) == plays
        })
        .await;
        // for the app
        pc.link("told", |_| true).await;
        while pc.chosen.as_ref() != Some(&output) {
            let told = timeout(Duration::from_secs(5), pc.app.recv()).await;
            if let Some(FromMedia::Chosen(output)) = told.expect("told") {
                pc.chosen = Some(output);
            }
        }
    }
    // not while it shares nothing
    pc.events
        .send(Event::App(ToMedia::Sound(SoundSettings::default())));
    mac.choose(&pc, Place::Here);
    sleep(Duration::from_millis(200)).await;
    assert!(!pc.system.is(|s| &s.recording));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sound_ends_with_the_permission_and_with_the_helper() {
    let (mut pc, mut mac) = pair().await;
    let mac_is = mac.fingerprint.clone();
    pc.play_on(mac.only());
    until("a tone", || mac.system.plays()).await;

    pc.allow(&[]);
    until("not recorded", || !pc.system.is(|s| &s.recording)).await;
    pc.link("lost", |link| link.is_none()).await;
    mac.link("lost", |link| link.is_none()).await;

    // it is as before when it is allowed again
    pc.allow(&[&mac_is]);
    until("a tone again", || {
        pc.system.is(|s| &s.recording) && mac.system.plays()
    })
    .await;

    pc.events.send(Event::AppGone);
    until("not recorded", || !pc.system.is(|s| &s.recording)).await;
    let gone =
        async { while pc.requests.recv().await != Some(FrontendRequest::MediaReady(None)) {} };
    timeout(Duration::from_secs(5), gone).await.expect("gone");
    until("quiet", || mac.system.is_silent()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_problem_is_told_until_it_is_solved() {
    let (mut pc, mac) = pair().await;
    pc.system.0.broken.store(true, Relaxed);
    pc.play_on(mac.only());
    let mut problem = async |wanted: Option<&str>| {
        let waiting = async {
            loop {
                if let FromMedia::Problem(problem) = pc.app.recv().await.expect("runs") {
                    if problem.as_deref() == wanted {
                        return;
                    }
                }
            }
        };
        timeout(Duration::from_secs(15), waiting)
            .await
            .expect("told");
    };
    let broken = "The sound of this computer cannot be recorded: no device.";
    problem(Some(broken)).await;
    pc.system.0.broken.store(false, Relaxed);
    problem(None).await;
    until("a tone", || mac.system.plays()).await;
}
