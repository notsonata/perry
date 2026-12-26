//! Knows what is switched on, and has sound recorded and played accordingly.
//!
//! # Between two helpers
//!
//! Each side opens one stream in one direction, and says there what is switched on at its end:
//!
//! ```text
//! version u8 = 1, then one u8 after every change:
//!     bit 0    your sound is played here: send it
//!     bit 1    my sound may be played there
//! ```
//!
//! Sound is only sent if both agree, as datagrams (see the crate `sound-stream`).

use std::{
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

use lan_mouse_ipc::{FrontendEvent, FrontendRequest, HelperPeer};
use peer_link::{Config, Connection, Fingerprint, Identity, Traffic};
use perry_tray::{
    backoff::Backoff,
    control::{FromMedia, SoundLink, SoundSwitches, ToMedia},
};
use tokio::{
    sync::{mpsc::UnboundedReceiver, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};

use super::{
    Event as Any, Events,
    incoming::{self, Incoming},
    outgoing::Outgoing,
    system::{Running, System, Trouble},
};
use crate::{
    helper::{
        Connector, Tell,
        service::{self, Requests},
    },
    ipc,
};

const VERSION: u8 = 1;
const PLAYS: u8 = 1;
const SENDS: u8 = 2;

/// the pauses before the certificate is read again
const PAUSE: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(30));
/// how long the connections get to end in order
const FAREWELL: Duration = Duration::from_millis(300);
/// how often to look whether something is to be heard, for the window
const LOOK: Duration = Duration::from_millis(500);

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
    /// what is switched on there
    Told {
        id: usize,
        bits: u8,
    },
    Lost {
        id: usize,
    },
    Trouble(Part, Option<String>),
    /// the connections could not be set up; try again
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Connections,
    Recording,
    Playing,
}

struct Link {
    connection: Connection,
    /// what is switched on there
    told: u8,
    /// what is switched on here
    tell: watch::Sender<u8>,
    incoming: Arc<Incoming>,
    tasks: [JoinHandle<()>; 2],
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

    switches: SoundSwitches,
    connector: Option<Connector>,
    backoff: Backoff,
    links: HashMap<Fingerprint, Link>,
    outgoing: Outgoing,
    recording: Option<Running>,

    problems: Vec<(Part, String)>,
    /// what the app was told last
    told: (Vec<SoundLink>, Option<String>),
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
            switches: SoundSwitches::default(),
            connector: None,
            backoff: Backoff::new(PAUSE.0, PAUSE.1),
            links: HashMap::new(),
            outgoing: Outgoing::default(),
            recording: None,
            problems: Vec::new(),
            told: Default::default(),
        }
    }

    /// until the app is gone
    pub async fn run(mut self, mut events: UnboundedReceiver<Any>) {
        (self.app)(FromMedia::Problem(None));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    None | Some(Any::AppGone) => break,
                    Some(event) => self.handle(event),
                },
                () = sleep(LOOK), if !self.links.is_empty() => {}
            }
            self.tell_app();
        }
        self.recording = None;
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
            Any::App(ToMedia::Sound(switches)) => {
                self.switches = switches;
                self.update();
            }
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
        let links = self.links.iter().map(|(device, link)| {
            let device = device.to_string();
            let on = self.switches.on.contains(&device);
            SoundLink {
                plays: link.told & PLAYS != 0,
                sends: link.told & SENDS != 0,
                heard_there: is_sounding && on && link.told & PLAYS != 0,
                heard_here: self.switches.from.contains(&device) && link.incoming.last.is_recent(),
                device,
            }
        });
        let mut links: Vec<_> = links.collect();
        links.sort_by(|a, b| a.device.cmp(&b.device));
        let problem = self.problems.first().map(|(_, problem)| problem.clone());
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
            Event::Told { id, bits } => {
                if let Some(link) = self.links.values_mut().find(|l| l.connection.id() == id) {
                    link.told = bits;
                    self.update();
                }
            }
            Event::Lost { id } => {
                self.links.retain(|_, link| link.connection.id() != id);
                self.update();
            }
            Event::Trouble(part, problem) => self.set_problem(part, problem),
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
        log::info!("sound can be exchanged with {}", device.short());
        let (tell, telling) = watch::channel(self.bits(device));
        let incoming = Arc::<Incoming>::default();
        let playing = incoming::play(connection.clone(), incoming.clone(), self.system.clone(), {
            let events = self.events.clone();
            move || trouble(events.clone(), Part::Playing)
        });
        let talking = talk(connection.clone(), telling, self.events.clone());
        let link = Link {
            tasks: [tokio::spawn(talking), tokio::spawn(playing)],
            connection,
            told: 0,
            tell,
            incoming,
        };
        self.links.insert(device, link);
        self.update();
    }

    /// what is switched on here for the device
    fn bits(&self, device: Fingerprint) -> u8 {
        let device = device.to_string();
        let bit = |bit, on| if on { bit } else { 0 };
        bit(PLAYS, self.switches.from.contains(&device))
            | bit(SENDS, self.switches.on.contains(&device))
    }

    /// Something was switched here or there, or the connections changed.
    fn update(&mut self) {
        let mut targets = Vec::new();
        for (device, link) in &self.links {
            let bits = self.bits(*device);
            link.tell
                .send_if_modified(|b| std::mem::replace(b, bits) != bits);
            link.incoming.wanted.store(bits & PLAYS != 0, Relaxed);
            if bits & SENDS != 0 && link.told & PLAYS != 0 {
                targets.push(link.connection.clone());
            }
        }
        let record = !targets.is_empty();
        self.outgoing.set_targets(targets);
        if record && self.recording.is_none() {
            log::info!("the sound of this computer is played on another device");
            let heard = Box::new(self.outgoing.sender());
            let trouble = trouble(self.events.clone(), Part::Recording);
            self.recording = Some(self.system.record(heard, trouble));
        } else if !record && self.recording.take().is_some() {
            log::info!("the sound of this computer is not played elsewhere any more");
            self.set_problem(Part::Recording, None);
        }
        if self.switches.from.is_empty() {
            self.set_problem(Part::Playing, None);
        }
    }
}

fn trouble(events: Events, part: Part) -> Trouble {
    Box::new(move |problem| {
        let what = match part {
            Part::Connections => "It cannot work",
            Part::Recording => "The sound of this computer cannot be recorded",
            Part::Playing => "The sound cannot be played",
        };
        let problem = problem.map(|problem| format!("{what}: {problem}."));
        events.send(Any::Link(Event::Trouble(part, problem)));
    })
}

/// Tell the other helper what is switched on here, and listen to what it says, until the
/// connection ends.
async fn talk(connection: Connection, telling: watch::Receiver<u8>, events: Events) {
    let id = connection.id();
    let listening = async {
        let mut stream = connection.quic().accept_uni().await.ok()?;
        let mut byte = [0];
        stream.read_exact(&mut byte).await.ok()?;
        while stream.read_exact(&mut byte).await.is_ok() {
            events.send(Any::Link(Event::Told { id, bits: byte[0] }));
        }
        Some(())
    };
    let telling = tell(&connection, telling);
    // either may end before, if the other helper is of another version
    let reason = tokio::select! {
        reason = connection.closed() => reason,
        _ = async { tokio::join!(listening, telling, std::future::pending::<()>()) } => return,
    };
    log::info!(
        "no sound can be exchanged with {} any more: {reason}",
        connection.fingerprint().short()
    );
    events.send(Any::Link(Event::Lost { id }));
}

async fn tell(connection: &Connection, mut telling: watch::Receiver<u8>) -> Option<()> {
    let mut stream = connection.quic().open_uni().await.ok()?;
    stream.write_all(&[VERSION]).await.ok()?;
    loop {
        let bits = *telling.borrow_and_update();
        stream.write_all(&[bits]).await.ok()?;
        telling.changed().await.ok()?;
    }
}
