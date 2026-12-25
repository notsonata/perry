use async_trait::async_trait;
use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    sync::{Arc, Mutex},
    time::Instant,
};

use input_event::rhythm::{Rhythm, Summary};
use input_event::{Event, KeyboardEvent, PointerEvent};

pub use self::error::{EmulationCreationError, EmulationError, InputEmulationError};
use self::transform::PeerTransform;
pub use self::transform::{Modifier, PeerSettings};

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod playout;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod pointer_speed;
#[cfg(any(target_os = "macos", test))]
mod pointer_track;
mod scroll;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod timer;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod touch_scroll;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod touchpad;
mod transform;

#[cfg(any(windows, test))]
mod drag;

#[cfg(any(windows, test))]
mod held_input;

#[cfg(windows)]
mod windows;

#[cfg(windows)]
mod windows_drag;

#[cfg(windows)]
mod windows_touchpad;

#[cfg(x11)]
mod x11;

#[cfg(wlroots)]
mod wlroots;

#[cfg(rdp)]
mod xdg_desktop_portal;

#[cfg(libei)]
mod libei;

#[cfg(target_os = "macos")]
mod macos;

/// fallback input emulation (logs events)
mod dummy;
mod error;

/// accumulates high-resolution scroll deltas into whole steps
#[cfg(any(rdp, x11, target_os = "macos"))]
mod scroll_accumulator;

pub type EmulationHandle = u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    #[cfg(wlroots)]
    Wlroots,
    #[cfg(libei)]
    Libei,
    #[cfg(rdp)]
    Xdp,
    #[cfg(x11)]
    X11,
    #[cfg(windows)]
    Windows,
    #[cfg(target_os = "macos")]
    MacOs,
    Dummy,
}

impl Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(wlroots)]
            Backend::Wlroots => write!(f, "wlroots"),
            #[cfg(libei)]
            Backend::Libei => write!(f, "libei"),
            #[cfg(rdp)]
            Backend::Xdp => write!(f, "xdg-desktop-portal"),
            #[cfg(x11)]
            Backend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            Backend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            Backend::MacOs => write!(f, "macos"),
            Backend::Dummy => write!(f, "dummy"),
        }
    }
}

pub struct InputEmulation {
    emulation: Box<dyn Emulation>,
    handles: HashSet<EmulationHandle>,
    /// per peer: settings plus everything currently held down on its behalf
    peers: HashMap<EmulationHandle, PeerTransform>,
    /// when movement arrived, only kept for the debug log
    arrivals: HashMap<EmulationHandle, Rhythm>,
}

fn log_arrivals(summary: Option<Summary>) {
    if let Some(summary) = summary {
        log::debug!("movement arrived: {summary}");
    }
}

/// identifies the window that portal dialogs are attached to
#[cfg(any(libei, rdp))]
pub use ashpd::WindowIdentifierType as WindowIdentifier;

/// no portal backend available -> there is never a window to attach to
#[cfg(not(any(libei, rdp)))]
#[derive(Clone, Debug)]
pub enum WindowIdentifier {}

impl InputEmulation {
    async fn with_backend(
        backend: Backend,
        _window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
    ) -> Result<InputEmulation, EmulationCreationError> {
        let emulation: Box<dyn Emulation> = match backend {
            #[cfg(wlroots)]
            Backend::Wlroots => Box::new(wlroots::WlrootsEmulation::new()?),
            #[cfg(libei)]
            Backend::Libei => Box::new(libei::LibeiEmulation::new(_window_identifier).await?),
            #[cfg(x11)]
            Backend::X11 => Box::new(x11::X11Emulation::new()?),
            #[cfg(rdp)]
            Backend::Xdp => {
                Box::new(xdg_desktop_portal::DesktopPortalEmulation::new(_window_identifier).await?)
            }
            #[cfg(windows)]
            Backend::Windows => Box::new(windows::WindowsEmulation::new()?),
            #[cfg(target_os = "macos")]
            Backend::MacOs => Box::new(macos::MacOSEmulation::new()?),
            Backend::Dummy => Box::new(dummy::DummyEmulation::new()),
        };
        Ok(Self {
            emulation,
            handles: HashSet::new(),
            peers: HashMap::new(),
            arrivals: HashMap::new(),
        })
    }

    pub async fn new(
        backend: Option<Backend>,
        window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
    ) -> Result<InputEmulation, EmulationCreationError> {
        if let Some(backend) = backend {
            let b = Self::with_backend(backend, window_identifier).await;
            if b.is_ok() {
                log::info!("using emulation backend: {backend}");
            }
            return b;
        }

        for backend in [
            #[cfg(wlroots)]
            Backend::Wlroots,
            #[cfg(libei)]
            Backend::Libei,
            #[cfg(rdp)]
            Backend::Xdp,
            #[cfg(x11)]
            Backend::X11,
            #[cfg(windows)]
            Backend::Windows,
            #[cfg(target_os = "macos")]
            Backend::MacOs,
            Backend::Dummy,
        ] {
            match Self::with_backend(backend, window_identifier.clone()).await {
                Ok(b) => {
                    log::info!("using emulation backend: {backend}");
                    return Ok(b);
                }
                Err(e) if e.cancelled_by_user() => return Err(e),
                Err(e) => log::warn!("{e}"),
            }
        }

        Err(EmulationCreationError::NoAvailableBackend)
    }

    pub async fn consume(
        &mut self,
        event: Event,
        handle: EmulationHandle,
    ) -> Result<(), EmulationError> {
        // Every handle is created before it receives input.
        let Some(peer) = self.peers.get_mut(&handle) else {
            return Ok(());
        };
        if matches!(event, Event::Pointer(PointerEvent::Motion { .. }))
            && log::log_enabled!(log::Level::Debug)
        {
            let rhythm = self.arrivals.entry(handle).or_default();
            let held = peer.has_pressed_buttons();
            log_arrivals(rhythm.note(Instant::now(), held));
        }
        // remap, scale and invert, and drop repeated presses and unseen key releases
        if let Some(event) = peer.transform(event) {
            self.emulation.consume(event, handle).await?;
        }
        Ok(())
    }

    /// Replace how events from the peer behind `handle` are transformed.
    ///
    /// If the settings differ from the current ones, everything the peer holds
    /// down is released first, so a key pressed under the old settings can
    /// never stay stuck under the new ones.
    pub async fn set_settings(
        &mut self,
        handle: EmulationHandle,
        settings: PeerSettings,
    ) -> Result<(), EmulationError> {
        let Some(peer) = self.peers.get_mut(&handle) else {
            return Ok(());
        };
        let smooth_drag = settings.smooth_drag();
        let releases = peer.set_settings(settings);
        if !releases.is_empty() {
            self.emulate_releases(handle, releases).await?;
        }
        self.emulation.set_smooth_drag(handle, smooth_drag);
        Ok(())
    }

    pub async fn create(&mut self, handle: EmulationHandle) -> bool {
        if self.handles.insert(handle) {
            self.peers.insert(handle, PeerTransform::default());
            self.emulation.create(handle).await;
            true
        } else {
            false
        }
    }

    pub async fn destroy(&mut self, handle: EmulationHandle) {
        let _ = self.release_keys(handle).await;
        if self.handles.remove(&handle) {
            self.peers.remove(&handle);
            self.emulation.destroy(handle).await
        }
    }

    pub async fn terminate(&mut self) {
        for handle in self.handles.iter().cloned().collect::<Vec<_>>() {
            self.destroy(handle).await
        }
        self.emulation.terminate().await
    }

    /// Releases every key and mouse button emulated on behalf of the peer
    /// (the keys actually emulated, after remapping) and resets the modifiers.
    pub async fn release_keys(&mut self, handle: EmulationHandle) -> Result<(), EmulationError> {
        if let Some(mut rhythm) = self.arrivals.remove(&handle) {
            log_arrivals(rhythm.finish());
        }
        if let Some(peer) = self.peers.get_mut(&handle) {
            let releases = peer.release_all();
            self.emulate_releases(handle, releases).await?;
        }

        let event = Event::Keyboard(KeyboardEvent::Modifiers {
            depressed: 0,
            latched: 0,
            locked: 0,
            group: 0,
        });
        self.emulation.consume(event, handle).await?;
        Ok(())
    }

    /// A new session with the peer behind `handle` begins. Input that was
    /// flushed earlier and is still waiting for its physical release is forgotten.
    pub fn new_session(&mut self, handle: EmulationHandle) {
        if let Some(peer) = self.peers.get_mut(&handle) {
            peer.new_session();
        }
    }

    /// Whether the user's own mouse or trackpad may move something that is dragged by an emulated
    /// button, because the user's hand holds it (ADR 0008). To be called before the press.
    pub fn permit_own_mouse(&mut self, permit: bool) {
        self.emulation.permit_own_mouse(permit);
    }

    pub fn has_pressed_keys(&self, handle: EmulationHandle) -> bool {
        self.peers
            .get(&handle)
            .is_some_and(|p| p.has_pressed_keys())
    }

    /// emulate release events that bypass the transformation
    async fn emulate_releases(
        &mut self,
        handle: EmulationHandle,
        releases: Vec<Event>,
    ) -> Result<(), EmulationError> {
        for event in releases {
            self.emulation.consume(event, handle).await?;
        }
        Ok(())
    }
}

#[async_trait]
trait Emulation: Send {
    async fn consume(
        &mut self,
        event: Event,
        handle: EmulationHandle,
    ) -> Result<(), EmulationError>;
    async fn create(&mut self, handle: EmulationHandle);
    async fn destroy(&mut self, handle: EmulationHandle);
    async fn terminate(&mut self);
    /// Whether what `handle` drags is to be moved more smoothly. Only Windows does anything.
    fn set_smooth_drag(&mut self, _handle: EmulationHandle, _smooth: bool) {}
    /// see [`InputEmulation::permit_own_mouse`]; only macOS mutes it
    fn permit_own_mouse(&mut self, _permit: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::{BTN_LEFT, scancode::Linux};
    use std::sync::{Arc, Mutex};

    const A: u32 = Linux::KeyA as u32;
    const LCTRL: u32 = Linux::KeyLeftCtrl as u32;
    const LALT: u32 = Linux::KeyLeftAlt as u32;
    const LMETA: u32 = Linux::KeyLeftMeta as u32;

    type Log = Arc<Mutex<Vec<(EmulationHandle, Event)>>>;

    /// backend that records everything it is asked to emulate
    #[derive(Clone, Default)]
    struct Recorder {
        events: Log,
        smooth_drag: Arc<Mutex<Vec<(EmulationHandle, bool)>>>,
    }

    #[async_trait]
    impl Emulation for Recorder {
        async fn consume(
            &mut self,
            event: Event,
            handle: EmulationHandle,
        ) -> Result<(), EmulationError> {
            self.events.lock().unwrap().push((handle, event));
            Ok(())
        }
        async fn create(&mut self, _: EmulationHandle) {}
        async fn destroy(&mut self, _: EmulationHandle) {}
        async fn terminate(&mut self) {}
        fn set_smooth_drag(&mut self, handle: EmulationHandle, smooth: bool) {
            self.smooth_drag.lock().unwrap().push((handle, smooth));
        }
    }

    fn emulation() -> (InputEmulation, Log) {
        recording(Recorder::default())
    }

    fn recording(recorder: Recorder) -> (InputEmulation, Log) {
        let log = recorder.events.clone();
        let emulation = InputEmulation {
            emulation: Box::new(recorder),
            handles: HashSet::new(),
            peers: HashMap::new(),
            arrivals: HashMap::new(),
        };
        (emulation, log)
    }

    /// take everything recorded so far
    fn drain(log: &Log) -> Vec<(EmulationHandle, Event)> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    fn key(key: u32, state: u8) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key,
            state,
        })
    }

    fn button(state: u32) -> Event {
        Event::Pointer(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state,
        })
    }

    fn mods(depressed: u32) -> Event {
        Event::Keyboard(KeyboardEvent::Modifiers {
            depressed,
            latched: 0,
            locked: 0,
            group: 0,
        })
    }

    fn zero_mods() -> Event {
        mods(0)
    }

    fn cmd_to_ctrl() -> PeerSettings {
        PeerSettings::new([(Modifier::Meta, Modifier::Ctrl)], false, false)
    }

    #[tokio::test]
    async fn no_settings_behave_like_before() {
        let (mut e, log) = emulation();
        e.create(0).await;
        for ev in [key(LMETA, 1), key(A, 1), key(A, 1), key(A, 0), key(A, 0)] {
            e.consume(ev, 0).await.unwrap();
        }
        // repeated press and unseen release are dropped as they always were
        assert_eq!(
            drain(&log),
            [(0, key(LMETA, 1)), (0, key(A, 1)), (0, key(A, 0)),]
        );
        assert!(e.has_pressed_keys(0));
    }

    #[tokio::test]
    async fn cmd_c_becomes_ctrl_c_and_releases_cleanly() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        for ev in [key(LMETA, 1), key(Linux::KeyC as u32, 1)] {
            e.consume(ev, 0).await.unwrap();
        }
        for ev in [key(Linux::KeyC as u32, 0), key(LMETA, 0)] {
            e.consume(ev, 0).await.unwrap();
        }
        assert_eq!(
            drain(&log),
            [
                (0, key(LCTRL, 1)),
                (0, key(Linux::KeyC as u32, 1)),
                (0, key(Linux::KeyC as u32, 0)),
                (0, key(LCTRL, 0)),
            ]
        );
        assert!(!e.has_pressed_keys(0));
    }

    #[tokio::test]
    async fn modifier_masks_follow_the_remap() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        e.consume(mods(1 << 6), 0).await.unwrap();
        assert_eq!(drain(&log), [(0, mods(1 << 2))]);
    }

    #[tokio::test]
    async fn release_keys_releases_the_emulated_keys() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        e.consume(key(LMETA, 1), 0).await.unwrap();
        e.consume(key(LCTRL, 1), 0).await.unwrap(); // many to one
        e.consume(key(A, 1), 0).await.unwrap();
        drain(&log);

        e.release_keys(0).await.unwrap();
        let out = drain(&log);
        // LCTRL once (not LMETA, which was never emulated), A, then mask reset
        assert_eq!(out.len(), 3);
        assert!(out.contains(&(0, key(LCTRL, 0))));
        assert!(out.contains(&(0, key(A, 0))));
        assert_eq!(out[2], (0, zero_mods()));
        assert!(!out.iter().any(|(_, ev)| *ev == key(LMETA, 0)));
        assert!(!e.has_pressed_keys(0));

        // physical releases that arrive afterwards are swallowed
        e.consume(key(LMETA, 0), 0).await.unwrap();
        e.consume(key(LCTRL, 0), 0).await.unwrap();
        assert!(drain(&log).is_empty());
    }

    #[tokio::test]
    async fn destroy_releases_emulated_keys_and_buttons() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        e.consume(key(LMETA, 1), 0).await.unwrap();
        e.consume(button(1), 0).await.unwrap();
        drain(&log);

        e.destroy(0).await;
        assert_eq!(
            drain(&log),
            [(0, key(LCTRL, 0)), (0, button(0)), (0, zero_mods()),]
        );
    }

    #[tokio::test]
    async fn terminate_releases_everything_for_every_peer() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.create(1).await;
        e.set_settings(1, cmd_to_ctrl()).await.unwrap();
        e.consume(key(A, 1), 0).await.unwrap();
        e.consume(key(LMETA, 1), 1).await.unwrap();
        e.consume(button(1), 1).await.unwrap();
        drain(&log);

        e.terminate().await;
        let out = drain(&log);
        assert!(out.contains(&(0, key(A, 0))));
        assert!(out.contains(&(1, key(LCTRL, 0))));
        assert!(out.contains(&(1, button(0))));
        assert!(!out.contains(&(1, key(LMETA, 0))));
    }

    #[tokio::test]
    async fn changing_settings_while_held_releases_first_then_applies() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        e.consume(key(LMETA, 1), 0).await.unwrap();
        e.consume(button(1), 0).await.unwrap();
        drain(&log);

        let alt = PeerSettings::new([(Modifier::Meta, Modifier::Alt)], false, false);
        e.set_settings(0, alt).await.unwrap();
        assert_eq!(drain(&log), [(0, key(LCTRL, 0)), (0, button(0))]);

        // new settings in effect; the late physical release is swallowed
        e.consume(key(LMETA, 0), 0).await.unwrap();
        assert!(drain(&log).is_empty());
        e.consume(key(LMETA, 1), 0).await.unwrap();
        assert_eq!(drain(&log), [(0, key(LALT, 1))]);
    }

    #[tokio::test]
    async fn setting_the_same_settings_while_held_releases_nothing() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        e.consume(key(LMETA, 1), 0).await.unwrap();
        drain(&log);
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        assert!(drain(&log).is_empty());
        e.consume(key(LMETA, 0), 0).await.unwrap();
        assert_eq!(drain(&log), [(0, key(LCTRL, 0))]);
    }

    #[tokio::test]
    async fn settings_are_per_handle() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.create(1).await;
        e.set_settings(1, cmd_to_ctrl()).await.unwrap();
        e.consume(key(LMETA, 1), 0).await.unwrap();
        e.consume(key(LMETA, 1), 1).await.unwrap();
        assert_eq!(drain(&log), [(0, key(LMETA, 1)), (1, key(LCTRL, 1))]);
    }

    #[tokio::test]
    async fn the_backend_learns_whose_drags_to_smooth_also_during_a_visit() {
        let recorder = Recorder::default();
        let told = recorder.smooth_drag.clone();
        let (mut e, log) = recording(recorder);
        e.create(0).await;
        e.consume(button(1), 0).await.unwrap();
        drain(&log);
        let on = PeerSettings::default().with_smooth_drag(true);
        e.set_settings(0, on).await.unwrap();
        // as with every change of the settings, what is held is let go first
        assert_eq!(drain(&log), [(0, button(0))]);
        e.set_settings(0, PeerSettings::default()).await.unwrap();
        assert_eq!(*told.lock().unwrap(), [(0, true), (0, false)]);
    }

    #[tokio::test]
    async fn scroll_is_inverted_per_axis() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, PeerSettings::new([], true, false))
            .await
            .unwrap();
        let v = Event::Pointer(PointerEvent::Axis {
            time: 0,
            axis: 0,
            value: 2.0,
        });
        let h = Event::Pointer(PointerEvent::AxisDiscrete120 {
            axis: 1,
            value: 120,
        });
        let v120 = Event::Pointer(PointerEvent::AxisDiscrete120 {
            axis: 0,
            value: 120,
        });
        for ev in [v, h, v120] {
            e.consume(ev, 0).await.unwrap();
        }
        assert_eq!(
            drain(&log),
            [
                (
                    0,
                    Event::Pointer(PointerEvent::Axis {
                        time: 0,
                        axis: 0,
                        value: -2.0
                    })
                ),
                (0, h),
                (
                    0,
                    Event::Pointer(PointerEvent::AxisDiscrete120 {
                        axis: 0,
                        value: -120
                    })
                ),
            ]
        );
    }

    #[tokio::test]
    async fn held_button_is_released_when_the_peer_leaves() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.consume(button(1), 0).await.unwrap();
        e.consume(button(1), 0).await.unwrap(); // duplicate press
        e.destroy(0).await;
        assert_eq!(
            drain(&log),
            [(0, button(1)), (0, button(0)), (0, zero_mods())]
        );
    }

    #[tokio::test]
    async fn a_button_release_that_was_never_seen_pressed_is_forwarded() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.consume(button(0), 0).await.unwrap();
        assert_eq!(drain(&log), [(0, button(0))]);
    }

    #[tokio::test]
    async fn settings_for_unknown_handle_are_ignored() {
        let (mut e, log) = emulation();
        e.set_settings(5, cmd_to_ctrl()).await.unwrap();
        e.consume(key(A, 1), 5).await.unwrap();
        assert!(drain(&log).is_empty());
    }

    #[tokio::test]
    async fn reloading_settings_over_held_keys_does_not_type_them() {
        // Cmd+S over the remote keyboard saves the config, which reloads it
        let (mut e, log) = emulation();
        e.create(0).await;
        e.set_settings(0, cmd_to_ctrl()).await.unwrap();
        e.consume(key(LMETA, 1), 0).await.unwrap();
        e.consume(key(A, 1), 0).await.unwrap();
        drain(&log);

        // the reload (different settings) flushes both keys
        e.set_settings(0, PeerSettings::default()).await.unwrap();
        assert_eq!(drain(&log), [(0, key(LCTRL, 0)), (0, key(A, 0))]);

        // auto-repeat and the physical releases produce nothing
        for ev in [key(A, 1), key(A, 1), key(A, 0), key(LMETA, 0)] {
            e.consume(ev, 0).await.unwrap();
        }
        assert!(drain(&log).is_empty());
        // typing resumes
        e.consume(key(A, 1), 0).await.unwrap();
        assert_eq!(drain(&log), [(0, key(A, 1))]);
    }

    #[tokio::test]
    async fn a_new_session_clears_the_memory_of_flushed_input() {
        let (mut e, log) = emulation();
        e.create(0).await;
        e.consume(key(A, 1), 0).await.unwrap();
        e.release_keys(0).await.unwrap();
        drain(&log);
        e.consume(key(A, 1), 0).await.unwrap();
        assert!(drain(&log).is_empty());
        e.new_session(0);
        e.consume(key(A, 1), 0).await.unwrap();
        assert_eq!(drain(&log), [(0, key(A, 1))]);
    }

    #[tokio::test]
    async fn releasing_the_keys_keeps_the_handle_usable_for_the_next_session() {
        // we hand control back: the peer's held input is released at once, and
        // its final releases are not emulated a second time
        let (mut e, log) = emulation();
        e.create(0).await;
        e.consume(key(A, 1), 0).await.unwrap();
        e.consume(button(1), 0).await.unwrap();
        drain(&log);

        e.release_keys(0).await.unwrap();
        assert_eq!(
            drain(&log),
            [(0, key(A, 0)), (0, button(0)), (0, zero_mods())]
        );
        assert!(!e.has_pressed_keys(0));
        e.consume(key(A, 0), 0).await.unwrap();
        e.consume(button(0), 0).await.unwrap();
        assert!(drain(&log).is_empty());

        // and the peer entering again works as before
        e.new_session(0);
        e.consume(button(1), 0).await.unwrap();
        assert_eq!(drain(&log), [(0, button(1))]);
    }
}
