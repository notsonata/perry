//! The dropdown as plain data. The binary turns it into native menu items.

use lan_mouse_ipc::{ClientHandle, Position, Status};

use crate::state::{State, short_fingerprint};

const MAX_ERROR_CHARS: usize = 90;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    SetActive(ClientHandle, bool),
    SetPosition(ClientHandle, Position),
    CopyFingerprint,
    Approve(String),
    EnableCapture,
    EnableEmulation,
    OpenConfig,
    OpenLogs,
    RestartDaemon,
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

fn same_target(a: &Action, b: &Action) -> bool {
    match (a, b) {
        // the flag follows the check mark; the item stays the peer's
        (Action::SetActive(a, _), Action::SetActive(b, _)) => a == b,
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

fn status_label(name: &str, status: Option<Status>) -> Entry {
    let status = match status {
        Some(Status::Enabled) => "Enabled",
        Some(Status::Disabled) => "Disabled",
        None => "unknown",
    };
    Entry::Label(format!("{name}: {status}"))
}

pub fn menu_model(state: &State) -> Vec<Entry> {
    // TODO(A2): macOS "needs Accessibility" status line goes with these.
    let mut menu = vec![
        Entry::Label(format!("Daemon: {}", state.daemon_status())),
        status_label("Capture", state.capture()),
        status_label("Emulation", state.emulation()),
    ];
    if let Some(error) = state.error() {
        let mut short: String = error.chars().take(MAX_ERROR_CHARS).collect();
        if short.len() < error.len() {
            short.push('…');
        }
        menu.push(Entry::Label(format!("Error: {short}")));
    }
    menu.push(Entry::Separator);

    let mut peers = state.peers().peekable();
    if peers.peek().is_none() {
        menu.push(Entry::Label("No peers configured".to_owned()));
    }
    for (handle, peer) in peers {
        let name = peer.name();
        menu.push(Entry::Check {
            label: format!("{name} ({})", peer.config.pos),
            checked: peer.state.active,
            action: Action::SetActive(handle, !peer.state.active),
        });
        let positions = [
            Position::Left,
            Position::Right,
            Position::Top,
            Position::Bottom,
        ];
        menu.push(Entry::Submenu {
            label: format!("Position of {name}"),
            entries: positions
                .into_iter()
                .map(|pos| Entry::Check {
                    label: pos.to_string(),
                    checked: peer.config.pos == pos,
                    action: Action::SetPosition(handle, pos),
                })
                .collect(),
        });
    }
    menu.push(Entry::Separator);

    menu.push(Entry::Item {
        label: "Copy this device's fingerprint".to_owned(),
        enabled: state.fingerprint().is_some(),
        action: Action::CopyFingerprint,
    });
    for fp in state.pending() {
        menu.push(item(
            format!("Approve connection from {}…", short_fingerprint(fp)),
            Action::Approve(fp.clone()),
        ));
    }
    if state.capture() == Some(Status::Disabled) {
        menu.push(item("Re-enable capture", Action::EnableCapture));
    }
    if state.emulation() == Some(Status::Disabled) {
        menu.push(item("Re-enable emulation", Action::EnableEmulation));
    }
    menu.push(Entry::Separator);

    menu.push(item("Open config file", Action::OpenConfig));
    menu.push(item("Open logs", Action::OpenLogs));
    // TODO(A2/A3): "Launch at login" check item goes here.
    menu.push(Entry::Separator);

    if state.process().owned() {
        menu.push(item("Restart daemon", Action::RestartDaemon));
    }
    menu.push(item("Quit Perry", Action::Quit));
    menu
}

#[cfg(test)]
mod tests {
    use lan_mouse_ipc::{ClientConfig, ClientState, FrontendEvent};

    use super::*;
    use crate::state::Process;

    /// all actions in the menu, including submenus, that can be clicked
    fn actions(menu: &[Entry]) -> Vec<Action> {
        menu.iter()
            .flat_map(|entry| match entry {
                Entry::Item {
                    enabled: true,
                    action,
                    ..
                }
                | Entry::Check { action, .. } => vec![action.clone()],
                Entry::Submenu { entries, .. } => actions(entries),
                _ => vec![],
            })
            .collect()
    }

    fn labels(menu: &[Entry]) -> Vec<&str> {
        menu.iter()
            .filter_map(|entry| match entry {
                Entry::Label(label)
                | Entry::Item { label, .. }
                | Entry::Check { label, .. }
                | Entry::Submenu { label, .. } => Some(label.as_str()),
                Entry::Separator => None,
            })
            .collect()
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

    #[test]
    fn initial_menu() {
        let menu = menu_model(&State::default());
        assert_eq!(
            labels(&menu),
            [
                "Daemon: starting",
                "Capture: unknown",
                "Emulation: unknown",
                "No peers configured",
                "Copy this device's fingerprint",
                "Open config file",
                "Open logs",
                "Quit Perry",
            ]
        );
        assert_eq!(
            actions(&menu),
            [Action::OpenConfig, Action::OpenLogs, Action::Quit]
        );
    }

    #[test]
    fn peer_entries_follow_the_state() {
        let mut state = State::default();
        state.apply(peer(3, true));
        let menu = menu_model(&state);
        assert!(labels(&menu).contains(&"windows-pc (right)"));
        let actions = actions(&menu);
        assert!(actions.contains(&Action::SetActive(3, false)));
        assert!(actions.contains(&Action::SetPosition(3, Position::Top)));

        let positions = menu
            .iter()
            .find_map(|e| match e {
                Entry::Submenu { entries, .. } => Some(entries),
                _ => None,
            })
            .unwrap();
        let checked: Vec<bool> = positions
            .iter()
            .map(|e| matches!(e, Entry::Check { checked: true, .. }))
            .collect();
        assert_eq!(checked, [false, true, false, false]);

        state.apply(FrontendEvent::Deleted(3));
        assert!(labels(&menu_model(&state)).contains(&"No peers configured"));
    }

    #[test]
    fn re_enable_only_when_disabled() {
        let mut state = State::default();
        state.apply(FrontendEvent::CaptureStatus(Status::Disabled));
        state.apply(FrontendEvent::EmulationStatus(Status::Enabled));
        let menu = menu_model(&state);
        assert!(labels(&menu).contains(&"Capture: Disabled"));
        assert!(labels(&menu).contains(&"Emulation: Enabled"));
        assert!(actions(&menu).contains(&Action::EnableCapture));
        assert!(!actions(&menu).contains(&Action::EnableEmulation));
    }

    #[test]
    fn fingerprint_and_approval_entries() {
        let mut state = State::default();
        state.apply(FrontendEvent::PublicKeyFingerprint("11:22".to_owned()));
        let fp = "aa:bb:cc:dd:ee:ff".to_owned();
        for _ in 0..2 {
            state.apply(FrontendEvent::ConnectionAttempt {
                fingerprint: fp.clone(),
            });
        }
        let menu = menu_model(&state);
        assert!(actions(&menu).contains(&Action::CopyFingerprint));
        let approvals: Vec<_> = labels(&menu)
            .into_iter()
            .filter(|l| l.starts_with("Approve"))
            .collect();
        assert_eq!(approvals, ["Approve connection from aa:bb:cc:dd…"]);
        assert!(actions(&menu).contains(&Action::Approve(fp.clone())));

        state.approve(&fp);
        assert!(!actions(&menu_model(&state)).contains(&Action::Approve(fp)));
    }

    #[test]
    fn restart_only_for_an_owned_daemon() {
        let mut state = State::default();
        state.set_process(Process::Adopted);
        assert!(!actions(&menu_model(&state)).contains(&Action::RestartDaemon));
        state.set_process(Process::Spawned);
        assert!(actions(&menu_model(&state)).contains(&Action::RestartDaemon));
    }

    #[test]
    fn long_errors_are_truncated() {
        let mut state = State::default();
        state.set_error("é".repeat(200));
        let menu = menu_model(&state);
        let error = labels(&menu)
            .into_iter()
            .find(|l| l.starts_with("Error: "))
            .unwrap();
        assert_eq!(error.chars().count(), "Error: ".len() + MAX_ERROR_CHARS + 1);
    }

    #[test]
    fn unchanged_structure_updates_in_place() {
        let mut state = State::default();
        state.apply(peer(1, false));
        let before = menu_model(&state);
        assert_eq!(menu_update(None, &before), Update::Replace);
        assert_eq!(menu_update(Some(&before), &before), Update::Keep);

        // check mark and the flag in its action
        state.apply(peer(1, true));
        let after = menu_model(&state);
        assert_eq!(menu_update(Some(&before), &after), Update::InPlace);

        // label texts and an enabled flag
        state.apply(FrontendEvent::PublicKeyFingerprint("11:22".to_owned()));
        state.apply(FrontendEvent::CaptureStatus(Status::Enabled));
        let after = menu_model(&state);
        assert_eq!(menu_update(Some(&before), &after), Update::InPlace);
    }

    #[test]
    fn changed_structure_replaces_the_menu() {
        let mut state = State::default();
        state.apply(peer(1, false));
        let before = menu_model(&state);
        let replaced = |state: &State| {
            assert_eq!(
                menu_update(Some(&before), &menu_model(state)),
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
    fn another_fingerprint_replaces_the_menu() {
        let model = |fp: &str| {
            let mut state = State::default();
            state.apply(FrontendEvent::ConnectionAttempt {
                fingerprint: fp.to_owned(),
            });
            menu_model(&state)
        };
        assert_eq!(
            menu_update(Some(&model("aa")), &model("bb")),
            Update::Replace
        );
    }
}
