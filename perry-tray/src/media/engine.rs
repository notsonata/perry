//! Knows where the sound of this computer is to be played and who may use its microphone and its
//! camera, and has them recorded, played and shown accordingly.
//!
//! # Between two helpers
//!
//! A helper runs where sound or cameras are shared. Whoever says where its sound is played may be
//! sent sound, and plays it. Each side opens one stream in one direction, and says there where its own sound
//! is played, so that the other can show it, and what it wants the other to do:
//!
//! ```text
//! version u8 = 2, then any number of u8:
//!     0x00 to 0x03    my sound is played here, on yours, everywhere, on a third device
//!     0x04            I do not share sound
//!     0x10 to 0x12    play your sound there, here, everywhere
//!     0x20            my microphone is not for you
//!     0x21            you may use it: it is on while you say 0x31
//!     0x22            likewise, but it stays off until you have said 0x30, as I was locked
//!     0x30, 0x31      no program here listens to your microphone, or one does
//!     0x40            I do not want your microphone any more
//!     0x50 to 0x54    programs here can choose no virtual microphone, BlackHole, that of
//!                     Steam, VB-CABLE, Perry's own
//!     0x60 to 0x62    like 0x20 to 0x22, for my camera, which is on while you say 0x71 or 0x72
//!     0x63            I have no camera
//!     0x70            no program here uses your camera
//!     0x71, 0x72      one does, in 1280 x 720 or 1920 x 1080
//!     0x73            send a picture that can be shown without the ones before
//!     0x80            I do not want your camera any more
//!     0x90 to 0x93    there is no virtual camera for my system or I do not share cameras, it is
//!                     not installed, Perry's own is, or that of OBS
//! ```
//!
//! What is not known is skipped, so more can be added.
//!
//! Both kinds of sound are sent as datagrams (see the crate `sound-stream`), and each picture of
//! the camera in a stream of its own (see `camera-stream`).

mod camera;

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use camera_stream::Size;
use lan_mouse_ipc::{FrontendEvent, FrontendRequest, HelperPeer};
use peer_link::{Config, Connection, Fingerprint, Identity, Traffic};
use perry_tray::{
    backoff::Backoff,
    control::{
        Access, CameraLink, CamerasHere, FromMedia, Offer, Output, Place, SoundLink, SoundSettings,
        ToMedia, VirtualMicrophone,
    },
};
use sound_stream::Source;
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    task::JoinHandle,
    time::{sleep, timeout},
};

use super::{
    Event as Any, Events,
    incoming::{self, Incoming},
    outgoing::Outgoing,
    pictures,
    system::{Ending, Running, System, Trouble, Watched},
};
use crate::{
    helper::{
        Connector, Tell,
        service::{self, Requests},
    },
    ipc,
};

const VERSION: u8 = 2;
/// instead of where its sound is played
const SILENT: u8 = 0x04;
/// set in what the other one is asked to do
const ASKED: u8 = 0x10;
/// the microphone of the one who says it is not for the other one, is, or is off since a lock
const PRIVATE: u8 = 0x20;
const OFFERED: u8 = 0x21;
const LOCKED: u8 = 0x22;
/// whether a program listens to the microphone of the other one
const IDLE: u8 = 0x30;
const LISTENS: u8 = 0x31;
const UNWANTED: u8 = 0x40;
/// which virtual microphone there is
const NONE: u8 = 0x50;
const VIRTUAL: [(u8, VirtualMicrophone); 5] = [
    (0x54, VirtualMicrophone::Perry),
    (0x55, VirtualMicrophone::PerryOnWindows),
    (0x51, VirtualMicrophone::BlackHole),
    (0x52, VirtualMicrophone::Steam),
    (0x53, VirtualMicrophone::Cable),
];

/// the pauses before the certificate is read again
const PAUSE: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(30));
/// how long the connections get to end in order
const FAREWELL: Duration = Duration::from_millis(300);
/// how long the recording gets to end, which may have turned off the speakers
const RESTORE: Duration = Duration::from_millis(300);
/// how often to look whether something is to be heard, for the window
const LOOK: Duration = Duration::from_millis(500);

/// How long a virtual microphone or camera stays when the other device is gone, so that a
/// program that uses it does not lose it.
const STAY: Duration = Duration::from_secs(120);

/// after so many bytes that are said, there is a pause
const TOLD: (u32, Duration) = (100, Duration::from_millis(100));

/// what can be different in a test
pub struct Options {
    pub certificate: Box<dyn Fn() -> io::Result<Identity> + Send>,
    pub listen: SocketAddr,
    /// whether others are told where it listens
    pub announce: bool,
    pub connect: Box<dyn Fn(Events) -> io::Result<ipc::Reconnect> + Send>,
}

pub enum Event {
    /// opened by either side
    Connected(Connection),
    /// what the other helper says
    Told {
        id: usize,
        byte: u8,
    },
    Lost {
        id: usize,
    },
    Trouble(Part, Option<String>),
    /// the virtual microphone of this computer
    Watched(Watched),
    CamerasHere(CamerasHere),
    /// what a program here wants of the virtual camera, of which this is the number
    Viewed(u64, Option<Size>),
    /// the connections could not be set up; try again
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Connections,
    Recording,
    Playing,
    Microphone,
    VirtualMicrophone,
    Camera,
    VirtualCamera,
}

impl Part {
    fn is_camera(self) -> bool {
        matches!(self, Self::Camera | Self::VirtualCamera)
    }
}

struct Link {
    connection: Connection,
    /// where the sound of that device is played; `None` until it has told, or if it does not
    /// share sound
    output: Option<Place>,
    /// what it says of its microphone; `None` until it has
    offer: Option<u8>,
    /// a program there listens to the microphone of this one
    listens: bool,
    virtual_microphone: Option<VirtualMicrophone>,
    /// what it was told last, for each kind
    told: HashMap<u8, u8>,
    tell: UnboundedSender<u8>,
    incoming: Arc<Incoming>,
    microphone: Arc<Incoming>,
    camera: camera::Other,
    tasks: [JoinHandle<()>; 2],
}

impl Link {
    /// if it was not told that already
    fn tell(&mut self, byte: u8) {
        if self.told.insert(byte >> 4, byte) != Some(byte) {
            let _ = self.tell.send(byte);
        }
    }
}

/// Who has the microphone or the camera of this computer, apart from what the user has chosen.
#[derive(Default)]
struct Given {
    /// This computer was locked. What was in use then stays off until the program there has ended,
    /// also when the other device was gone meanwhile.
    was_locked: bool,
    /// No program there has used it since then, or one has ended.
    since: HashSet<Fingerprint>,
    /// They do not want it, though everyone may use it.
    declined: HashSet<Fingerprint>,
}

impl Given {
    /// the user has chosen something else
    fn begin_anew(&mut self) {
        *self = Self::default();
    }

    fn is_locked_for(&self, device: Fingerprint) -> bool {
        self.was_locked && !self.since.contains(&device)
    }

    fn lock(&mut self, unused_by: HashSet<Fingerprint>) {
        self.was_locked = true;
        self.since = unused_by;
    }

    fn is_unused_by(&mut self, device: Fingerprint) {
        self.since.insert(device);
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.connection.close();
        // the other task ends with the connection, and lets the sound fade out
        self.tasks[0].abort();
    }
}

pub struct Engine {
    options: Options,
    system: Arc<dyn System>,
    app: Tell<FromMedia>,
    events: Events,

    reconnect: Option<ipc::Reconnect>,
    service: Option<(u64, Requests)>,
    /// as the service has told
    own: Option<String>,
    allowed: HashSet<Fingerprint>,
    peers: Vec<HelperPeer>,

    settings: SoundSettings,
    connector: Option<Connector>,
    backoff: Backoff,
    links: HashMap<Fingerprint, Link>,
    outgoing: Outgoing,
    recording: Option<Running>,
    /// The one before. It has to be over first, as others decide how often it begins.
    recorded: Option<Ending>,
    /// it is not to be heard here meanwhile
    quiet: Arc<AtomicBool>,

    /// what is sent of the microphone, and to whom
    speech: Outgoing,
    listening: Option<Running>,
    /// like `recorded`
    listened: Option<Ending>,
    microphone_access: Given,
    /// whose microphone the programs here get
    speaker: Option<Fingerprint>,
    /// as long as another device is there, and [`STAY`] longer
    watching: Option<Running>,
    watching_until: Option<Instant>,
    watched: Watched,
    /// it was told since
    is_watched: bool,

    cameras: camera::Cameras,

    problems: Vec<(Part, String)>,
    /// what the app was told last
    told: (Vec<SoundLink>, Option<String>),
    told_of_cameras: (Vec<CameraLink>, Option<String>),
}

impl Engine {
    pub fn new(
        options: Options,
        system: Arc<dyn System>,
        app: Tell<FromMedia>,
        events: Events,
    ) -> Self {
        Self {
            options,
            system,
            app,
            events,
            reconnect: None,
            service: None,
            own: None,
            allowed: HashSet::new(),
            peers: Vec::new(),
            settings: SoundSettings::default(),
            connector: None,
            backoff: Backoff::new(PAUSE.0, PAUSE.1),
            links: HashMap::new(),
            outgoing: Outgoing::new(Source::Sound),
            recording: None,
            recorded: None,
            quiet: Arc::default(),
            speech: Outgoing::new(Source::Microphone),
            listening: None,
            listened: None,
            microphone_access: Given::default(),
            speaker: None,
            watching: None,
            watching_until: None,
            watched: Watched::default(),
            is_watched: false,
            cameras: camera::Cameras::default(),
            problems: Vec::new(),
            told: Default::default(),
            told_of_cameras: Default::default(),
        }
    }

    /// until the app is gone
    pub async fn run(mut self, mut events: UnboundedReceiver<Any>) {
        (self.app)(FromMedia::Problem(None));
        (self.app)(FromMedia::CameraProblem(None));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    None | Some(Any::AppGone) => break,
                    Some(event) => self.handle(event),
                },
                () = sleep(LOOK), if self.has_to_look() => {}
            }
            self.look_at_lock();
            self.look_at_what_ended();
            self.tell_app();
        }
        self.listening = None;
        self.end_cameras();
        // which may take the virtual microphone away
        if let Some(watching) = self.watching.take() {
            watching.end(RESTORE);
        }
        if let Some(recording) = self.recording.take() {
            recording.end(RESTORE);
        }
        self.request(FrontendRequest::MediaReady(None));
        self.links.clear();
        if let Some(connector) = self.connector.take() {
            let _ = timeout(FAREWELL, connector.endpoint().close()).await;
        }
        // what was told to the service is written on another thread
        sleep(Duration::from_millis(20)).await;
    }

    fn handle(&mut self, event: Any) {
        match event {
            Any::App(ToMedia::Connect) => match &self.reconnect {
                Some(reconnect) => reconnect.soon(),
                None => match (self.options.connect)(self.events.clone()) {
                    Ok(reconnect) => self.reconnect = Some(reconnect),
                    Err(e) => {
                        self.set_problem(Part::Connections, Some(format!("It cannot work: {e}.")));
                    }
                },
            },
            Any::App(ToMedia::Sound(settings)) => {
                if settings.microphone != self.settings.microphone {
                    // while somebody is there to answer
                    if settings.shared && settings.microphone != Access::NoOne {
                        self.system.ask_to_listen();
                    }
                    self.microphone_access.begin_anew();
                }
                self.settings = settings;
                self.update();
            }
            Any::App(ToMedia::StopMicrophoneOf(device)) => {
                let device = device.parse().ok();
                if let Some(link) = device.and_then(|device| self.links.get(&device)) {
                    let _ = link.tell.send(UNWANTED);
                }
            }
            Any::App(ToMedia::Camera(settings)) => self.set_cameras(settings),
            Any::App(ToMedia::StopCameraOf(device)) => self.stop_camera_of(&device),
            Any::App(ToMedia::Choose { device, on }) => self.choose(&device, on),
            // see `run`
            Any::AppGone => {}
            Any::Service(event) => self.service(event),
            Any::Link(event) => self.link(event),
        }
    }

    // --- the app ---

    fn set_problem(&mut self, part: Part, problem: Option<String>) {
        self.problems.retain(|(p, _)| *p != part);
        self.problems.extend(problem.map(|problem| (part, problem)));
    }

    /// if there is anything new
    fn tell_app(&mut self) {
        let is_sounding = self.recording.is_some() && self.outgoing.is_sounding();
        let speaker = self.speaker;
        let links = self.links.iter().filter_map(|(device, link)| {
            let output = link.output?;
            let is_chosen = speaker == Some(*device);
            let is_used = is_chosen && self.watched.used;
            Some(SoundLink {
                output,
                is_chosen,
                heard_there: is_sounding && self.is_sent_to(*device, link),
                heard_here: self.is_played(link) && link.incoming.last.is_recent(),
                microphone: match link.offer {
                    Some(OFFERED) if is_used => Offer::InUse,
                    Some(OFFERED) => Offer::Offered,
                    Some(LOCKED) => Offer::Locked,
                    _ => Offer::Private,
                },
                listens: self.listening.is_some() && self.may_listen(*device, link),
                virtual_microphone: link.virtual_microphone,
                device: device.to_string(),
            })
        });
        let mut links: Vec<_> = links.collect();
        links.sort_by(|a, b| a.device.cmp(&b.device));
        let problem = |other: fn(Part) -> bool| {
            let first = self.problems.iter().find(|(part, _)| !other(*part));
            first.map(|(_, problem)| problem.clone())
        };
        let camera_problem = problem(|part| !part.is_camera() && part != Part::Connections);
        let problem = problem(Part::is_camera);
        let cameras = self.camera_links();
        if self.told_of_cameras.0 != cameras {
            (self.app)(FromMedia::Cameras(cameras.clone()));
        }
        if self.told_of_cameras.1 != camera_problem {
            (self.app)(FromMedia::CameraProblem(camera_problem.clone()));
        }
        self.told_of_cameras = (cameras, camera_problem);
        if self.told.0 != links {
            (self.app)(FromMedia::Sound(links.clone()));
        }
        if self.told.1 != problem {
            (self.app)(FromMedia::Problem(problem.clone()));
        }
        self.told = (links, problem);
    }

    // --- the service ---

    fn request(&mut self, request: FrontendRequest) {
        let Some((session, requests)) = &self.service else {
            return;
        };
        if !requests(request) {
            let session = *session;
            log::warn!("the service does not take requests");
            self.service_lost(session);
        }
    }

    fn service_lost(&mut self, session: u64) {
        if self.service.take_if(|(s, _)| *s == session).is_some() {
            if let Some(reconnect) = &self.reconnect {
                reconnect.session_over(session);
            }
            // Connections go on: what is allowed cannot change without the service.
        }
    }

    fn service(&mut self, event: service::Event) {
        match event {
            service::Event::Connected { session, requests } => {
                if let Some((old, _)) = self.service {
                    self.service_lost(old);
                }
                self.service = Some((session, requests));
                self.request(FrontendRequest::Sync);
                self.ready();
            }
            service::Event::Lost { session } => self.service_lost(session),
            service::Event::Said { session, event } => {
                if self.service.as_ref().is_some_and(|(s, _)| *s == session) {
                    self.service_event(*event);
                }
            }
        }
    }

    fn service_event(&mut self, event: FrontendEvent) {
        match event {
            FrontendEvent::AuthorizedUpdated(allowed) => {
                let allowed = allowed.keys().filter_map(|device| device.parse().ok());
                self.allowed = allowed.collect();
                if let Some(connector) = &self.connector {
                    connector.set_allowed(self.allowed.clone());
                }
            }
            FrontendEvent::PublicKeyFingerprint(own) => {
                self.own = Some(own);
                self.connect();
            }
            FrontendEvent::MediaPeers(peers) => {
                self.peers = peers;
                self.set_peers();
            }
            _ => {}
        }
    }

    /// tell the service, if it is
    fn ready(&mut self) {
        if let Some(connector) = &self.connector {
            let port = match self.options.announce {
                true => connector.port(),
                false => 0,
            };
            self.request(FrontendRequest::MediaReady(Some(port)));
        }
    }

    // --- the other devices ---

    fn set_peers(&mut self) {
        if let Some(connector) = &mut self.connector {
            for device in connector.set_peers(&self.peers) {
                self.links.remove(&device);
            }
            self.update();
        }
    }

    /// With the certificate that the service uses. Nothing is listened on before it has said
    /// which one that is.
    fn connect(&mut self) {
        let Some(own) = self.own.clone() else {
            return;
        };
        let is_own = |fingerprint: Fingerprint| own.parse().is_ok_and(|own| fingerprint == own);
        let connected = self.connector.as_ref().map(Connector::fingerprint);
        if connected.is_some_and(is_own) {
            return self.ready();
        }
        self.links.clear();
        self.connector = None;
        let identity = (self.options.certificate)().map_err(|e| e.to_string());
        let started = identity.and_then(|identity| {
            if !is_own(identity.fingerprint()) {
                return Err("it is not the one the service uses".to_owned());
            }
            let config = Config {
                listen: self.options.listen,
                identity,
                allowed: self.allowed.clone(),
                traffic: Traffic::Voice,
            };
            let events = self.events.clone();
            Connector::start(config, "sound", move |connection| {
                events.send(Any::Link(Event::Connected(connection)));
            })
            .map_err(|e| e.to_string())
        });
        match started {
            Ok(connector) => {
                self.connector = Some(connector);
                self.set_peers();
                self.backoff.reset();
                self.set_problem(Part::Connections, None);
                self.ready();
            }
            Err(e) => {
                log::error!("cannot connect to other devices with the certificate: {e}");
                let problem = format!("The certificate of this device cannot be used: {e}.");
                self.set_problem(Part::Connections, Some(problem));
                // nobody is connected any more
                self.update();
                // it may only just be written
                let (pause, events) = (self.backoff.next_delay(), self.events.clone());
                tokio::spawn(async move {
                    sleep(pause).await;
                    events.send(Any::Link(Event::Retry));
                });
            }
        }
    }

    fn link(&mut self, event: Event) {
        match event {
            Event::Connected(connection) => self.connected(connection),
            Event::Told { id, byte } => self.told_by(id, byte),
            Event::Lost { id } => {
                self.links.retain(|_, link| link.connection.id() != id);
                self.update();
            }
            Event::Trouble(part, problem) => self.set_problem(part, problem),
            Event::Watched(watched) => {
                if self.watched.microphone != watched.microphone {
                    (self.app)(FromMedia::VirtualMicrophone(watched.microphone));
                }
                self.watched = watched;
                self.is_watched = true;
                self.update();
            }
            Event::CamerasHere(here) => self.cameras_here(here),
            Event::Viewed(screen, size) => self.viewed(screen, size),
            Event::Retry => self.connect(),
        }
    }

    fn connected(&mut self, connection: Connection) {
        let (device, id) = (connection.fingerprint(), connection.id());
        // the one that was dialled may also be reported as accepted, and late
        let known = self.links.get(&device).map(|link| link.connection.id());
        if known == Some(id) || connection.is_closed() {
            return;
        }
        log::info!("sound and cameras can be shared with {}", device.short());
        let (tell, telling) = unbounded_channel();
        let incoming = Arc::<Incoming>::default();
        let microphone = Arc::<Incoming>::default();
        let both = [incoming.clone(), microphone.clone()];
        let playing = incoming::play(connection.clone(), both, self.system.clone(), {
            let events = self.events.clone();
            move |source| {
                let part = match source {
                    Source::Sound => Part::Playing,
                    Source::Microphone => Part::VirtualMicrophone,
                };
                trouble(events.clone(), part)
            }
        });
        let camera = camera::Other::default();
        let pictures = pictures::receive(connection.clone(), camera.route.clone(), {
            let tell = tell.clone();
            move || {
                let _ = tell.send(camera::WHOLE);
            }
        });
        let talking = talk(connection.clone(), telling, pictures, self.events.clone());
        let link = Link {
            tasks: [tokio::spawn(talking), tokio::spawn(playing)],
            connection,
            output: None,
            offer: None,
            listens: false,
            virtual_microphone: None,
            told: HashMap::new(),
            tell,
            incoming,
            microphone,
            camera,
        };
        self.links.insert(device, link);
        self.update();
    }

    fn told_by(&mut self, id: usize, byte: u8) {
        let link = (self.links.iter_mut()).find(|(_, link)| link.connection.id() == id);
        let Some((device, link)) = link else {
            return;
        };
        match byte {
            0 => link.output = Some(Place::Itself),
            1 => link.output = Some(Place::Here),
            2 => link.output = Some(Place::Everywhere),
            3 => link.output = Some(Place::Elsewhere),
            SILENT => link.output = None,
            asked if asked & !0x0F == ASKED => {
                let output = match asked & 0x0F {
                    0 => Output::Here,
                    1 => Output::Only(device.to_string()),
                    2 => Output::Everywhere,
                    _ => return,
                };
                if self.settings.shared {
                    log::info!("{} chose where the sound is played", device.short());
                    self.settings.output = output.clone();
                    // which keeps it
                    (self.app)(FromMedia::Chosen(output));
                }
            }
            PRIVATE | OFFERED | LOCKED => link.offer = Some(byte),
            IDLE => {
                link.listens = false;
                self.microphone_access.is_unused_by(*device);
            }
            LISTENS => link.listens = true,
            UNWANTED => {
                let device = *device;
                if self.is_offered(device) {
                    log::info!("{} does not want the microphone any more", device.short());
                    if self.settings.microphone == Access::Everyone {
                        self.microphone_access.declined.insert(device);
                    } else {
                        self.settings.microphone = Access::NoOne;
                        // which keeps it
                        (self.app)(FromMedia::MicrophoneStopped);
                    }
                }
            }
            NONE => link.virtual_microphone = None,
            _ => match VIRTUAL.iter().find(|(there, _)| *there == byte) {
                Some((_, microphone)) => link.virtual_microphone = Some(*microphone),
                None => match link.camera.told(byte) {
                    Some(told) => {
                        let device = *device;
                        self.told_about_camera(device, told);
                    }
                    // of a newer version
                    None => return,
                },
            },
        }
        self.look_at_lock();
        self.update();
    }

    /// ask another device to play its sound there
    fn choose(&self, device: &str, on: Place) {
        let link = device
            .parse()
            .ok()
            .and_then(|device| self.links.get(&device));
        let place = match on {
            Place::Itself => 0,
            Place::Here => 1,
            Place::Everywhere => 2,
            Place::Elsewhere => return,
        };
        if let Some(link) = link.filter(|_| self.settings.shared) {
            let _ = link.tell.send(ASKED | place);
        }
    }

    /// what the device is told about the sound of this one
    fn state(&self, device: Fingerprint) -> u8 {
        match &self.settings.output {
            _ if !self.settings.shared => SILENT,
            Output::Here => 0,
            Output::Only(only) if *only == device.to_string() => 1,
            Output::Everywhere => 2,
            Output::Only(_) => 3,
        }
    }

    fn is_sent_to(&self, device: Fingerprint, link: &Link) -> bool {
        link.output.is_some() && matches!(self.state(device), 1 | 2)
    }

    /// whether the sound of that device is played here
    fn is_played(&self, link: &Link) -> bool {
        self.settings.shared && matches!(link.output, Some(Place::Here | Place::Everywhere))
    }

    // --- microphones ---

    /// whether that device may have the microphone of this computer, and wants it
    fn may_listen(&self, device: Fingerprint, link: &Link) -> bool {
        self.is_offered(device) && link.listens && !self.microphone_access.is_locked_for(device)
    }

    fn is_offered(&self, device: Fingerprint) -> bool {
        self.settings.shared
            && self.settings.microphone.includes(&device.to_string())
            && !self.microphone_access.declined.contains(&device)
    }

    /// The device whose microphone the programs here get. There is one virtual microphone, so it
    /// is only one. If none was chosen, it stays the same.
    fn find_speaker(&self) -> Option<Fingerprint> {
        self.choose_one(&self.settings.microphone_of, self.speaker, |link| {
            !matches!(link.offer, None | Some(PRIVATE))
        })
        .filter(|_| self.settings.shared)
    }

    /// of those that offer something: the chosen one, the one it was, or any
    fn choose_one(
        &self,
        chosen: &Option<String>,
        now: Option<Fingerprint>,
        offers: impl Fn(&Link) -> bool,
    ) -> Option<Fingerprint> {
        let is_there = |device: &Fingerprint| self.links.get(device).is_some_and(&offers);
        let chosen = chosen.as_ref().and_then(|device| device.parse().ok());
        let first = || self.links.keys().copied().filter(is_there).min();
        (chosen.filter(is_there))
            .or_else(|| now.filter(is_there))
            .or_else(first)
    }

    /// Whether a lock changes anything: at first, and then if a device whose programs did not use
    /// it does so again, or is gone, so that it is not known what they do.
    fn could_use(&self, given: &Given, uses: impl Fn(&Link) -> bool) -> bool {
        let mut free = given.since.iter();
        !given.was_locked || free.any(|device| self.links.get(device).is_none_or(&uses))
    }

    /// the connected devices whose programs do not use it
    fn without(&self, uses: impl Fn(&Link) -> bool) -> HashSet<Fingerprint> {
        let idle = self.links.iter().filter(|(_, link)| !uses(link));
        idle.map(|(device, _)| *device).collect()
    }

    /// A microphone or camera that is on is turned off when the computer is locked, and none is turned
    /// on then.
    fn look_at_lock(&mut self) {
        let listens = |link: &Link| link.listens;
        let is_offered = self.is_microphone_offered();
        let microphone = is_offered && self.could_use(&self.microphone_access, listens);
        let camera = self.could_film();
        if (microphone || camera) && self.system.is_locked() {
            log::info!("the microphone and the camera stay off, as this computer is locked");
            if microphone {
                let unused = self.without(listens);
                self.microphone_access.lock(unused);
            }
            if camera {
                self.lock_camera();
            }
            self.update();
        }
    }

    fn is_microphone_offered(&self) -> bool {
        self.settings.shared && self.settings.microphone != Access::NoOne
    }

    /// whether something can change that nobody tells
    fn has_to_look(&self) -> bool {
        let has_to_end = self.recorded.is_some() || self.listened.is_some();
        !self.links.is_empty()
            || self.is_microphone_offered()
            || has_to_end
            || self.watching_until.is_some()
            || self.has_to_look_at_cameras()
    }

    /// whether what had to end before something else can begin is over
    fn look_at_what_ended(&mut self) {
        let recorded = is_over(&mut self.recorded);
        let listened = is_over(&mut self.listened);
        let is_late = (self.watching_until).is_some_and(|until| until <= Instant::now());
        if self.look_at_cameras() || recorded || listened || is_late {
            self.update();
        }
    }

    fn update_microphones(&mut self) {
        self.speaker = self.find_speaker();
        let speaker = self.speaker;
        let mut targets = Vec::new();
        let virtual_microphone = self.watched.microphone;
        let is_there = |(_, there): &&(u8, _)| virtual_microphone == Some(*there);
        let virtual_microphone = VIRTUAL
            .iter()
            .find(is_there)
            .map_or(NONE, |(byte, _)| *byte);
        let devices: Vec<_> = self.links.keys().copied().collect();
        for device in devices {
            let is_offered = self.is_offered(device);
            let is_locked = self.microphone_access.is_locked_for(device);
            let is_used = speaker == Some(device) && self.watched.used;
            let Some(link) = self.links.get_mut(&device) else {
                continue;
            };
            link.tell(match (is_offered, is_locked) {
                (false, _) => PRIVATE,
                (true, false) => OFFERED,
                (true, true) => LOCKED,
            });
            link.tell(virtual_microphone);
            // not before it is known: the other one takes it for a program that has ended
            if link.offer.is_some() && (self.is_watched || !self.settings.shared) {
                link.tell(if is_used { LISTENS } else { IDLE });
            }
            link.microphone.wanted.store(is_used, Relaxed);
            if is_offered && link.listens && !is_locked {
                targets.push(link.connection.clone());
            }
        }
        let listen = !targets.is_empty();
        self.speech.set_targets(targets);
        if listen && self.listening.is_none() && self.listened.is_none() {
            log::info!("the microphone is on, for another device");
            let trouble = trouble(self.events.clone(), Part::Microphone);
            let heard = Box::new(self.speech.sender());
            self.listening = Some(self.system.listen(heard, trouble));
        } else if !listen {
            if let Some(listening) = self.listening.take() {
                log::info!("the microphone is off");
                self.listened = Some(listening.stop());
                self.set_problem(Part::Microphone, None);
            }
        }
        if !self.watched.used {
            self.set_problem(Part::VirtualMicrophone, None);
        }
        let now = Instant::now();
        self.watching_until = match self.links.is_empty() && self.watching.is_some() {
            true => self.watching_until.or(Some(now + STAY)),
            false => None,
        };
        let is_late = self.watching_until.is_some_and(|until| until <= now);
        if is_late || !self.settings.shared {
            self.watching = None;
            self.watching_until = None;
            // what programs do meanwhile is not known
            self.watched.used = false;
            self.is_watched = false;
        } else if self.watching.is_none() && !self.links.is_empty() {
            let events = self.events.clone();
            self.watching = Some(self.system.watch(Box::new(move |watched| {
                events.send(Any::Link(Event::Watched(watched)));
            })));
        }
    }

    // --- both ---

    /// Something was chosen here or there, or the connections changed.
    fn update(&mut self) {
        self.update_microphones();
        self.update_cameras();
        let mut targets = Vec::new();
        let mut plays = false;
        for (device, link) in &self.links {
            let is_played = self.is_played(link);
            link.incoming.wanted.store(is_played, Relaxed);
            plays |= is_played;
            if self.is_sent_to(*device, link) {
                targets.push(link.connection.clone());
            }
        }
        let states: Vec<_> = self.links.keys().map(|d| (*d, self.state(*d))).collect();
        for (device, state) in states {
            if let Some(link) = self.links.get_mut(&device) {
                link.tell(state);
            }
        }
        let record = !targets.is_empty();
        // it is to be heard somewhere at any rate
        let only_there = record && matches!(self.settings.output, Output::Only(_));
        let quiet = only_there && !(plays && self.system.quiet_is_for_all());
        self.quiet.store(quiet, Relaxed);
        self.outgoing.set_targets(targets);
        if record && self.recording.is_none() && self.recorded.is_none() {
            log::info!("the sound of this computer is played on another device");
            let heard = Box::new(self.outgoing.sender());
            let trouble = trouble(self.events.clone(), Part::Recording);
            let recording = self.system.record(heard, self.quiet.clone(), trouble);
            self.recording = Some(recording);
        } else if !record {
            if let Some(recording) = self.recording.take() {
                log::info!("the sound of this computer is not played elsewhere any more");
                self.recorded = Some(recording.stop());
                self.set_problem(Part::Recording, None);
            }
        }
        if !plays {
            self.set_problem(Part::Playing, None);
        }
    }
}

/// once
fn is_over(ending: &mut Option<Ending>) -> bool {
    ending.take_if(|ending| ending.is_over()).is_some()
}

fn trouble(events: Events, part: Part) -> Trouble {
    Box::new(move |problem| {
        let what = match part {
            Part::Connections => "It cannot work",
            Part::Recording => "The sound of this computer cannot be recorded",
            Part::Playing => "The sound cannot be played",
            Part::Microphone => "The microphone of this computer cannot be used",
            Part::VirtualMicrophone => "The microphone of the other device cannot be used here",
            Part::Camera => "The camera of this computer cannot be used",
            Part::VirtualCamera => "The camera of the other device cannot be used here",
        };
        let problem = problem.map(|problem| format!("{what}: {problem}."));
        events.send(Any::Link(Event::Trouble(part, problem)));
    })
}

/// Tell the other helper what is in `telling`, listen to what it says, and receive its pictures,
/// until the connection ends.
async fn talk(
    connection: Connection,
    telling: UnboundedReceiver<u8>,
    pictures: impl Future<Output = ()>,
    events: Events,
) {
    let id = connection.id();
    let listening = async {
        let mut stream = connection.quic().accept_uni().await.ok()?;
        let mut byte = [0];
        stream.read_exact(&mut byte).await.ok()?;
        if byte[0] != VERSION {
            log::warn!(
                "{} has another version of Perry, and nothing can be shared with it",
                connection.fingerprint().short()
            );
            return None;
        }
        // the streams after the first one
        let pictures = async {
            pictures.await;
            Some(())
        };
        let told = async {
            let mut count = 0_u32;
            while stream.read_exact(&mut byte).await.is_ok() {
                events.send(Any::Link(Event::Told { id, byte: byte[0] }));
                // far more than there is to say, so that nobody can keep this one busy
                count = count.wrapping_add(1);
                if count.is_multiple_of(TOLD.0) {
                    sleep(TOLD.1).await;
                }
            }
            Some(())
        };
        tokio::join!(told, pictures).0
    };
    let telling = tell(&connection, telling);
    // either may end before, if the other helper is of another version
    let reason = tokio::select! {
        reason = connection.closed() => reason,
        _ = async { tokio::join!(listening, telling, std::future::pending::<()>()) } => return,
    };
    log::info!(
        "nothing can be shared with {} any more: {reason}",
        connection.fingerprint().short()
    );
    events.send(Any::Link(Event::Lost { id }));
}

async fn tell(connection: &Connection, mut telling: UnboundedReceiver<u8>) -> Option<()> {
    let mut stream = connection.quic().open_uni().await.ok()?;
    stream.write_all(&[VERSION]).await.ok()?;
    while let Some(byte) = telling.recv().await {
        stream.write_all(&[byte]).await.ok()?;
    }
    Some(())
}
