//! Made-up data for the tests.

use std::{collections::BTreeMap, time::Instant};

use device_names::approval_description;
use lan_mouse_ipc::{
    ClientConfig, ClientState, ClipboardStatus, FrontendEvent, IncomingSettings, ModifierKey,
    Position,
};
use perry_tray::{
    control::{
        Files, LaunchAtLogin, Service, Sound, Status, ToWindow, Transfer, TransferState, UacHelper,
    },
    permissions::Permissions,
};

use super::model::{Device, Model, Os};

pub const FP_OWN: &str = "3e:91:0c:d4:7a:55:b8:1f:62:e0:9d:43:aa:17:cc:58:04:f6:2b:8e:71:d9:35:a0:6c:fb:12:87:4d:e3:90:5a";
pub const FP_PC: &str = "a4:07:5d:c2:88:1e:f3:6b:90:2a:d7:4c:11:be:65:39:e8:70:0f:9b:56:cd:23:84:fa:42:ab:1d:7e:c6:08:b3";
pub const FP_LAPTOP: &str = "d8:33:6a:f5:0b:9e:41:c7:2c:80:e4:59:b6:1d:73:fa:15:ce:97:08:ab:62:3f:d0:84:e9:56:2a:bd:71:c3:0e";
pub const FP_NEW: &str = "5c:e2:19:8f:b0:47:da:76:03:ad:6e:c8:34:f1:9a:20:7d:bb:48:15:e6:5f:82:d0:29:c7:94:3b:f8:61:0e:a5";

/// what this computer is called
pub const COMPUTER: &str = "Kim’s MacBook Air";

/// what the helper for files has told, all on this computer's side
pub fn transfer(receiving: bool, files: u32, state: TransferState) -> Transfer {
    Transfer {
        id: 77,
        device: "DESKTOP-4F7K2".to_owned(),
        receiving,
        files,
        folders: 0,
        state,
    }
}

pub fn device(hostname: &str, pos: Position, active: bool) -> Device {
    let config = ClientConfig {
        hostname: Some(hostname.to_owned()),
        pos,
        ..Default::default()
    };
    let state = ClientState {
        active,
        ..Default::default()
    };
    Device { config, state }
}

/// everything is fine
pub fn with_status(os: Os, change: impl FnOnce(&mut Status)) -> ToWindow {
    let mac = os == Os::Mac;
    let logs = match os {
        Os::Mac => "/Users/me/Library/Logs/Perry/",
        Os::Windows => r"C:\Users\me\AppData\Local\Perry\logs\",
    };
    let mut status = Status {
        service: Service::Running,
        trouble: None,
        detailed_logs: false,
        launch_at_login: Some(LaunchAtLogin {
            enabled: true,
            needs_approval: false,
        }),
        uac_helper: (!mac).then_some(UacHelper {
            installed: true,
            running: true,
            busy: false,
        }),
        permissions: mac.then_some(Permissions {
            accessibility: true,
            input_monitoring: true,
            post_event: true,
        }),
        pending: vec![],
        error: None,
        files: mac.then(Files::default),
        sound: Some(Sound {
            leaves: !mac,
            arrives: mac,
            ..Default::default()
        }),
        service_log: format!("{logs}lan-mouse.log").into(),
        app_log: format!("{logs}perry.log").into(),
    };
    change(&mut status);
    ToWindow::Status(Box::new(status))
}

pub fn status(os: Os) -> ToWindow {
    with_status(os, |_| {})
}

/// what a service sends when asked to `Sync`
pub fn snapshot(os: Os) -> Vec<FrontendEvent> {
    let mut pc = device("office-pc", Position::Right, true);
    pc.state.ips.insert("192.0.2.20".parse().unwrap());
    pc.state.active_addr = Some("192.0.2.20:4242".parse().unwrap());
    pc.state.alive = true;
    let mut laptop = device("", Position::Left, false);
    laptop.config.hostname = None;
    laptop.config.fix_ips = vec!["192.0.2.31".parse().unwrap()];
    laptop.state.ips = laptop.config.fix_ips.iter().copied().collect();
    let devices = [(1, pc), (2, laptop)].map(|(h, d)| (h, d.config, d.state));
    let keys = [(FP_PC, "Office PC"), (FP_LAPTOP, "Living room")];
    let remap = match os {
        Os::Mac => BTreeMap::new(),
        Os::Windows => BTreeMap::from([
            (ModifierKey::Meta, ModifierKey::Ctrl),
            (ModifierKey::Ctrl, ModifierKey::Meta),
        ]),
    };
    vec![
        FrontendEvent::Enumerate(devices.into()),
        FrontendEvent::ClipboardStatus(ClipboardStatus::Enabled),
        FrontendEvent::Incoming(IncomingSettings {
            remap,
            scroll_speed: 1.5,
            ..Default::default()
        }),
        FrontendEvent::PublicKeyFingerprint(FP_OWN.to_owned()),
        FrontendEvent::DeviceNames {
            own: None,
            computer: Some(COMPUTER.to_owned()),
            given: Default::default(),
        },
        FrontendEvent::AuthorizedUpdated(
            keys.map(|(fp, name)| (fp.to_owned(), name.to_owned()))
                .into(),
        ),
    ]
}

/// connected to a service that has reported everything
pub fn ready(os: Os) -> Model {
    let mut model = Model::new(os);
    model.app(status(os));
    model.connected();
    for event in snapshot(os) {
        model.event(event, Instant::now(), &mut vec![]);
    }
    model
}

/// The same, some time later: both devices have been connected to, and call themselves
/// something or nothing.
pub fn known(os: Os, own: Option<&str>, given: &[(&str, &str)]) -> Model {
    let mut model = ready(os);
    let mut events = snapshot(os);
    if let FrontendEvent::Enumerate(devices) = &mut events[0] {
        for ((_, _, state), fingerprint) in devices.iter_mut().zip([FP_PC, FP_LAPTOP]) {
            state.fingerprint = Some(fingerprint.to_owned());
        }
    }
    let approved = [FP_PC, FP_LAPTOP].map(|fp| (fp.to_owned(), approval_description("2026-12-07")));
    let given = given.iter();
    events.extend([
        FrontendEvent::AuthorizedUpdated(approved.into()),
        FrontendEvent::DeviceNames {
            own: own.map(str::to_owned),
            computer: Some(COMPUTER.to_owned()),
            given: given
                .map(|(fp, name)| ((*fp).to_owned(), (*name).to_owned()))
                .collect(),
        },
    ]);
    for event in events {
        model.event(event, Instant::now(), &mut vec![]);
    }
    model
}
