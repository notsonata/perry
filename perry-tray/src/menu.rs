//! The dropdown as plain data. The binary turns it into native menu items.

use lan_mouse_ipc::{ClientHandle, ClipboardStatus, Position, Status};

use crate::{
    permissions::Permissions,
    state::{Process, State, UacHelper, short_fingerprint},
};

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
    /// open the Accessibility pane of System Settings
    GrantAccessibility,
    /// open the Input Monitoring pane of System Settings
    GrantInputMonitoring,
    /// start Perry anew, for grants a running process does not pick up
    Relaunch,
    SetLaunchAtLogin(bool),
    OpenLoginItems,
    ShareClipboard(bool),
    /// open the System Settings pane for access to what other apps copied
    GrantClipboard,
    /// install the Windows input helper, or repair it
    InstallUacHelper,
    RemoveUacHelper,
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

fn same_target(a: &Action, b: &Action) -> bool {
    match (a, b) {
        // the flag follows the check mark; the item stays the peer's
        (Action::SetActive(a, _), Action::SetActive(b, _)) => a == b,
        (Action::SetLaunchAtLogin(_), Action::SetLaunchAtLogin(_)) => true,
        // the same item, whichever way a click would go
        (Action::ShareClipboard(_), Action::ShareClipboard(_)) => true,
        (
            Action::InstallUacHelper | Action::RemoveUacHelper,
            Action::InstallUacHelper | Action::RemoveUacHelper,
        ) => true,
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

/// `missing`: the permission without which the daemon's report means nothing
fn status_label(name: &str, status: Option<Status>, missing: Option<&str>) -> Entry {
    let status = match (missing, status) {
        (Some(permission), _) => return Entry::Label(format!("{name}: needs {permission}")),
        (None, Some(Status::Enabled)) => "Enabled",
        (None, Some(Status::Disabled)) => "Disabled",
        (None, None) => "unknown",
    };
    Entry::Label(format!("{name}: {status}"))
}

fn capture_needs(permissions: Permissions) -> Option<&'static str> {
    if !permissions.accessibility {
        Some("Accessibility")
    } else if !permissions.input_monitoring {
        Some("Input Monitoring")
    } else {
        None
    }
}

fn emulation_needs(permissions: Permissions) -> Option<&'static str> {
    if !permissions.accessibility {
        Some("Accessibility")
    } else if !permissions.post_event {
        Some("input control (Accessibility)")
    } else {
        None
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

/// A running service is removed by a click; one that is installed but not
/// running is installed again, which repairs it.
fn uac_helper_entry(helper: UacHelper, busy: bool) -> Entry {
    let (label, action) = match (helper.installed, helper.running) {
        (true, true) => ("Allow input on UAC prompts", Action::RemoveUacHelper),
        (true, false) => (
            "Allow input on UAC prompts (not running)",
            Action::InstallUacHelper,
        ),
        (false, _) => ("Allow input on UAC prompts", Action::InstallUacHelper),
    };
    Entry::Check {
        label: label.to_owned(),
        checked: helper.installed,
        // a second install or removal cannot start meanwhile
        enabled: !busy,
        action,
    }
}

/// Nothing where the daemon cannot use the clipboard.
fn clipboard_entries(status: ClipboardStatus) -> Vec<Entry> {
    if status == ClipboardStatus::Unsupported {
        return vec![];
    }
    let on = status != ClipboardStatus::Disabled;
    let mut entries = vec![Entry::Check {
        label: "Share clipboard text".to_owned(),
        checked: on,
        enabled: true,
        action: Action::ShareClipboard(!on),
    }];
    // texts from the other machine still arrive
    if status == ClipboardStatus::AccessDenied {
        entries.push(item(
            "Allow reading the clipboard in System Settings…",
            Action::GrantClipboard,
        ));
    }
    entries
}

pub fn menu_model(state: &State) -> Vec<Entry> {
    let permissions = state.permissions();
    let capture_needs = permissions.and_then(capture_needs);
    let emulation_needs = permissions.and_then(emulation_needs);
    let mut menu = vec![
        Entry::Label(format!("Daemon: {}", state.daemon_status())),
        status_label("Capture", state.capture(), capture_needs),
    ];
    if emulation_needs.is_none() && emulation_unverified(state) {
        menu.push(Entry::Label(
            "Emulation: Lan Mouse service needs a restart to apply permissions".to_owned(),
        ));
        menu.push(Entry::Label(
            "Stop that service and Perry starts its own".to_owned(),
        ));
    } else {
        menu.push(status_label(
            "Emulation",
            state.emulation(),
            emulation_needs,
        ));
    }
    if let Some(error) = state.error() {
        let mut short: String = error.chars().take(MAX_ERROR_CHARS).collect();
        if short.len() < error.len() {
            short.push('…');
        }
        menu.push(Entry::Label(format!("Error: {short}")));
    }
    if let Some(permissions) = permissions {
        // input control is granted through the Accessibility pane as well
        if !permissions.accessibility || !permissions.post_event {
            menu.push(item("Grant Accessibility…", Action::GrantAccessibility));
        }
        // Accessibility comes first and usually covers Input Monitoring
        if permissions.accessibility && !permissions.input_monitoring {
            menu.push(item(
                "Grant Input Monitoring…",
                Action::GrantInputMonitoring,
            ));
        }
        let stuck = capture_needs.is_some()
            || emulation_needs.is_some()
            || state.capture() == Some(Status::Disabled)
            || state.emulation() == Some(Status::Disabled);
        if stuck && state.relaunchable() {
            menu.push(item("Relaunch Perry", Action::Relaunch));
        }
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
            enabled: true,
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
                    enabled: true,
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
    if state.capture() == Some(Status::Disabled) && capture_needs.is_none() {
        menu.push(item("Re-enable capture", Action::EnableCapture));
    }
    if state.emulation() == Some(Status::Disabled) && emulation_needs.is_none() {
        menu.push(item("Re-enable emulation", Action::EnableEmulation));
    }
    menu.push(Entry::Separator);

    menu.push(item("Open config file", Action::OpenConfig));
    menu.push(item("Open logs", Action::OpenLogs));
    menu.extend(state.clipboard().into_iter().flat_map(clipboard_entries));
    if let Some(login_item) = state.login_item() {
        // a registration awaiting approval is one that can still be taken back
        let registered = login_item.enabled || login_item.needs_approval;
        let label = if login_item.needs_approval {
            "Launch at login (needs approval)"
        } else {
            "Launch at login"
        };
        menu.push(Entry::Check {
            label: label.to_owned(),
            checked: registered,
            enabled: true,
            action: Action::SetLaunchAtLogin(!registered),
        });
        if login_item.needs_approval {
            menu.push(item("Open Login Items settings…", Action::OpenLoginItems));
        }
    }
    if let Some(helper) = state.uac_helper() {
        menu.push(uac_helper_entry(helper, state.uac_helper_busy()));
    }
    menu.push(Entry::Separator);

    if state.process().owned() && *state.process() != Process::Suspended {
        menu.push(item("Restart daemon", Action::RestartDaemon));
    }
    menu.push(item("Quit Perry", Action::Quit));
    menu
}

#[cfg(test)]
mod tests {
    use lan_mouse_ipc::{ClientConfig, ClientState, FrontendEvent};

    use super::*;
    use crate::state::LoginItem;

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

    fn permissions(accessibility: bool, input_monitoring: bool, post_event: bool) -> Permissions {
        Permissions {
            accessibility,
            input_monitoring,
            post_event,
        }
    }

    /// a daemon that claims everything works, as it does with dummy emulation
    fn enabled_state() -> State {
        let mut state = State::default();
        state.apply(FrontendEvent::CaptureStatus(Status::Enabled));
        state.apply(FrontendEvent::EmulationStatus(Status::Enabled));
        state
    }

    #[test]
    fn missing_accessibility_overrides_the_daemon_status() {
        let mut state = enabled_state();
        state.set_permissions(permissions(false, false, false));
        let menu = menu_model(&state);
        let labels = labels(&menu);
        assert!(labels.contains(&"Capture: needs Accessibility"));
        assert!(labels.contains(&"Emulation: needs Accessibility"));
        assert!(!labels.iter().any(|l| l.ends_with("Enabled")));
        let actions = actions(&menu);
        assert!(actions.contains(&Action::GrantAccessibility));
        assert!(!actions.contains(&Action::GrantInputMonitoring));
        assert!(!actions.contains(&Action::Relaunch), "not from a bundle");

        // re-enabling cannot help either
        state.apply(FrontendEvent::CaptureStatus(Status::Disabled));
        state.apply(FrontendEvent::EmulationStatus(Status::Disabled));
        let actions = self::actions(&menu_model(&state));
        assert!(!actions.contains(&Action::EnableCapture));
        assert!(!actions.contains(&Action::EnableEmulation));
    }

    #[test]
    fn missing_input_monitoring_only_affects_capture() {
        let mut state = enabled_state();
        state.set_permissions(permissions(true, false, true));
        let menu = menu_model(&state);
        assert!(labels(&menu).contains(&"Capture: needs Input Monitoring"));
        assert!(labels(&menu).contains(&"Emulation: Enabled"));
        let actions = actions(&menu);
        assert!(actions.contains(&Action::GrantInputMonitoring));
        assert!(!actions.contains(&Action::GrantAccessibility));
    }

    #[test]
    fn missing_input_control_only_affects_emulation() {
        let mut state = enabled_state();
        state.set_permissions(permissions(true, true, false));
        let menu = menu_model(&state);
        assert!(labels(&menu).contains(&"Capture: Enabled"));
        assert!(labels(&menu).contains(&"Emulation: needs input control (Accessibility)"));
        assert!(actions(&menu).contains(&Action::GrantAccessibility));
    }

    #[test]
    fn full_permissions_add_nothing() {
        let mut state = enabled_state();
        state.set_relaunchable(true);
        let without = menu_model(&state);
        state.set_permissions(permissions(true, true, true));
        assert_eq!(menu_model(&state), without);
    }

    #[test]
    fn a_grant_does_not_make_an_adopted_daemon_emulate() {
        const RESTART: &str = "Emulation: Lan Mouse service needs a restart to apply permissions";
        let mut state = enabled_state();
        state.set_process(Process::Adopted);
        state.set_permissions(permissions(false, false, false));
        assert!(labels(&menu_model(&state)).contains(&"Emulation: needs Accessibility"));

        // granted after adoption; the daemon still says "Enabled"
        state.set_permissions(permissions(true, true, true));
        let menu = menu_model(&state);
        assert!(labels(&menu).contains(&RESTART));
        assert!(!labels(&menu).contains(&"Emulation: Enabled"));
        assert!(labels(&menu).contains(&"Capture: Enabled"));

        // nor can it be told for one adopted with all grants already there
        let mut fresh = enabled_state();
        fresh.set_permissions(permissions(true, true, true));
        fresh.set_process(Process::Adopted);
        assert!(labels(&menu_model(&fresh)).contains(&RESTART));

        // what the daemon says about not emulating is believed
        state.apply(FrontendEvent::EmulationStatus(Status::Disabled));
        assert!(labels(&menu_model(&state)).contains(&"Emulation: Disabled"));

        // our own daemon is restarted on a grant, so it can be believed
        state.apply(FrontendEvent::EmulationStatus(Status::Enabled));
        state.set_process(Process::Spawned);
        let menu = menu_model(&state);
        assert!(labels(&menu).contains(&"Emulation: Enabled"));
        assert!(!labels(&menu).contains(&RESTART));
    }

    #[test]
    fn without_permissions_an_adopted_daemon_is_believed() {
        // Windows
        let mut state = enabled_state();
        state.set_process(Process::Adopted);
        assert!(labels(&menu_model(&state)).contains(&"Emulation: Enabled"));
    }

    #[test]
    fn relaunch_is_offered_while_something_is_stuck() {
        let mut state = enabled_state();
        state.set_relaunchable(true);
        state.set_permissions(permissions(false, false, false));
        assert!(actions(&menu_model(&state)).contains(&Action::Relaunch));

        // granted, but the daemon still did not come up
        state.set_permissions(permissions(true, true, true));
        state.apply(FrontendEvent::CaptureStatus(Status::Disabled));
        let actions = actions(&menu_model(&state));
        assert!(actions.contains(&Action::Relaunch));
        assert!(actions.contains(&Action::EnableCapture));
    }

    #[test]
    fn a_suspended_daemon_cannot_be_restarted_from_the_menu() {
        let mut state = State::default();
        state.set_process(Process::Suspended);
        assert!(!actions(&menu_model(&state)).contains(&Action::RestartDaemon));
    }

    #[test]
    fn launch_at_login_is_hidden_where_unsupported() {
        let state = State::default();
        assert!(!labels(&menu_model(&state)).contains(&"Launch at login"));
    }

    #[test]
    fn launch_at_login_follows_the_state() {
        let mut state = State::default();
        state.set_login_item(Some(LoginItem::default()));
        let off = menu_model(&state);
        assert!(actions(&off).contains(&Action::SetLaunchAtLogin(true)));
        assert!(!actions(&off).contains(&Action::OpenLoginItems));

        state.set_login_item(Some(LoginItem {
            enabled: true,
            needs_approval: false,
        }));
        let on = menu_model(&state);
        assert!(actions(&on).contains(&Action::SetLaunchAtLogin(false)));
        assert_eq!(menu_update(Some(&off), &on), Update::InPlace);

        state.set_login_item(Some(LoginItem {
            enabled: false,
            needs_approval: true,
        }));
        let waiting = menu_model(&state);
        assert!(actions(&waiting).contains(&Action::OpenLoginItems));
    }

    #[test]
    fn a_pending_login_registration_can_be_cancelled() {
        let mut state = State::default();
        state.set_login_item(Some(LoginItem {
            enabled: false,
            needs_approval: true,
        }));
        let menu = menu_model(&state);
        assert!(menu.contains(&Entry::Check {
            label: "Launch at login (needs approval)".to_owned(),
            checked: true,
            enabled: true,
            // a click unregisters, rather than registering again
            action: Action::SetLaunchAtLogin(false),
        }));
        assert!(!actions(&menu).contains(&Action::SetLaunchAtLogin(true)));

        state.set_login_item(Some(LoginItem::default()));
        assert!(menu_model(&state).contains(&Entry::Check {
            label: "Launch at login".to_owned(),
            checked: false,
            enabled: true,
            action: Action::SetLaunchAtLogin(true),
        }));
    }

    #[test]
    fn the_clipboard_item_follows_the_daemon() {
        let entry = |state: &State| {
            menu_model(state).into_iter().find(|entry| {
                matches!(entry, Entry::Check { label, .. } if label.starts_with("Share clipboard"))
            })
        };
        let mut state = State::default();
        assert_eq!(entry(&state), None);
        let mut set = |status| {
            state.apply(FrontendEvent::ClipboardStatus(status));
            (entry(&state), menu_model(&state))
        };
        let check = |label: &str, checked, action| {
            Some(Entry::Check {
                label: label.to_owned(),
                checked,
                enabled: true,
                action,
            })
        };

        assert_eq!(set(ClipboardStatus::Unsupported).0, None);
        let (on, shown) = set(ClipboardStatus::Enabled);
        let action = Action::ShareClipboard(false);
        assert_eq!(on, check("Share clipboard text", true, action));
        let (off, next) = set(ClipboardStatus::Disabled);
        let action = Action::ShareClipboard(true);
        assert_eq!(off, check("Share clipboard text", false, action));
        assert_eq!(menu_update(Some(&shown), &next), Update::InPlace);
        // it can still be switched off, and there is a way to allow it
        let (denied, menu) = set(ClipboardStatus::AccessDenied);
        let action = Action::ShareClipboard(false);
        assert_eq!(denied, check("Share clipboard text", true, action));
        assert!(actions(&menu).contains(&Action::GrantClipboard));
        assert!(!actions(&shown).contains(&Action::GrantClipboard));

        // a new daemon has to report it again
        state.disconnected();
        assert_eq!(entry(&state), None);
    }

    fn uac_entry(menu: &[Entry]) -> Option<&Entry> {
        menu.iter().find(|entry| {
            matches!(entry, Entry::Check { label, .. } if label.starts_with("Allow input on UAC"))
        })
    }

    fn uac_state(installed: bool, running: bool, busy: bool) -> State {
        let mut state = State::default();
        state.set_uac_helper(Some(UacHelper { installed, running }));
        state.set_uac_helper_busy(busy);
        state
    }

    #[test]
    fn the_uac_item_is_hidden_where_unsupported() {
        let menu = menu_model(&State::default());
        assert!(uac_entry(&menu).is_none());
        // the helper may be hidden again after it was shown
        let mut state = uac_state(false, false, false);
        state.set_uac_helper(None);
        assert!(uac_entry(&menu_model(&state)).is_none());
    }

    #[test]
    fn the_uac_item_offers_the_install_while_off() {
        let menu = menu_model(&uac_state(false, false, false));
        assert_eq!(
            uac_entry(&menu),
            Some(&Entry::Check {
                label: "Allow input on UAC prompts".to_owned(),
                checked: false,
                enabled: true,
                action: Action::InstallUacHelper,
            })
        );
    }

    #[test]
    fn the_uac_item_offers_the_removal_while_running() {
        let menu = menu_model(&uac_state(true, true, false));
        assert_eq!(
            uac_entry(&menu),
            Some(&Entry::Check {
                label: "Allow input on UAC prompts".to_owned(),
                checked: true,
                enabled: true,
                action: Action::RemoveUacHelper,
            })
        );
    }

    #[test]
    fn an_installed_but_stopped_service_is_repaired_by_a_click() {
        let menu = menu_model(&uac_state(true, false, false));
        assert_eq!(
            uac_entry(&menu),
            Some(&Entry::Check {
                label: "Allow input on UAC prompts (not running)".to_owned(),
                checked: true,
                enabled: true,
                action: Action::InstallUacHelper,
            })
        );
    }

    #[test]
    fn the_uac_item_is_disabled_while_a_change_is_under_way() {
        for (installed, running) in [(false, false), (true, true), (true, false)] {
            let menu = menu_model(&uac_state(installed, running, true));
            assert!(
                matches!(uac_entry(&menu), Some(Entry::Check { enabled: false, .. })),
                "{installed} {running}"
            );
        }
    }

    #[test]
    fn the_uac_item_changes_in_place() {
        let off = menu_model(&uac_state(false, false, false));
        let busy = menu_model(&uac_state(false, false, true));
        let on = menu_model(&uac_state(true, true, false));
        let stopped = menu_model(&uac_state(true, false, false));
        for next in [&busy, &on, &stopped] {
            assert_eq!(menu_update(Some(&off), next), Update::InPlace);
        }
        assert_eq!(menu_update(Some(&on), &stopped), Update::InPlace);
        // appearing or disappearing needs a new menu
        let hidden = menu_model(&State::default());
        assert_eq!(menu_update(Some(&hidden), &off), Update::Replace);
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
