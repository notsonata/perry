//! Cameras: who may use the one of this computer, and whose the programs here get.
//!
//! Like with microphones, a camera is on only while a program on another device uses it, and
//! is turned off when the computer is locked. What programs can choose is a virtual camera, which
//! is there as long as another device offers its camera.

use std::{
    sync::{Arc, atomic::AtomicU32, mpsc::sync_channel},
    time::Instant,
};

use camera_stream::Size;
use peer_link::Fingerprint;
use perry_tray::control::{
    Access, CameraLink, CameraSettings, CamerasHere, FromMedia, Offer, VirtualCamera,
};

use super::{Any, Engine, Event, Given, Link, Part, RESTORE, STAY, is_over, trouble};
use crate::media::{
    film::{Audience, Film},
    pictures::{Route, Target},
    system::{Ending, Running, Show},
};

/// the camera of the one who says it is not for the other one, is, or is off since a lock
const PRIVATE: u8 = 0x60;
const OFFERED: u8 = 0x61;
const LOCKED: u8 = 0x62;
const NOTHING: u8 = 0x63;
/// what a program here wants of the camera of the other one
const IDLE: u8 = 0x70;
const WANTED: [(u8, Size); 2] = [(0x71, Size::ALL[0]), (0x72, Size::ALL[1])];
pub const WHOLE: u8 = 0x73;
const UNWANTED: u8 = 0x80;
/// the virtual camera
const VIRTUAL: [(u8, VirtualCamera); 4] = [
    (0x90, VirtualCamera::Unavailable),
    (0x91, VirtualCamera::Missing),
    (0x92, VirtualCamera::Perry),
    (0x93, VirtualCamera::Obs),
];

/// pictures that may wait to be decoded
const WAITING: usize = 8;

/// of this computer
#[derive(Default)]
pub struct Cameras {
    settings: CameraSettings,
    given: Given,
    filming: Option<(Arc<Audience>, Running)>,
    /// The one before. It has to be over first, as nobody else limits how often it begins.
    filmed: Option<Ending>,
    /// while cameras are shared
    watching: Option<Running>,
    /// `None` until it is known
    here: Option<CamerasHere>,
    screen: Option<Screen>,
    /// like `filmed`
    shown: Option<Ending>,
    /// how many there were
    screens: u64,
    /// what a program here wants of the virtual camera
    viewed: Option<Size>,
}

/// the virtual camera is there
struct Screen {
    number: u64,
    /// whose pictures it shows
    of: Fingerprint,
    target: Target,
    route: Arc<Route>,
    /// that device is gone, and so is this then
    until: Option<Instant>,
    running: Running,
}

/// of another device
#[derive(Default)]
pub struct Other {
    /// `None` until it has told
    offer: Option<Offer>,
    wants: Option<Size>,
    virtual_camera: VirtualCamera,
    /// where its pictures go
    pub route: Arc<Route>,
    /// of the next picture that it is sent
    number: Arc<AtomicU32>,
}

impl Other {
    fn offers(&self) -> bool {
        self.offer.is_some_and(Offer::is_there)
    }

    /// Returns whether it is about cameras. What is wanted of this side is in `Told`.
    pub fn told(&mut self, byte: u8) -> Option<Told> {
        match byte {
            PRIVATE => self.offer = Some(Offer::Private),
            OFFERED => self.offer = Some(Offer::Offered),
            LOCKED => self.offer = Some(Offer::Locked),
            NOTHING => self.offer = Some(Offer::Nothing),
            IDLE => {
                self.wants = None;
                return Some(Told::Unused);
            }
            WHOLE => return Some(Told::NeedsWhole),
            UNWANTED => return Some(Told::Unwanted),
            _ => {
                let wanted = WANTED.iter().find(|(there, _)| *there == byte);
                let there = VIRTUAL.iter().find(|(there, _)| *there == byte);
                match (wanted, there) {
                    (Some((_, size)), _) => self.wants = Some(*size),
                    (_, Some((_, camera))) => self.virtual_camera = *camera,
                    _ => return None,
                }
            }
        }
        Some(Told::Changed)
    }
}

pub enum Told {
    Changed,
    /// no program there uses the camera
    Unused,
    NeedsWhole,
    Unwanted,
}

impl Engine {
    pub(super) fn set_cameras(&mut self, settings: CameraSettings) {
        let before = std::mem::replace(&mut self.cameras.settings, settings);
        let now = &self.cameras.settings;
        if now.offered_to != before.offered_to {
            // while somebody is there to answer
            if now.is_offered() {
                self.system.ask_to_film();
            }
            self.cameras.given.begin_anew();
        }
        if !self.cameras.settings.is_shared() {
            self.cameras.watching = None;
            self.cameras.here = None;
        } else if self.cameras.watching.is_none() {
            let events = self.events.clone();
            let watching = self.system.watch_cameras(Box::new(move |here| {
                events.send(Any::Link(Event::CamerasHere(here)));
            }));
            self.cameras.watching = Some(watching);
        }
        self.update();
    }

    pub(super) fn cameras_here(&mut self, here: CamerasHere) {
        // otherwise it is late
        if self.cameras.watching.is_some() {
            self.cameras.here = Some(here);
            (self.app)(FromMedia::CamerasHere(here));
            self.update();
        }
    }

    pub(super) fn stop_camera_of(&self, device: &str) {
        let device = device.parse().ok();
        if let Some(link) = device.and_then(|device: Fingerprint| self.links.get(&device)) {
            let _ = link.tell.send(UNWANTED);
        }
    }

    pub(super) fn told_about_camera(&mut self, device: Fingerprint, told: Told) {
        match told {
            Told::Changed => {}
            Told::Unused => self.cameras.given.is_unused_by(device),
            Told::NeedsWhole => {
                let link = self.links.get(&device);
                let filming = self.cameras.filming.as_ref();
                if let (Some(link), Some((audience, _))) = (link, filming) {
                    let id = link.connection.id();
                    let films = audience.films().into_iter();
                    films
                        .filter(|film| film.connection() == id)
                        .for_each(|film| film.needs_whole());
                }
            }
            Told::Unwanted => {
                if self.is_camera_offered(device) {
                    log::info!("{} does not want the camera any more", device.short());
                    if self.cameras.settings.offered_to == Access::Everyone {
                        self.cameras.given.declined.insert(device);
                    } else {
                        self.cameras.settings.offered_to = Access::NoOne;
                        // which keeps it
                        (self.app)(FromMedia::CameraStopped);
                    }
                }
            }
        }
    }

    /// what a program here wants of the virtual camera
    pub(super) fn viewed(&mut self, screen: u64, size: Option<Size>) {
        let now = self.cameras.screen.as_ref().map(|screen| screen.number);
        if now == Some(screen) {
            self.cameras.viewed = size;
            self.update();
        }
    }

    fn is_camera_offered(&self, device: Fingerprint) -> bool {
        let Cameras {
            settings, given, ..
        } = &self.cameras;
        settings.is_shared()
            && settings.offered_to.includes(&device.to_string())
            && !given.declined.contains(&device)
    }

    /// the size in which that device is to get the camera of this computer now
    fn is_filmed_for(&self, device: Fingerprint, link: &Link) -> Option<Size> {
        let may = self.is_camera_offered(device) && !self.cameras.given.is_locked_for(device);
        link.camera.wants.filter(|_| may)
    }

    /// see [`Engine::could_use`]
    pub(super) fn could_film(&self) -> bool {
        let uses = |link: &Link| link.camera.wants.is_some();
        self.cameras.settings.is_offered() && self.could_use(&self.cameras.given, uses)
    }

    pub(super) fn lock_camera(&mut self) {
        let unused = self.without(|link| link.camera.wants.is_some());
        self.cameras.given.lock(unused);
    }

    /// The device whose camera the programs here get. There is one virtual camera, so it is only
    /// one. If none was chosen, it stays the same.
    fn filmer(&self) -> Option<Fingerprint> {
        let now = self.cameras.screen.as_ref().map(|screen| screen.of);
        let settings = &self.cameras.settings;
        self.choose_one(&settings.camera_of, now, |link| link.camera.offers())
            .filter(|_| settings.is_shared())
    }

    pub(super) fn has_to_look_at_cameras(&self) -> bool {
        let Cameras {
            settings,
            screen,
            shown,
            filmed,
            ..
        } = &self.cameras;
        settings.is_offered() || screen.is_some() || shown.is_some() || filmed.is_some()
    }

    /// Whether the virtual camera was kept for long enough, and whether what had to end before
    /// something else can begin is over.
    pub(super) fn look_at_cameras(&mut self) -> bool {
        let until = self.cameras.screen.as_ref().and_then(|screen| screen.until);
        let is_late = until.is_some_and(|until| until <= Instant::now());
        let was_filmed = is_over(&mut self.cameras.filmed);
        let was_shown = is_over(&mut self.cameras.shown);
        is_late || was_filmed || was_shown
    }

    pub(super) fn update_cameras(&mut self) {
        let filmer = self.filmer();
        self.update_screen(filmer);
        self.update_film();
        let own = match self.cameras.here {
            _ if !self.cameras.settings.is_shared() => Some(VIRTUAL[0].0),
            // until then, nothing is said
            None => None,
            Some(here) => {
                let own = (VIRTUAL.iter()).find(|(_, camera)| *camera == here.virtual_camera);
                // one of another version cannot be used either
                Some(own.map_or(VIRTUAL[1].0, |(byte, _)| *byte))
            }
        };
        let viewed = self.cameras.viewed;
        let viewed = WANTED.iter().find(|(_, size)| Some(*size) == viewed);
        let viewed = viewed.map_or(IDLE, |(byte, _)| *byte);
        let is_shown = self.cameras.screen.is_some();
        let has_none = self.cameras.here.is_some_and(|here| !here.is_there);
        let devices: Vec<_> = self.links.keys().copied().collect();
        for device in devices {
            let is_offered = self.is_camera_offered(device);
            let is_locked = self.cameras.given.is_locked_for(device);
            let Some(link) = self.links.get_mut(&device) else {
                continue;
            };
            link.tell(match (is_offered, is_locked) {
                _ if has_none => NOTHING,
                (false, _) => PRIVATE,
                (true, true) => LOCKED,
                (true, false) => OFFERED,
            });
            if let Some(own) = own {
                link.tell(own);
            }
            // not before it is known: the other one takes it for a program that has ended
            if link.camera.offer.is_some() {
                link.tell(if is_shown && filmer == Some(device) {
                    viewed
                } else {
                    IDLE
                });
            }
        }
    }

    /// Have the virtual camera there or not, with the pictures of that device.
    fn update_screen(&mut self, filmer: Option<Fingerprint>) {
        let here = self.cameras.here.unwrap_or_default();
        let is_installed = here.virtual_camera.is_installed();
        if let Some(screen) = &mut self.cameras.screen {
            let of = self.links.get(&screen.of);
            let is_withdrawn =
                of.is_some_and(|l| l.camera.offer.is_some_and(|offer| !offer.is_there()));
            let now = Instant::now();
            screen.until = match filmer {
                Some(_) => None,
                None => screen.until.or(Some(now + STAY)),
            };
            let is_over = filmer.is_none() && (is_withdrawn || !self.cameras.settings.is_shared());
            if !is_installed || is_over || screen.until.is_some_and(|until| until <= now) {
                self.end_screen();
            }
        }
        let Some(filmer) = filmer.filter(|_| is_installed) else {
            return;
        };
        let Some(link) = self.links.get(&filmer) else {
            return;
        };
        if self.cameras.screen.is_none() && self.cameras.shown.is_some() {
            // the one before still has to go
            return;
        }
        let route = link.camera.route.clone();
        let number = self.cameras.screens;
        let events = self.events.clone();
        let screen = self.cameras.screen.get_or_insert_with(|| {
            log::info!("programs can choose the virtual camera");
            let (pictures, receiver) = sync_channel(WAITING);
            let target = Target {
                pictures,
                broken: Arc::default(),
            };
            let trouble = trouble(events.clone(), Part::VirtualCamera);
            let show = Show {
                pictures: receiver,
                broken: target.broken.clone(),
                viewed: Arc::new(move |size| {
                    events.send(Any::Link(Event::Viewed(number, size)));
                }),
            };
            self.cameras.screens += 1;
            Screen {
                number,
                of: filmer,
                target,
                route: route.clone(),
                until: None,
                running: self.system.show(show, trouble),
            }
        });
        if !Arc::ptr_eq(&screen.route, &route) {
            screen.route.set(None);
            screen.route = route;
        }
        screen.of = filmer;
        let is_used = self.cameras.viewed.is_some();
        screen.route.set(is_used.then(|| screen.target.clone()));
    }

    /// Have the camera on or off.
    fn update_film(&mut self) {
        let wanted = self.links.iter().filter_map(|(device, link)| {
            let size = self.is_filmed_for(*device, link)?;
            Some((link.connection.clone(), link.camera.number.clone(), size))
        });
        let wanted: Vec<_> = wanted.collect();
        if wanted.is_empty() {
            self.end_film();
            self.set_problem(Part::Camera, None);
            return;
        }
        if self.cameras.filming.is_none() && self.cameras.filmed.is_some() {
            // it goes on when that is over
            return;
        }
        let filming = self.cameras.filming.as_ref();
        let audience = filming.map_or_else(Arc::default, |(audience, _)| audience.clone());
        let known = audience.films();
        let films = wanted.into_iter().map(|(connection, number, size)| {
            let same = known.iter().find(|f| f.connection() == connection.id());
            match same {
                Some(film) => {
                    film.set_size(size);
                    film.clone()
                }
                None => Arc::new(Film::new(connection, number, size)),
            }
        });
        audience.set(films.collect());
        if self.cameras.filming.is_none() {
            log::info!("the camera is on, for another device");
            let trouble = trouble(self.events.clone(), Part::Camera);
            let running = self.system.film(audience.clone(), trouble);
            self.cameras.filming = Some((audience, running));
        }
    }

    fn end_film(&mut self) {
        if let Some((_, running)) = self.cameras.filming.take() {
            log::info!("the camera is off");
            self.cameras.filmed = Some(running.stop());
        }
    }

    fn end_screen(&mut self) {
        if let Some(screen) = self.cameras.screen.take() {
            log::info!("the virtual camera is not there any more");
            screen.route.set(None);
            self.cameras.shown = Some(screen.running.stop());
            self.cameras.viewed = None;
            self.set_problem(Part::VirtualCamera, None);
        }
    }

    /// The helper ends.
    pub(super) fn end_cameras(&mut self) {
        self.cameras.filming = None;
        if let Some(screen) = self.cameras.screen.take() {
            screen.running.end(RESTORE);
        }
    }

    pub(super) fn camera_links(&self) -> Vec<CameraLink> {
        let shown = self.cameras.screen.as_ref().map(|screen| screen.of);
        let filmer = self.filmer();
        let is_viewed = self.cameras.viewed.is_some();
        let links = self.links.iter().filter_map(|(device, link)| {
            let camera = match link.camera.offer? {
                Offer::Offered if is_viewed && shown == Some(*device) => Offer::InUse,
                offer => offer,
            };
            let films = self.is_filmed_for(*device, link).is_some();
            Some(CameraLink {
                camera,
                is_chosen: filmer == Some(*device),
                films: films && self.cameras.filming.is_some(),
                virtual_camera: link.camera.virtual_camera,
                device: device.to_string(),
            })
        });
        let mut links: Vec<_> = links.collect();
        links.sort_by(|a, b| a.device.cmp(&b.device));
        links
    }
}
