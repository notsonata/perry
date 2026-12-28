use crate::capture_test::TestCaptureArgs;
use crate::emulation_test::TestEmulationArgs;
use clap::{Parser, Subcommand, ValueEnum};
use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::env::{self, VarError};
use std::fmt::Display;
use std::fs::{self, File};
use std::io::Write;
use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{collections::HashSet, io};
use thiserror::Error;
use toml;
use toml_edit::DocumentMut;

use input_emulation::{Modifier, PeerSettings};
use lan_mouse_cli::CliArgs;
use lan_mouse_ipc::{Cell, DEFAULT_PORT, IncomingSettings, ModifierKey, Position};

use input_event::scancode::{
    self,
    Linux::{KeyLeftAlt, KeyLeftCtrl, KeyLeftMeta, KeyLeftShift},
};

use shadow_rs::shadow;

shadow!(build);

/// Local build's 8-byte ASCII short commit hash, suitable for use
/// in [`lan_mouse_proto::ProtoEvent::Hello`]. Pads with `'?'` if
/// shadow_rs returns an unexpected length so the field is always
/// well-formed on the wire.
pub fn local_commit() -> [u8; 8] {
    let bytes = build::SHORT_COMMIT.as_bytes();
    let mut out = [b'?'; 8];
    let n = bytes.len().min(8);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

const CONFIG_FILE_NAME: &str = "config.toml";
const CERT_FILE_NAME: &str = "lan-mouse.pem";

pub(crate) fn default_path() -> Result<PathBuf, VarError> {
    #[cfg(unix)]
    let default_path = {
        let xdg_config_home =
            env::var("XDG_CONFIG_HOME").unwrap_or(format!("{}/.config", env::var("HOME")?));
        format!("{xdg_config_home}/lan-mouse/")
    };

    #[cfg(not(unix))]
    let default_path = {
        let app_data =
            env::var("LOCALAPPDATA").unwrap_or(format!("{}/.config", env::var("USERPROFILE")?));
        format!("{app_data}\\lan-mouse\\")
    };
    Ok(PathBuf::from(default_path))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
struct ConfigToml {
    capture_backend: Option<CaptureBackend>,
    emulation_backend: Option<EmulationBackend>,
    port: Option<u16>,
    release_bind: Option<Vec<scancode::Linux>>,
    cert_path: Option<PathBuf>,
    /// Perry: what this device is called, instead of the name of the computer
    name: Option<String>,
    /// Perry: share clipboard text with authorized peers (default: true)
    clipboard: Option<bool>,
    /// Perry: when the user last changed how the devices stand, in milliseconds since 1970,
    /// see [`crate::shared_layout`]
    arranged_at: Option<u64>,
    clients: Option<Vec<TomlClient>>,
    authorized_fingerprints: Option<HashMap<String, String>>,
    /// Perry: how input from each sending peer is transformed on this machine.
    /// Keys are `default` or a certificate fingerprint. A real field (not a
    /// passthrough), because `write_back` drops everything the structs do not
    /// know.
    #[serde(default, deserialize_with = "deserialize_incoming")]
    incoming: Option<BTreeMap<String, TomlIncomingPeer>>,
    /// Perry: what the allowed devices call themselves, by certificate fingerprint. Written
    /// by the service; a name typed by the user goes to `authorized_fingerprints`.
    device_names: Option<BTreeMap<String, String>>,
}

/// settings table name used for peers without an entry of their own
const INCOMING_DEFAULT: &str = "default";

/// `[incoming.default]` or `[incoming."<fingerprint>"]`
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct TomlIncomingPeer {
    /// modifier remap, e.g. `{ meta = "ctrl", ctrl = "meta" }`
    remap: Option<BTreeMap<ModifierName, ModifierName>>,
    invert_scroll_vertical: Option<bool>,
    invert_scroll_horizontal: Option<bool>,
    /// factor for scroll distances
    #[serde(default, deserialize_with = "deserialize_scroll_speed")]
    scroll_speed: Option<f64>,
    /// factor for pointer movement
    #[serde(default, deserialize_with = "deserialize_pointer_speed")]
    pointer_speed: Option<f64>,
    /// trackpad scrolling as a precision touchpad on Windows; `false` makes wheel events
    /// (default `true`)
    touchpad_scroll: Option<bool>,
    /// fill in movement while the sender drags, on Windows (default `false`)
    smooth_drag: Option<bool>,
}

/// Limits for `scroll_speed` and `pointer_speed`; a typo should not make them unusable.
const SPEED_FACTOR: RangeInclusive<f64> = 0.1..=10.0;

fn deserialize_speed_factor<'de, D>(deserializer: D, name: &str) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let speed = Option::<f64>::deserialize(deserializer)?;
    match speed {
        Some(speed) if !SPEED_FACTOR.contains(&speed) => Err(serde::de::Error::custom(format!(
            "{name} must be between {} and {}",
            SPEED_FACTOR.start(),
            SPEED_FACTOR.end()
        ))),
        speed => Ok(speed),
    }
}

fn deserialize_scroll_speed<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_speed_factor(deserializer, "scroll_speed")
}

fn deserialize_pointer_speed<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_speed_factor(deserializer, "pointer_speed")
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum ModifierName {
    Ctrl,
    Shift,
    Alt,
    Meta,
}

impl From<ModifierName> for Modifier {
    fn from(name: ModifierName) -> Self {
        match name {
            ModifierName::Ctrl => Modifier::Ctrl,
            ModifierName::Shift => Modifier::Shift,
            ModifierName::Alt => Modifier::Alt,
            ModifierName::Meta => Modifier::Meta,
        }
    }
}

impl From<ModifierName> for ModifierKey {
    fn from(name: ModifierName) -> Self {
        match name {
            ModifierName::Ctrl => ModifierKey::Ctrl,
            ModifierName::Shift => ModifierKey::Shift,
            ModifierName::Alt => ModifierKey::Alt,
            ModifierName::Meta => ModifierKey::Meta,
        }
    }
}

impl From<ModifierKey> for ModifierName {
    fn from(key: ModifierKey) -> Self {
        match key {
            ModifierKey::Ctrl => ModifierName::Ctrl,
            ModifierKey::Shift => ModifierName::Shift,
            ModifierKey::Alt => ModifierName::Alt,
            ModifierKey::Meta => ModifierName::Meta,
        }
    }
}

impl From<&TomlIncomingPeer> for IncomingSettings {
    fn from(peer: &TomlIncomingPeer) -> Self {
        let default = Self::default();
        Self {
            remap: peer
                .remap
                .iter()
                .flatten()
                .map(|(from, to)| ((*from).into(), (*to).into()))
                .collect(),
            invert_scroll_vertical: peer.invert_scroll_vertical.unwrap_or(false),
            invert_scroll_horizontal: peer.invert_scroll_horizontal.unwrap_or(false),
            scroll_speed: peer.scroll_speed.unwrap_or(default.scroll_speed),
            pointer_speed: peer.pointer_speed.unwrap_or(default.pointer_speed),
            touchpad_scroll: peer.touchpad_scroll.unwrap_or(default.touchpad_scroll),
            smooth_drag: peer.smooth_drag.unwrap_or(default.smooth_drag),
        }
    }
}

impl TryFrom<IncomingSettings> for TomlIncomingPeer {
    type Error = String;

    /// Settings at their default are left out.
    fn try_from(settings: IncomingSettings) -> Result<Self, String> {
        for (name, speed) in [
            ("scroll_speed", settings.scroll_speed),
            ("pointer_speed", settings.pointer_speed),
        ] {
            if !SPEED_FACTOR.contains(&speed) {
                return Err(format!(
                    "{name} must be between {} and {}",
                    SPEED_FACTOR.start(),
                    SPEED_FACTOR.end()
                ));
            }
        }
        let default = IncomingSettings::default();
        let remap = settings
            .remap
            .into_iter()
            .filter(|(from, to)| from != to)
            .map(|(from, to)| (from.into(), to.into()))
            .collect::<BTreeMap<_, _>>();
        Ok(Self {
            remap: (!remap.is_empty()).then_some(remap),
            invert_scroll_vertical: settings.invert_scroll_vertical.then_some(true),
            invert_scroll_horizontal: settings.invert_scroll_horizontal.then_some(true),
            scroll_speed: (settings.scroll_speed != default.scroll_speed)
                .then_some(settings.scroll_speed),
            pointer_speed: (settings.pointer_speed != default.pointer_speed)
                .then_some(settings.pointer_speed),
            touchpad_scroll: (settings.touchpad_scroll != default.touchpad_scroll)
                .then_some(settings.touchpad_scroll),
            smooth_drag: (settings.smooth_drag != default.smooth_drag)
                .then_some(settings.smooth_drag),
        })
    }
}

impl From<&TomlIncomingPeer> for PeerSettings {
    fn from(peer: &TomlIncomingPeer) -> Self {
        PeerSettings::new(
            peer.remap
                .iter()
                .flatten()
                .map(|(from, to)| ((*from).into(), (*to).into())),
            peer.invert_scroll_vertical.unwrap_or(false),
            peer.invert_scroll_horizontal.unwrap_or(false),
        )
        .with_scroll_speed(peer.scroll_speed.unwrap_or(1.))
        .with_pointer_speed(peer.pointer_speed.unwrap_or(1.))
        .with_touchpad_scroll(peer.touchpad_scroll.unwrap_or(true))
        .with_smooth_drag(peer.smooth_drag.unwrap_or(false))
    }
}

/// Normalize a fingerprint to the format of `authorized_fingerprints`
/// (what `crypto::generate_fingerprint` produces): 32 lowercase hex bytes
/// separated by colons.
fn normalize_fingerprint(fingerprint: &str) -> Option<String> {
    let fingerprint = fingerprint.to_ascii_lowercase();
    let groups = fingerprint.split(':').collect::<Vec<_>>();
    let valid = groups.len() == 32
        && groups
            .iter()
            .all(|g| g.len() == 2 && g.bytes().all(|b| b.is_ascii_hexdigit()));
    valid.then_some(fingerprint)
}

fn deserialize_incoming<'de, D>(
    deserializer: D,
) -> Result<Option<BTreeMap<String, TomlIncomingPeer>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    let Some(table) = Option::<BTreeMap<String, TomlIncomingPeer>>::deserialize(deserializer)?
    else {
        return Ok(None);
    };
    let mut normalized = BTreeMap::new();
    for (name, peer) in table {
        let key = if name == INCOMING_DEFAULT {
            name
        } else {
            normalize_fingerprint(&name).ok_or_else(|| {
                D::Error::custom(format!(
                    "invalid key `{name}` in [incoming]: expected `{INCOMING_DEFAULT}` or a \
                     sha256 certificate fingerprint like `ab:cd:...` (32 colon-separated hex bytes)"
                ))
            })?
        };
        if normalized.insert(key.clone(), peer).is_some() {
            return Err(D::Error::custom(format!(
                "duplicate fingerprint `{key}` in [incoming]"
            )));
        }
    }
    Ok(Some(normalized))
}

/// How input from each sending peer is transformed on this machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IncomingConfig {
    /// for peers without an entry of their own
    default: PeerSettings,
    /// by certificate fingerprint; replaces `default` for that peer
    peers: HashMap<String, PeerSettings>,
}

impl IncomingConfig {
    /// the settings for the peer with the given certificate fingerprint
    pub fn settings_for(&self, fingerprint: &str) -> PeerSettings {
        self.peers
            .get(&fingerprint.to_ascii_lowercase())
            .unwrap_or(&self.default)
            .clone()
    }
}

impl From<&BTreeMap<String, TomlIncomingPeer>> for IncomingConfig {
    fn from(table: &BTreeMap<String, TomlIncomingPeer>) -> Self {
        let mut config = IncomingConfig::default();
        for (name, peer) in table {
            if name == INCOMING_DEFAULT {
                config.default = peer.into();
            } else {
                config.peers.insert(name.clone(), peer.into());
            }
        }
        config
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
struct TomlClient {
    hostname: Option<String>,
    host_name: Option<String>,
    ips: Option<Vec<IpAddr>>,
    port: Option<u16>,
    position: Option<Position>,
    /// Perry: columns to the right and rows below, if it is not right beside this computer
    cell: Option<(i32, i32)>,
    activate_on_startup: Option<bool>,
    enter_hook: Option<String>,
    leave_hook: Option<String>,
    /// Perry: which device it is, as found when connecting to it
    fingerprint: Option<String>,
}

impl TomlClient {
    fn is_same_device(&self, other: &Self) -> bool {
        let address = |c: &Self| {
            let ConfigClient {
                ips,
                hostname,
                port,
                pos,
                ..
            } = c.clone().into();
            (ips, hostname, port, pos)
        };
        address(self) == address(other)
    }
}

impl ConfigToml {
    fn new(path: &Path) -> Result<ConfigToml, ConfigError> {
        let config = fs::read_to_string(path)?;
        Ok(toml::from_str::<_>(&config)?)
    }
}

#[derive(Parser, Debug)]
#[command(author, version=build::CLAP_LONG_VERSION, about, long_about = None)]
struct Args {
    /// the listen port for lan-mouse
    #[arg(short, long)]
    port: Option<u16>,

    /// wait for a window to overlay the capture / emulation dialogs
    /// used internally
    #[arg(long, hide = true)]
    pub(crate) wait_for_window: bool,

    /// non-default config file location
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// capture backend override
    #[arg(long)]
    capture_backend: Option<CaptureBackend>,

    /// emulation backend override
    #[arg(long)]
    emulation_backend: Option<EmulationBackend>,

    /// path to non-default certificate location
    #[arg(long)]
    cert_path: Option<PathBuf>,

    /// subcommands
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Clone, Debug, Eq, PartialEq)]
pub enum Command {
    /// test input emulation
    TestEmulation(TestEmulationArgs),
    /// test input capture
    TestCapture(TestCaptureArgs),
    /// Lan Mouse commandline interface
    Cli(CliArgs),
    /// run in daemon mode
    Daemon,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum CaptureBackend {
    #[cfg(libei_capture)]
    #[serde(rename = "input-capture-portal")]
    InputCapturePortal,
    #[cfg(layer_shell_capture)]
    #[serde(rename = "layer-shell")]
    LayerShell,
    #[cfg(x11_capture)]
    #[serde(rename = "x11")]
    X11,
    #[cfg(windows)]
    #[serde(rename = "windows")]
    Windows,
    #[cfg(target_os = "macos")]
    #[serde(rename = "macos")]
    MacOs,
    #[serde(rename = "dummy")]
    Dummy,
}

impl Display for CaptureBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(libei_capture)]
            CaptureBackend::InputCapturePortal => write!(f, "input-capture-portal"),
            #[cfg(layer_shell_capture)]
            CaptureBackend::LayerShell => write!(f, "layer-shell"),
            #[cfg(x11_capture)]
            CaptureBackend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            CaptureBackend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            CaptureBackend::MacOs => write!(f, "MacOS"),
            CaptureBackend::Dummy => write!(f, "dummy"),
        }
    }
}

impl From<CaptureBackend> for input_capture::Backend {
    fn from(backend: CaptureBackend) -> Self {
        match backend {
            #[cfg(libei_capture)]
            CaptureBackend::InputCapturePortal => Self::InputCapturePortal,
            #[cfg(layer_shell_capture)]
            CaptureBackend::LayerShell => Self::LayerShell,
            #[cfg(x11_capture)]
            CaptureBackend::X11 => Self::X11,
            #[cfg(windows)]
            CaptureBackend::Windows => Self::Windows,
            #[cfg(target_os = "macos")]
            CaptureBackend::MacOs => Self::MacOs,
            CaptureBackend::Dummy => Self::Dummy,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum EmulationBackend {
    #[cfg(wlroots_emulation)]
    #[serde(rename = "wlroots")]
    Wlroots,
    #[cfg(libei_emulation)]
    #[serde(rename = "libei")]
    Libei,
    #[cfg(rdp_emulation)]
    #[serde(rename = "xdp")]
    Xdp,
    #[cfg(x11_emulation)]
    #[serde(rename = "x11")]
    X11,
    #[cfg(windows)]
    #[serde(rename = "windows")]
    Windows,
    #[cfg(target_os = "macos")]
    #[serde(rename = "macos")]
    MacOs,
    #[serde(rename = "dummy")]
    Dummy,
}

impl From<EmulationBackend> for input_emulation::Backend {
    fn from(backend: EmulationBackend) -> Self {
        match backend {
            #[cfg(wlroots_emulation)]
            EmulationBackend::Wlroots => Self::Wlroots,
            #[cfg(libei_emulation)]
            EmulationBackend::Libei => Self::Libei,
            #[cfg(rdp_emulation)]
            EmulationBackend::Xdp => Self::Xdp,
            #[cfg(x11_emulation)]
            EmulationBackend::X11 => Self::X11,
            #[cfg(windows)]
            EmulationBackend::Windows => Self::Windows,
            #[cfg(target_os = "macos")]
            EmulationBackend::MacOs => Self::MacOs,
            EmulationBackend::Dummy => Self::Dummy,
        }
    }
}

impl Display for EmulationBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(wlroots_emulation)]
            EmulationBackend::Wlroots => write!(f, "wlroots"),
            #[cfg(libei_emulation)]
            EmulationBackend::Libei => write!(f, "libei"),
            #[cfg(rdp_emulation)]
            EmulationBackend::Xdp => write!(f, "xdg-desktop-portal"),
            #[cfg(x11_emulation)]
            EmulationBackend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            EmulationBackend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            EmulationBackend::MacOs => write!(f, "macos"),
            EmulationBackend::Dummy => write!(f, "dummy"),
        }
    }
}

#[derive(Debug)]
pub struct Config {
    /// command line arguments
    args: Args,
    /// path to the certificate file used
    cert_path: PathBuf,
    /// path to the config file used
    config_path: PathBuf,
    /// path to config directory (parent of above)
    config_dir: PathBuf,
    /// the (optional) toml config and it's path
    config_toml: Option<ConfigToml>,
    /// filesystem watcher
    watcher: notify::RecommendedWatcher,
    /// channel for filesystem events
    watch_rx: tokio::sync::mpsc::UnboundedReceiver<Result<notify::Event, notify::Error>>,
    /// When a change to the config file was seen, the time at which it is read.
    /// Kept here (not in `changed`) so that dropping the `changed` future in a
    /// `select!` does not lose a pending reload.
    reload_at: Option<tokio::time::Instant>,
    /// The content of an invalid file that the frontends were told about, so that the
    /// same mistake is not reported again.
    reported_invalid: Option<Vec<u8>>,
    /// see [`Config::problem`]
    problem: Option<String>,
    /// the content of the file as it was last read or written
    on_disk: Vec<u8>,
}

/// What [`Config::changed`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Reload {
    /// the config was replaced by the file's
    Changed,
    /// The file has a mistake and is ignored; what to tell the user.
    Invalid(String),
}

/// A save is often several events (temp file, write, rename, metadata); the
/// file is read once this long after the last of them.
const RELOAD_DEBOUNCE: Duration = Duration::from_millis(200);

pub struct ConfigClient {
    pub ips: HashSet<IpAddr>,
    pub hostname: Option<String>,
    pub port: u16,
    pub pos: Position,
    /// see [`lan_mouse_ipc::ClientConfig::cell`]
    pub cell: Option<Cell>,
    pub active: bool,
    pub enter_hook: Option<String>,
    pub leave_hook: Option<String>,
    pub fingerprint: Option<String>,
}

impl From<TomlClient> for ConfigClient {
    fn from(toml: TomlClient) -> Self {
        let active = toml.activate_on_startup.unwrap_or(false);
        let enter_hook = toml.enter_hook;
        let leave_hook = toml.leave_hook;
        let hostname = toml.hostname;
        let ips = HashSet::from_iter(toml.ips.into_iter().flatten());
        let port = toml.port.unwrap_or(DEFAULT_PORT);
        let cell = toml.cell.map(|(x, y)| Cell::new(x, y));
        let side = cell.map(Cell::side);
        let pos = toml.position.or(side).unwrap_or_default();
        let fingerprint = toml.fingerprint.and_then(|f| normalize_fingerprint(&f));
        Self {
            ips,
            hostname,
            port,
            pos,
            cell,
            active,
            enter_hook,
            leave_hook,
            fingerprint,
        }
    }
}

impl From<ConfigClient> for TomlClient {
    fn from(client: ConfigClient) -> Self {
        let hostname = client.hostname;
        let host_name = None;
        let mut ips = client.ips.into_iter().collect::<Vec<_>>();
        ips.sort();
        let ips = Some(ips);
        let port = if client.port == DEFAULT_PORT {
            None
        } else {
            Some(client.port)
        };
        let position = Some(client.pos);
        let activate_on_startup = if client.active { Some(true) } else { None };
        let enter_hook = client.enter_hook;
        let leave_hook = client.leave_hook;
        Self {
            hostname,
            host_name,
            ips,
            port,
            position,
            cell: client.cell.map(|cell| (cell.x, cell.y)),
            activate_on_startup,
            enter_hook,
            leave_hook,
            fingerprint: client.fingerprint,
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error(transparent)]
    Toml(#[from] toml::de::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Var(#[from] VarError),
    #[error(transparent)]
    Watcher(#[from] notify::Error),
}

const DEFAULT_RELEASE_KEYS: [scancode::Linux; 4] =
    [KeyLeftCtrl, KeyLeftShift, KeyLeftMeta, KeyLeftAlt];

/// Name of the log file for the command we were started with, `None` for
/// commands that do not keep running.
#[cfg(windows)]
pub(crate) fn log_name() -> Option<&'static str> {
    match Args::try_parse().ok()?.command {
        None => Some("gui"),
        Some(Command::Daemon) => Some("daemon"),
        Some(_) => None,
    }
}

impl Config {
    pub fn new() -> Result<Self, ConfigError> {
        Self::from_args(Args::parse())
    }

    fn from_args(args: Args) -> Result<Self, ConfigError> {
        // --config <file> overrules default location
        let config_path = args
            .config
            .clone()
            .unwrap_or(default_path()?.join(CONFIG_FILE_NAME));
        let config_dir = config_path
            .parent()
            .expect("config directory")
            .to_path_buf();

        // Ensure the config directory exists and write a default config file
        // if none is present. Runs on every Config::new(), regardless of which
        // entry path (GUI main, spawned daemon, CLI, test commands) we're on,
        // so a fresh Mac never hits "No such file or directory" on config.toml
        // and notify::Watcher (which requires the dir to exist on macOS
        // FSEvents and some Linux backends) has a concrete path to watch.
        fs::create_dir_all(&config_dir)?;
        if !config_path.exists() {
            let default_toml = toml::to_string_pretty(&ConfigToml::default())
                .expect("default ConfigToml serialization cannot fail");
            fs::write(&config_path, default_toml)?;
        }

        let (mut reported_invalid, mut problem) = (None, None);
        let on_disk = fs::read(&config_path).unwrap_or_default();
        let config_toml = match ConfigToml::new(&config_path) {
            Err(e) => {
                log::warn!("{config_path:?}: {e}");
                log::warn!("Continuing without config file ...");
                // the next `write_back` replaces the file with what is left in
                // memory, so a typo would otherwise cost the whole config
                let copy = keep_copy(&config_path);
                let file = fs::read(&config_path).unwrap_or_default();
                problem = Some(describe_mistake(&file, STARTED_WITHOUT, copy.as_deref()));
                reported_invalid = Some(file);
                None
            }
            Ok(c) => Some(c),
        };

        // --cert-path <file> overrules default location
        let cert_path = args
            .cert_path
            .clone()
            .or(config_toml.as_ref().and_then(|c| c.cert_path.clone()))
            .unwrap_or(default_path()?.join(CERT_FILE_NAME));

        // Unbounded: on macOS, `unwatch` waits until the watcher's thread is idle. If that
        // thread waited for room in a channel which only the caller of `unwatch` empties, both
        // would wait forever, and with them all input.
        let (tx, watch_rx) = tokio::sync::mpsc::unbounded_channel();
        let watcher = RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            notify::Config::default(),
        )?;
        let mut config = Config {
            args,
            cert_path,
            config_path,
            config_dir,
            config_toml,
            watcher,
            watch_rx,
            reload_at: None,
            reported_invalid,
            problem,
            on_disk,
        };
        config.watch()?;
        Ok(config)
    }

    fn watch(&mut self) -> Result<(), notify::Error> {
        self.watcher
            .watch(&self.config_dir, notify::RecursiveMode::NonRecursive)?;
        Ok(())
    }

    fn unwatch(&mut self) -> Result<(), notify::Error> {
        self.watcher.unwatch(&self.config_dir)?;
        Ok(())
    }

    /// Resolves once the config file was changed on disk (and differs from what
    /// is loaded), or has a mistake that was not reported yet. Cancel safe.
    ///
    /// Editors save in place or by writing a temp file and renaming it over the
    /// config, so create, data and rename events all count. A save is read once,
    /// after things have been quiet for [`RELOAD_DEBOUNCE`]. A file that is
    /// missing or empty keeps the current config; one that is not valid keeps it as well,
    /// but is reported once.
    pub async fn changed(&mut self) -> Result<Reload, notify::Error> {
        loop {
            let event = match self.reload_at {
                Some(at) => tokio::select! {
                    event = self.watch_rx.recv() => event,
                    _ = tokio::time::sleep_until(at) => {
                        self.reload_at = None;
                        match self.read_settled() {
                            Ok(Some(reload)) => return Ok(reload),
                            Ok(None) => {}
                            Err(e) => log::warn!(
                                "could not reload {:?}, keeping the current config: {e}",
                                self.config_path
                            ),
                        }
                        continue;
                    }
                },
                None => self.watch_rx.recv().await,
            };
            match event.expect("channel closed") {
                Ok(event) if self.is_config_event(&event) => {
                    self.reload_at = Some(tokio::time::Instant::now() + RELOAD_DEBOUNCE);
                }
                Ok(_) => {}
                Err(e) => log::warn!("config watcher: {e}"),
            }
        }
    }

    /// [`Self::read_from_disk`], except that a file that is empty (caught
    /// mid-write) is left alone. Reads once: the file can change in between.
    fn read_settled(&mut self) -> Result<Option<Reload>, io::Error> {
        let config = fs::read(&self.config_path)?;
        if config.trim_ascii().is_empty() {
            log::debug!(
                "{:?} is empty, keeping the current config",
                self.config_path
            );
            return Ok(None);
        }
        Ok(self.load(&config))
    }

    /// does the event (possibly) change the config file
    fn is_config_event(&self, event: &Event) -> bool {
        // the file as it is reported by the OS (FSEvents resolves symlinks)
        let is_config = |path: &Path| {
            path == self.config_path
                || path.file_name() == self.config_path.file_name()
                    && path.parent().is_some_and(|dir| {
                        fs::canonicalize(&self.config_dir).is_ok_and(|d| d == dir)
                    })
        };
        match event.kind {
            EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Any | ModifyKind::Data(_)) => {
                event.paths.iter().any(|p| is_config(p))
            }
            // only a rename that puts a file at the config path: `To`/`Both`
            // (destination last), `Any` (e.g. FSEvents, one event per path)
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
                event.paths.last().is_some_and(|p| is_config(p))
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any)) => {
                event.paths.iter().any(|p| is_config(p))
            }
            _ => false,
        }
    }

    /// the command to run
    pub fn command(&self) -> Option<Command> {
        self.args.command.clone()
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// public key fingerprints authorized for connection
    pub fn authorized_fingerprints(&self) -> HashMap<String, String> {
        self.config_toml
            .as_ref()
            .and_then(|c| c.authorized_fingerprints.clone())
            .unwrap_or_default()
    }

    /// path to certificate
    pub fn cert_path(&self) -> &Path {
        &self.cert_path
    }

    /// optional input-capture backend override
    pub fn capture_backend(&self) -> Option<CaptureBackend> {
        self.args
            .capture_backend
            .or(self.config_toml.as_ref().and_then(|c| c.capture_backend))
    }

    /// optional input-emulation backend override
    pub fn emulation_backend(&self) -> Option<EmulationBackend> {
        self.args
            .emulation_backend
            .or(self.config_toml.as_ref().and_then(|c| c.emulation_backend))
    }

    /// the port to use (initially)
    pub fn port(&self) -> u16 {
        self.args
            .port
            .or(self.config_toml.as_ref().and_then(|c| c.port))
            .unwrap_or(DEFAULT_PORT)
    }

    pub fn wait_for_window(&self) -> bool {
        self.args.wait_for_window
    }

    /// list of configured clients
    pub fn clients(&self) -> Vec<ConfigClient> {
        self.config_toml
            .as_ref()
            .map(|c| c.clients.clone())
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .map(From::<TomlClient>::from)
            .collect()
    }

    /// release bind for returning control to the host
    pub fn release_bind(&self) -> Vec<scancode::Linux> {
        self.config_toml
            .as_ref()
            .and_then(|c| c.release_bind.clone())
            .unwrap_or(Vec::from_iter(DEFAULT_RELEASE_KEYS.iter().cloned()))
    }

    /// per sending peer input transformation (remap, scroll direction and speed)
    pub fn incoming(&self) -> IncomingConfig {
        self.config_toml
            .as_ref()
            .and_then(|c| c.incoming.as_ref())
            .map(IncomingConfig::from)
            .unwrap_or_default()
    }

    /// `[incoming.default]`, for devices without an entry of their own
    pub fn incoming_default(&self) -> IncomingSettings {
        self.config_toml
            .as_ref()
            .and_then(|c| c.incoming.as_ref()?.get(INCOMING_DEFAULT))
            .map(IncomingSettings::from)
            .unwrap_or_default()
    }

    pub fn set_incoming_default(&mut self, settings: IncomingSettings) -> Result<(), String> {
        let peer = TomlIncomingPeer::try_from(settings)?;
        self.config_toml
            .get_or_insert_with(Default::default)
            .incoming
            .get_or_insert_with(Default::default)
            .insert(INCOMING_DEFAULT.to_owned(), peer);
        Ok(())
    }

    /// whether clipboard text is shared with authorized peers
    pub fn clipboard(&self) -> bool {
        self.config_toml
            .as_ref()
            .and_then(|c| c.clipboard)
            .unwrap_or(true)
    }

    pub fn set_clipboard(&mut self, enabled: bool) {
        self.config_toml
            .get_or_insert_with(Default::default)
            .clipboard = Some(enabled);
    }

    /// when the user last changed how the devices stand, 0 if never
    pub fn arranged_at(&self) -> u64 {
        let config = self.config_toml.as_ref();
        config.and_then(|c| c.arranged_at).unwrap_or(0)
    }

    pub fn set_arranged_at(&mut self, time: u64) {
        let config = self.config_toml.get_or_insert_with(Default::default);
        config.arranged_at = Some(time);
    }

    /// what the user calls this device
    pub fn name(&self) -> Option<String> {
        let name = self.config_toml.as_ref().and_then(|c| c.name.as_deref());
        name.and_then(device_names::clean)
    }

    pub fn set_name(&mut self, name: Option<String>) {
        self.config_toml.get_or_insert_with(Default::default).name = name;
    }

    /// what the allowed devices call themselves, by fingerprint
    pub fn device_names(&self) -> HashMap<String, String> {
        let allowed = self.authorized_fingerprints();
        let names = self
            .config_toml
            .as_ref()
            .and_then(|c| c.device_names.as_ref());
        let names = names.into_iter().flatten();
        names
            .filter(|(fingerprint, _)| allowed.contains_key(*fingerprint))
            .filter_map(|(fp, name)| Some((fp.clone(), device_names::clean(name)?)))
            .collect()
    }

    pub fn set_device_names(&mut self, names: HashMap<String, String>) {
        let names = (!names.is_empty()).then(|| names.into_iter().collect());
        self.config_toml
            .get_or_insert_with(Default::default)
            .device_names = names;
    }

    /// set configured clients
    pub fn set_clients(&mut self, clients: Vec<ConfigClient>) {
        if self.config_toml.is_none() {
            if clients.is_empty() {
                return;
            }
            self.config_toml = Some(Default::default());
        }
        self.config_toml.as_mut().expect("config").clients =
            Some(clients.into_iter().map(|c| c.into()).collect::<Vec<_>>());
    }

    /// set authorized keys
    pub fn set_authorized_keys(&mut self, fingerprints: HashMap<String, String>) {
        if self.config_toml.is_none() {
            self.config_toml = Some(Default::default());
        }
        self.config_toml
            .as_mut()
            .expect("config")
            .authorized_fingerprints = Some(fingerprints);
    }

    /// set the listen port
    pub fn set_port(&mut self, port: u16) {
        if self.config_toml.is_none() {
            self.config_toml = Some(Default::default());
        }
        self.config_toml.as_mut().expect("config").port = Some(port);
    }

    pub fn read_from_disk(&mut self) -> Result<bool, io::Error> {
        let config = fs::read(&self.config_path)?;
        Ok(self.load(&config) == Some(Reload::Changed))
    }

    /// Replace the loaded config with `config`, unless it is invalid: then the file is
    /// copied before anything can overwrite it, and the first time for this content the
    /// user is told.
    fn load(&mut self, config: &[u8]) -> Option<Reload> {
        log::info!("reading config from {:?}", self.config_path);
        self.on_disk = config.to_owned();

        let parsed = str::from_utf8(config)
            .map_err(|e| e.to_string())
            .and_then(|text| {
                toml_edit::de::from_str::<ConfigToml>(text).map_err(|e| e.to_string())
            });
        let new = match parsed {
            Ok(new) => new,
            Err(e) => {
                log::warn!("{:?} {e}", self.config_path());
                if self.reported_invalid.as_deref() == Some(config) {
                    return None;
                }
                self.reported_invalid = Some(config.to_owned());
                let copy = keep_copy(&self.config_path);
                let problem = describe_mistake(config, KEEPS_SETTINGS, copy.as_deref());
                self.problem = Some(problem.clone());
                return Some(Reload::Invalid(problem));
            }
        };
        self.reported_invalid = None;
        self.problem = None;
        let changed = self.config_toml.as_ref().is_none_or(|c| c != &new);
        self.config_toml.replace(new);
        if changed {
            log::info!("config changed");
        } else {
            log::info!("config unchanged");
        }
        changed.then_some(Reload::Changed)
    }

    /// What to tell the user about the mistake in the file, as long as it is there.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Returns what to tell the user if this has replaced a file with a mistake that
    /// nobody has heard of yet.
    pub fn write_back(&mut self) -> Result<Option<String>, io::Error> {
        log::info!("writing config to {:?}", self.config_path);
        /* the new config */
        let new_config = self.config_toml.clone().unwrap_or_default();
        let new_config = toml_edit::ser::to_string_pretty(&new_config).expect("config");

        /*
         * TODO merge with current config file to preserve comments
         * => eventually we might want to split this up into clients configured
         * via the config file and clients managed through the GUI / frontend.
         * The latter should be saved to $XDG_DATA_HOME instead of $XDG_CONFIG_HOME,
         * and clients configured through .config could be made permanent.
         * For now we just override the config file.
         */

        // a mistake that was just made in the file is not ours to overwrite
        let mut replaced = None;
        if let Ok(file) = fs::read(&self.config_path) {
            let is_known = self.reported_invalid.as_ref() == Some(&file);
            if !is_known && !file.trim_ascii().is_empty() && mistake(&file).is_some() {
                let copy = keep_copy(&self.config_path);
                replaced = Some(describe_mistake(&file, WAS_REPLACED, copy.as_deref()));
            }
        }
        self.write(&new_config)?;
        self.reported_invalid = None;
        self.problem = None;
        Ok(replaced)
    }

    fn write(&mut self, text: &str) -> io::Result<()> {
        let _ = self.unwatch();
        let written = write_file(&self.config_path, text);
        let _ = self.watch();
        written?;
        self.on_disk = text.as_bytes().to_vec();
        Ok(())
    }

    /// Save who the clients are and what the devices call themselves, which the service
    /// finds out by itself. As the user did not ask for it, the rest of the file stays as it
    /// is, with its comments. Returns `false` if the file has a mistake, or was changed and
    /// not read yet: then it is the user's turn.
    pub fn write_found(&mut self) -> Result<bool, io::Error> {
        let file = fs::read(&self.config_path)?;
        if file != self.on_disk || self.problem.is_some() {
            return Ok(false);
        }
        let Some(new) = str::from_utf8(&file).ok().and_then(|t| self.with_found(t)) else {
            return Ok(false);
        };
        if new.as_bytes() != file {
            log::info!("remembering devices in {:?}", self.config_path);
            self.write(&new)?;
        }
        Ok(true)
    }

    /// `text`, a valid config file, with what [`Self::write_found`] saves
    fn with_found(&self, text: &str) -> Option<String> {
        let mut document = text.parse::<DocumentMut>().ok()?;
        let saved = toml_edit::de::from_str::<ConfigToml>(text).ok()?;
        let config = self.config_toml.as_ref()?;

        let saved = saved.clients.unwrap_or_default();
        let clients = config.clients.as_deref().unwrap_or_default();
        for (i, client) in saved.iter().enumerate() {
            let known = clients.iter().find(|c| c.is_same_device(client));
            let Some(fingerprint) = known.and_then(|c| c.fingerprint.as_deref()) else {
                continue;
            };
            // `[[clients]]` or a list
            let table = document["clients"].get_mut(i)?.as_table_like_mut()?;
            if client.fingerprint.as_deref() != Some(fingerprint) {
                table.insert("fingerprint", toml_edit::value(fingerprint));
            }
        }

        let names = config.device_names.clone().unwrap_or_default();
        if names.is_empty() {
            document.remove("device_names");
            return Some(document.to_string());
        }
        let table = document.entry("device_names").or_insert(toml_edit::table());
        let table = table.as_table_like_mut()?;
        let gone = table.iter().map(|(fp, _)| fp.to_owned());
        for fingerprint in gone
            .filter(|fp| !names.contains_key(fp))
            .collect::<Vec<_>>()
        {
            table.remove(&fingerprint);
        }
        for (fingerprint, name) in &names {
            let saved = table.get(fingerprint).and_then(|name| name.as_str());
            if saved != Some(name) {
                table.insert(fingerprint, toml_edit::value(name));
            }
        }
        Some(document.to_string())
    }
}

/// Copy the config file to `config.toml.bak`, for a file that is invalid and would be
/// overwritten by the next `write_back`.
fn keep_copy(config_path: &Path) -> Option<PathBuf> {
    let backup = config_path.with_extension("toml.bak");
    match fs::copy(config_path, &backup) {
        Ok(_) => {
            log::warn!("kept a copy of the invalid config in {backup:?}");
            Some(backup)
        }
        Err(e) => {
            log::warn!("could not back up the invalid config: {e}");
            None
        }
    }
}

/// what is wrong with `file` as a config file, and where, if it is
fn mistake(file: &[u8]) -> Option<(String, Option<usize>)> {
    let Ok(text) = str::from_utf8(file) else {
        return Some(("it is not saved as UTF-8".to_owned(), None));
    };
    let (message, span) = match toml_edit::de::from_str::<ConfigToml>(text) {
        Ok(_) => return None,
        Err(e) => (e.message().to_owned(), e.span()),
    };
    let line = span.map(|span| {
        let before = &text.as_bytes()[..span.start.min(text.len())];
        before.iter().filter(|b| **b == b'\n').count() + 1
    });
    Some((message, line))
}

const STARTED_WITHOUT: &str = "Perry started without your settings. Correct the file before \
     changing anything in Perry, which replaces it.";
const KEEPS_SETTINGS: &str = "Perry goes on with the settings it has. Correct the file before \
     changing anything in Perry, which replaces it.";
const WAS_REPLACED: &str = "A change made in Perry has replaced it.";

/// what to tell the user about a config file that cannot be used, and what came of it
fn describe_mistake(file: &[u8], result: &str, copy: Option<&Path>) -> String {
    let mut message = String::from("The config file has a mistake");
    if let Some((what, line)) = mistake(file) {
        if let Some(line) = line {
            message.push_str(&format!(" in line {line}"));
        }
        message.push_str(&format!(": {what}"));
    }
    message.push_str(&format!(". {result}"));
    if let Some(copy) = copy {
        message.push_str(&format!(" A copy of the file is in {}.", copy.display()));
    }
    message
}

/// Replace the file with `text` in one step, so that a crash leaves the old or the new
/// content and not half of it. A link is followed, and the file keeps its permissions.
fn write_file(path: &Path, text: &str) -> io::Result<()> {
    let is_link = fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    let target = if is_link {
        fs::canonicalize(path)?
    } else {
        path.to_path_buf()
    };
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    // replacing it does not ask whether it may be written
    match fs::OpenOptions::new().write(true).open(&target) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let temp = temp_path(&target);
    let prepare = || {
        let mut f = File::create(&temp)?;
        f.write_all(text.as_bytes())?;
        if let Ok(old) = fs::metadata(&target) {
            f.set_permissions(old.permissions())?;
        }
        f.sync_all()
    };
    if let Err(e) = prepare() {
        // say the disk is full: the old file stays as it is
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    fs::rename(&temp, &target).or_else(|e| {
        let _ = fs::remove_file(&temp);
        // Windows does not replace a file that another program has open, but often lets
        // others write to it. Not in one step, but there was just room for the text.
        log::info!("cannot replace the config file, writing to it: {e}");
        let mut f = File::create(&target)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()
    })
}

fn temp_path(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    target.with_file_name(format!(".{name}.{}.tmp", std::process::id()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// temp directory removed on drop
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            let dir = env::temp_dir().join(format!("perry-config-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            // FSEvents reports resolved paths
            Self(fs::canonicalize(dir).unwrap())
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// a config watching `<dir>/config.toml`, which starts out as `port = 1000`
    fn watched_config(dir: &TempDir) -> Config {
        let config = config_with(dir, "port = 1000\n");
        assert_eq!(config.port(), 1000);
        config
    }

    /// a config read from `<dir>/config.toml`, which starts out as `text`
    pub(crate) fn config_with(dir: &TempDir, text: impl AsRef<[u8]>) -> Config {
        fs::write(dir.path("config.toml"), text).unwrap();
        let args = Args::parse_from([
            "perry-test",
            "--config",
            dir.path("config.toml").to_str().unwrap(),
            "--cert-path",
            dir.path("cert.pem").to_str().unwrap(),
        ]);
        Config::from_args(args).unwrap()
    }

    const SEEN: Duration = Duration::from_secs(10);
    const QUIET: Duration = Duration::from_millis(900);

    async fn assert_reloaded(config: &mut Config, port: u16) {
        let reload = tokio::time::timeout(SEEN, config.changed())
            .await
            .expect("change not noticed")
            .unwrap();
        assert_eq!(reload, Reload::Changed);
        assert_eq!(config.port(), port);
    }

    /// the message of a mistake that is reported
    async fn invalid(config: &mut Config) -> String {
        let reload = tokio::time::timeout(SEEN, config.changed())
            .await
            .expect("mistake not noticed")
            .unwrap();
        match reload {
            Reload::Invalid(message) => message,
            other => panic!("{other:?}"),
        }
    }

    async fn assert_quiet(config: &mut Config) {
        assert!(
            tokio::time::timeout(QUIET, config.changed()).await.is_err(),
            "unexpected reload"
        );
    }

    #[tokio::test]
    async fn an_in_place_write_is_reloaded() {
        let dir = TempDir::new("in-place");
        let mut config = watched_config(&dir);
        fs::write(dir.path("config.toml"), "port = 2000\n").unwrap();
        assert_reloaded(&mut config, 2000).await;
    }

    #[tokio::test]
    async fn an_atomic_rename_over_the_config_is_reloaded() {
        let dir = TempDir::new("rename");
        let mut config = watched_config(&dir);
        fs::write(dir.path("config.toml.tmp"), "port = 3000\n").unwrap();
        fs::rename(dir.path("config.toml.tmp"), dir.path("config.toml")).unwrap();
        assert_reloaded(&mut config, 3000).await;
        // and again, the way an editor keeps saving
        fs::write(dir.path(".config.toml.swp"), "port = 3001\n").unwrap();
        fs::rename(dir.path(".config.toml.swp"), dir.path("config.toml")).unwrap();
        assert_reloaded(&mut config, 3001).await;
    }

    #[tokio::test]
    async fn one_save_is_one_reload() {
        let dir = TempDir::new("burst");
        let mut config = watched_config(&dir);
        for port in [4001, 4002, 4003] {
            fs::write(dir.path("config.toml"), format!("port = {port}\n")).unwrap();
        }
        // the first reload already has the final content ...
        assert_reloaded(&mut config, 4003).await;
        // ... and nothing is left over
        assert_quiet(&mut config).await;
    }

    #[tokio::test]
    async fn a_missing_or_half_written_file_keeps_the_current_config() {
        let dir = TempDir::new("half");
        let mut config = watched_config(&dir);

        fs::remove_file(dir.path("config.toml")).unwrap();
        assert_quiet(&mut config).await;
        assert_eq!(config.port(), 1000);

        fs::write(dir.path("config.toml"), "").unwrap();
        assert_quiet(&mut config).await;
        assert_eq!(config.port(), 1000);

        fs::write(dir.path("config.toml"), "port = 50").unwrap();
        fs::write(dir.path("config.toml"), "port = [").unwrap();
        invalid(&mut config).await;
        assert_eq!(config.port(), 1000);

        // the file coming back is picked up
        fs::write(dir.path("config.toml"), "port = 5000\n").unwrap();
        assert_reloaded(&mut config, 5000).await;
    }

    #[tokio::test]
    async fn the_daemons_own_write_back_is_not_a_change() {
        let dir = TempDir::new("write-back");
        let mut config = watched_config(&dir);
        config.set_authorized_keys(HashMap::from([(FP_A.to_string(), "peer".to_string())]));
        config.write_back().unwrap();
        assert_quiet(&mut config).await;
        assert_eq!(config.authorized_fingerprints().len(), 1);
    }

    #[tokio::test]
    async fn a_mistake_in_the_file_is_kept_and_reported_once() {
        let dir = TempDir::new("mistake");
        let mut config = watched_config(&dir);
        let text = "# my devices\nport = 1000\nclipboard = maybe\n";
        fs::write(dir.path("config.toml"), text).unwrap();
        let message = invalid(&mut config).await;
        assert!(message.contains("line 3"), "{message}");
        assert!(message.contains("settings it has"), "{message}");
        assert!(message.contains("config.toml.bak"), "{message}");
        assert_eq!(
            fs::read_to_string(dir.path("config.toml.bak")).unwrap(),
            text
        );
        assert_eq!(config.port(), 1000);

        assert_eq!(config.problem(), Some(&*message));

        // the same content again says nothing
        fs::write(dir.path("config.toml"), text).unwrap();
        assert_quiet(&mut config).await;

        // another mistake does, and so does the same one after the file was right in between
        let other = "port = [\n";
        fs::write(dir.path("config.toml"), other).unwrap();
        assert!(invalid(&mut config).await.contains("line"));
        fs::write(dir.path("config.toml"), "port = 2000\n").unwrap();
        assert_reloaded(&mut config, 2000).await;
        fs::write(dir.path("config.toml"), other).unwrap();
        invalid(&mut config).await;
    }

    #[tokio::test]
    async fn a_save_does_not_overwrite_a_mistake_without_a_copy() {
        let dir = TempDir::new("mistake-save");
        let mut config = watched_config(&dir);
        config.set_authorized_keys(HashMap::from([(FP_A.to_string(), "peer".to_string())]));
        assert_eq!(config.write_back().unwrap(), None);
        // before the file was read again; the second one is not UTF-8
        for text in [
            &b"port = 1000\nclipboard = maybe\n"[..],
            b"# B\xfcro\nport = 1000\n",
        ] {
            fs::write(dir.path("config.toml"), text).unwrap();
            let message = config.write_back().unwrap().unwrap();
            assert!(message.contains("has replaced it"), "{message}");
            assert_eq!(fs::read(dir.path("config.toml.bak")).unwrap(), text);
            assert_eq!(config.problem(), None);
        }
        assert_eq!(config.authorized_fingerprints().len(), 1);
        assert!(ConfigToml::new(&dir.path("config.toml")).is_ok());
    }

    #[tokio::test]
    async fn a_save_leaves_a_whole_file_that_can_still_be_edited() {
        let dir = TempDir::new("atomic");
        let mut config = watched_config(&dir);
        config.set_authorized_keys(HashMap::from([(FP_A.to_string(), "peer".to_string())]));
        config.write_back().unwrap();
        assert_quiet(&mut config).await;
        let names: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["config.toml"]);
        // the watcher goes on after our own write
        fs::write(dir.path("config.toml"), "port = 2000\n").unwrap();
        assert_reloaded(&mut config, 2000).await;
        config.write_back().unwrap();
        fs::write(dir.path("config.toml"), "port = 2001\n").unwrap();
        assert_reloaded(&mut config, 2001).await;
    }

    /// Saving stops the watcher for a moment, which must not wait for anybody to read what it
    /// has seen.
    #[tokio::test]
    async fn many_changes_do_not_block_a_save() {
        let dir = TempDir::new("many");
        let mut config = watched_config(&dir);
        for i in 0..60 {
            fs::write(dir.path(&format!("{i}")), "x").unwrap();
        }
        // until they have been seen
        std::thread::sleep(QUIET);
        let (done_tx, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            config.write_back().unwrap();
            let _ = done_tx.send(());
        });
        done.recv_timeout(SEEN).expect("the save is stuck");
    }

    #[tokio::test]
    async fn a_mistake_at_the_start_can_be_asked_for() {
        let dir = TempDir::new("mistake-start");
        for text in [&b"port = [\n"[..], b"# B\xfcro\nport = 1000\n"] {
            let mut config = config_with(&dir, text);
            let problem = config.problem().unwrap();
            assert!(problem.contains("started without"), "{problem}");
            assert_eq!(fs::read(dir.path("config.toml.bak")).unwrap(), text);
            // known already
            assert_eq!(config.write_back().unwrap(), None);
            assert_eq!(config.problem(), None);
        }
    }

    #[tokio::test]
    async fn a_save_that_fails_leaves_the_old_file() {
        let dir = TempDir::new("failing");
        let mut config = watched_config(&dir);
        // in place of a full disk
        fs::create_dir(temp_path(&dir.path("config.toml"))).unwrap();
        config.set_clipboard(false);
        assert!(config.write_back().is_err());
        assert_eq!(fs::read(dir.path("config.toml")).unwrap(), b"port = 1000\n");
    }

    #[tokio::test]
    async fn a_write_protected_file_is_left_alone() {
        let dir = TempDir::new("protected");
        let mut config = watched_config(&dir);
        let mut permissions = fs::metadata(dir.path("config.toml")).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(dir.path("config.toml"), permissions.clone()).unwrap();
        config.set_clipboard(false);
        assert!(config.write_back().is_err());
        assert_eq!(fs::read(dir.path("config.toml")).unwrap(), b"port = 1000\n");
        // so that the directory can be removed everywhere
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(dir.path("config.toml"), permissions).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_save_keeps_the_permissions_and_a_link() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = TempDir::new("link");
        let real = dir.path("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("config.toml"), "port = 1000\n").unwrap();
        fs::set_permissions(real.join("config.toml"), fs::Permissions::from_mode(0o600)).unwrap();
        symlink(real.join("config.toml"), dir.path("config.toml")).unwrap();
        let args = Args::parse_from([
            "perry-test",
            "--config",
            dir.path("config.toml").to_str().unwrap(),
            "--cert-path",
            dir.path("cert.pem").to_str().unwrap(),
        ]);
        let mut config = Config::from_args(args).unwrap();
        config.set_authorized_keys(HashMap::from([(FP_A.to_string(), "peer".to_string())]));
        config.write_back().unwrap();
        assert!(
            fs::symlink_metadata(dir.path("config.toml"))
                .unwrap()
                .is_symlink()
        );
        let mode = fs::metadata(real.join("config.toml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let written = ConfigToml::new(&real.join("config.toml")).unwrap();
        assert_eq!(written.authorized_fingerprints.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_clipboard_switch_is_kept_and_reloaded() {
        let dir = TempDir::new("clipboard");
        let mut config = watched_config(&dir);
        assert!(config.clipboard(), "on by default");
        for enabled in [false, true] {
            config.set_clipboard(enabled);
            config.write_back().unwrap();
            let written = ConfigToml::new(&dir.path("config.toml")).unwrap();
            assert_eq!(written.clipboard, Some(enabled));
            assert_eq!(written.port, Some(1000));
        }
        fs::write(dir.path("config.toml"), "port = 2000\nclipboard = false\n").unwrap();
        assert_reloaded(&mut config, 2000).await;
        assert!(!config.clipboard());
        // another change does not lose it
        config.set_authorized_keys(HashMap::from([(FP_A.to_string(), "peer".to_string())]));
        config.write_back().unwrap();
        let written = ConfigToml::new(&dir.path("config.toml")).unwrap();
        assert_eq!(written.clipboard, Some(false));
    }

    const FP_A: &str = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99";
    const FP_B: &str = "01:02:03:04:05:06:07:08:09:0a:0b:0c:0d:0e:0f:10:11:12:13:14:15:16:17:18:19:1a:1b:1c:1d:1e:1f:20";

    fn parse(text: &str) -> Result<ConfigToml, toml::de::Error> {
        toml::from_str(text)
    }

    fn settings(remap: &[(Modifier, Modifier)], v: bool, h: bool) -> PeerSettings {
        PeerSettings::new(remap.iter().copied(), v, h)
    }

    fn incoming(config: &ConfigToml) -> IncomingConfig {
        config
            .incoming
            .as_ref()
            .map(IncomingConfig::from)
            .unwrap_or_default()
    }

    #[test]
    fn no_incoming_table_changes_nothing() {
        let config = parse("port = 4242\n").unwrap();
        assert_eq!(config.incoming, None);
        assert_eq!(
            incoming(&config).settings_for(FP_A),
            PeerSettings::default()
        );
        // and the default config serializes without an [incoming] table
        let out = toml::to_string_pretty(&ConfigToml::default()).unwrap();
        assert!(!out.contains("incoming"), "{out}");
    }

    #[test]
    fn parses_default_and_per_fingerprint_entries() {
        let config = parse(&format!(
            r#"
[incoming.default]
remap = {{ meta = "ctrl", ctrl = "meta" }}
invert_scroll_vertical = true

[incoming."{FP_A}"]
remap = {{ meta = "alt" }}
invert_scroll_horizontal = true
"#
        ))
        .unwrap();
        let incoming = incoming(&config);

        // any other peer gets the default
        assert_eq!(
            incoming.settings_for(FP_B),
            settings(
                &[
                    (Modifier::Meta, Modifier::Ctrl),
                    (Modifier::Ctrl, Modifier::Meta)
                ],
                true,
                false
            )
        );
        // the fingerprint entry replaces the default entirely (no merging)
        assert_eq!(
            incoming.settings_for(FP_A),
            settings(&[(Modifier::Meta, Modifier::Alt)], false, true)
        );
        // lookup is case insensitive
        assert_eq!(
            incoming.settings_for(&FP_A.to_ascii_uppercase()),
            incoming.settings_for(FP_A)
        );
    }

    #[test]
    fn entry_without_default_leaves_other_peers_unchanged() {
        let config = parse(&format!(
            "[incoming.\"{FP_A}\"]\ninvert_scroll_vertical = true\n"
        ))
        .unwrap();
        let incoming = incoming(&config);
        assert_eq!(incoming.settings_for(FP_B), PeerSettings::default());
        assert_eq!(incoming.settings_for(FP_A), settings(&[], true, false));
    }

    #[test]
    fn uppercase_fingerprints_are_normalized() {
        let config = parse(&format!(
            "[incoming.\"{}\"]\ninvert_scroll_vertical = true\n",
            FP_A.to_ascii_uppercase()
        ))
        .unwrap();
        assert!(config.incoming.unwrap().contains_key(FP_A));
    }

    #[test]
    fn scroll_speed_is_a_number_within_limits() {
        for (text, speed) in [("1.5", 1.5), ("2", 2.), ("0.1", 0.1), ("10", 10.)] {
            let text = format!("[incoming.default]\nscroll_speed = {text}\n");
            // at startup and on reload
            let reloaded =
                toml_edit::de::from_document(text.parse::<DocumentMut>().unwrap()).unwrap();
            for config in [parse(&text).unwrap(), reloaded] {
                assert_eq!(
                    incoming(&config).settings_for(FP_A),
                    PeerSettings::default().with_scroll_speed(speed)
                );
            }
        }
        for bad in ["0", "-1", "0.05", "11", "nan", "inf", "\"fast\""] {
            let err = parse(&format!("[incoming.default]\nscroll_speed = {bad}\n"));
            assert!(err.is_err(), "{bad}");
        }
    }

    #[test]
    fn pointer_speed_is_a_number_within_limits() {
        for (text, speed) in [("1.5", 1.5), ("2", 2.), ("0.1", 0.1), ("10", 10.)] {
            let text = format!("[incoming.default]\npointer_speed = {text}\n");
            // at startup and on reload
            let reloaded =
                toml_edit::de::from_document(text.parse::<DocumentMut>().unwrap()).unwrap();
            for config in [parse(&text).unwrap(), reloaded] {
                assert_eq!(
                    incoming(&config).settings_for(FP_A),
                    PeerSettings::default().with_pointer_speed(speed)
                );
            }
        }
        for bad in ["0", "-1", "0.05", "11", "nan", "inf", "\"fast\""] {
            let err = parse(&format!("[incoming.default]\npointer_speed = {bad}\n"));
            assert!(err.is_err(), "{bad}");
        }
        // the message names the key
        let err = parse("[incoming.default]\npointer_speed = 11\n").unwrap_err();
        assert!(err.to_string().contains("pointer_speed"), "{err}");
        let err = parse("[incoming.default]\nscroll_speed = 11\n").unwrap_err();
        assert!(err.to_string().contains("scroll_speed"), "{err}");
    }

    #[test]
    fn touchpad_scroll_is_a_boolean_that_defaults_to_on() {
        assert!(PeerSettings::default() == PeerSettings::default().with_touchpad_scroll(true));
        for (text, on) in [("true", true), ("false", false)] {
            let text = format!("[incoming.default]\ntouchpad_scroll = {text}\n");
            // at startup and on reload
            let reloaded =
                toml_edit::de::from_document(text.parse::<DocumentMut>().unwrap()).unwrap();
            for config in [parse(&text).unwrap(), reloaded] {
                assert_eq!(
                    incoming(&config).settings_for(FP_A),
                    PeerSettings::default().with_touchpad_scroll(on)
                );
            }
        }
        // not set: on, and the other settings do not change it
        let config = parse("[incoming.default]\nscroll_speed = 2\n").unwrap();
        assert_eq!(
            incoming(&config).settings_for(FP_A),
            PeerSettings::default().with_scroll_speed(2.)
        );
        // a peer of its own, and the default for the others
        let config = parse(&format!(
            "[incoming.default]\ntouchpad_scroll = false\n[incoming.\"{FP_A}\"]\ntouchpad_scroll = true\n"
        ))
        .unwrap();
        let incoming = incoming(&config);
        assert_eq!(incoming.settings_for(FP_A), PeerSettings::default());
        assert_eq!(
            incoming.settings_for(FP_B),
            PeerSettings::default().with_touchpad_scroll(false)
        );
        for bad in ["\"off\"", "1", "0", "[]"] {
            let err = parse(&format!("[incoming.default]\ntouchpad_scroll = {bad}\n"));
            assert!(err.is_err(), "{bad}");
        }
    }

    #[test]
    fn smooth_drag_is_a_boolean_that_defaults_to_off() {
        assert!(PeerSettings::default() == PeerSettings::default().with_smooth_drag(false));
        for (text, on) in [("true", true), ("false", false)] {
            let config = parse(&format!("[incoming.default]\nsmooth_drag = {text}\n")).unwrap();
            assert_eq!(
                incoming(&config).settings_for(FP_A),
                PeerSettings::default().with_smooth_drag(on)
            );
        }
        for bad in ["\"on\"", "1", "[]"] {
            let err = parse(&format!("[incoming.default]\nsmooth_drag = {bad}\n"));
            assert!(err.is_err(), "{bad}");
        }
    }

    #[test]
    fn rejects_unknown_modifier_names() {
        for bad in [
            r#"remap = { hyper = "ctrl" }"#,
            r#"remap = { meta = "super" }"#,
            r#"remap = { Meta = "ctrl" }"#,
            r#"remap = { meta = 3 }"#,
            r#"remap = "meta""#,
        ] {
            let err = parse(&format!("[incoming.default]\n{bad}\n")).unwrap_err();
            assert!(!err.to_string().is_empty(), "{bad}");
        }
        let err = parse("[incoming.default]\nremap = { meta = \"super\" }\n").unwrap_err();
        assert!(err.to_string().contains("unknown variant `super`"), "{err}");
    }

    #[test]
    fn rejects_malformed_entries() {
        // misspelled field
        assert!(parse("[incoming.default]\ninvert_scroll = true\n").is_err());
        // wrong type
        assert!(parse("[incoming.default]\ninvert_scroll_vertical = \"yes\"\n").is_err());
        // not `default` and not a fingerprint
        let err = parse("[incoming.laptop]\ninvert_scroll_vertical = true\n").unwrap_err();
        assert!(err.to_string().contains("invalid key `laptop`"), "{err}");
        // truncated fingerprint
        assert!(parse("[incoming.\"aa:bb\"]\ninvert_scroll_vertical = true\n").is_err());
        // right shape, not hex
        let not_hex = FP_A.replace("aa", "zz");
        assert!(parse(&format!("[incoming.\"{not_hex}\"]\n")).is_err());
        // same fingerprint twice, once in upper case
        let err = parse(&format!(
            "[incoming.\"{FP_A}\"]\n[incoming.\"{}\"]\n",
            FP_A.to_ascii_uppercase()
        ))
        .unwrap_err();
        assert!(err.to_string().contains("duplicate"), "{err}");
    }

    #[test]
    fn invalid_incoming_is_an_error_on_the_reload_path_too() {
        // `read_from_disk` uses toml_edit and keeps the previous config on Err
        let doc = "[incoming.default]\nremap = { hyper = \"ctrl\" }\n"
            .parse::<DocumentMut>()
            .unwrap();
        assert!(toml_edit::de::from_document::<ConfigToml>(doc).is_err());
    }

    #[test]
    fn survives_load_write_back_load() {
        let original = parse(&format!(
            r#"
port = 4343
clipboard = false
authorized_fingerprints = {{ "{FP_B}" = "pc" }}

name = "Studio"

[[clients]]
hostname = "pc"
position = "left"
fingerprint = "{FP_B}"

[device_names]
"{FP_B}" = "Büro"

[incoming.default]
remap = {{ meta = "ctrl", ctrl = "meta", alt = "alt" }}
invert_scroll_vertical = true
invert_scroll_horizontal = false

[incoming."{FP_A}"]
remap = {{ meta = "ctrl" }}
scroll_speed = 1.5
pointer_speed = 0.8
"#
        ))
        .unwrap();
        assert!(original.incoming.is_some());

        // `write_back` serializes with toml_edit, `Config::new` writes with toml
        let written = [
            toml_edit::ser::to_string_pretty(&original).unwrap(),
            toml::to_string_pretty(&original).unwrap(),
            toml::to_string(&original).unwrap(),
        ];
        for text in written {
            let reloaded = parse(&text).unwrap();
            assert_eq!(reloaded, original, "{text}");
            // also through the toml_edit reload path
            let doc = text.parse::<DocumentMut>().unwrap();
            let reloaded = toml_edit::de::from_document::<ConfigToml>(doc).unwrap();
            assert_eq!(reloaded, original, "{text}");
        }
    }

    #[test]
    fn how_the_devices_stand_makes_the_round_trip() {
        let dir = TempDir::new("arranged");
        // the first one is from before there were cells
        let text = "[[clients]]\nhostname = \"a\"\nposition = \"top\"\n\
                    [[clients]]\nhostname = \"b\"\ncell = [2, 0]\n";
        let mut config = config_with(&dir, text);
        assert_eq!(config.arranged_at(), 0);
        let by_name = |config: &Config| {
            let mut clients = config.clients();
            clients.sort_by_key(|c| c.hostname.clone());
            clients
        };
        let mut clients = by_name(&config);
        assert_eq!((clients[0].pos, clients[0].cell), (Position::Top, None));
        let cell = Some(Cell::new(2, 0));
        assert_eq!((clients[1].pos, clients[1].cell), (Position::Right, cell));

        clients[0].cell = Some(Cell::new(-3, 1));
        clients[0].pos = Position::Left;
        config.set_clients(clients);
        config.set_arranged_at(1_798_000_000_123);
        config.write_back().unwrap();
        let written = fs::read_to_string(dir.path("config.toml")).unwrap();
        let read = config_with(&dir, written);
        assert_eq!(read.arranged_at(), 1_798_000_000_123);
        let clients = by_name(&read);
        assert_eq!(clients[0].cell, Some(Cell::new(-3, 1)));
        assert_eq!(clients[0].pos, Position::Left);
        assert_eq!(clients[1].cell, cell);
    }

    #[test]
    fn incoming_settings_make_the_round_trip() {
        let dir = TempDir::new("incoming");
        let text = format!(
            "[incoming.default]\nremap = {{ meta = \"ctrl\" }}\n[incoming.\"{FP_A}\"]\nscroll_speed = 2.0\n"
        );
        let mut config = config_with(&dir, &text);
        let mut settings = config.incoming_default();
        assert_eq!(
            settings.remap,
            [(ModifierKey::Meta, ModifierKey::Ctrl)].into()
        );
        assert!(settings.touchpad_scroll && settings.pointer_speed == 1.);
        assert!(!settings.smooth_drag);

        settings.remap = [
            (ModifierKey::Meta, ModifierKey::Ctrl),
            (ModifierKey::Ctrl, ModifierKey::Meta),
            (ModifierKey::Alt, ModifierKey::Alt),
        ]
        .into();
        settings.pointer_speed = 1.5;
        settings.touchpad_scroll = false;
        settings.smooth_drag = true;
        config.set_incoming_default(settings.clone()).unwrap();
        settings.remap.remove(&ModifierKey::Alt);
        assert_eq!(config.incoming_default(), settings);
        let expected = PeerSettings::new(
            [
                (Modifier::Meta, Modifier::Ctrl),
                (Modifier::Ctrl, Modifier::Meta),
            ],
            false,
            false,
        )
        .with_pointer_speed(1.5)
        .with_touchpad_scroll(false)
        .with_smooth_drag(true);
        assert_eq!(config.incoming().settings_for(FP_B), expected);
        // a device with settings of its own keeps them
        let own = PeerSettings::default().with_scroll_speed(2.);
        assert_eq!(config.incoming().settings_for(FP_A), own);

        for bad in [0., 11., f64::NAN] {
            let settings = IncomingSettings {
                scroll_speed: bad,
                ..Default::default()
            };
            assert!(config.set_incoming_default(settings).is_err());
        }
        assert_eq!(config.incoming_default(), settings);
    }

    #[test]
    fn names_are_cleaned_and_only_those_of_allowed_devices_are_kept() {
        let dir = TempDir::new("names");
        let text = format!(
            "name = \" Studio\\nMac \"\n[authorized_fingerprints]\n\"{FP_A}\" = \"\"\n\
             [device_names]\n\"{FP_A}\" = \"a\\u202Eb\"\n\"{FP_B}\" = \"gone\"\n"
        );
        let mut config = config_with(&dir, text);
        assert_eq!(config.name().as_deref(), Some("Studio Mac"));
        let names = HashMap::from([(FP_A.to_owned(), "ab".to_owned())]);
        assert_eq!(config.device_names(), names);
        config.set_name(Some("Desk".to_owned()));
        config.write_back().unwrap();
        let written = ConfigToml::new(&dir.path("config.toml")).unwrap();
        assert_eq!(written.name.as_deref(), Some("Desk"));
        config.set_name(None);
        config.set_device_names(HashMap::new());
        config.write_back().unwrap();
        let written = ConfigToml::new(&dir.path("config.toml")).unwrap();
        assert_eq!((written.name, written.device_names), (None, None));
    }

    /// what the service does when it has found out who the clients are
    fn found(config: &mut Config, fingerprint: &str, names: &[(&str, &str)]) {
        let mut clients = config.clients();
        clients[0].fingerprint = Some(fingerprint.to_owned());
        config.set_clients(clients);
        let names = names
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()));
        config.set_device_names(names.collect());
    }

    #[tokio::test]
    async fn what_is_found_out_leaves_the_rest_of_the_file_alone() {
        let dir = TempDir::new("found");
        let file = || fs::read_to_string(dir.path("config.toml")).unwrap();
        let keys = format!("[authorized_fingerprints]\n\"{FP_A}\" = \"x\" # mine\n");
        for clients in [
            "[[clients]] # the pc\nips = [\"192.0.2.1\"]\n\n[[clients]]\nhostname = \"b\"\n",
            "clients = [{ ips = [\"192.0.2.1\"] }, { hostname = \"b\" }]\n",
        ] {
            let text = format!("# hand-made\nport   = 1000\nnew = 1\n{clients}{keys}");
            let mut config = config_with(&dir, &text);
            found(&mut config, FP_A, &[(FP_A, "Büro"), (FP_B, "b")]);
            assert!(config.write_found().unwrap());
            let written = file();
            for part in ["# hand-made\nport   = 1000\nnew = 1\n", "# mine"] {
                assert!(written.contains(part), "{written}");
            }
            assert_eq!(written.contains("# the pc"), clients.contains("# the pc"));
            let saved = config_with(&dir, &written);
            assert_eq!(saved.clients()[0].fingerprint.as_deref(), Some(FP_A));
            assert_eq!(saved.clients()[1].fingerprint, None);
            assert_eq!(saved.device_names()[FP_A], "Büro");

            // nothing new, and then another device and other names
            assert!(config.write_found().unwrap());
            assert_eq!(file(), written);
            found(&mut config, FP_B, &[(FP_A, "Desk")]);
            assert!(config.write_found().unwrap());
            let written = ConfigToml::new(&dir.path("config.toml")).unwrap();
            let client = &written.clients.unwrap()[0];
            assert_eq!(client.fingerprint.as_deref(), Some(FP_B));
            let names = BTreeMap::from([(FP_A.to_owned(), "Desk".to_owned())]);
            assert_eq!(written.device_names, Some(names));
            found(&mut config, FP_B, &[]);
            assert!(config.write_found().unwrap());
            assert!(!file().contains("device_names"));
        }
    }

    #[tokio::test]
    async fn what_is_found_out_does_not_overwrite_an_edit() {
        let dir = TempDir::new("found-edit");
        let mut config = config_with(&dir, "[[clients]]\nhostname = \"a\"\n");
        assert_quiet(&mut config).await;
        for edit in ["[[clients]]\nhostname = \"b\"\n", "[[clients]\n"] {
            fs::write(dir.path("config.toml"), edit).unwrap();
            found(&mut config, FP_A, &[]);
            assert!(!config.write_found().unwrap());
            let file = fs::read_to_string(dir.path("config.toml")).unwrap();
            assert_eq!(file, edit);
            let reload = tokio::time::timeout(SEEN, config.changed()).await;
            match reload.expect("change not noticed").unwrap() {
                // it can be written again
                Reload::Changed => {
                    found(&mut config, FP_A, &[]);
                    assert!(config.write_found().unwrap());
                }
                Reload::Invalid(_) => assert!(!config.write_found().unwrap()),
            }
        }
    }

    #[test]
    fn removing_the_last_device_is_kept() {
        let dir = TempDir::new("last-device");
        let mut config = config_with(&dir, "[[clients]]\nposition = \"top\"\n");
        assert_eq!(config.clients().len(), 1);
        config.set_clients(vec![]);
        assert!(config.clients().is_empty());
    }

    #[test]
    fn other_config_edits_keep_incoming() {
        // mirrors what `set_clients` / `set_authorized_keys` do before write_back
        let mut config = parse("[incoming.default]\ninvert_scroll_vertical = true\n").unwrap();
        config.clients = Some(vec![]);
        config.authorized_fingerprints = Some(HashMap::from([(FP_A.to_owned(), "x".to_owned())]));
        let text = toml_edit::ser::to_string_pretty(&config).unwrap();
        assert_eq!(parse(&text).unwrap().incoming, config.incoming);
    }
}
