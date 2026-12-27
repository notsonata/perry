//! Cameras: who may use the one of this computer, and whose the programs here get.
//!
//! Like with microphones, a camera is on only while a program on the other device uses it, and
//! is turned off when the computer is locked. What programs can choose is a virtual camera, which
//! is there as long as another device offers its camera.

use std::{
    sync::{Arc, atomic::AtomicU32, mpsc::sync_channel},
    time::{Duration, Instant},
};

use camera_stream::Size;
use peer_link::Fingerprint;
use perry_tray::control::{CameraLink, FromMedia, Offer, VirtualCamera};

use super::{Any, Engine, Event, Link, Part, RESTORE, trouble};
use crate::media::{
    film::Film,
    pictures::{Route, Target},
    system::{Ending, Running, Show},
};

/// the camera of the one who says it is not for the other one, is, or is off since a lock
const PRIVATE: u8 = 0x60;
const OFFERED: u8 = 0x61;
const LOCKED: u8 = 0x62;
/// what a program here wants of the camera of the other one
const IDLE: u8 = 0x70;
const WANTED: [(u8, Size); 2] = [(0x71, Size::ALL[0]), (0x72, Size::ALL[1])];
pub const WHOLE: u8 = 0x73;
const UNWANTED: u8 = 0x80;
/// the virtual camera
const VIRTUAL: [(u8, VirtualCamera); 3] = [
    (0x90, VirtualCamera::Unavailable),
    (0x91, VirtualCamera::Missing),
    (0x92, VirtualCamera::Installed),
];

/// How long the virtual camera stays when the other device is gone, so that a program that uses
/// it does not lose it.
const STAY: Duration = Duration::from_secs(120);
/// pictures that may wait to be decoded
const WAITING: usize = 8;

/// of this computer
#[derive(Default)]
pub struct Cameras {
    /// The device that may use the camera.
    pub offered_to: Option<String>,
    /// This computer was locked since a program there used the camera. It stays off until none
    /// does any more, also when the other device was gone meanwhile.
    pub locked: bool,
    filming: Option<(Arc<Film>, Running)>,
    /// The one before. It has to be over first, as nobody else limits how often it begins.
    filmed: Option<Ending>,
    virtual_camera: VirtualCamera,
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
        !matches!(self.offer, None | Some(Offer::Private))
    }

    /// Returns whether it is about cameras. What is wanted of this side is in `Told`.
    pub fn told(&mut self, byte: u8) -> Option<Told> {
        match byte {
            PRIVATE => self.offer = Some(Offer::Private),
            OFFERED => self.offer = Some(Offer::Offered),
            LOCKED => self.offer = Some(Offer::Locked),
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

/// once
fn is_over(ending: &mut Option<Ending>) -> bool {
    ending.take_if(|ending| ending.is_over()).is_some()
}

impl Engine {
    pub(super) fn offer_camera(&mut self, to: Option<String>) {
        self.cameras.virtual_camera = self.system.virtual_camera();
        if to != self.cameras.offered_to {
            // while somebody is there to answer
            if to.is_some() {
                self.system.ask_to_film();
            }
            self.cameras.locked = false;
        }
        self.cameras.offered_to = to;
        self.update();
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
            Told::Unused => {
                if self.is_camera_offered(device) {
                    self.cameras.locked = false;
                }
            }
            Told::NeedsWhole => {
                let link = self.links.get(&device);
                let filming = self.cameras.filming.as_ref();
                if let (Some(link), Some((film, _))) = (link, filming) {
                    if film.connection() == link.connection.id() {
                        film.needs_whole();
                    }
                }
            }
            Told::Unwanted => {
                if self.is_camera_offered(device) {
                    log::info!("{} does not want the camera any more", device.short());
                    self.cameras.offered_to = None;
                    // which keeps it
                    (self.app)(FromMedia::CameraStopped);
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
        self.cameras.offered_to == Some(device.to_string())
    }

    /// the size in which that device is to get the camera of this computer now
    pub(super) fn is_filmed_for(&self, device: Fingerprint, link: &Link) -> Option<Size> {
        let may = self.is_camera_offered(device) && !self.cameras.locked;
        link.camera.wants.filter(|_| may)
    }

    /// Whether a lock has to be remembered. While the other device is gone, it is not known what
    /// its programs do.
    pub(super) fn could_film(&self) -> bool {
        let device = self.cameras.offered_to.as_ref();
        let device = device.filter(|_| !self.cameras.locked);
        device.is_some_and(|device| {
            let link = self.link_to(device);
            link.is_none_or(|link| link.camera.wants.is_some())
        })
    }

    /// The device whose camera the programs here get. There is one virtual camera, so it is only
    /// one, and it stays the same.
    fn filmer(&self) -> Option<Fingerprint> {
        let offers =
            |device: &Fingerprint| self.links.get(device).is_some_and(|l| l.camera.offers());
        let now = self.cameras.screen.as_ref().map(|screen| screen.of);
        let first = || self.links.keys().copied().filter(offers).min();
        now.filter(offers).or_else(first)
    }

    pub(super) fn has_to_look_at_cameras(&self) -> bool {
        let Cameras {
            offered_to,
            screen,
            shown,
            filmed,
            ..
        } = &self.cameras;
        offered_to.is_some() || screen.is_some() || shown.is_some() || filmed.is_some()
    }

    /// Whether the virtual camera was kept for long enough, and whether what had to end before
    /// something else can begin is over.
    pub(super) fn look_at_cameras(&mut self) {
        let until = self.cameras.screen.as_ref().and_then(|screen| screen.until);
        let is_late = until.is_some_and(|until| until <= Instant::now());
        let was_filmed = is_over(&mut self.cameras.filmed);
        let was_shown = is_over(&mut self.cameras.shown);
        if is_late || was_filmed || was_shown {
            self.update();
        }
    }

    pub(super) fn update_cameras(&mut self) {
        let filmer = self.filmer();
        self.update_screen(filmer);
        self.update_film();
        let own = VIRTUAL
            .iter()
            .find(|(_, c)| *c == self.cameras.virtual_camera);
        // one of another version cannot be used either
        let own = own.map_or(VIRTUAL[1].0, |(byte, _)| *byte);
        let viewed = self.cameras.viewed;
        let viewed = WANTED.iter().find(|(_, size)| Some(*size) == viewed);
        let viewed = viewed.map_or(IDLE, |(byte, _)| *byte);
        let is_shown = self.cameras.screen.is_some();
        let is_locked = self.cameras.locked;
        let offered_to = self.cameras.offered_to.clone();
        for (device, link) in &mut self.links {
            link.tell(match offered_to == Some(device.to_string()) {
                false => PRIVATE,
                true if is_locked => LOCKED,
                true => OFFERED,
            });
            link.tell(own);
            // not before it is known: the other one takes it for a program that has ended
            if link.camera.offer.is_some() {
                link.tell(if is_shown && filmer == Some(*device) {
                    viewed
                } else {
                    IDLE
                });
            }
        }
    }

    /// Have the virtual camera there or not, with the pictures of that device.
    fn update_screen(&mut self, filmer: Option<Fingerprint>) {
        let is_installed = self.cameras.virtual_camera == VirtualCamera::Installed;
        if let Some(screen) = &mut self.cameras.screen {
            let of = self.links.get(&screen.of);
            let is_withdrawn = of.is_some_and(|l| l.camera.offer == Some(Offer::Private));
            let now = Instant::now();
            screen.until = match filmer {
                Some(_) => None,
                None => screen.until.or(Some(now + STAY)),
            };
            let is_over = filmer.is_none() && is_withdrawn;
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
        let wanted = self.links.iter().find_map(|(device, link)| {
            let size = self.is_filmed_for(*device, link)?;
            Some((link.connection.clone(), link.camera.number.clone(), size))
        });
        let Some((connection, number, size)) = wanted else {
            self.end_film();
            self.set_problem(Part::Camera, None);
            return;
        };
        match &self.cameras.filming {
            Some((film, _)) if film.connection() == connection.id() => film.set_size(size),
            _ => {
                self.end_film();
                if self.cameras.filmed.is_some() {
                    // it goes on when that is over
                    return;
                }
                log::info!("the camera is on, for another device");
                let film = Arc::new(Film::new(connection, number, size));
                let trouble = trouble(self.events.clone(), Part::Camera);
                let running = self.system.film(film.clone(), trouble);
                self.cameras.filming = Some((film, running));
            }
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
        let is_viewed = self.cameras.viewed.is_some();
        let links = self.links.iter().filter_map(|(device, link)| {
            let camera = match link.camera.offer? {
                Offer::Offered if is_viewed && shown == Some(*device) => Offer::InUse,
                offer => offer,
            };
            let films = self.is_filmed_for(*device, link).is_some();
            Some(CameraLink {
                camera,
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
