//! The dropdown as plain data. The binary turns it into native menu items. It is for
//! daily use, short, and the same on both systems; what is set once is in the settings window.

use std::iter;

use lan_mouse_ipc::{ClientHandle, ClipboardStatus, Status};

use crate::{
    control::{CAMERA_AVAILABLE, Camera, CameraLink, Offer, Output, Page, Place, Sound, SoundLink},
    state::{Connection, Health, Process, State},
};

/// the longest line sets the width of the menu
const MAX_ERROR_CHARS: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    SetActive(ClientHandle, bool),
    Approve(String),
    ShareClipboard(bool),
    /// where the sound of this computer is played
    PlaySoundOn(Output),
    /// ask the device with this fingerprint to play its sound there
    PlaySoundOf(String, Place),
    /// let the device with this fingerprint use the microphone of this computer, or none
    OfferMicrophone(Option<String>),
    /// do not use the microphone of the device with this fingerprint any more
    StopMicrophoneOf(String),
    /// let the device with this fingerprint use the camera of this computer, or none
    OfferCamera(Option<String>),
    /// do not use the camera of the device with this fingerprint any more
    StopCameraOf(String),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// disabled text line
    Label(String),
    Item {
        label: String,
        enabled: bool,
        action: Action,
    },
    Check {
        label: String,
        checked: bool,
        enabled: bool,
        action: Action,
    },
    Submenu {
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
            (Entry::Label(_), Entry::Label(_)) | (Entry::Separator, Entry::Separator) => true,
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
        // the same item, whichever way a click would go
        (Action::ShareClipboard(_), Action::ShareClipboard(_)) => true,
        _ => a == b,
    }
}

fn item(label: impl Into<String>, action: Action) -> Entry {
    Entry::Item {
        label: label.into(),
        enabled: true,
        action,
    }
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
    let connection = state.connection().map(|c| connection_label(state, &c));
    let status = match health {
        Health::Running if foreign => "Perry is running (started elsewhere)".to_owned(),
        Health::Running => connection.unwrap_or_else(|| "Perry is running".to_owned()),
        Health::Starting => "Perry is starting…".to_owned(),
        Health::Stopped => "Perry is stopped".to_owned(),
        Health::Needs(permission) => format!("Perry needs {permission}"),
        Health::Failing(reason) => format!("Perry is not working: {reason}"),
    };
    let mut entries = vec![Entry::Label(status)];
    if *health == Health::Running && emulation_unverified(state) {
        entries.push(Entry::Label(
            "If this Mac cannot be controlled, quit the other Lan Mouse".to_owned(),
        ));
    }
    entries
}

fn connection_label(state: &State, connection: &Connection) -> String {
    let mut peers = state.peers().map(|(_, peer)| state.peer_name(peer));
    let only = peers.next().filter(|_| peers.next().is_none());
    match connection {
        // its name is right below
        Connection::Connected(names) if only.is_some_and(|only| *names == [only]) => {
            "Connected".to_owned()
        }
        Connection::Controlling(Some(name)) => format!("Controlling {name}"),
        Connection::Controlling(None) => "Controlling another device".to_owned(),
        Connection::Connected(names) => format!("Connected to {}", names.join(", ")),
        Connection::Nobody => "Not connected".to_owned(),
    }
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
            entries.push(item("Allow Accessibility…", Action::GrantAccessibility));
        }
        // Accessibility comes first and usually covers Input Monitoring
        if permissions.accessibility && !permissions.input_monitoring {
            entries.push(item(
                "Allow Input Monitoring…",
                Action::GrantInputMonitoring,
            ));
        }
        if (permissions.missing().is_some() || disabled) && state.relaunchable() {
            entries.push(item("Relaunch Perry", Action::Relaunch));
        }
    }
    // our own service is restarted instead
    if disabled && !matches!(health, Health::Needs(_)) && *state.process() == Process::Adopted {
        entries.push(item("Try again", Action::TryAgain));
    }
    // what comes from the other machine still arrives
    if state.clipboard() == Some(ClipboardStatus::AccessDenied) {
        entries.push(item("Allow reading the clipboard…", Action::GrantClipboard));
    }
    entries
}

/// Nothing where the service cannot use the clipboard.
fn clipboard_entry(status: ClipboardStatus) -> Option<Entry> {
    let on = match status {
        ClipboardStatus::Unsupported => return None,
        ClipboardStatus::Disabled => false,
        ClipboardStatus::Enabled | ClipboardStatus::AccessDenied => true,
    };
    Some(Entry::Check {
        label: "Share clipboard".to_owned(),
        checked: on,
        enabled: true,
        action: Action::ShareClipboard(!on),
    })
}

const HERE: &str = if cfg!(windows) { "This PC" } else { "This Mac" };

/// Where the sound of each device is played, and who may use the microphone. Nothing before
/// there is another one.
fn sound_entries(state: &State, sound: &Sound) -> Vec<Entry> {
    let settings = &sound.settings;
    let is_first = settings.output == Output::Here && settings.microphone.is_none();
    if !settings.shared || sound.links.is_empty() && is_first {
        return vec![];
    }
    let mut entries = vec![];
    if let Some(problem) = &sound.problem {
        entries.push(Entry::Label(format!("Problem: {}", shortened(problem))));
    }
    let this = if cfg!(windows) { "this PC" } else { "this Mac" };
    // whoever speaks near it has to be able to see this
    for link in &sound.links {
        let name = state.name_of(&link.device);
        if link.listens {
            entries.push(Entry::Label(format!("Microphone on: {name} is listening")));
        }
        if link.microphone == Offer::InUse {
            entries.push(Entry::Label(format!("Microphone of {name} is on")));
        }
    }
    let play_on = || Entry::Label("Play on".to_owned());
    let outputs = sound.outputs().into_iter().map(|(output, is_there)| {
        let label = match &output {
            Output::Here => HERE.to_owned(),
            Output::Only(device) if is_there => state.name_of(device),
            Output::Only(device) => format!("{} (not connected)", state.name_of(device)),
            Output::Everywhere => "Everywhere".to_owned(),
        };
        Entry::Check {
            label,
            checked: output == settings.output,
            enabled: is_there,
            action: Action::PlaySoundOn(output),
        }
    });
    entries.push(Entry::Submenu {
        label: format!("Sound of {this}"),
        entries: iter::once(play_on()).chain(outputs).collect(),
    });
    for link in &sound.links {
        let name = state.name_of(&link.device);
        let outputs = link.outputs().into_iter().map(|place| Entry::Check {
            label: match place {
                Place::Itself => name.clone(),
                Place::Here => HERE.to_owned(),
                Place::Everywhere => "Everywhere".to_owned(),
                Place::Elsewhere => "Another device".to_owned(),
            },
            checked: place == link.output,
            enabled: place != Place::Elsewhere,
            action: Action::PlaySoundOf(link.device.clone(), place),
        });
        entries.push(Entry::Submenu {
            label: format!("Sound of {name}"),
            entries: iter::once(play_on()).chain(outputs).collect(),
        });
    }
    let mut microphone = vec![Entry::Label(format!("Use {this}’s microphone on"))];
    let current = &settings.microphone;
    let listeners = sound.listeners();
    microphone.extend(offers(state, listeners, current, Action::OfferMicrophone));
    let offered = |link: &&SoundLink| link.microphone != Offer::Private;
    let mut others = sound.links.iter().filter(offered).peekable();
    if others.peek().is_some() {
        microphone.push(Entry::Separator);
    }
    microphone.extend(others.map(|link| {
        item(
            format!("Stop using {}’s microphone", state.name_of(&link.device)),
            Action::StopMicrophoneOf(link.device.clone()),
        )
    }));
    entries.push(Entry::Submenu {
        label: "Microphone".to_owned(),
        entries: microphone,
    });
    entries
}

/// One of these devices, or none, may use something of this computer.
fn offers<'a>(
    state: &'a State,
    devices: Vec<(Option<String>, bool)>,
    current: &'a Option<String>,
    action: fn(Option<String>) -> Action,
) -> impl Iterator<Item = Entry> + 'a {
    devices.into_iter().map(move |(device, is_there)| {
        let label = match &device {
            None => "No other device".to_owned(),
            Some(device) if is_there => state.name_of(device),
            Some(device) => format!("{} (not connected)", state.name_of(device)),
        };
        Entry::Check {
            label,
            checked: device == *current,
            // it can always be taken back
            enabled: is_there,
            action: action(device),
        }
    })
}

/// Who may use the camera, and whose is used here. Nothing before one can be.
fn camera_entries(state: &State, camera: &Camera) -> Vec<Entry> {
    let offered = |link: &&CameraLink| link.camera != Offer::Private;
    let others: Vec<_> = camera.links.iter().filter(offered).collect();
    let viewers = camera.viewers();
    let can_offer = CAMERA_AVAILABLE && viewers.len() > 1;
    if !can_offer && others.is_empty() {
        return vec![];
    }
    let mut entries = vec![];
    if let Some(problem) = &camera.problem {
        entries.push(Entry::Label(format!("Problem: {}", shortened(problem))));
    }
    // whoever sits in front of it has to be able to see this
    for link in &camera.links {
        let name = state.name_of(&link.device);
        if link.films {
            entries.push(Entry::Label(format!("Camera on: {name} is using it")));
        }
        if link.camera == Offer::InUse {
            entries.push(Entry::Label(format!("Camera of {name} is on")));
        }
    }
    let mut inside = vec![];
    if can_offer {
        let this = if cfg!(windows) { "this PC" } else { "this Mac" };
        inside.push(Entry::Label(format!("Use {this}’s camera on")));
        let current = &camera.offered_to;
        inside.extend(offers(state, viewers, current, Action::OfferCamera));
    }
    if !inside.is_empty() && !others.is_empty() {
        inside.push(Entry::Separator);
    }
    inside.extend(others.into_iter().map(|link| {
        item(
            format!("Stop using {}’s camera", state.name_of(&link.device)),
            Action::StopCameraOf(link.device.clone()),
        )
    }));
    entries.push(Entry::Submenu {
        label: "Camera".to_owned(),
        entries: inside,
    });
    entries
}

/// The window has all of this at any time. Here it is what is needed now.
fn service_entries(process: &Process, health: &Health) -> Vec<Entry> {
    match process {
        Process::Stopped => vec![item("Start Perry", Action::Start)],
        // a restart would not bring back the permission
        Process::Suspended => vec![item("Stop Perry", Action::Stop)],
        Process::Spawned | Process::Exited { .. } | Process::SpawnFailed { .. } => {
            let restart = matches!(health, Health::Failing(_));
            let restart = restart.then(|| item("Restart Perry", Action::Restart));
            let stop = item("Stop Perry", Action::Stop);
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
        first.push(Entry::Label(format!("Problem: {}", shortened(error))));
    }
    first.extend(remedies(state, &health));
    for fp in state.pending() {
        first.push(item(
            format!("Approve new device {}…", state.name_of(fp)),
            Action::Approve(fp.clone()),
        ));
    }

    let mut devices: Vec<Entry> = state
        .peers()
        .map(|(handle, peer)| Entry::Check {
            label: state.peer_name(peer),
            checked: peer.state.active,
            enabled: true,
            action: Action::SetActive(handle, !peer.state.active),
        })
        .collect();
    // only once the service has told that there are none
    if devices.is_empty() && state.synced() {
        devices.push(item("Set up a device…", Action::OpenWindow(Page::Devices)));
    }
    devices.extend(state.clipboard().and_then(clipboard_entry));

    let mut last = vec![item("Settings…", Action::OpenWindow(Page::default()))];
    if matches!(health, Health::Failing(_)) || state.error().is_some() {
        last.push(item("Logs…", Action::OpenWindow(Page::Logs)));
    }
    last.extend(service_entries(state.process(), &health));
    last.push(item("Quit Perry", Action::Quit));
    let mut sound = sound_entries(state, state.sound());
    sound.extend(camera_entries(state, state.camera()));
    [first, devices, sound, last]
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
    use crate::{control::VirtualCamera, state::Shared};

    /// all entries, those of a submenu after it
    fn flat(menu: &[Entry]) -> Vec<&Entry> {
        menu.iter()
            .flat_map(|entry| {
                let inner = match entry {
                    Entry::Submenu { entries, .. } => flat(entries),
                    _ => vec![],
                };
                iter::once(entry).chain(inner)
            })
            .collect()
    }

    /// all actions in the menu that can be clicked
    fn actions(menu: &[Entry]) -> Vec<Action> {
        flat(menu)
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Item {
                    enabled: true,
                    action,
                    ..
                }
                | Entry::Check { action, .. } => Some(action.clone()),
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
            Entry::Label(label)
            | Entry::Item { label, .. }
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
            "Not connected",
            "-",
            "windows-pc",
            "Share clipboard",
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
        assert!(actions(&menu).contains(&Action::SetActive(3, false)));
        assert!(!labels(&menu).contains(&"Set up a device…"));
        state.apply(FrontendEvent::Deleted(3));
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
        let unnamed = device_names::unnamed(&fp).to_string();
        assert!(labels(&before).contains(&unnamed.as_str()));

        state.apply(FrontendEvent::DeviceNames {
            own: None,
            computer: None,
            given: [(fp.clone(), "Studio".to_owned())].into(),
        });
        state.apply(FrontendEvent::Controlling(true));
        let menu = menu_model(&state, true);
        assert!(labels(&menu).contains(&"Studio"));
        assert!(labels(&menu).contains(&"Controlling Studio"));
        // an open menu is not replaced
        assert_eq!(menu_update(Some(&before), &menu), Update::InPlace);
        // typed on this computer
        let keys = [(fp, "Desk".to_owned())].into();
        state.apply(FrontendEvent::AuthorizedUpdated(keys));
        assert!(labels(&menu_model(&state, true)).contains(&"Desk"));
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
        let name = device_names::unnamed(&fp);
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
    fn the_clipboard_item_follows_the_service() {
        let entry = |state: &State| {
            menu_model(state, true).into_iter().find(|entry| {
                matches!(entry, Entry::Check { label, .. } if label.starts_with("Share clipboard"))
            })
        };
        let mut state = running();
        assert_eq!(entry(&state), None);
        let mut set = |status| {
            state.apply(FrontendEvent::ClipboardStatus(status));
            (entry(&state), menu_model(&state, true))
        };
        let check = |checked| {
            Some(Entry::Check {
                label: "Share clipboard".to_owned(),
                checked,
                enabled: true,
                action: Action::ShareClipboard(!checked),
            })
        };

        assert_eq!(set(ClipboardStatus::Unsupported).0, None);
        let (on, shown) = set(ClipboardStatus::Enabled);
        assert_eq!(on, check(true));
        let (off, next) = set(ClipboardStatus::Disabled);
        assert_eq!(off, check(false));
        assert_eq!(menu_update(Some(&shown), &next), Update::InPlace);
        // it can still be switched off, and there is a way to allow it
        let (denied, menu) = set(ClipboardStatus::AccessDenied);
        assert_eq!(denied, check(true));
        assert!(actions(&menu).contains(&Action::GrantClipboard));
        assert!(!actions(&shown).contains(&Action::GrantClipboard));

        // a new service has to report it again
        state.disconnected();
        assert_eq!(entry(&state), None);
    }

    #[test]
    fn the_output_of_each_device_can_be_chosen() {
        const PC: &str = "ab:cd:ef:01:02";
        let entries = |sound: &Sound| {
            let mut state = running();
            state.set_sound(sound.clone());
            let menu = menu_model(&state, true);
            let checked = flat(&menu).into_iter().filter_map(|entry| match entry {
                Entry::Check {
                    checked: true,
                    enabled,
                    action,
                    ..
                } => Some((action.clone(), *enabled)),
                _ => None,
            });
            let labels = labels(&menu).into_iter().map(str::to_owned);
            (
                labels.collect::<Vec<_>>().join("|"),
                checked.collect::<Vec<_>>(),
            )
        };
        let mut sound = Sound::default();
        sound.links.push(SoundLink {
            device: PC.to_owned(),
            output: Place::Itself,
            ..Default::default()
        });
        assert!(!entries(&sound).0.contains("Sound"), "not shared");
        sound.settings.shared = true;
        let pc = "Device ab:cd:ef:01";
        let (labels, checked) = entries(&sound);
        let own = format!(
            "Sound of this {}|Play on|{HERE}|{pc}|Everywhere|Sound of",
            &HERE[5..]
        );
        assert!(labels.contains(&own), "{labels}");
        let others = format!("Sound of {pc}|Play on|{pc}|{HERE}|Everywhere|Microphone|Use ");
        assert!(labels.contains(&others), "{labels}");
        let itself = (Action::PlaySoundOf(PC.to_owned(), Place::Itself), true);
        let nobody = (Action::OfferMicrophone(None), true);
        assert_eq!(
            checked,
            [
                (Action::PlaySoundOn(Output::Here), true),
                itself.clone(),
                nobody.clone()
            ]
        );

        sound.settings.output = Output::Only(PC.to_owned());
        let only = Action::PlaySoundOn(sound.settings.output.clone());
        assert_eq!(
            entries(&sound).1,
            [(only.clone(), true), itself, nobody.clone()]
        );
        sound.links[0].output = Place::Elsewhere;
        assert!(
            entries(&sound)
                .0
                .contains("Everywhere|Another device|Microphone|")
        );
        // it is still what is chosen
        sound.links.clear();
        let (labels, checked) = entries(&sound);
        assert!(labels.contains(&format!("|{pc} (not connected)|Everywhere|Microphone|")));
        assert_eq!(checked, [(only, false), nobody]);
        sound.settings.output = Output::Here;
        assert!(
            !entries(&sound).0.contains("Sound"),
            "there is nothing to choose"
        );
    }

    #[test]
    fn a_microphone_that_is_on_is_shown() {
        const PC: &str = "ab:cd:ef:01:02";
        let pc = "Device ab:cd:ef:01";
        let menu = |sound: &Sound| {
            let mut state = running();
            state.set_sound(sound.clone());
            menu_model(&state, true)
        };
        let mut sound = Sound::default();
        sound.settings.shared = true;
        sound.links.push(SoundLink {
            device: PC.to_owned(),
            ..Default::default()
        });
        let offer = Action::OfferMicrophone(Some(PC.to_owned()));
        let is_offered = |menu: &[Entry]| {
            flat(menu).into_iter().any(|entry| {
                matches!(entry, Entry::Check { checked: true, action, .. } if *action == offer)
            })
        };
        let first = menu(&sound);
        let labels_of = |menu: &[Entry]| labels(menu).join("|");
        assert!(labels_of(&first).contains(&format!("’s microphone on|No other device|{pc}|")));
        assert!(!is_offered(&first));
        assert!(!labels_of(&first).contains("listening"));
        assert!(!labels_of(&first).contains("Stop using"));

        sound.settings.microphone = Some(PC.to_owned());
        sound.links[0].listens = true;
        sound.links[0].microphone = Offer::InUse;
        let both = menu(&sound);
        assert!(is_offered(&both));
        for text in [
            format!("Microphone on: {pc} is listening"),
            format!("Microphone of {pc} is on"),
            format!("Stop using {pc}’s microphone"),
        ] {
            assert!(labels_of(&both).contains(&text), "{text}");
        }
        // whoever speaks near it sees that without opening anything
        let top: Vec<_> = both.iter().map(label).collect();
        assert!(top.contains(&format!("Microphone on: {pc} is listening").as_str()));
        assert!(top.len() <= 13, "short: {top:?}");
        assert_eq!(menu_update(Some(&first), &first.clone()), Update::Keep);
        // it can be taken back while the device is away
        sound.links.clear();
        let away = labels_of(&menu(&sound));
        assert!(away.contains(&format!("|No other device|{pc} (not connected)")));
    }

    #[test]
    fn a_camera_that_is_on_is_shown() {
        const PC: &str = "ab:cd:ef:01:02";
        let pc = "Device ab:cd:ef:01";
        let menu = |camera: &Camera| {
            let mut state = running();
            state.set_camera(camera.clone());
            menu_model(&state, true)
        };
        let mut camera = Camera::default();
        assert!(!labels(&menu(&camera)).join("|").contains("Camera"));
        camera.links.push(CameraLink {
            device: PC.to_owned(),
            virtual_camera: VirtualCamera::Installed,
            ..Default::default()
        });
        let offered = menu(&camera);
        let offer = Action::OfferCamera(Some(PC.to_owned()));
        assert_eq!(actions(&offered).contains(&offer), CAMERA_AVAILABLE);

        camera.offered_to = Some(PC.to_owned());
        camera.links[0].films = true;
        camera.links[0].camera = Offer::InUse;
        let both = menu(&camera);
        let top: Vec<_> = both.iter().map(label).collect();
        for text in [
            format!("Camera on: {pc} is using it"),
            format!("Camera of {pc} is on"),
        ] {
            assert!(top.contains(&text.as_str()), "{text}");
        }
        assert!(actions(&both).contains(&Action::StopCameraOf(PC.to_owned())));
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
    fn start_does_not_take_the_place_of_stop() {
        let one = |action| vec![item("", action)];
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
