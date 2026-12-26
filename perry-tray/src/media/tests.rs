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
use perry_tray::control::{FromMedia, SoundLink, SoundSwitches, ToMedia};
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
    fn record(&self, mut heard: Heard, trouble: Trouble) -> Running {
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
            }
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
            Ok(())
        })
    }
}

impl FakeSystem {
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

    fn switch(&self, on: Option<&str>, from: Option<&str>) {
        let set = |device: Option<&str>| device.into_iter().map(str::to_owned).collect();
        let switches = SoundSwitches {
            on: set(on),
            from: set(from),
        };
        self.events.send(Event::App(ToMedia::Sound(switches)));
    }

    /// until the app is told that its only connection is like this
    async fn link(&mut self, what: &str, is_so: impl Fn(Option<&SoundLink>) -> bool) {
        let waiting = async {
            while !is_so(self.links.first()) {
                match self.app.recv().await.expect("runs") {
                    FromMedia::Sound(links) => self.links = links,
                    FromMedia::Problem(problem) => self.problem = problem,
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
    // like the PC, whose firewall lets nobody in
    pc.sees(&mac);
    pc.link("connected", |link| link.is_some()).await;
    mac.link("connected", |link| link.is_some()).await;
    (pc, mac)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sound_is_played_there_only_if_both_want_it() {
    let (mut pc, mut mac) = pair().await;
    let (pc_is, mac_is) = (pc.fingerprint.clone(), mac.fingerprint.clone());

    mac.switch(None, Some(&pc_is));
    pc.link("told", |link| link.unwrap().plays).await;
    assert!(!pc.links[0].heard_there);
    sleep(Duration::from_millis(100)).await;
    assert!(!pc.system.is(|s| &s.recording), "not switched on here");

    pc.switch(Some(&mac_is), None);
    mac.link("told", |link| link.unwrap().sends).await;
    until("a full tone", || {
        (mac.system.loudness() - 0.177).abs() < 0.01
    })
    .await;
    pc.link("heard", |link| link.unwrap().heard_there).await;
    mac.link("heard", |link| link.unwrap().heard_here).await;
    assert!(!mac.system.is(|s| &s.recording));
    assert!(!pc.system.is(|s| &s.playing));

    // switched off where it is played, and on again
    for _ in 0..4 {
        mac.switch(None, None);
        until("not recorded", || !pc.system.is(|s| &s.recording)).await;
        until("quiet", || mac.system.loudness() < 0.001).await;
        mac.switch(None, Some(&pc_is));
        until("a tone again", || mac.system.loudness() > 0.15).await;
    }
    mac.switch(None, None);
    pc.link("told", |link| !link.unwrap().plays).await;
    mac.link("not heard", |link| !link.unwrap().heard_here)
        .await;
    mac.switch(None, Some(&pc_is));
    until("a tone again", || mac.system.loudness() > 0.15).await;
    // and where it comes from
    pc.switch(None, None);
    until("not recorded", || !pc.system.is(|s| &s.recording)).await;
    mac.link("told", |link| !link.unwrap().sends).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sound_ends_with_the_permission_and_with_the_helper() {
    let (mut pc, mut mac) = pair().await;
    let (pc_is, mac_is) = (pc.fingerprint.clone(), mac.fingerprint.clone());
    mac.switch(None, Some(&pc_is));
    pc.switch(Some(&mac_is), None);
    until("a tone", || mac.system.loudness() > 0.15).await;

    pc.allow(&[]);
    until("not recorded", || !pc.system.is(|s| &s.recording)).await;
    pc.link("lost", |link| link.is_none()).await;
    mac.link("lost", |link| link.is_none()).await;

    // it is as before when it is allowed again
    pc.allow(&[&mac_is]);
    until("a tone again", || {
        pc.system.is(|s| &s.recording) && mac.system.loudness() > 0.15
    })
    .await;

    pc.events.send(Event::AppGone);
    until("not recorded", || !pc.system.is(|s| &s.recording)).await;
    let gone =
        async { while pc.requests.recv().await != Some(FrontendRequest::MediaReady(None)) {} };
    timeout(Duration::from_secs(5), gone).await.expect("gone");
    until("quiet", || mac.system.loudness() < 0.001).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_problem_is_told_until_it_is_solved() {
    let (mut pc, mac) = pair().await;
    pc.system.0.broken.store(true, Relaxed);
    let (pc_is, mac_is) = (pc.fingerprint.clone(), mac.fingerprint.clone());
    mac.switch(None, Some(&pc_is));
    pc.switch(Some(&mac_is), None);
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
    until("a tone", || mac.system.loudness() > 0.15).await;
}
