//! Two helpers that play each other's sound, over real connections on this computer. The sound
//! devices, the service and the app are played by the tests: nothing is recorded or heard.

use std::{
    f32::consts::PI,
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use camera_stream::{Encoded, Picture, Size};
use lan_mouse_ipc::{FrontendEvent, FrontendRequest, HelperPeer};
use peer_link::Identity;
use perry_tray::control::{
    Access, CameraLink, CameraSettings, CamerasHere, FromMedia, Offer, Output, Place, SoundLink,
    SoundSettings, ToMedia, VirtualCamera, VirtualMicrophone,
};
use sound_stream::RATE;
use tokio::{
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    time::{sleep, timeout},
};

use super::{
    Event, Events,
    engine::{Engine, Options},
    film::{Audience, Encode, Encoders},
    system::{Fill, Heard, Running, Show, System, Trouble, Watch, WatchCameras, Watched, run},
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
    /// the microphone is on
    listening: AtomicBool,
    /// a program listens to the virtual microphone, and gets this
    program: AtomicBool,
    speaking: AtomicBool,
    spoken: Mutex<Vec<f32>>,
    locked: AtomicBool,
    asked: AtomicBool,
    /// one began before the one before it had ended
    crowded: AtomicBool,
    /// the camera is on
    filming: AtomicBool,
    /// it is installed, there, and what a program wants of it
    virtual_camera: AtomicBool,
    shown: AtomicBool,
    viewing: Mutex<Option<Size>>,
    pictures: Mutex<Vec<Picture>>,
    /// it needs a whole picture
    lost: AtomicBool,
    /// it was unplugged
    no_camera: AtomicBool,
}

/// sets it as long as this is there
struct Set(Arc<Fake>, fn(&Fake) -> &AtomicBool);

impl Set {
    fn new(fake: &Arc<Fake>, which: fn(&Fake) -> &AtomicBool) -> Self {
        if which(fake).swap(true, Relaxed) {
            fake.crowded.store(true, Relaxed);
            panic!("only one at a time");
        }
        Self(fake.clone(), which)
    }
}

impl Drop for Set {
    fn drop(&mut self) {
        (self.1)(&self.0).store(false, Relaxed);
    }
}

impl System for FakeSystem {
    fn record(&self, heard: Heard, quiet: Arc<AtomicBool>, trouble: Trouble) -> Running {
        self.tone(1., heard, quiet, trouble, |fake| &fake.recording)
    }

    fn play(&self, fill: Fill, trouble: Trouble) -> Running {
        self.output(fill, trouble, |fake| &fake.playing, |fake| &fake.played)
    }

    fn quiet_is_for_all(&self) -> bool {
        self.0.quiet_is_for_all.load(Relaxed)
    }

    /// half as loud, to tell them apart
    fn listen(&self, heard: Heard, trouble: Trouble) -> Running {
        self.tone(0.5, heard, Arc::default(), trouble, |fake| &fake.listening)
    }

    fn ask_to_listen(&self) {
        self.0.asked.store(true, Relaxed);
    }

    fn speak(&self, fill: Fill, trouble: Trouble) -> Running {
        self.output(fill, trouble, |fake| &fake.speaking, |fake| &fake.spoken)
    }

    fn watch(&self, report: Watch) -> Running {
        let fake = self.0.clone();
        run("watching", Box::new(|_| {}), move |control| {
            let mut last = None;
            loop {
                let watched = Watched {
                    microphone: Some(VirtualMicrophone::Cable),
                    used: fake.program.load(Relaxed),
                };
                if last.replace(watched) != Some(watched) {
                    report(watched);
                }
                if control.stopped_within(TEN) {
                    return Ok(());
                }
            }
        })
    }

    fn is_locked(&self) -> bool {
        self.0.locked.load(Relaxed)
    }

    fn film(&self, audience: Arc<Audience>, trouble: Trouble) -> Running {
        let fake = self.0.clone();
        run("filming", trouble, move |control| {
            let _set = Set::new(&fake, |fake| &fake.filming);
            let mut encoders = Encoders::<FakeEncoder>::new(audience.clone());
            control.works();
            while !control.stopped_within(TEN) {
                encoders.encode(&())?;
            }
            // a camera takes a while to end
            std::thread::sleep(TEN * 5);
            Ok(())
        })
    }

    fn ask_to_film(&self) {}

    fn watch_cameras(&self, report: WatchCameras) -> Running {
        let fake = self.0.clone();
        run("watching", Box::new(|_| {}), move |control| {
            let mut last = None;
            while !control.stopped_within(TEN) {
                let here = CamerasHere {
                    is_there: !fake.no_camera.load(Relaxed),
                    virtual_camera: match fake.virtual_camera.load(Relaxed) {
                        true => VirtualCamera::Perry,
                        false => VirtualCamera::Missing,
                    },
                };
                if last.replace(here) != Some(here) {
                    report(here);
                }
            }
            Ok(())
        })
    }

    fn show(&self, show: Show, trouble: Trouble) -> Running {
        let fake = self.0.clone();
        run("showing", trouble, move |control| {
            let _set = Set::new(&fake, |fake| &fake.shown);
            control.works();
            let mut last = None;
            while !control.stopped_within(Duration::from_millis(1)) {
                let viewing = *fake.viewing.lock().unwrap();
                if std::mem::replace(&mut last, viewing) != viewing {
                    (show.viewed)(viewing);
                }
                if fake.lost.swap(false, Relaxed) {
                    show.broken.store(true, Relaxed);
                }
                fake.pictures
                    .lock()
                    .unwrap()
                    .extend(show.pictures.try_iter());
            }
            Ok(())
        })
    }
}

struct FakeEncoder(Box<dyn Fn(Encoded) + Send + Sync>);

impl Encode for FakeEncoder {
    type Picture = ();

    fn start(_: Size, _: u32, done: super::film::Done) -> Result<Self, String> {
        Ok(Self(done))
    }

    fn set_rate(&mut self, _: u32) -> Result<(), String> {
        Ok(())
    }

    fn encode(&mut self, (): &(), whole: bool) -> Result<(), String> {
        let bytes = vec![7; 20_000];
        (self.0)(Encoded { bytes, whole });
        Ok(())
    }
}

impl FakeSystem {
    /// a tone of 480 Hz
    fn tone(
        &self,
        volume: f32,
        mut heard: Heard,
        quiet: Arc<AtomicBool>,
        trouble: Trouble,
        which: fn(&Fake) -> &AtomicBool,
    ) -> Running {
        let fake = self.0.clone();
        run("recording", trouble, move |control| {
            if fake.broken.load(Relaxed) {
                return Err("no device".to_owned());
            }
            let _set = Set::new(&fake, which);
            control.works();
            let tone: Vec<_> = (0..BLOCK)
                .map(|i| {
                    [((i as f32 * 480. * 2. * PI / RATE as f32).sin() * 8192. * volume) as i16; 2]
                })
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
            // and so does a microphone
            std::thread::sleep(TEN * 5);
            Ok(())
        })
    }

    fn output(
        &self,
        mut fill: Fill,
        trouble: Trouble,
        which: fn(&Fake) -> &AtomicBool,
        into: fn(&Fake) -> &Mutex<Vec<f32>>,
    ) -> Running {
        let fake = self.0.clone();
        run("playing", trouble, move |control| {
            let _set = Set::new(&fake, which);
            control.works();
            let start = Instant::now();
            for block in 1.. {
                if control.stopped_within((TEN * block).saturating_sub(start.elapsed())) {
                    break;
                }
                let mut out = [[0.; 2]; BLOCK];
                fill(&mut out);
                into(&fake).lock().unwrap().extend(out.map(|f| f[0]));
            }
            // it ends with silence
            into(&fake).lock().unwrap().extend([0.; 4800]);
            Ok(())
        })
    }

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

    /// the program that listens hears the microphone of the other device
    fn speaks(&self) -> bool {
        (loudness(&self.0.spoken) - 0.0885).abs() < 0.005
    }

    fn loudness(&self) -> f32 {
        loudness(&self.0.played)
    }
}

/// how loud the last 100 ms were, where a full tone is 0.177
fn loudness(played: &Mutex<Vec<f32>>) -> f32 {
    let played = played.lock().unwrap();
    let last = &played[played.len().saturating_sub(4800)..];
    (last.iter().map(|s| s * s).sum::<f32>() / 4800.).sqrt()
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
    cameras: Vec<CameraLink>,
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
            cameras: Vec::new(),
            system,
            port: 0,
        }
    }

    /// the service is there, and allows the other device
    async fn connect(&mut self, others: &[&str]) {
        let (sender, requests) = unbounded_channel();
        self.requests = requests;
        self.events.send(Event::Service(service::Event::Connected {
            session: 1,
            requests: Box::new(move |request| sender.send(request).is_ok()),
        }));
        self.allow(others);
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

    fn sees(&self, others: &[&Device]) {
        let peers = others.iter().map(|other| HelperPeer {
            fingerprint: other.fingerprint.clone(),
            addr: [127, 0, 0, 1].into(),
            port: other.port,
            name: "it".to_owned(),
        });
        self.service(FrontendEvent::MediaPeers(peers.collect()));
    }

    fn play_on(&self, output: Output) {
        let settings = SoundSettings {
            shared: true,
            output,
            ..Default::default()
        };
        self.events.send(Event::App(ToMedia::Sound(settings)));
    }

    fn offer_microphone(&self, to: Option<&Device>) {
        let settings = SoundSettings {
            shared: true,
            microphone: only(to),
            ..Default::default()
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
                self.hear().await;
            }
        };
        timeout(Duration::from_secs(15), waiting).await.expect(what);
    }

    /// likewise, for cameras
    async fn camera(&mut self, what: &str, is_so: impl Fn(Option<&CameraLink>) -> bool) {
        let waiting = async {
            while !is_so(self.cameras.first()) {
                self.hear().await;
            }
        };
        timeout(Duration::from_secs(15), waiting).await.expect(what);
    }

    /// what the app is told next
    async fn hear(&mut self) {
        match self.app.recv().await.expect("runs") {
            FromMedia::Sound(links) => self.links = links,
            FromMedia::Problem(problem) => self.problem = problem,
            FromMedia::Chosen(output) => self.chosen = Some(output),
            FromMedia::VirtualMicrophone(_) | FromMedia::CamerasHere(_) => {}
            FromMedia::Cameras(cameras) => self.cameras = cameras,
            FromMedia::CameraProblem(problem) => assert_eq!(problem, None),
        }
    }

    fn offer_camera(&self, to: Option<&Device>) {
        self.cameras(CameraSettings {
            shared: Some(true),
            offered_to: only(to),
            ..Default::default()
        });
    }

    fn cameras(&self, settings: CameraSettings) {
        self.events.send(Event::App(ToMedia::Camera(settings)));
    }

    /// a program chooses the virtual camera
    fn view(&self, size: Option<Size>) {
        *self.system.0.viewing.lock().unwrap() = size;
    }

    fn pictures(&self) -> Vec<Picture> {
        std::mem::take(&mut *self.system.0.pictures.lock().unwrap())
    }
}

fn only(device: Option<&Device>) -> Access {
    device.map(|device| device.fingerprint.clone()).into()
}

async fn pair() -> (Device, Device) {
    let (mut pc, mut mac) = (Device::start(), Device::start());
    let (pc_is, mac_is) = (pc.fingerprint.clone(), mac.fingerprint.clone());
    pc.connect(&[&mac_is]).await;
    mac.connect(&[&pc_is]).await;
    // the app says this first
    pc.play_on(Output::Here);
    mac.play_on(Output::Here);
    // like the PC, whose firewall lets nobody in
    pc.sees(&[&mac]);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_microphone_is_on_only_while_a_program_of_the_chosen_device_listens() {
    let (mut pc, mut mac) = pair().await;
    let is_on = |device: &Device| device.system.is(|s| &s.listening);
    let program = |listens| mac.system.0.program.store(listens, Relaxed);
    let pause = || sleep(Duration::from_millis(300));
    // nobody has offered it
    program(true);
    pause().await;
    assert!(!is_on(&pc) && !pc.system.is(|s| &s.asked));
    program(false);

    pc.offer_microphone(Some(&mac));
    mac.link("offered", |link| link.unwrap().microphone == Offer::Offered)
        .await;
    assert!(pc.system.is(|s| &s.asked), "while somebody is there");
    pc.link("known", |link| {
        link.unwrap().virtual_microphone == Some(VirtualMicrophone::Cable)
    })
    .await;
    pause().await;
    assert!(!is_on(&pc), "nobody listens");

    let program = |listens| mac.system.0.program.store(listens, Relaxed);
    program(true);
    until("the voice", || is_on(&pc) && mac.system.speaks()).await;
    pc.link("told", |link| link.unwrap().listens).await;
    assert!(
        !mac.system.is(|s| &s.playing),
        "not to be heard in the room"
    );
    assert!(!is_on(&mac), "only the other one");
    program(false);
    until("off", || !is_on(&pc)).await;
    pc.link("told", |link| !link.unwrap().listens).await;

    // sound and microphone at once
    program(true);
    mac.play_on(pc.only());
    until("both", || pc.system.plays() && mac.system.speaks()).await;

    // taken back
    pc.offer_microphone(None);
    until("off", || !is_on(&pc)).await;
    mac.link("taken back", |link| {
        link.unwrap().microphone == Offer::Private
    })
    .await;
    pc.offer_microphone(Some(&mac));
    until("on again", || is_on(&pc)).await;

    // the approval as well
    pc.allow(&[]);
    until("off", || !is_on(&pc)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_computer_does_not_listen_and_does_not_begin_again_by_itself() {
    let (pc, mut mac) = pair().await;
    let is_on = || pc.system.is(|s| &s.listening);
    let lock = |locked| pc.system.0.locked.store(locked, Relaxed);
    let mac_system = mac.system.clone();
    let program = |listens| mac_system.0.program.store(listens, Relaxed);
    let pause = || sleep(Duration::from_millis(700));
    pc.offer_microphone(Some(&mac));
    program(true);
    until("on", is_on).await;
    lock(true);
    until("off", || !is_on()).await;
    mac.link("told", |link| link.unwrap().microphone == Offer::Locked)
        .await;
    lock(false);
    pause().await;
    assert!(!is_on(), "not by itself");

    // a program begins anew, but too early
    lock(true);
    program(false);
    mac.link("told", |link| link.unwrap().microphone == Offer::Offered)
        .await;
    program(true);
    mac.link("told", |link| link.unwrap().microphone == Offer::Locked)
        .await;
    assert!(!is_on());
    lock(false);
    program(false);
    pause().await;
    program(true);
    until("on", is_on).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_microphone_is_not_used_where_it_is_unwanted_until_it_is_wanted_again() {
    let (mut pc, mut mac) = pair().await;
    let listening = pc.system.clone();
    let is_on = || listening.is(|s| &s.listening);
    let device = pc.fingerprint.clone();
    mac.system.0.program.store(true, Relaxed);
    let everyone = SoundSettings {
        shared: true,
        microphone: Access::Everyone,
        ..Default::default()
    };
    let mut settings = SoundSettings {
        shared: true,
        ..Default::default()
    };
    // it can be taken back however it is offered
    for offer in [only(Some(&mac)), Access::Everyone] {
        let sound = SoundSettings {
            microphone: offer,
            ..everyone.clone()
        };
        pc.events.send(Event::App(ToMedia::Sound(sound)));
        until("on", is_on).await;
        settings.stop_microphone_of(device.clone());
        mac.events
            .send(Event::App(ToMedia::Sound(settings.clone())));
        until("off", || !is_on()).await;
        // so that it can be used again
        mac.link("still offered", |link| {
            let link = link.unwrap();
            link.microphone == Offer::Offered && !link.is_chosen
        })
        .await;
        pc.link("not used", |link| !link.unwrap().listens).await;
        sleep(Duration::from_millis(200)).await;
        assert!(!is_on());
        settings.use_microphone_of(device.clone());
        mac.events
            .send(Event::App(ToMedia::Sound(settings.clone())));
        until("on again", is_on).await;
    }
}

/// The Mac has the camera, and neither shares sound.
async fn with_camera() -> (Device, Device) {
    let (mut pc, mut mac) = pair().await;
    pc.system.0.virtual_camera.store(true, Relaxed);
    for device in [&pc, &mac] {
        let sound = ToMedia::Sound(SoundSettings::default());
        device.events.send(Event::App(sound));
        device.offer_camera(None);
    }
    pc.link("no sound", |link| link.is_none()).await;
    mac.link("no sound", |link| link.is_none()).await;
    mac.camera("known", |link| {
        link.is_some_and(|link| link.virtual_camera == VirtualCamera::Perry)
    })
    .await;
    assert!(!pc.system.is(|s| &s.shown), "nobody offers one");
    mac.offer_camera(Some(&pc));
    until("there", || pc.system.is(|s| &s.shown)).await;
    pc.camera("offered", |link| {
        link.is_some_and(|link| link.camera == Offer::Offered)
    })
    .await;
    (pc, mac)
}

/// each can be shown after the one before
fn follow(pictures: &[Picture]) -> bool {
    let pairs = pictures.windows(2);
    let follows = |two: &[Picture]| {
        two[1].number == two[0].number + 1 || two[1].encoded.whole && two[1].number > two[0].number
    };
    pictures[0].encoded.whole && pairs.into_iter().all(follows)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_camera_is_on_only_while_a_program_of_the_chosen_device_uses_it() {
    let (mut pc, mut mac) = with_camera().await;
    let filming = mac.system.clone();
    let is_on = || filming.is(|s| &s.filming);
    sleep(Duration::from_millis(100)).await;
    assert!(!is_on(), "nobody uses it");

    pc.view(Some(Size::ALL[0]));
    until("on", is_on).await;
    mac.camera("told", |link| link.unwrap().films).await;
    pc.camera("told", |link| link.unwrap().camera == Offer::InUse)
        .await;
    sleep(Duration::from_millis(500)).await;
    let pictures = pc.pictures();
    assert!(pictures.len() > 20, "{}", pictures.len());
    assert!(follow(&pictures));
    assert!(
        pictures
            .iter()
            .all(|p| p.size == Size::ALL[0] && p.encoded.bytes.len() == 20_000)
    );
    let whole = pictures.iter().filter(|p| p.encoded.whole).count();
    assert!(whole <= 3, "only when it is needed: {whole}");

    // one could not be shown
    pc.system.0.lost.store(true, Relaxed);
    sleep(Duration::from_millis(300)).await;
    let pictures = pc.pictures();
    assert!(pictures.iter().any(|p| p.encoded.whole));

    // the program wants another size
    pc.view(Some(Size::ALL[1]));
    let system = pc.system.clone();
    until("larger", || {
        let pictures = system.0.pictures.lock().unwrap();
        pictures
            .iter()
            .any(|p| p.size == Size::ALL[1] && p.encoded.whole)
    })
    .await;
    assert!(is_on());

    pc.view(None);
    until("off", || !is_on()).await;
    mac.camera("told", |link| !link.unwrap().films).await;
    sleep(Duration::from_millis(100)).await;
    pc.pictures();
    pc.view(Some(Size::ALL[0]));
    until("on again", is_on).await;
    sleep(Duration::from_millis(300)).await;
    assert!(follow(&pc.pictures()));

    // taken back
    mac.offer_camera(None);
    until("off", || !is_on()).await;
    until("gone", || !pc.system.is(|s| &s.shown)).await;
    mac.offer_camera(Some(&pc));
    until("on again", is_on).await;

    // the approval as well, but a program does not lose the virtual camera at once
    mac.allow(&[]);
    until("off", || !is_on()).await;
    pc.camera("told", |link| link.is_none()).await;
    assert!(pc.system.is(|s| &s.shown));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_computer_does_not_film_and_an_unwanted_camera_is_off() {
    let (mut pc, mac) = with_camera().await;
    let filming = mac.system.clone();
    let is_on = || filming.is(|s| &s.filming);
    pc.view(Some(Size::ALL[0]));
    until("on", is_on).await;
    filming.0.locked.store(true, Relaxed);
    until("off", || !is_on()).await;
    pc.camera("told", |link| link.unwrap().camera == Offer::Locked)
        .await;
    filming.0.locked.store(false, Relaxed);
    sleep(Duration::from_millis(700)).await;
    assert!(!is_on(), "not by itself");
    assert!(pc.system.is(|s| &s.shown));
    pc.view(None);
    pc.camera("told", |link| link.unwrap().camera == Offer::Offered)
        .await;
    pc.view(Some(Size::ALL[0]));
    until("on", is_on).await;

    let mut settings = CameraSettings {
        shared: Some(true),
        ..Default::default()
    };
    settings.stop_camera_of(mac.fingerprint.clone());
    pc.cameras(settings.clone());
    until("off", || !is_on()).await;
    // at once, and not only after a while
    until("gone", || !pc.system.is(|s| &s.shown)).await;
    pc.camera("still offered", |link| {
        let link = link.unwrap();
        link.camera == Offer::Offered && !link.is_chosen
    })
    .await;
    settings.use_camera_of(mac.fingerprint.clone());
    pc.cameras(settings);
    until("on again", is_on).await;
}

/// The other device was gone while this one was locked, or since then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_is_remembered_when_the_connection_is_lost() {
    let pause = || sleep(Duration::from_millis(700));
    for lock_first in [true, false] {
        let (mut pc, mac) = with_camera().await;
        let sound = SoundSettings {
            shared: true,
            microphone: only(Some(&pc)),
            ..Default::default()
        };
        mac.events.send(Event::App(ToMedia::Sound(sound)));
        let shared = SoundSettings {
            shared: true,
            ..Default::default()
        };
        pc.events.send(Event::App(ToMedia::Sound(shared)));
        let is_on = |which: fn(&Fake) -> &AtomicBool| mac.system.is(which);
        pc.view(Some(Size::ALL[0]));
        pc.system.0.program.store(true, Relaxed);
        until("the camera is on", || is_on(|s| &s.filming)).await;
        until("the microphone is on", || is_on(|s| &s.listening)).await;

        let lock = |locked| mac.system.0.locked.store(locked, Relaxed);
        if lock_first {
            lock(true);
            pause().await;
        }
        mac.allow(&[]);
        until("off", || !is_on(|s| &s.filming)).await;
        until("off", || !is_on(|s| &s.listening)).await;
        pc.camera("gone", |link| link.is_none()).await;
        if !lock_first {
            lock(true);
            pause().await;
        }
        lock(false);
        mac.allow(&[&pc.fingerprint]);
        pc.camera("locked", |link| {
            link.is_some_and(|link| link.camera == Offer::Locked)
        })
        .await;
        pause().await;
        assert!(!is_on(|s| &s.filming), "not by itself");
        assert!(!is_on(|s| &s.listening), "not by itself");

        pc.view(None);
        pc.system.0.program.store(false, Relaxed);
        pc.camera("free", |link| link.unwrap().camera == Offer::Offered)
            .await;
        pc.link("free", |link| link.unwrap().microphone == Offer::Offered)
            .await;
        pc.view(Some(Size::ALL[0]));
        pc.system.0.program.store(true, Relaxed);
        until("the camera is on", || is_on(|s| &s.filming)).await;
        until("the microphone is on", || is_on(|s| &s.listening)).await;
    }
}

/// However often the other device changes its mind, one after the other is started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn there_is_one_of_each_at_a_time() {
    let (pc, mac) = with_camera().await;
    for (device, other) in [(&pc, &mac), (&mac, &pc)] {
        let sound = SoundSettings {
            shared: true,
            microphone: only(Some(other)),
            ..Default::default()
        };
        device.events.send(Event::App(ToMedia::Sound(sound)));
    }
    let is_on = |which: fn(&Fake) -> &AtomicBool| mac.system.is(which);
    for i in 0..=40 {
        let wanted = i % 2 == 0;
        pc.view(wanted.then_some(Size::ALL[0]));
        pc.system.0.program.store(wanted, Relaxed);
        let place = if wanted { Place::Here } else { Place::Itself };
        pc.choose(&mac, place);
        sleep(Duration::from_millis(20)).await;
    }
    until("the camera is on", || is_on(|s| &s.filming)).await;
    until("the microphone is on", || is_on(|s| &s.listening)).await;
    until("the sound is recorded", || is_on(|s| &s.recording)).await;
    assert!(!is_on(|s| &s.crowded));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_virtual_camera_nothing_is_filmed() {
    let (pc, mac) = with_camera().await;
    pc.view(Some(Size::ALL[0]));
    until("on", || mac.system.is(|s| &s.filming)).await;
    pc.system.0.virtual_camera.store(false, Relaxed);
    until("gone", || !pc.system.is(|s| &s.shown)).await;
    until("off", || !mac.system.is(|s| &s.filming)).await;
}

/// a third device, and what the programs of two others get of its camera and microphone
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn several_devices_use_the_camera_and_the_microphone_of_one() {
    let mut devices = [Device::start(), Device::start(), Device::start()];
    let all: Vec<_> = devices.iter().map(|d| d.fingerprint.clone()).collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    for device in &mut devices {
        device.system.0.virtual_camera.store(true, Relaxed);
        device.connect(&all).await;
        device.play_on(Output::Here);
        device.offer_camera(None);
    }
    let [one, two, three] = &devices;
    one.sees(&[two, three]);
    two.sees(&[three]);
    for device in [two, three] {
        device.view(Some(Size::ALL[0]));
        device.system.0.program.store(true, Relaxed);
    }
    three.view(Some(Size::ALL[1]));
    let everyone = SoundSettings {
        shared: true,
        microphone: Access::Everyone,
        ..Default::default()
    };
    one.events.send(Event::App(ToMedia::Sound(everyone)));
    let everyone = CameraSettings {
        shared: Some(true),
        offered_to: Access::Everyone,
        ..Default::default()
    };
    one.cameras(everyone.clone());
    let gets = async |device: &Device, size: Size| {
        let mut pictures = device.pictures();
        until("pictures", || {
            pictures.extend(device.pictures());
            // it may have begun long ago
            let first = pictures.iter().position(|p| p.encoded.whole);
            pictures.drain(..first.unwrap_or(pictures.len()));
            pictures.len() > 10
        })
        .await;
        assert!(pictures.iter().all(|p| p.size == size));
        assert!(follow(&pictures));
    };
    until("both hear it", || {
        two.system.speaks() && three.system.speaks()
    })
    .await;
    gets(two, Size::ALL[0]).await;
    gets(three, Size::ALL[1]).await;

    // one of them does not want it any more
    let device = one.fingerprint.clone();
    let mut camera = CameraSettings {
        shared: Some(true),
        ..Default::default()
    };
    camera.stop_camera_of(device.clone());
    three.cameras(camera.clone());
    let mut sound = SoundSettings {
        shared: true,
        ..Default::default()
    };
    sound.stop_microphone_of(device.clone());
    three.events.send(Event::App(ToMedia::Sound(sound)));
    until("not shown", || !three.system.is(|s| &s.shown)).await;
    until("not heard", || !three.system.is(|s| &s.speaking)).await;
    sleep(Duration::from_millis(300)).await;
    assert!(one.system.is(|s| &s.filming) && two.system.speaks());

    // and another one is chosen there
    two.offer_camera(Some(three));
    until("shown", || three.system.is(|s| &s.shown)).await;
    until("on", || two.system.is(|s| &s.filming)).await;
    // everyone may use it again
    one.cameras(CameraSettings {
        offered_to: Access::NoOne,
        ..everyone.clone()
    });
    one.cameras(everyone);
    sleep(Duration::from_millis(200)).await;
    assert!(two.system.is(|s| &s.filming), "it stays the same");
    camera.use_camera_of(device);
    three.cameras(camera);
    until("off", || !two.system.is(|s| &s.filming)).await;
    until("on", || one.system.is(|s| &s.filming)).await;
    // those of the other camera, whose numbers are its own
    three.pictures();
    three.system.0.lost.store(true, Relaxed);
    gets(three, Size::ALL[1]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_camera_can_be_unplugged() {
    let (mut pc, mac) = with_camera().await;
    pc.view(Some(Size::ALL[0]));
    until("on", || mac.system.is(|s| &s.filming)).await;
    mac.system.0.no_camera.store(true, Relaxed);
    pc.camera("told", |link| link.unwrap().camera == Offer::Nothing)
        .await;
    until("off", || !mac.system.is(|s| &s.filming)).await;
    mac.system.0.no_camera.store(false, Relaxed);
    until("on again", || mac.system.is(|s| &s.filming)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_camera_is_not_used_after_sharing_is_turned_off() {
    for on_the_pc in [true, false] {
        let (pc, mac) = with_camera().await;
        pc.view(Some(Size::ALL[0]));
        let is_on = || mac.system.is(|s| &s.filming);
        until("on", is_on).await;
        let off = CameraSettings {
            shared: Some(false),
            offered_to: only(Some(&pc)),
            ..Default::default()
        };
        let device = if on_the_pc { &pc } else { &mac };
        device.cameras(off);
        until("off", || !is_on()).await;
        until("gone", || !pc.system.is(|s| &s.shown)).await;
    }
}
