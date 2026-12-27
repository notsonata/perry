use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Display,
    mem::swap,
    sync::{Arc, Mutex},
    task::{Poll, ready},
    time::Instant,
};

use async_trait::async_trait;
use futures::StreamExt;
use futures_core::Stream;

use input_event::{Event, KeyboardEvent, PointerEvent, rhythm, scancode};

pub use error::{CaptureCreationError, CaptureError, InputCaptureError};

pub mod error;

#[cfg(libei)]
mod libei;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(layer_shell)]
mod layer_shell;

/// event queue for the Windows hook thread (platform neutral so it is unit tested everywhere)
#[cfg(any(windows, test))]
mod coalesce;

/// what the user holds and drags (platform neutral like `coalesce`)
#[cfg(any(windows, target_os = "macos", test))]
mod hand;

/// which keys are down where (platform neutral like `coalesce`)
#[cfg(any(windows, test))]
mod keys;

#[cfg(windows)]
mod windows;

#[cfg(x11)]
mod x11;

/// fallback input capture (does not produce events)
mod dummy;

pub type CaptureHandle = u64;

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum CaptureEvent {
    /// capture on this capture handle is now active
    Begin,
    /// input event coming from capture handle
    Input(Event),
    /// The user pushes against the edge while the left button is down. Nothing is captured.
    /// Reported again only after the pointer has left the edge or the button was released.
    Pushed(Holder),
    /// The button of the last `Pushed` was released here, or [`InputCapture::cross`] is not
    /// possible. Nothing is captured.
    LetGo,
    /// While [`InputCapture::hold`] is on and nothing is captured (any more): whether the left
    /// button of this computer's own mouse is down. Reported once, then whenever it changes.
    /// `None`: events were missed, it is not known. The handle means nothing.
    Holds(Option<bool>),
}

/// whose hand holds the mouse buttons that are down
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Holder {
    /// this computer's own mouse or trackpad
    Own,
    /// the input that is emulated here for another device
    Peer,
}

impl Display for CaptureEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureEvent::Begin => write!(f, "begin capture"),
            CaptureEvent::Input(e) => write!(f, "{e}"),
            CaptureEvent::Pushed(_) => write!(f, "pushed with a button down"),
            CaptureEvent::LetGo => write!(f, "let go"),
            CaptureEvent::Holds(_) => write!(f, "the own left button"),
        }
    }
}

/// what goes with [`CaptureEvent::Holds`], which is about no position
#[cfg(any(windows, target_os = "macos"))]
const NO_POSITION: Position = Position::Left;

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq)]
pub enum Position {
    Left,
    Right,
    Top,
    Bottom,
}

impl Position {
    pub fn opposite(&self) -> Self {
        match self {
            Position::Left => Self::Right,
            Position::Right => Self::Left,
            Position::Top => Self::Bottom,
            Position::Bottom => Self::Top,
        }
    }
}

impl Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pos = match self {
            Position::Left => "left",
            Position::Right => "right",
            Position::Top => "top",
            Position::Bottom => "bottom",
        };
        write!(f, "{pos}")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    #[cfg(libei)]
    InputCapturePortal,
    #[cfg(layer_shell)]
    LayerShell,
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
            #[cfg(libei)]
            Backend::InputCapturePortal => write!(f, "input-capture-portal"),
            #[cfg(layer_shell)]
            Backend::LayerShell => write!(f, "layer-shell"),
            #[cfg(x11)]
            Backend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            Backend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            Backend::MacOs => write!(f, "MacOS"),
            Backend::Dummy => write!(f, "dummy"),
        }
    }
}

pub struct InputCapture {
    /// capture backend
    capture: Box<dyn Capture>,
    /// keys pressed by active capture
    pressed_keys: HashSet<scancode::Linux>,
    /// mouse buttons pressed by active capture
    pressed_buttons: HashSet<u32>,
    /// map from position to ids
    position_map: HashMap<Position, Vec<CaptureHandle>>,
    /// map from id to position
    id_map: HashMap<CaptureHandle, Position>,
    /// pending events
    pending: VecDeque<(CaptureHandle, CaptureEvent)>,
    /// when movement was captured, only kept for the debug log
    rhythm: rhythm::Rhythm,
}

fn log_rhythm(summary: Option<rhythm::Summary>) {
    if let Some(summary) = summary {
        log::debug!("movement captured: {summary}");
    }
}

/// identifies the window that portal dialogs are attached to
#[cfg(libei)]
pub use ashpd::WindowIdentifierType as WindowIdentifier;

/// no portal backend available -> there is never a window to attach to
#[cfg(not(libei))]
#[derive(Clone, Debug)]
pub enum WindowIdentifier {}

impl InputCapture {
    /// create a new client with the given id
    pub async fn create(&mut self, id: CaptureHandle, pos: Position) -> Result<(), CaptureError> {
        assert!(!self.id_map.contains_key(&id));

        self.id_map.insert(id, pos);

        if let Some(v) = self.position_map.get_mut(&pos) {
            v.push(id);
            Ok(())
        } else {
            self.position_map.insert(pos, vec![id]);
            self.capture.create(pos).await
        }
    }

    /// destroy the client with the given id, if it exists
    pub async fn destroy(&mut self, id: CaptureHandle) -> Result<(), CaptureError> {
        let pos = self
            .id_map
            .remove(&id)
            .expect("no position for this handle");

        log::debug!("destroying capture {id} @ {pos}");
        let remaining = self.position_map.get_mut(&pos).expect("id vector");
        remaining.retain(|&i| i != id);

        log::debug!("remaining ids @ {pos}: {remaining:?}");
        if remaining.is_empty() {
            log::debug!("destroying capture @ {pos} - no remaining ids");
            self.position_map.remove(&pos);
            self.capture.destroy(pos).await?;
        }
        Ok(())
    }

    /// release mouse
    pub async fn release(&mut self) -> Result<(), CaptureError> {
        self.pressed_keys.clear();
        self.pressed_buttons.clear();
        log_rhythm(self.rhythm.finish());
        self.capture.release().await
    }

    /// After a [`CaptureEvent::Pushed`]: capture as if the pointer had crossed without a button.
    /// The release of the button then comes as input. Answered by either `Begin` or `LetGo`.
    /// The file helper must have released the button for the system.
    pub fn cross(&mut self, id: CaptureHandle) {
        if let Some(&pos) = self.id_map.get(&id) {
            self.capture.cross(pos);
        }
    }

    /// Keep the pointer on this computer, until this is called with `false`. Meanwhile the
    /// own left button is reported, see [`CaptureEvent::Holds`].
    pub fn hold(&mut self, hold: bool) {
        self.capture.hold(hold);
    }

    /// Drain and return every key the capture has forwarded as
    /// down-but-not-up. The caller is expected to synthesize key-up
    /// events to the remote peer for each — otherwise the peer
    /// retains phantom-held keys after capture is released. The
    /// canonical case is the release-bind chord
    /// (Ctrl+Shift+Alt+Meta): the down events were sent while
    /// capture was active, but the matching up events arrive after
    /// the local tap has flipped to passthrough and never reach
    /// the peer.
    pub fn take_pressed_keys(&mut self) -> HashSet<scancode::Linux> {
        std::mem::take(&mut self.pressed_keys)
    }

    /// Drain and return every mouse button the capture has forwarded as
    /// down-but-not-up, like [`Self::take_pressed_keys`]: a drag that is
    /// still held when capture is released would otherwise stay held on the peer.
    pub fn take_pressed_buttons(&mut self) -> HashSet<u32> {
        std::mem::take(&mut self.pressed_buttons)
    }

    /// destroy the input capture
    pub async fn terminate(&mut self) -> Result<(), CaptureError> {
        self.capture.terminate().await
    }

    /// creates a new [`InputCapture`]
    pub async fn new(
        backend: Option<Backend>,
        window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
    ) -> Result<Self, CaptureCreationError> {
        let capture = create(backend, window_identifier).await?;
        Ok(Self {
            capture,
            id_map: Default::default(),
            pending: Default::default(),
            rhythm: Default::default(),
            position_map: Default::default(),
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
        })
    }

    /// check whether the given keys are pressed
    pub fn keys_pressed(&self, keys: &[scancode::Linux]) -> bool {
        keys.iter().all(|k| self.pressed_keys.contains(k))
    }

    fn update_pressed_keys(&mut self, key: u32, state: u8) {
        if let Ok(scancode) = scancode::Linux::try_from(key) {
            // never above trace: this is what the user types
            log::trace!("key: {key}, state: {state}, scancode: {scancode:?}");
            match state {
                1 => self.pressed_keys.insert(scancode),
                _ => self.pressed_keys.remove(&scancode),
            };
        }
    }
}

impl Stream for InputCapture {
    type Item = Result<(CaptureHandle, CaptureEvent), CaptureError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        if let Some(e) = self.pending.pop_front() {
            return Poll::Ready(Some(Ok(e)));
        }

        // ready
        let event = ready!(self.capture.poll_next_unpin(cx));

        // stream closed
        let event = match event {
            Some(e) => e,
            None => return Poll::Ready(None),
        };

        // error occurred
        let (pos, event) = match event {
            Ok(e) => e,
            Err(e) => return Poll::Ready(Some(Err(e))),
        };

        // about this computer, not about a client
        if matches!(event, CaptureEvent::Holds(_)) {
            return Poll::Ready(Some(Ok((CaptureHandle::MAX, event))));
        }

        // handle key presses
        if let CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key { key, state, .. })) = event {
            self.update_pressed_keys(key, state);
        }
        if let CaptureEvent::Input(Event::Pointer(PointerEvent::Button { button, state, .. })) =
            event
        {
            match state {
                0 => self.pressed_buttons.remove(&button),
                _ => self.pressed_buttons.insert(button),
            };
        }

        if matches!(
            event,
            CaptureEvent::Input(Event::Pointer(PointerEvent::Motion { .. }))
        ) && log::log_enabled!(log::Level::Debug)
        {
            let held = !self.pressed_buttons.is_empty();
            log_rhythm(self.rhythm.note(Instant::now(), held));
        }

        let len = self
            .position_map
            .get(&pos)
            .map(|ids| ids.len())
            .unwrap_or(0);

        match len {
            0 => Poll::Pending,
            1 => Poll::Ready(Some(Ok((
                self.position_map.get(&pos).expect("no id")[0],
                event,
            )))),
            _ => {
                let mut position_map = HashMap::new();
                swap(&mut self.position_map, &mut position_map);
                {
                    for &id in position_map.get(&pos).expect("position") {
                        self.pending.push_back((id, event));
                    }
                }
                swap(&mut self.position_map, &mut position_map);

                Poll::Ready(Some(Ok(self.pending.pop_front().expect("event"))))
            }
        }
    }
}

#[async_trait]
trait Capture: Stream<Item = Result<(Position, CaptureEvent), CaptureError>> + Unpin {
    /// create a new client with the given id
    async fn create(&mut self, pos: Position) -> Result<(), CaptureError>;

    /// destroy the client with the given id, if it exists
    async fn destroy(&mut self, pos: Position) -> Result<(), CaptureError>;

    /// release mouse
    async fn release(&mut self) -> Result<(), CaptureError>;

    /// see [`InputCapture::cross`]; only for backends that report `Pushed`
    fn cross(&mut self, _pos: Position) {}

    /// see [`InputCapture::hold`]
    fn hold(&mut self, _hold: bool) {}

    /// destroy the input capture
    async fn terminate(&mut self) -> Result<(), CaptureError>;
}

async fn create_backend(
    backend: Backend,
    _window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
) -> Result<Box<dyn Capture>, CaptureCreationError> {
    match backend {
        #[cfg(libei)]
        Backend::InputCapturePortal => Ok(Box::new(
            libei::LibeiInputCapture::new(_window_identifier).await?,
        )),
        #[cfg(layer_shell)]
        Backend::LayerShell => Ok(Box::new(layer_shell::LayerShellInputCapture::new()?)),
        #[cfg(x11)]
        Backend::X11 => Ok(Box::new(x11::X11InputCapture::new()?)),
        #[cfg(windows)]
        Backend::Windows => Ok(Box::new(windows::WindowsInputCapture::new())),
        #[cfg(target_os = "macos")]
        Backend::MacOs => Ok(Box::new(macos::MacOSInputCapture::new().await?)),
        Backend::Dummy => Ok(Box::new(dummy::DummyInputCapture::new())),
    }
}

async fn create(
    backend: Option<Backend>,
    window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
) -> Result<Box<dyn Capture>, CaptureCreationError> {
    if let Some(backend) = backend {
        let b = create_backend(backend, window_identifier).await;
        if b.is_ok() {
            log::info!("using capture backend: {backend}");
        }
        return b;
    }

    for backend in [
        #[cfg(libei)]
        Backend::InputCapturePortal,
        #[cfg(layer_shell)]
        Backend::LayerShell,
        #[cfg(x11)]
        Backend::X11,
        #[cfg(windows)]
        Backend::Windows,
        #[cfg(target_os = "macos")]
        Backend::MacOs,
    ] {
        match create_backend(backend, window_identifier.clone()).await {
            Ok(b) => {
                log::info!("using capture backend: {backend}");
                return Ok(b);
            }
            Err(e) if e.cancelled_by_user() => return Err(e),
            Err(e) => log::warn!("{backend} input capture backend unavailable: {e}"),
        }
    }
    Err(CaptureCreationError::NoAvailableBackend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use input_event::{BTN_LEFT, BTN_RIGHT, PointerEvent};
    use std::pin::Pin;
    use std::task::Context;

    /// backend that replays a fixed list of events
    struct Replay(VecDeque<CaptureEvent>);

    impl Stream for Replay {
        type Item = Result<(Position, CaptureEvent), CaptureError>;
        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(self.0.pop_front().map(|e| Ok((Position::Left, e))))
        }
    }

    #[async_trait]
    impl Capture for Replay {
        async fn create(&mut self, _: Position) -> Result<(), CaptureError> {
            Ok(())
        }
        async fn destroy(&mut self, _: Position) -> Result<(), CaptureError> {
            Ok(())
        }
        async fn release(&mut self) -> Result<(), CaptureError> {
            Ok(())
        }
        async fn terminate(&mut self) -> Result<(), CaptureError> {
            Ok(())
        }
    }

    fn button(button: u32, state: u32) -> CaptureEvent {
        CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
            time: 0,
            button,
            state,
        }))
    }

    #[tokio::test]
    async fn buttons_held_when_capture_is_released_can_be_taken() {
        let events = [
            button(BTN_LEFT, 1),
            button(BTN_RIGHT, 1),
            button(BTN_RIGHT, 0),
        ];
        let mut capture = InputCapture {
            capture: Box::new(Replay(events.into())),
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            position_map: HashMap::new(),
            id_map: HashMap::new(),
            pending: VecDeque::new(),
            rhythm: Default::default(),
        };
        capture.create(0, Position::Left).await.unwrap();
        for _ in 0..3 {
            capture.next().await.unwrap().unwrap();
        }
        // the right button went up again, the left one is a drag in progress
        assert_eq!(capture.take_pressed_buttons(), HashSet::from([BTN_LEFT]));
        assert!(capture.take_pressed_buttons().is_empty());
    }

    #[tokio::test]
    async fn release_forgets_pressed_buttons() {
        let mut capture = InputCapture {
            capture: Box::new(Replay([button(BTN_LEFT, 1)].into())),
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            position_map: HashMap::new(),
            id_map: HashMap::new(),
            pending: VecDeque::new(),
            rhythm: Default::default(),
        };
        capture.create(0, Position::Left).await.unwrap();
        capture.next().await.unwrap().unwrap();
        capture.release().await.unwrap();
        assert!(capture.take_pressed_buttons().is_empty());
    }
}
