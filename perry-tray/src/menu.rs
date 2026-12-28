//! The dropdown as plain data. The binary turns it into native menu items. It is the same on
//! both systems and has only what is used every day: how it is going, what needs an answer, a
//! microphone or camera that is on, and where to listen. All that is set once is in the
//! settings window.

use lan_mouse_ipc::{ClientHandle, ClipboardStatus, Status};

use crate::{
    control::{Listen, Offer, Page, Sound},
    menu_text,
    state::{Connection, Health, Peer, Process, State},
};

/// the longest line sets the width of the menu
const MAX_ERROR_CHARS: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    SetActive(ClientHandle, bool),
    Approve(String),
    /// where the sound of all devices is played
    Listen(Listen),
    /// nobody may use the microphone of this computer any more
    StopMicrophone,
    /// nobody may use the camera of this computer any more
    StopCamera,
    /// open the System Settings pane for access to what other apps copied
    GrantClipboard,
    /// open the Accessibility pane of System Settings
    GrantAccessibility,
    /// open the Input Monitoring pane of System Settings
    GrantInputMonitoring,
    /// start Perry anew, for grants a running process does not pick up
    Relaunch,
    /// the service
    Start,
    Stop,
    Restart,
    /// ask a service that cannot be restarted to use the mouse and keyboard again
    TryAgain,
    OpenWindow(Page),
    Quit,
}

/// what is drawn in front of an entry
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Symbol {
    Connected,
    Controlling,
    NotConnected,
    Starting,
    Stopped,
    Warning,
    Microphone,
    NoMicrophone,
    Camera,
    NoCamera,
    Device,
    NewDevice,
    AddDevice,
    Quiet,
    Sound,
    Loud,
    Permission,
    Keyboard,
    Clipboard,
    Settings,
    Logs,
    Start,
    Stop,
    Again,
    Quit,
}

impl Symbol {
    pub const ALL: [Symbol; 25] = [
        Symbol::Connected,
        Symbol::Controlling,
        Symbol::NotConnected,
        Symbol::Starting,
        Symbol::Stopped,
        Symbol::Warning,
        Symbol::Microphone,
        Symbol::NoMicrophone,
        Symbol::Camera,
        Symbol::NoCamera,
        Symbol::Device,
        Symbol::NewDevice,
        Symbol::AddDevice,
        Symbol::Quiet,
        Symbol::Sound,
        Symbol::Loud,
        Symbol::Permission,
        Symbol::Keyboard,
        Symbol::Clipboard,
        Symbol::Settings,
        Symbol::Logs,
        Symbol::Start,
        Symbol::Stop,
        Symbol::Again,
        Symbol::Quit,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Item {
        /// `None`: goes on from the entry above
        symbol: Option<Symbol>,
        label: String,
        action: Action,
    },
    Check {
        symbol: Symbol,
        label: String,
        checked: bool,
        action: Action,
    },
    Submenu {
        symbol: Symbol,
        label: String,
        entries: Vec<Entry>,
    },
    Separator,
}

/// how to get from the menu that is shown to a new model
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    /// nothing changed
    Keep,
    /// same items: only texts, checks and enabled flags differ
    InPlace,
    /// items appeared, disappeared or now stand for something else
    Replace,
}

pub fn menu_update(shown: Option<&[Entry]>, next: &[Entry]) -> Update {
    match shown {
        Some(shown) if shown == next => Update::Keep,
        Some(shown) if same_structure(shown, next) => Update::InPlace,
        _ => Update::Replace,
    }
}

/// whether both menus consist of the same kinds of items for the same targets,
/// in the same order
fn same_structure(a: &[Entry], b: &[Entry]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|entries| match entries {
            (Entry::Separator, Entry::Separator) => true,
            (Entry::Item { action: a, .. }, Entry::Item { action: b, .. })
            | (Entry::Check { action: a, .. }, Entry::Check { action: b, .. }) => same_target(a, b),
            (Entry::Submenu { entries: a, .. }, Entry::Submenu { entries: b, .. }) => {
                same_structure(a, b)
            }
            _ => false,
        })
}

/// Start and Stop are different items: a click that was made on one and arrives late must
/// not do the other.
fn same_target(a: &Action, b: &Action) -> bool {
    match (a, b) {
        // the flag follows the check mark; the item stays the peer's
        (Action::SetActive(a, _), Action::SetActive(b, _)) => a == b,
        _ => a == b,
    }
}

fn item(symbol: Symbol, label: impl Into<String>, action: Action) -> Entry {
    Entry::Item {
        symbol: Some(symbol),
        label: label.into(),
        action,
    }
}

/// Something to know. A click leads to the page with more about it: an entry that cannot be
/// clicked is hard to read, and a long one could not move.
fn info(symbol: Symbol, label: impl Into<String>, more: Page) -> Entry {
    item(symbol, label, Action::OpenWindow(more))
}

/// `entries` for a system whose menus have no entries of two lines: a long one becomes two.
/// Those with a check mark and submenus stay one, and move.
pub fn in_single_lines(entries: Vec<Entry>, measure: &dyn Fn(&str) -> f32) -> Vec<Entry> {
    let single = |entry| match entry {
        Entry::Item {
            symbol,
            label,
            action,
        } => {
            let lines = menu_text::split(&label, true, measure).lines.into_iter();
            let lines = lines.enumerate().map(|(i, label)| Entry::Item {
                symbol: symbol.filter(|_| i == 0),
                label,
                action: action.clone(),
            });
            lines.collect()
        }
        entry => vec![entry],
    };
    entries.into_iter().flat_map(single).collect()
}

/// Whether the daemon's "Enabled" for emulation cannot be believed. A daemon
/// Perry did not start may still run the dummy backend it fell back to without
/// the permissions: it ignores `EnableEmulation` while that runs, reports
/// "Enabled" all the same, and IPC does not say which backend is active. Perry's
/// own grants say nothing about it either, and it is not restarted by Perry.
/// Capture has no such fallback. Only matters where there are permissions.
fn emulation_unverified(state: &State) -> bool {
    state.permissions().is_some()
        && *state.process() == Process::Adopted
        && state.emulation() == Some(Status::Enabled)
}

fn status_entries(state: &State, health: &Health) -> Vec<Entry> {
    let foreign = *state.process() == Process::Adopted;
    let general = |symbol, status: String| info(symbol, status, Page::General);
    let status = match health {
        Health::Running if foreign => {
            let status = "Perry is running (started elsewhere)".to_owned();
            general(Symbol::Connected, status)
        }
        Health::Running => match state.connection() {
            Some(connection) => {
                let symbol = match connection {
                    Connection::Controlling(_) => Symbol::Controlling,
                    Connection::Connected(_) => Symbol::Connected,
                    Connection::Nobody => Symbol::NotConnected,
                };
                info(symbol, connection_label(state, &connection), Page::Devices)
            }
            None => general(Symbol::Connected, "Perry is running".to_owned()),
        },
        Health::Starting => general(Symbol::Starting, "Perry is starting…".to_owned()),
        Health::Stopped => general(Symbol::Stopped, "Perry is stopped".to_owned()),
        Health::Needs(permission) => general(Symbol::Warning, format!("Perry needs {permission}")),
        Health::Failing(reason) => {
            general(Symbol::Warning, format!("Perry is not working: {reason}"))
        }
    };
    let mut entries = vec![status];
    if *health == Health::Running && emulation_unverified(state) {
        entries.push(info(
            Symbol::Warning,
            "If this Mac cannot be controlled, quit the other Lan Mouse",
            Page::General,
        ));
    }
    entries
}

fn connection_label(state: &State, connection: &Connection) -> String {
    let mut peers = state.peers().map(|(_, peer)| peer_name(state, peer));
    let only = peers.next().filter(|_| peers.next().is_none());
    match connection {
        Connection::Controlling(Some(name)) => format!("Controlling {}", menu_text::name(name)),
        Connection::Controlling(None) => "Controlling another device".to_owned(),
        Connection::Connected(names) => {
            let names: Vec<_> = names.iter().map(|name| menu_text::name(name)).collect();
            format!("Connected to {}", names.join(", "))
        }
        Connection::Nobody => match only {
            Some(only) => format!("Not connected to {only}"),
            None => "Not connected".to_owned(),
        },
    }
}

fn peer_name(state: &State, peer: &Peer) -> String {
    menu_text::name(&state.peer_name(peer))
}

fn name_of(state: &State, device: &str) -> String {
    menu_text::name(&state.name_of(device))
}

fn shortened(error: &str) -> String {
    let mut short: String = error.chars().take(MAX_ERROR_CHARS).collect();
    if short.len() < error.len() {
        short.push('…');
    }
    short
}

/// what to do about missing permissions and the like
fn remedies(state: &State, health: &Health) -> Vec<Entry> {
    // before it is started, the service needs nothing
    if *health == Health::Stopped {
        return vec![];
    }
    let mut entries = vec![];
    let disabled = [state.capture(), state.emulation()].contains(&Some(Status::Disabled));
    if let Some(permissions) = state.permissions() {
        // input control is granted through the Accessibility pane as well
        if !permissions.accessibility || !permissions.post_event {
            entries.push(item(
                Symbol::Permission,
                "Allow Accessibility…",
                Action::GrantAccessibility,
            ));
        }
        // Accessibility comes first and usually covers Input Monitoring
        if permissions.accessibility && !permissions.input_monitoring {
            entries.push(item(
                Symbol::Keyboard,
                "Allow Input Monitoring…",
                Action::GrantInputMonitoring,
            ));
        }
        if (permissions.missing().is_some() || disabled) && state.relaunchable() {
            entries.push(item(Symbol::Again, "Relaunch Perry", Action::Relaunch));
        }
    }
    // our own service is restarted instead
    if disabled && !matches!(health, Health::Needs(_)) && *state.process() == Process::Adopted {
        entries.push(item(Symbol::Again, "Try again", Action::TryAgain));
    }
    // what comes from the other machine still arrives
    if state.clipboard() == Some(ClipboardStatus::AccessDenied) {
        entries.push(item(
            Symbol::Clipboard,
            "Allow reading the clipboard…",
            Action::GrantClipboard,
        ));
    }
    entries
}

const HERE: &str = if cfg!(windows) { "this PC" } else { "this Mac" };

/// Who uses a microphone or camera now, on both sides: whoever is near it has to be able to
/// see that, and to end it.
fn use_entries(state: &State) -> Vec<Entry> {
    let mut entries = vec![];
    let sound = &state.sound().links;
    for link in sound.iter().filter(|link| link.listens) {
        let name = name_of(state, &link.device);
        let text = format!("Microphone on: {name} is listening");
        entries.push(info(Symbol::Microphone, text, Page::Audio));
        entries.push(item(
            Symbol::NoMicrophone,
            "Stop sharing the microphone",
            Action::StopMicrophone,
        ));
    }
    let cameras = &state.camera().links;
    for link in cameras.iter().filter(|link| link.films) {
        let name = name_of(state, &link.device);
        let text = format!("Camera on: {name} is using it");
        entries.push(info(Symbol::Camera, text, Page::Camera));
        entries.push(item(
            Symbol::NoCamera,
            "Stop sharing the camera",
            Action::StopCamera,
        ));
    }
    for link in sound.iter().filter(|l| l.microphone == Offer::InUse) {
        let name = name_of(state, &link.device);
        let text = format!("Using {name}’s microphone");
        entries.push(info(Symbol::Microphone, text, Page::Audio));
    }
    for link in cameras.iter().filter(|l| l.camera == Offer::InUse) {
        let name = name_of(state, &link.device);
        let text = format!("Using {name}’s camera");
        entries.push(info(Symbol::Camera, text, Page::Camera));
    }
    entries
}

/// One choice for all devices. Which one plays where, each by itself, is in the window.
fn sound_entry(state: &State, sound: &Sound) -> Option<Entry> {
    let all = sound.listens();
    let several = sound.links.len() > 1;
    let entries = all.into_iter().map(|listen| Entry::Check {
        symbol: match &listen {
            Listen::Apart => Symbol::Quiet,
            Listen::Here | Listen::On(_) => Symbol::Device,
            Listen::Everywhere => Symbol::Loud,
        },
        label: match &listen {
            Listen::Apart => "Each device plays its own".to_owned(),
            Listen::Here => format!("All on {HERE}"),
            Listen::On(device) => format!("All on {}", name_of(state, device)),
            Listen::Everywhere if several => "All on every device".to_owned(),
            Listen::Everywhere => "All on both".to_owned(),
        },
        checked: sound.is(&listen),
        action: Action::Listen(listen),
    });
    let entries: Vec<_> = entries.collect();
    (!entries.is_empty()).then(|| Entry::Submenu {
        symbol: Symbol::Sound,
        label: "Sound".to_owned(),
        entries,
    })
}

/// The window has all of this at any time. Here it is what is needed now.
fn service_entries(process: &Process, health: &Health) -> Vec<Entry> {
    match process {
        Process::Stopped => vec![item(Symbol::Start, "Start Perry", Action::Start)],
        // a restart would not bring back the permission
        Process::Suspended => vec![item(Symbol::Stop, "Stop Perry", Action::Stop)],
        Process::Spawned | Process::Exited { .. } | Process::SpawnFailed { .. } => {
            let restart = matches!(health, Health::Failing(_));
            let restart = restart.then(|| item(Symbol::Again, "Restart Perry", Action::Restart));
            let stop = item(Symbol::Stop, "Stop Perry", Action::Stop);
            restart.into_iter().chain([stop]).collect()
        }
        // not ours, or not known yet
        Process::Adopted | Process::Pending => vec![],
    }
}

/// `settled`: see [`State::health`]
pub fn menu_model(state: &State, settled: bool) -> Vec<Entry> {
    let health = state.health(settled);
    let mut first = status_entries(state, &health);
    if let Some(error) = state.error() {
        let text = format!("Problem: {}", shortened(error));
        first.push(info(Symbol::Warning, text, Page::Logs));
    }
    first.extend(remedies(state, &health));
    for fp in state.pending() {
        first.push(item(
            Symbol::NewDevice,
            format!("Approve new device {}…", name_of(state, fp)),
            Action::Approve(fp.clone()),
        ));
    }

    first.extend(use_entries(state));

    // A single one that is on is in the first line already.
    let is_on = |(_, peer): &(ClientHandle, &Peer)| peer.state.active;
    let choose = state.peers().count() > 1 || !state.peers().all(|peer| is_on(&peer));
    let devices = state.peers().filter(|_| choose);
    let mut daily: Vec<Entry> = devices
        .map(|(handle, peer)| Entry::Check {
            symbol: Symbol::Device,
            label: peer_name(state, peer),
            checked: peer.state.active,
            action: Action::SetActive(handle, !peer.state.active),
        })
        .collect();
    // only once the service has told that there are none
    if state.synced() && state.peers().next().is_none() {
        daily.push(item(
            Symbol::AddDevice,
            "Set up a device…",
            Action::OpenWindow(Page::Devices),
        ));
    }
    daily.extend(sound_entry(state, state.sound()));

    let mut last = vec![item(
        Symbol::Settings,
        "Settings…",
        Action::OpenWindow(Page::default()),
    )];
    if matches!(health, Health::Failing(_)) || state.error().is_some() {
        last.push(item(Symbol::Logs, "Logs…", Action::OpenWindow(Page::Logs)));
    }
    last.extend(service_entries(state.process(), &health));
    last.push(item(Symbol::Quit, "Quit Perry", Action::Quit));
    [first, daily, last]
        .into_iter()
        .filter(|group| !group.is_empty())
        .collect::<Vec<_>>()
        .join(&Entry::Separator)
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use lan_mouse_ipc::{ClientConfig, ClientState, FrontendEvent, Position};

    use super::*;
    use crate::permissions::Permissions;
    use crate::{
        control::{
            Access, Camera, CameraLink, CameraSettings, Output, Place, SoundLink, VirtualCamera,
        },
        state::Shared,
    };

    const PC: &str = "ab:cd:ef:01:02";

    /// all entries, those of a submenu after it
    fn flat(menu: &[Entry]) -> Vec<&Entry> {
        menu.iter()
            .flat_map(|entry| {
                let inner = match entry {
                    Entry::Submenu { entries, .. } => flat(entries),
                    _ => vec![],
                };
                std::iter::once(entry).chain(inner)
            })
            .collect()
    }

    /// all actions in the menu that can be clicked
    fn actions(menu: &[Entry]) -> Vec<Action> {
        flat(menu)
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Item { action, .. } | Entry::Check { action, .. } => Some(action.clone()),
                _ => None,
            })
            .collect()
    }

    /// all texts, with `-` for separators
    fn labels(menu: &[Entry]) -> Vec<&str> {
        flat(menu).into_iter().map(label).collect()
    }

    fn label(entry: &Entry) -> &str {
        match entry {
            Entry::Item { label, .. }
            | Entry::Check { label, .. }
            | Entry::Submenu { label, .. } => label,
            Entry::Separator => "-",
        }
    }

    fn peer(handle: ClientHandle, active: bool) -> FrontendEvent {
        let config = ClientConfig {
            hostname: Some("windows-pc".to_owned()),
            pos: Position::Right,
            ..Default::default()
        };
        let state = ClientState {
            active,
            ..Default::default()
        };
        FrontendEvent::Created(handle, config, state)
    }

    /// our own service, connected and reporting that everything works
    fn running() -> State {
        let mut state = State::default();
        state.set_process(Process::Spawned);
        state.connected(1);
        state.apply(FrontendEvent::Enumerate(vec![]));
        report(&mut state, Status::Enabled, Status::Enabled);
        state
    }

    fn report(state: &mut State, capture: Status, emulation: Status) {
        state.apply(FrontendEvent::CaptureStatus(capture));
        state.apply(FrontendEvent::EmulationStatus(emulation));
    }

    fn status(state: &State) -> String {
        labels(&menu_model(state, true))[0].to_owned()
    }

    fn assert_menu(state: &State, expected: &[&str]) {
        assert_eq!(labels(&menu_model(state, true)), expected);
    }

    #[test]
    fn initial_menu() {
        let expected = ["Perry is starting…", "-", "Settings…", "Quit Perry"];
        assert_menu(&State::default(), &expected);
    }

    #[test]
    fn the_menu_of_a_running_service() {
        let mut state = running();
        let without = [
            "Not connected",
            "-",
            "Set up a device…",
            "-",
            "Settings…",
            "Stop Perry",
            "Quit Perry",
        ];
        assert_menu(&state, &without);
        state.apply(peer(3, true));
        state.apply(FrontendEvent::ClipboardStatus(ClipboardStatus::Enabled));
        let with = [
            "Not connected to windows-pc",
            "-",
            "Settings…",
            "Stop Perry",
            "Quit Perry",
        ];
        assert_menu(&state, &with);
        state.apply(FrontendEvent::Controlling(true));
        assert!(labels(&menu_model(&state, true)).contains(&"Controlling windows-pc"));
    }

    #[test]
    fn a_stopped_service_can_only_be_started() {
        let mut state = running();
        state.set_permissions(permissions(false, false, false));
        state.set_process(Process::Stopped);
        state.disconnected();
        assert_menu(
            &state,
            &[
                "Perry is stopped",
                "-",
                "Settings…",
                "Start Perry",
                "Quit Perry",
            ],
        );
    }

    #[test]
    fn a_foreign_service_can_neither_be_stopped_nor_restarted() {
        let mut state = running();
        state.set_process(Process::Adopted);
        assert_eq!(status(&state), "Perry is running (started elsewhere)");
        let actions = actions(&menu_model(&state, true));
        for action in [Action::Start, Action::Stop, Action::Restart] {
            assert!(!actions.contains(&action), "{action:?}");
        }
    }

    #[test]
    fn a_failing_service_says_so_and_can_be_stopped() {
        let retry_in = Duration::from_secs(1);
        let exited = Process::Exited {
            code: None,
            retry_in,
        };
        let error = "no such file".to_owned();
        let unstartable = Process::SpawnFailed { error, retry_in };
        for process in [exited, unstartable] {
            let mut state = State::default();
            state.set_process(process);
            assert!(status(&state).starts_with("Perry is not working: "));
            let actions = actions(&menu_model(&state, true));
            assert!(actions.contains(&Action::Stop));
            assert!(actions.contains(&Action::Restart));
        }
    }

    #[test]
    fn a_suspended_service_can_be_stopped_but_not_restarted() {
        let mut state = State::default();
        state.set_permissions(permissions(false, false, false));
        state.set_process(Process::Suspended);
        assert_eq!(status(&state), "Perry needs Accessibility");
        let actions = actions(&menu_model(&state, true));
        assert!(actions.contains(&Action::Stop));
        assert!(!actions.contains(&Action::Restart));
    }

    #[test]
    fn device_entries_follow_the_state() {
        let mut state = running();
        state.apply(peer(3, true));
        let menu = menu_model(&state, true);
        // with one that is on there is nothing to choose
        assert!(!actions(&menu).contains(&Action::SetActive(3, false)));
        assert!(!labels(&menu).contains(&"Set up a device…"));
        state.apply(peer(4, false));
        let both = actions(&menu_model(&state, true));
        assert!(both.contains(&Action::SetActive(3, false)));
        assert!(both.contains(&Action::SetActive(4, true)));
        state.apply(FrontendEvent::Deleted(3));
        let off = actions(&menu_model(&state, true));
        assert!(off.contains(&Action::SetActive(4, true)));
        state.apply(FrontendEvent::Deleted(4));
        assert!(labels(&menu_model(&state, true)).contains(&"Set up a device…"));
    }

    #[test]
    fn the_window_says_what_the_menu_says() {
        use crate::control::Trouble;

        let window = |state: &State, settled| {
            let settings = Default::default();
            state.window_status(
                settled,
                &settings,
                Shared::default(),
                Path::new("s"),
                Path::new("a"),
            )
        };
        let mut state = running();
        report(&mut state, Status::Disabled, Status::Enabled);
        for process in [Process::Spawned, Process::Adopted] {
            state.set_process(process);
            for settled in [false, true] {
                let menu = labels(&menu_model(&state, settled))[0].to_owned();
                match window(&state, settled).trouble {
                    Some(Trouble::Starting) => assert_eq!(menu, "Perry is starting…"),
                    Some(Trouble::Failing(why)) => {
                        assert_eq!(menu, format!("Perry is not working: {why}"))
                    }
                    None => panic!("{menu}"),
                }
            }
        }
        report(&mut state, Status::Enabled, Status::Enabled);
        assert_eq!(window(&state, true).trouble, None);
    }

    #[test]
    fn disabled_input_is_a_failure_once_it_lasts() {
        let mut state = running();
        for (capture, emulation) in [
            (Status::Disabled, Status::Enabled),
            (Status::Enabled, Status::Disabled),
            (Status::Disabled, Status::Disabled),
        ] {
            report(&mut state, capture, emulation);
            let early = menu_model(&state, false);
            assert_eq!(labels(&early)[0], "Perry is starting…");
            assert!(status(&state).starts_with("Perry is not working: "));
            // restarting covers it for our own service
            assert!(!actions(&menu_model(&state, true)).contains(&Action::TryAgain));
            state.set_process(Process::Adopted);
            assert!(actions(&menu_model(&state, true)).contains(&Action::TryAgain));
            // which cannot help without the permission
            let mut denied = State::default();
            denied.set_process(Process::Adopted);
            denied.connected(1);
            denied.set_permissions(permissions(false, false, false));
            report(&mut denied, capture, emulation);
            assert!(!actions(&menu_model(&denied, true)).contains(&Action::TryAgain));
            state.set_process(Process::Spawned);
        }
    }

    #[test]
    fn a_known_device_has_its_name_everywhere() {
        let mut state = running();
        let fp = "aa:bb:cc:dd:ee:ff".to_owned();
        let FrontendEvent::Created(handle, config, mut client) = peer(3, true) else {
            unreachable!()
        };
        client.fingerprint = Some(fp.clone());
        state.apply(FrontendEvent::Created(handle, config, client));
        let before = menu_model(&state, true);
        let unnamed = menu_text::name(&device_names::unnamed(&fp));
        let unnamed = format!("Not connected to {unnamed}");
        assert!(labels(&before).contains(&unnamed.as_str()));

        state.apply(FrontendEvent::DeviceNames {
            own: None,
            computer: None,
            given: [(fp.clone(), "Studio".to_owned())].into(),
        });
        state.apply(FrontendEvent::Controlling(true));
        let menu = menu_model(&state, true);
        assert!(labels(&menu).contains(&"Controlling Studio"));
        // an open menu is not replaced
        assert_eq!(menu_update(Some(&before), &menu), Update::InPlace);
        // typed on this computer
        let keys = [(fp, "Desk".to_owned())].into();
        state.apply(FrontendEvent::AuthorizedUpdated(keys));
        assert!(labels(&menu_model(&state, true)).contains(&"Controlling Desk"));
    }

    #[test]
    fn approval_entries() {
        let mut state = running();
        let fp = "aa:bb:cc:dd:ee:ff".to_owned();
        for _ in 0..2 {
            state.apply(FrontendEvent::ConnectionAttempt {
                fingerprint: fp.clone(),
            });
        }
        let menu = menu_model(&state, true);
        let approvals: Vec<_> = labels(&menu)
            .into_iter()
            .filter(|l| l.starts_with("Approve"))
            .collect();
        let name = menu_text::name(&device_names::unnamed(&fp));
        assert_eq!(approvals, [format!("Approve new device {name}…")]);
        assert!(actions(&menu).contains(&Action::Approve(fp.clone())));

        state.approve(&fp);
        assert!(!actions(&menu_model(&state, true)).contains(&Action::Approve(fp)));
    }

    fn permissions(accessibility: bool, input_monitoring: bool, post_event: bool) -> Permissions {
        Permissions {
            accessibility,
            input_monitoring,
            post_event,
        }
    }

    #[test]
    fn a_missing_permission_overrides_what_the_service_reports() {
        // it claims that everything works, as it does with dummy emulation
        let accessibility = Action::GrantAccessibility;
        let input_monitoring = Action::GrantInputMonitoring;
        for (granted, needs, offered, other) in [
            (
                permissions(false, false, false),
                "Perry needs Accessibility",
                &accessibility,
                &input_monitoring,
            ),
            (
                permissions(true, false, true),
                "Perry needs Input Monitoring",
                &input_monitoring,
                &accessibility,
            ),
            (
                permissions(true, true, false),
                "Perry needs Accessibility",
                &accessibility,
                &input_monitoring,
            ),
        ] {
            let mut state = running();
            state.set_permissions(granted);
            assert_eq!(status(&state), needs);
            let actions = actions(&menu_model(&state, true));
            assert!(actions.contains(offered));
            assert!(!actions.contains(other));
            assert!(!actions.contains(&Action::Relaunch), "not from a bundle");
        }
    }

    #[test]
    fn full_permissions_add_nothing() {
        let mut state = running();
        state.set_relaunchable(true);
        let without = menu_model(&state, true);
        state.set_permissions(permissions(true, true, true));
        assert_eq!(menu_model(&state, true), without);
    }

    #[test]
    fn a_grant_does_not_make_a_foreign_service_emulate() {
        const HINT: &str = "If this Mac cannot be controlled, quit the other Lan Mouse";
        let hinted = |state: &State| labels(&menu_model(state, true)).contains(&HINT);
        let mut state = running();
        state.set_process(Process::Adopted);
        // Windows has no such fallback
        assert!(!hinted(&state));
        state.set_permissions(permissions(true, true, true));
        assert!(hinted(&state));
        // what it says about not emulating is believed
        report(&mut state, Status::Enabled, Status::Disabled);
        assert!(!hinted(&state));
        // our own one is restarted on a grant
        report(&mut state, Status::Enabled, Status::Enabled);
        state.set_process(Process::Spawned);
        assert!(!hinted(&state));
    }

    #[test]
    fn relaunch_is_offered_while_something_is_stuck() {
        let mut state = running();
        state.set_relaunchable(true);
        state.set_permissions(permissions(false, false, false));
        let offered = |state: &State| actions(&menu_model(state, true)).contains(&Action::Relaunch);
        assert!(offered(&state));
        state.set_permissions(permissions(true, true, true));
        assert!(!offered(&state));
        // granted, but the service still did not come up
        report(&mut state, Status::Disabled, Status::Enabled);
        assert!(offered(&state));
    }

    #[test]
    fn what_was_denied_can_be_allowed() {
        let mut state = running();
        let mut offered = |status| {
            state.apply(FrontendEvent::ClipboardStatus(status));
            actions(&menu_model(&state, true)).contains(&Action::GrantClipboard)
        };
        assert!(!offered(ClipboardStatus::Enabled));
        assert!(offered(ClipboardStatus::AccessDenied));
        assert!(!offered(ClipboardStatus::Disabled));
    }

    #[test]
    fn all_sound_can_be_heard_in_one_place() {
        let entries = |sound: &Sound| {
            let mut state = running();
            state.set_sound(sound.clone());
            let menu = menu_model(&state, true);
            let sound = menu.into_iter().find_map(|entry| match entry {
                Entry::Submenu { label, entries, .. } if label == "Sound" => Some(entries),
                _ => None,
            });
            let entries = sound.into_iter().flatten().map(|entry| match entry {
                Entry::Check {
                    label,
                    checked,
                    action: Action::Listen(listen),
                    ..
                } => (label, checked, listen),
                other => panic!("{other:?}"),
            });
            entries.collect::<Vec<_>>()
        };
        let checked = |sound: &Sound| {
            let entries = entries(sound).into_iter();
            let checked = entries.filter(|(_, checked, _)| *checked);
            checked.map(|(_, _, listen)| listen).collect::<Vec<_>>()
        };
        let mut sound = Sound::default();
        sound.links.push(SoundLink {
            device: PC.to_owned(),
            output: Place::Itself,
            ..Default::default()
        });
        assert_eq!(entries(&sound), [], "not shared");
        sound.settings.shared = true;
        let labels: Vec<_> = entries(&sound).into_iter().map(|(l, _, _)| l).collect();
        let expected = [
            "Each device plays its own".to_owned(),
            format!("All on {HERE}"),
            format!("All on {}", menu_text::name("Device ab:cd:ef:01")),
            "All on both".to_owned(),
        ];
        assert_eq!(labels, expected);
        assert_eq!(checked(&sound), [Listen::Apart]);

        sound.settings.output = Output::Only(PC.to_owned());
        assert_eq!(checked(&sound), [Listen::On(PC.to_owned())]);
        sound.settings.output = Output::Here;
        sound.links[0].output = Place::Here;
        assert_eq!(checked(&sound), [Listen::Here]);
        sound.settings.output = Output::Everywhere;
        sound.links[0].output = Place::Everywhere;
        assert_eq!(checked(&sound), [Listen::Everywhere]);
        // each one's is played by the other: that is none of these
        sound.settings.output = Output::Only(PC.to_owned());
        sound.links[0].output = Place::Here;
        assert_eq!(checked(&sound), []);

        sound.links.clear();
        assert_eq!(entries(&sound), [], "nowhere else to hear it");
    }

    #[test]
    fn a_microphone_or_camera_that_is_on_is_shown() {
        let pc = &menu_text::name("Device ab:cd:ef:01");
        let mut sound = Sound::default();
        sound.settings.shared = true;
        sound.settings.microphone = Access::Only(PC.to_owned());
        sound.links.push(SoundLink {
            device: PC.to_owned(),
            microphone: Offer::Offered,
            ..Default::default()
        });
        let mut camera = Camera {
            settings: CameraSettings {
                shared: Some(true),
                offered_to: Access::Only(PC.to_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        camera.links.push(CameraLink {
            device: PC.to_owned(),
            camera: Offer::Offered,
            virtual_camera: VirtualCamera::Perry,
            ..Default::default()
        });
        let mut state = running();
        // that they are shared is no news
        state.set_sound(sound.clone());
        state.set_camera(camera.clone());
        let before = labels(&menu_model(&state, true)).join("|");
        assert!(!before.contains("icrophone") && !before.contains("amera"));

        sound.links[0].listens = true;
        camera.links[0].films = true;
        state.set_sound(sound.clone());
        state.set_camera(camera.clone());
        let menu = menu_model(&state, true);
        // whoever is near it sees that without opening anything else
        let top: Vec<_> = menu.iter().map(label).collect();
        let expected = [
            &format!("Microphone on: {pc} is listening"),
            "Stop sharing the microphone",
            &format!("Camera on: {pc} is using it"),
            "Stop sharing the camera",
            "-",
        ];
        assert_eq!(top[1..6], expected);
        assert!(actions(&menu).contains(&Action::StopMicrophone));
        assert!(actions(&menu).contains(&Action::StopCamera));

        // the other way round
        sound.links[0].listens = false;
        sound.links[0].microphone = Offer::InUse;
        camera.links[0].films = false;
        camera.links[0].camera = Offer::InUse;
        state.set_sound(sound);
        state.set_camera(camera);
        let menu = menu_model(&state, true);
        let expected = [
            format!("Using {pc}’s microphone"),
            format!("Using {pc}’s camera"),
        ];
        assert_eq!(labels(&menu)[1..3], expected);
    }

    #[test]
    fn no_jargon() {
        let mut states = vec![State::default(), running()];
        let mut foreign = running();
        foreign.set_process(Process::Adopted);
        foreign.set_permissions(permissions(true, true, true));
        states.push(foreign);
        for (capture, emulation) in [
            (Status::Disabled, Status::Enabled),
            (Status::Enabled, Status::Disabled),
            (Status::Disabled, Status::Disabled),
        ] {
            let mut state = running();
            state.set_process(Process::Adopted);
            report(&mut state, capture, emulation);
            states.push(state);
        }
        for state in &states {
            for label in labels(&menu_model(state, true)) {
                let label = label.to_lowercase();
                for word in ["daemon", "peer", "client", "capture", "emulation"] {
                    assert!(!label.contains(word), "{label}");
                }
            }
        }
    }

    #[test]
    fn long_errors_are_truncated() {
        let mut state = State::default();
        state.set_error("é".repeat(200));
        let menu = menu_model(&state, true);
        let error = labels(&menu)
            .into_iter()
            .find(|l| l.starts_with("Problem: "))
            .unwrap();
        assert_eq!(
            error.chars().count(),
            "Problem: ".len() + MAX_ERROR_CHARS + 1
        );
    }

    #[test]
    fn unchanged_structure_updates_in_place() {
        let mut state = running();
        state.apply(peer(1, false));
        state.apply(peer(2, false));
        let before = menu_model(&state, true);
        assert_eq!(menu_update(None, &before), Update::Replace);
        assert_eq!(menu_update(Some(&before), &before), Update::Keep);

        // check mark and the flag in its action, and the texts
        state.apply(peer(1, true));
        state.apply(FrontendEvent::Controlling(true));
        let after = menu_model(&state, true);
        assert_eq!(menu_update(Some(&before), &after), Update::InPlace);
    }

    #[test]
    fn changed_structure_replaces_the_menu() {
        let mut state = running();
        state.apply(peer(1, false));
        let before = menu_model(&state, true);
        let replaced = |state: &State| {
            assert_eq!(
                menu_update(Some(&before), &menu_model(state, true)),
                Update::Replace
            );
        };

        // same shape, but the items now belong to another client handle
        state.apply(FrontendEvent::Deleted(1));
        state.apply(peer(2, false));
        replaced(&state);

        state.apply(FrontendEvent::Deleted(2));
        state.apply(peer(1, false));
        state.set_error("boom");
        replaced(&state);
    }

    #[test]
    fn a_status_leads_to_more_about_it() {
        let page = |state: &State| match &menu_model(state, true)[0] {
            Entry::Item { symbol, action, .. } => (symbol.unwrap(), action.clone()),
            other => panic!("{other:?}"),
        };
        let mut state = running();
        state.apply(peer(3, true));
        let devices = Action::OpenWindow(Page::Devices);
        assert_eq!(page(&state), (Symbol::NotConnected, devices.clone()));
        state.apply(FrontendEvent::Controlling(true));
        assert_eq!(page(&state), (Symbol::Controlling, devices));
        state.set_process(Process::Stopped);
        let general = Action::OpenWindow(Page::General);
        assert_eq!(page(&state), (Symbol::Stopped, general));
    }

    #[test]
    fn a_long_entry_becomes_two_where_they_have_one_line() {
        let long = "Connected to DESKTOP-4F7K2QX";
        let devices = Action::OpenWindow(Page::Devices);
        let menu = vec![
            info(Symbol::Connected, long, Page::Devices),
            Entry::Separator,
            item(Symbol::Quit, "Quit Perry", Action::Quit),
        ];
        let narrow = in_single_lines(menu.clone(), &|text| text.len() as f32 * 10.);
        assert_eq!(
            labels(&narrow),
            ["Connected to", "DESKTOP-4F7K2QX", "-", "Quit Perry"]
        );
        let second = Entry::Item {
            symbol: None,
            label: "DESKTOP-4F7K2QX".to_owned(),
            action: devices,
        };
        assert_eq!(narrow[1], second);
        assert_eq!(in_single_lines(menu.clone(), &|_| 0.), menu);
    }

    #[test]
    fn start_does_not_take_the_place_of_stop() {
        let one = |action| vec![item(Symbol::Again, "", action)];
        assert_eq!(
            menu_update(Some(&one(Action::Stop)), &one(Action::Start)),
            Update::Replace
        );
    }

    #[test]
    fn another_fingerprint_replaces_the_menu() {
        let model = |fp: &str| {
            let mut state = State::default();
            state.apply(FrontendEvent::ConnectionAttempt {
                fingerprint: fp.to_owned(),
            });
            menu_model(&state, true)
        };
        assert_eq!(
            menu_update(Some(&model("aa")), &model("bb")),
            Update::Replace
        );
    }
}
