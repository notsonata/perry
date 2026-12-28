use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env::VarError,
    fmt::Display,
    io,
    net::{IpAddr, SocketAddr},
    str::FromStr,
};
use thiserror::Error;

#[cfg(unix)]
use std::{
    env,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

mod connect;
mod connect_async;
pub mod layout;
mod listen;

pub use connect::{FrontendEventReader, FrontendRequestWriter, connect, try_connect};
pub use connect_async::{
    AsyncFrontendEventReader, AsyncFrontendRequestWriter, connect_async, finish,
};
pub use layout::Cell;
use layout::HERE;
pub use listen::AsyncFrontendListener;

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error(transparent)]
    SocketPath(#[from] SocketPathError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("connection timed out")]
    Timeout,
}

#[derive(Debug, Error)]
pub enum IpcListenerCreationError {
    #[error("could not determine socket-path: `{0}`")]
    SocketPath(#[from] SocketPathError),
    #[error("service already running!")]
    AlreadyRunning,
    #[error("failed to bind lan-mouse socket: `{0}`")]
    Bind(io::Error),
}

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("io error occured: `{0}`")]
    Io(#[from] io::Error),
    #[error("invalid json: `{0}`")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Connection(#[from] ConnectionError),
    #[error(transparent)]
    Listen(#[from] IpcListenerCreationError),
}

pub const DEFAULT_PORT: u16 = 4242;

#[derive(Debug, Default, Eq, Hash, PartialEq, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

impl Position {
    pub fn opposite(&self) -> Self {
        match self {
            Position::Left => Position::Right,
            Position::Right => Position::Left,
            Position::Top => Position::Bottom,
            Position::Bottom => Position::Top,
        }
    }
}

#[derive(Debug, Error)]
#[error("not a valid position: {pos}")]
pub struct PositionParseError {
    pos: String,
}

impl FromStr for Position {
    type Err = PositionParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            _ => Err(PositionParseError { pos: s.into() }),
        }
    }
}

impl Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Position::Left => "left",
                Position::Right => "right",
                Position::Top => "top",
                Position::Bottom => "bottom",
            }
        )
    }
}

impl TryFrom<&str> for Position {
    type Error = ();

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        match s {
            "left" => Ok(Position::Left),
            "right" => Ok(Position::Right),
            "top" => Ok(Position::Top),
            "bottom" => Ok(Position::Bottom),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Clone, Serialize, Deserialize)]
pub struct ClientConfig {
    /// hostname of this client
    pub hostname: Option<String>,
    /// fix ips, determined by the user
    pub fix_ips: Vec<IpAddr>,
    /// both active_addr and addrs can be None / empty so port needs to be stored seperately
    pub port: u16,
    /// position of a client on screen
    pub pos: Position,
    /// Perry: where it stands, if that is not right beside this computer at `pos`; see
    /// [`Self::cell`]
    #[serde(default)]
    pub cell: Option<Cell>,
    /// enter hook
    pub cmd: Option<String>,
    /// leave hook
    pub leave_cmd: Option<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            hostname: Default::default(),
            fix_ips: Default::default(),
            pos: Default::default(),
            cell: None,
            cmd: None,
            leave_cmd: None,
        }
    }
}

impl ClientConfig {
    /// Where it stands. A cell that is not at `pos` does not count: `pos` was changed alone.
    pub fn cell(&self) -> Cell {
        let cell = self.cell.filter(|cell| cell.side() == self.pos);
        cell.unwrap_or(HERE.beside(self.pos))
    }

    pub fn set_cell(&mut self, cell: Cell) {
        self.pos = cell.side();
        self.cell = (cell != HERE.beside(self.pos)).then_some(cell);
    }
}

pub type ClientHandle = u64;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ClientState {
    /// events should be sent to and received from the client
    pub active: bool,
    /// `active` address of the client, used to send data to.
    /// This should generally be the socket address where data
    /// was last received from.
    pub active_addr: Option<SocketAddr>,
    /// tracks whether or not the client is available for emulation
    pub alive: bool,
    /// ips from dns
    pub dns_ips: Vec<IpAddr>,
    /// all ip addresses associated with a particular client
    /// e.g. Laptops usually have at least an ethernet and a wifi port
    /// which have different ip addresses
    pub ips: HashSet<IpAddr>,
    /// client has pressed keys
    pub has_pressed_keys: bool,
    /// dns resolving in progress
    pub resolving: bool,
    /// Peer's build short commit hash from the [`Hello`] proto
    /// event. `None` means we haven't received a Hello yet — either
    /// the connection is fresh, or the peer is on an older build
    /// that predates the Hello event. The frontend uses this to
    /// soft-warn on version mismatch.
    pub peer_commit: Option<[u8; 8]>,
    /// Certificate fingerprint of the device that was last found at the client's address,
    /// saved with the client. `None` if there never was one.
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FrontendEvent {
    /// a client was created
    Created(ClientHandle, ClientConfig, ClientState),
    /// no such client
    NoSuchClient(ClientHandle),
    /// state changed
    State(ClientHandle, ClientConfig, ClientState),
    /// the client was deleted
    Deleted(ClientHandle),
    /// new port, reason of failure (if failed)
    PortChanged(u16, Option<String>),
    /// list of all clients, used for initial state synchronization
    Enumerate(Vec<(ClientHandle, ClientConfig, ClientState)>),
    /// an error occured
    Error(String),
    /// capture status
    CaptureStatus(Status),
    /// emulation status
    EmulationStatus(Status),
    /// whether this computer's keyboard and mouse currently control a client
    Controlling(bool),
    /// authorized public key fingerprints have been updated
    AuthorizedUpdated(HashMap<String, String>),
    /// public key fingerprint of this device
    PublicKeyFingerprint(String),
    /// what the devices call themselves
    DeviceNames {
        /// `None` if the user has not renamed this device
        own: Option<String>,
        /// what it is called then: the name of the computer
        #[serde(default)]
        computer: Option<String>,
        /// Names of allowed devices, by fingerprint. Those without one are not listed.
        given: HashMap<String, String>,
    },
    /// new device connected
    DeviceConnected {
        addr: SocketAddr,
        fingerprint: String,
    },
    /// incoming device entered the screen
    DeviceEntered {
        fingerprint: String,
        addr: SocketAddr,
        pos: Position,
    },
    /// incoming disconnected
    IncomingDisconnected(SocketAddr),
    /// failed connection attempt (approval for fingerprint required)
    ConnectionAttempt { fingerprint: String },
    /// whether clipboard text is shared with the peers
    ClipboardStatus(ClipboardStatus),
    /// how input from devices without settings of their own is treated here
    Incoming(IncomingSettings),
    /// what became of a [`FrontendRequest::SyncIncoming`], once for each of its clients
    IncomingSynced {
        id: u64,
        client: ClientHandle,
        result: SyncResult,
    },
    /// the last sync, after it and whenever a frontend asks for everything
    LastSync(LastSync),
    /// where the file helpers of connected, allowed devices can be reached, after every change
    /// and whenever a frontend asks for everything
    FilesPeers(Vec<HelperPeer>),
    /// the same for the helpers for sound
    MediaPeers(Vec<HelperPeer>),
    /// The left button is held at the edge to this device. If files are being dragged, the file
    /// helper takes them over and answers with [`FrontendRequest::TakeDrag`] within 2 s.
    DragAtEdge { drag: u64, fingerprint: String },
    /// a device comes over with a drag
    DragArrived { drag: u64, fingerprint: String },
    /// The drag is over. On the device it arrived at, the file helper cancels it and answers with
    /// [`FrontendRequest::DragEnded`] within 200 ms, or it may be dropped. Where it came from, this
    /// says that a [`FrontendRequest::TakeDrag`] came too late, or that the pointer came back
    /// before the button was released.
    DragCancelled { drag: u64 },
}

/// a device whose helper for something is ready
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HelperPeer {
    pub fingerprint: String,
    /// the address it is connected from or at
    pub addr: IpAddr,
    /// where its helper listens, 0 if it only connects to others
    pub port: u16,
    /// what the user calls it
    pub name: String,
}

/// The last time input settings were synced with other devices, in either direction.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LastSync {
    /// They came from the device. Otherwise they were sent to it.
    pub received: bool,
    /// seconds since 1970, UTC
    pub at: u64,
    /// names of the devices
    pub synced: Vec<String>,
    /// names of those it did not work with
    pub failed: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SyncResult {
    /// the client uses the settings and has saved them
    Applied,
    /// also if it is switched off here, or was changed meanwhile
    NotReachable,
    /// it runs a version that cannot receive settings
    TooOld,
    /// it does not allow this device, or could not use or save the settings
    Refused,
}

/// How input from other devices is treated on this computer: `[incoming.default]`.
///
/// The app and a service of another version may list different settings: those missing are the
/// default, so that the two can still talk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IncomingSettings {
    /// the sender's modifier => the one pressed here; those not listed stay as they are
    pub remap: BTreeMap<ModifierKey, ModifierKey>,
    pub invert_scroll_vertical: bool,
    pub invert_scroll_horizontal: bool,
    /// 0.1 to 10
    pub scroll_speed: f64,
    /// 0.1 to 10
    pub pointer_speed: f64,
    /// scroll like a touchpad where the system supports it (Windows 11)
    pub touchpad_scroll: bool,
    /// fill in movement while something is dragged (Windows only)
    pub smooth_drag: bool,
}

impl Default for IncomingSettings {
    fn default() -> Self {
        Self {
            remap: BTreeMap::new(),
            invert_scroll_vertical: false,
            invert_scroll_horizontal: false,
            scroll_speed: 1.,
            pointer_speed: 1.,
            touchpad_scroll: true,
            smooth_drag: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum ModifierKey {
    Ctrl,
    Shift,
    Alt,
    /// Command or the Windows key
    Meta,
}

#[derive(Debug, PartialEq, Clone, Serialize, Deserialize)]
pub enum FrontendRequest {
    /// activate/deactivate client
    Activate(ClientHandle, bool),
    /// add a new client
    Create,
    /// change the listen port (recreate udp listener)
    ChangePort(u16),
    /// remove a client
    Delete(ClientHandle),
    /// request an enumeration of all clients
    Enumerate(),
    /// resolve dns
    ResolveDns(ClientHandle),
    /// update hostname
    UpdateHostname(ClientHandle, Option<String>),
    /// update port
    UpdatePort(ClientHandle, u16),
    /// update position
    UpdatePosition(ClientHandle, Position),
    /// Perry: Use exactly these clients, and have them stand like this. The other devices are
    /// told as well.
    Arrange(Vec<(ClientHandle, Cell)>),
    /// update fix-ips
    UpdateFixIps(ClientHandle, Vec<IpAddr>),
    /// request reenabling input capture
    EnableCapture,
    /// request reenabling input emulation
    EnableEmulation,
    /// synchronize all state
    Sync,
    /// authorize fingerprint (description, fingerprint)
    AuthorizeKey(String, String),
    /// remove fingerprint (fingerprint)
    RemoveAuthorizedKey(String),
    /// change the hook command
    UpdateEnterHook(u64, Option<String>),
    /// change the leave hook command
    UpdateLeaveHook(u64, Option<String>),
    /// save config file
    SaveConfiguration,
    /// window identifier used to present input-capture / remote-desktop prompts.
    /// The frontend always sends this once on startup (`None` if no handle is
    /// available on this platform) so a service started with `--wait-for-window`
    /// does not block forever. `None` also clears a previously sent identifier,
    /// e.g. once the window was closed and its handle became invalid.
    WindowIdentifier(Option<WindowIdentifier>),
    /// share clipboard text with the peers, or stop doing so
    ShareClipboard(bool),
    /// change `[incoming.default]`; values out of range are refused with an `Error`
    SetIncoming(IncomingSettings),
    /// Call this device so on all devices, or with `None` by the name of the computer.
    SetName(Option<String>),
    /// Replace `[incoming.default]` of these clients by `settings`, which are what the user
    /// confirmed. `id` is chosen by the frontend and comes back with each
    /// [`FrontendEvent::IncomingSynced`].
    SyncIncoming {
        id: u64,
        settings: IncomingSettings,
        targets: Vec<SyncTarget>,
    },
    /// Perry's file helper is ready, or (`None`) not any more. `port` is where it listens for
    /// other devices, 0 if they cannot connect to it. The end of the connection this came over
    /// counts as `None`.
    FilesReady(Option<u16>),
    /// the same for Perry's helper for sound
    MediaReady(Option<u16>),
    /// Files are dragged and have been taken over, and the button has been released for the
    /// system: go to the other device with them.
    TakeDrag { drag: u64 },
    /// it is none of files: nothing happens
    LeaveDrag { drag: u64 },
    /// the card is under the pointer: press the button
    DragReady { drag: u64 },
    /// the native drag runs
    DragRuns { drag: u64 },
    /// dropped or cancelled: nothing is held back for it any more
    DragEnded { drag: u64 },
}

/// A client, as the user saw it when they chose it. If its handle belongs to another device
/// by the time the request is handled, that one gets nothing.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SyncTarget {
    pub client: ClientHandle,
    pub hostname: Option<String>,
    pub port: u16,
    pub fix_ips: Vec<IpAddr>,
    /// the device it was shown as, if that was known: nobody else gets the settings
    pub fingerprint: Option<String>,
}

impl SyncTarget {
    pub fn new(client: ClientHandle, config: &ClientConfig, fingerprint: Option<String>) -> Self {
        Self {
            client,
            hostname: config.hostname.clone(),
            port: config.port,
            fix_ips: config.fix_ips.clone(),
            fingerprint,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowIdentifier {
    Wayland(String),
    X11(u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Status {
    #[default]
    Disabled,
    Enabled,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ClipboardStatus {
    /// not on this system
    Unsupported,
    Disabled,
    Enabled,
    /// Switched on, but the system does not let the service read the clipboard.
    /// Texts from peers are still received.
    AccessDenied,
}

impl From<Status> for bool {
    fn from(status: Status) -> Self {
        match status {
            Status::Enabled => true,
            Status::Disabled => false,
        }
    }
}

#[cfg(unix)]
const LAN_MOUSE_SOCKET_NAME: &str = "lan-mouse-socket.sock";

#[derive(Debug, Error)]
pub enum SocketPathError {
    #[error("could not determine $XDG_RUNTIME_DIR: `{0}`")]
    XdgRuntimeDirNotFound(VarError),
    #[error("could not determine $HOME: `{0}`")]
    HomeDirNotFound(VarError),
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn default_socket_path() -> Result<PathBuf, SocketPathError> {
    let xdg_runtime_dir =
        env::var("XDG_RUNTIME_DIR").map_err(SocketPathError::XdgRuntimeDirNotFound)?;
    Ok(Path::new(xdg_runtime_dir.as_str()).join(LAN_MOUSE_SOCKET_NAME))
}

#[cfg(all(unix, target_os = "macos"))]
pub fn default_socket_path() -> Result<PathBuf, SocketPathError> {
    let home = env::var("HOME").map_err(SocketPathError::HomeDirNotFound)?;
    Ok(Path::new(home.as_str())
        .join("Library")
        .join("Caches")
        .join(LAN_MOUSE_SOCKET_NAME))
}

/// Check if a lan-mouse service is already running by probing the IPC socket.
#[cfg(unix)]
pub fn is_service_running() -> bool {
    let Ok(socket_path) = default_socket_path() else {
        return false;
    };
    std::os::unix::net::UnixStream::connect(socket_path).is_ok()
}

/// Check if a lan-mouse service is already running by probing the IPC socket.
#[cfg(windows)]
pub fn is_service_running() -> bool {
    std::net::TcpStream::connect("127.0.0.1:5252").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_of_a_version_with_fewer_of_them() {
        let settings = IncomingSettings {
            pointer_speed: 2.,
            ..Default::default()
        };
        let mut json = serde_json::to_value(&settings).unwrap();
        assert!(
            json.as_object_mut()
                .unwrap()
                .remove("smooth_drag")
                .is_some()
        );
        let read: IncomingSettings = serde_json::from_value(json).unwrap();
        assert_eq!(read, settings);
    }
}
