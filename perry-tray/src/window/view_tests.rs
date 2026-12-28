//! Clicks through the window without showing one.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Key, Modifiers, Theme, accesskit::Role};
use egui_kittest::{
    Harness, Node,
    kittest::{NodeT, Queryable},
};
use lan_mouse_ipc::{
    Cell, ClientConfig, ClientState, ClipboardStatus, FrontendEvent, FrontendRequest,
    IncomingSettings, LastSync, ModifierKey, Position, SyncResult, SyncTarget,
};
use perry_tray::{
    control::{
        Access, Camera, CameraLink, Driver, Files, Firewall, LaunchAtLogin, Offer, Output, Page,
        Place, Service, Sound, SoundLink, SoundSettings, ToApp, Transfer, TransferState, Trouble,
        UacHelper, VirtualCamera, VirtualMicrophone,
    },
    permissions::Permissions,
    state::two_lines,
};

use super::{
    logs::Update,
    model::{Effect, Model, Os},
    testing::*,
    theme,
    view::View,
};

struct Shown {
    view: View,
    installed: bool,
}

type Window = Harness<'static, Shown>;

struct Look {
    theme: Theme,
    scale: f32,
    size: [f32; 2],
}

impl Default for Look {
    fn default() -> Self {
        Self {
            theme: Theme::Light,
            scale: 1.,
            size: [1100., 760.],
        }
    }
}

fn open_as(model: Model, look: &Look) -> Window {
    let os = model.os;
    let draw = move |ui: &mut egui::Ui, shown: &mut Shown| {
        if std::mem::replace(&mut shown.installed, true) {
            // the harness has a margin, the window has none
            let rect = ui.ctx().content_rect();
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            ui.set_clip_rect(rect);
            shown.view.show(&mut ui);
        } else {
            // the fonts are there from the next frame on
            theme::install(ui.ctx(), os);
            ui.ctx().request_repaint();
        }
    };
    let mut view = View::new(model, |_| 3600);
    // the buttons of a new device do not wait, unless a test wants to see that
    view.settle = Duration::ZERO;
    let shown = Shown {
        view,
        installed: false,
    };
    let mut window = Harness::builder()
        .with_size(look.size)
        .with_pixels_per_point(look.scale)
        .with_theme(look.theme)
        .with_max_steps(20)
        .build_ui_state(draw, shown);
    window.run();
    window
}

fn open(model: Model) -> Window {
    // all of a page is in sight
    let size = [1100., 1200.];
    open_as(
        model,
        &Look {
            size,
            ..Default::default()
        },
    )
}

fn on_page(os: Os, page: Page) -> Window {
    let mut model = ready(os);
    model.page = page;
    open(model)
}

/// the control with this label, not the text next to it
fn control<'a>(window: &'a Window, label: &'a str) -> Node<'a> {
    let nodes = window.query_all_by_label(label);
    let mut controls = nodes.filter(|n| n.accesskit_node().role() != Role::Label);
    let control = controls.next();
    assert!(controls.next().is_none(), "more than one {label}");
    control.unwrap_or_else(|| panic!("no {label}"))
}

fn click(window: &mut Window, label: &str) {
    control(window, label).click();
    window.run();
}

/// opens a dropdown and takes one of its choices
fn choose(window: &mut Window, dropdown: &str, choice: &str) {
    click(window, dropdown);
    click(window, choice);
}

fn event(window: &mut Window, event: FrontendEvent) {
    let View { model, out, .. } = &mut window.state_mut().view;
    model.event(event, Instant::now(), out);
    window.run();
}

fn sent(window: &mut Window) -> Vec<Effect> {
    std::mem::take(&mut window.state_mut().view.out)
}

fn service(request: FrontendRequest) -> Effect {
    Effect::Service(request)
}

fn shows(window: &Window, label: &str) -> bool {
    window.query_all_by_label(label).next().is_some()
}

/// part of a label
fn contains(window: &Window, text: &str) -> bool {
    window.query_all_by_label_contains(text).next().is_some()
}

fn wants_to_close(window: &Window) -> bool {
    let output = window.output();
    let mut commands = output.viewport_output.values().flat_map(|v| &v.commands);
    commands.any(|c| *c == egui::ViewportCommand::Close)
}

#[test]
fn the_service_is_controlled_from_every_page() {
    for page in [
        Page::Devices,
        Page::Input,
        Page::Audio,
        Page::Camera,
        Page::General,
        Page::Logs,
    ] {
        let mut window = on_page(Os::Mac, page);
        assert!(shows(&window, "Perry is running"));
        click(&mut window, "Stop");
        assert_eq!(sent(&mut window), [Effect::App(ToApp::StopService)]);
        // for when something is wrong
        assert_eq!(shows(&window, "Restart"), page == Page::General);
    }
    let mut window = on_page(Os::Mac, Page::General);
    click(&mut window, "Restart");
    assert_eq!(sent(&mut window), [Effect::App(ToApp::RestartService)]);
}

#[test]
fn a_service_that_answers_but_cannot_work_says_so_and_stays_usable() {
    for (trouble, headline, note) in [
        (Trouble::Starting, "Starting…", None),
        (
            Trouble::Failing("it cannot read the mouse and keyboard".into()),
            "Perry isn’t working",
            Some("It cannot read the mouse and keyboard."),
        ),
    ] {
        let mut model = ready(Os::Mac);
        model.app(with_status(Os::Mac, |s| s.trouble = Some(trouble)));
        let window = open(model);
        assert!(shows(&window, headline));
        assert!(!shows(&window, "Perry is running"));
        assert!(note.is_none_or(|note| shows(&window, note)));
        assert!(shows(&window, "Use office-pc"));
    }
}

#[test]
fn a_service_that_does_not_answer_is_not_said_to_have_stopped() {
    let mut model = ready(Os::Mac);
    let reason = "its service does not answer";
    model.app(with_status(Os::Mac, |s| {
        s.service = Service::Failed(reason.into())
    }));
    let mut window = open(model);
    assert!(shows(
        &window,
        "Perry isn’t working: its service does not answer. Restarting it may help."
    ));
    assert!(shows(
        &window,
        "It may recover by itself. If it does not, restart it."
    ));
    click(&mut window, "Restart now");
    assert_eq!(sent(&mut window), [Effect::App(ToApp::RestartService)]);
}

#[test]
fn a_service_of_somebody_else_is_left_alone() {
    let mut model = ready(Os::Mac);
    model.app(with_status(Os::Mac, |s| s.service = Service::Foreign));
    let window = open(model);
    for button in ["Start", "Stop", "Restart"] {
        assert!(!shows(&window, button), "{button}");
    }
    assert!(shows(&window, "Use office-pc"));
}

#[test]
fn a_stopped_service_shows_nothing_to_change() {
    for (page, control) in [
        (Page::Devices, "Use office-pc"),
        (Page::Input, "Pointer speed"),
    ] {
        let mut window = on_page(Os::Mac, page);
        assert!(shows(&window, control));
        let stopped = with_status(Os::Mac, |s| s.service = Service::Stopped);
        window.state_mut().view.model.app(stopped);
        window.run();
        assert!(!shows(&window, control));
        click(&mut window, "Start Perry");
        click(&mut window, "Start");
        let start = || Effect::App(ToApp::StartService);
        assert_eq!(sent(&mut window), [start(), start()]);
    }
}

#[test]
fn devices_are_switched() {
    let mut window = on_page(Os::Mac, Page::Devices);
    click(&mut window, "Use office-pc");
    let request = FrontendRequest::Activate(1, false);
    assert_eq!(sent(&mut window), [service(request)]);
    // it stays in sight
    let pc = device("office-pc", Position::Right, false);
    event(&mut window, FrontendEvent::State(1, pc.config, pc.state));
    assert!(shows(&window, "Use office-pc"));
    assert!(shows(&window, "office-pc, not in use"));
    assert!(shows(&window, "Right of this Mac: empty"));

    click(&mut window, "192.0.2.31, not in use");
    click(&mut window, "Use 192.0.2.31");
    let request = FrontendRequest::Activate(2, true);
    assert_eq!(sent(&mut window), [service(request)]);
}

fn arrange<const N: usize>(devices: [(u64, i32, i32); N]) -> Effect {
    let devices = devices.map(|(handle, x, y)| (handle, Cell::new(x, y)));
    service(FrontendRequest::Arrange(devices.into()))
}

fn drag(window: &mut Window, from: &str, to: &str) {
    let [from, to] = [from, to].map(|label| control(window, label).rect().center());
    drag_to(window, from, to);
}

fn drag_to(window: &mut Window, from: egui::Pos2, to: egui::Pos2) {
    window.drag_at(from);
    window.run();
    window.hover_at(to);
    window.run();
    window.drop_at(to);
    window.run();
}

#[test]
fn a_device_is_chosen_for_a_place() {
    let mut window = on_page(Os::Mac, Page::Devices);
    choose(&mut window, "Above this Mac: empty", "office-pc");
    assert_eq!(sent(&mut window), [arrange([(1, 0, -1)])]);
    // the one that was not used goes behind the other, and is what is shown now
    choose(&mut window, "Right of office-pc: empty", "192.0.2.31");
    assert_eq!(sent(&mut window), [arrange([(1, 1, 0), (2, 2, 0)])]);
    assert!(shows(&window, "Use 192.0.2.31"));
}

#[test]
fn three_computers_stand_in_a_row() {
    let mut window = open(row(Os::Mac));
    assert!(shows(&window, "office-pc, right of this Mac"));
    let second = "second-pc, right of office-pc";
    click(&mut window, second);
    assert!(contains(
        &window,
        "The pointer gets there through office-pc."
    ));
    assert!(shows(&window, "Right of office-pc"));
    // there is nothing between them, and one could go on
    assert!(!shows(&window, "Right of office-pc: empty"));
    assert!(shows(&window, "Right of second-pc: empty"));
    click(&mut window, "office-pc, right of this Mac");
    assert!(!contains(&window, "The pointer gets there through"));

    // this computer goes between them, and to the other end
    drag(&mut window, "This Mac", "office-pc, right of this Mac");
    assert_eq!(sent(&mut window), [arrange([(1, -1, 0), (4, 1, 0)])]);
    drag(&mut window, "This Mac", "Right of second-pc: empty");
    assert_eq!(sent(&mut window), [arrange([(1, -2, 0), (4, -1, 0)])]);
}

#[test]
fn a_device_is_dragged_to_its_place() {
    let mut window = open(several(Os::Mac));
    let (pc, mac) = ("office-pc, right of this Mac", "studio-mac, above this Mac");
    drag(&mut window, pc, "Below this Mac: empty");
    assert_eq!(sent(&mut window), [arrange([(1, 0, 1), (3, 0, -1)])]);
    // they change places
    drag(&mut window, mac, pc);
    assert_eq!(sent(&mut window), [arrange([(1, 0, -1), (3, 1, 0)])]);
    assert!(shows(&window, "Use studio-mac"));
    // from below the grid
    let unused = "192.0.2.31, not in use";
    drag(&mut window, unused, "Left of this Mac: empty");
    let expected = [arrange([(1, 1, 0), (2, -1, 0), (3, 0, -1)])];
    assert_eq!(sent(&mut window), expected);
    // far from the others it snaps to them
    let at = control(&window, unused).rect().center();
    let corner = control(&window, "Right of office-pc: empty").rect();
    drag_to(&mut window, at, corner.right_center() + egui::vec2(60., 0.));
    let expected = [arrange([(1, 1, 0), (2, 2, 0), (3, 0, -1)])];
    assert_eq!(sent(&mut window), expected);
    // back to where it is, and out of the grid
    let at = control(&window, pc).rect().center();
    drag_to(&mut window, at, at + egui::vec2(9., 9.));
    drag_to(&mut window, at, at + egui::vec2(0., 900.));
    assert_eq!(sent(&mut window), []);
}

#[test]
fn many_devices_can_all_be_got_at() {
    let mut model = ready(Os::Mac);
    for i in 1..=9 {
        let mut pc = device(&format!("pc-{i}"), Position::Right, true);
        pc.config.set_cell(Cell::new(i as i32, 0));
        let event = FrontendEvent::State(i, pc.config, pc.state);
        model.event(event, Instant::now(), &mut vec![]);
    }
    let size = [700., 900.];
    let window = open_as(
        model,
        &Look {
            size,
            ..Default::default()
        },
    );
    let [first, second] = ["pc-1, right of this Mac", "pc-2, right of pc-1"]
        .map(|label| control(&window, label).rect());
    assert!(first.width() > 90. && first.right() < second.left());
}

#[test]
fn the_first_device_is_added_where_it_stands() {
    let mut model = ready(Os::Mac);
    let none = FrontendEvent::Enumerate(vec![]);
    model.event(none, Instant::now(), &mut vec![]);
    let mut window = open(model);
    assert!(contains(&window, "where your other computer stands"));
    click(&mut window, "Left of this Mac: empty");
    assert!(shows(&window, "Add a device to the left of this Mac"));
}

#[test]
fn a_device_is_added() {
    let mut window = on_page(Os::Mac, Page::Devices);
    choose(&mut window, "Above this Mac: empty", "Add a device…");
    let field = "Network name or IP address of the other device";
    assert!(control(&window, field).is_focused());
    control(&window, field).type_text("http://pc");
    window.run();
    click(&mut window, "Add");
    assert!(shows(
        &window,
        "“http://pc” is not a network name or an IP address."
    ));
    assert!(sent(&mut window).is_empty());

    // the app makes the service send the list all the time
    event(&mut window, snapshot(Os::Mac).remove(0));
    assert!(control(&window, field).is_focused());

    window.key_press_modifiers(Modifiers::COMMAND, Key::A);
    control(&window, field).type_text("laptop.local");
    window.run();
    window.key_press(Key::Enter);
    window.run();
    assert_eq!(sent(&mut window), [service(FrontendRequest::Create)]);
    assert!(!shows(&window, field));
}

#[test]
fn an_address_is_changed() {
    let mut window = on_page(Os::Mac, Page::Devices);
    click(&mut window, "Change address…");
    let field = control(&window, "Network name or IP address of the other device");
    assert_eq!(field.value().as_deref(), Some("office-pc"));
    window.key_press_modifiers(Modifiers::COMMAND, Key::A);
    let field = control(&window, "Network name or IP address of the other device");
    field.type_text("192.0.2.40");
    window.run();
    click(&mut window, "Save");
    let ip = "192.0.2.40".parse().unwrap();
    assert_eq!(
        sent(&mut window),
        [
            service(FrontendRequest::UpdateHostname(1, None)),
            service(FrontendRequest::UpdateFixIps(1, vec![ip])),
        ]
    );
}

#[test]
fn removing_is_confirmed() {
    let mut window = on_page(Os::Mac, Page::Devices);
    for (answer, removed) in [("Cancel", false), ("Remove", true)] {
        click(&mut window, "Remove…");
        // a new list does not end the question
        event(&mut window, snapshot(Os::Mac).remove(0));
        click(&mut window, answer);
        let expected = removed.then(|| service(FrontendRequest::Delete(1)));
        assert_eq!(sent(&mut window), Vec::from_iter(expected));

        click(&mut window, "Don’t allow Office PC…");
        click(&mut window, if removed { "Don’t allow" } else { answer });
        let expected =
            removed.then(|| service(FrontendRequest::RemoveAuthorizedKey(FP_PC.to_owned())));
        assert_eq!(sent(&mut window), Vec::from_iter(expected));
    }
}

#[test]
fn a_question_is_about_the_device_it_was_asked_for() {
    let mut window = on_page(Os::Mac, Page::Devices);
    let asked = |window: &mut Window, item: &str| {
        click(window, item);
        assert!(shows(window, "Cancel"));
    };
    let new = |window: &mut Window, change: &dyn Fn(&mut ClientConfig, &mut ClientState)| {
        let mut pc = device("office-pc", Position::Right, true);
        change(&mut pc.config, &mut pc.state);
        event(window, FrontendEvent::State(1, pc.config, pc.state));
    };
    for item in ["Remove…", "Change address…"] {
        // what the service finds out, and what is the same device still
        asked(&mut window, item);
        new(&mut window, &|_, state| {
            state.active = false;
            state.ips.insert("192.0.2.99".parse().unwrap());
            state.alive = true;
        });
        assert!(shows(&window, "Cancel"), "{item}");
        click(&mut window, "Cancel");

        // the handle is somebody else's now
        for change in [
            (&|c: &mut ClientConfig, _: &mut ClientState| c.hostname = Some("laptop".into()))
                as &dyn Fn(&mut ClientConfig, &mut ClientState),
            &|c, _| c.fix_ips = vec!["192.0.2.50".parse().unwrap()],
            &|c, _| c.pos = Position::Top,
        ] {
            new(&mut window, &|_, _| {});
            asked(&mut window, item);
            new(&mut window, change);
            assert!(!shows(&window, "Cancel"), "{item}");
            assert!(sent(&mut window).is_empty());
        }
        // another device answers at the address; finding out who it is closes nothing
        let known = |code: &'static str| {
            move |_: &mut ClientConfig, state: &mut ClientState| {
                state.fingerprint = Some(code.to_owned());
            }
        };
        new(&mut window, &|_, _| {});
        asked(&mut window, item);
        new(&mut window, &known("aa:bb"));
        assert!(shows(&window, "Cancel"), "{item}");
        click(&mut window, "Cancel");
        event(&mut window, snapshot(Os::Mac).remove(0));
        let mut gone = snapshot(Os::Mac).remove(0);
        if let FrontendEvent::Enumerate(devices) = &mut gone {
            devices.retain(|(handle, ..)| *handle != 1);
        }
        event(&mut window, snapshot(Os::Mac).remove(0));
        asked(&mut window, item);
        event(&mut window, gone);
        assert!(!shows(&window, "Cancel"), "{item}");
        event(&mut window, snapshot(Os::Mac).remove(0));
    }
}

#[test]
fn a_question_ends_with_the_connection_it_is_about() {
    let mut window = on_page(Os::Mac, Page::Devices);
    click(&mut window, "Remove…");
    window.state_mut().view.model.connected();
    window.run();
    for answer in snapshot(Os::Mac) {
        event(&mut window, answer);
    }
    // the same number may be another device now
    assert!(!shows(&window, "Cancel"));
}

#[test]
fn a_new_device_is_allowed_by_its_code() {
    let mut model = ready(Os::Mac);
    model.app(with_status(Os::Mac, |s| s.pending = vec![FP_NEW.into()]));
    let mut window = open(model);
    let name = device_names::unnamed(FP_NEW);
    assert!(shows(&window, &format!("“{name}” wants to connect")));
    // all of it, as anybody can have the name
    assert!(shows(&window, &two_lines(FP_NEW)));
    click(&mut window, "Allow");
    match &sent(&mut window)[..] {
        [Effect::Service(FrontendRequest::AuthorizeKey(_, fp))] => assert_eq!(fp, FP_NEW),
        other => panic!("{other:?}"),
    }
    assert!(!shows(&window, "Allow"));
}

#[test]
fn a_new_device_with_the_name_of_another_one_is_told_apart() {
    let name = device_names::unnamed(FP_NEW);
    let mut model = known(Os::Mac, None, &[(FP_PC, &name)]);
    model.app(with_status(Os::Mac, |s| s.pending = vec![FP_NEW.into()]));
    let window = open(model);
    let title = format!("“{name} (5c:e2:19:8f)” wants to connect");
    assert!(shows(&window, &title));
    assert!(shows(&window, &format!("Use {name}")));
}

#[test]
fn a_device_has_one_name_everywhere() {
    let mut window = open(known(Os::Mac, None, &[]));
    let [pc, laptop] = [FP_PC, FP_LAPTOP].map(device_names::unnamed);
    let select = |window: &mut Window, laptop: &str| {
        click(window, &format!("{laptop}, not in use"));
        assert!(shows(window, &format!("Use {laptop}")));
        assert!(shows(window, &format!("Don’t allow {laptop}…")));
        // how it is reached can still be seen
        assert!(shows(window, "192.0.2.31"));
    };
    assert!(shows(&window, &format!("Use {pc}")));
    assert!(shows(&window, "office-pc"));
    // each has its place in the grid, and says there that it is allowed
    assert!(!contains(&window, "Others that can control"));
    select(&mut window, &laptop);
    click(&mut window, "This Mac");
    assert!(shows(&window, COMPUTER));

    let names = |name: &str| FrontendEvent::DeviceNames {
        own: None,
        computer: Some(COMPUTER.to_owned()),
        given: [(FP_PC.to_owned(), name.to_owned())].into(),
    };
    event(&mut window, names("Studio"));
    click(&mut window, "Studio, right of this Mac");
    assert!(shows(&window, "Use Studio") && shows(&window, "Don’t allow Studio…"));
    // two that call themselves the same
    event(&mut window, names(&laptop));
    let both = format!("{laptop} (a4:07:5d:c2)");
    assert!(shows(&window, &format!("Use {both}")));
    // the dialogs as well
    event(&mut window, names("Studio"));
    click(&mut window, "Remove…");
    assert!(shows(&window, "Remove Studio?"));
    click(&mut window, "Cancel");
    click(&mut window, "Mouse & keyboard");
    click(&mut window, "Sync settings…");
    assert!(is_checked(&window, "Studio"));
}

#[test]
fn this_computer_is_renamed() {
    let mut window = on_page(Os::Windows, Page::Devices);
    let reset = format!("Use “{COMPUTER}”");
    let edit = |window: &mut Window, text: &str| {
        window.key_press_modifiers(Modifiers::COMMAND, Key::A);
        window.key_press(Key::Backspace);
        control(window, "Name").type_text(text);
        window.run();
    };
    let set = |name: Option<&str>| service(FrontendRequest::SetName(name.map(str::to_owned)));
    click(&mut window, "This PC");
    click(&mut window, "Rename…");
    assert!(control(&window, "Name").is_focused());
    let name = control(&window, "Name").value();
    assert_eq!(name.as_deref(), Some(COMPUTER));
    assert!(!shows(&window, &reset), "it has this name");

    edit(&mut window, " ");
    click(&mut window, "Save");
    assert!(shows(&window, "Enter a name."));
    assert!(sent(&mut window).is_empty());
    edit(&mut window, "  Büro \u{202E} PC ");
    window.key_press(Key::Enter);
    window.run();
    assert_eq!(sent(&mut window), [set(Some("Büro PC"))]);
    assert!(!shows(&window, "Save"));

    let renamed = FrontendEvent::DeviceNames {
        own: Some("Büro PC".to_owned()),
        computer: Some(COMPUTER.to_owned()),
        given: Default::default(),
    };
    event(&mut window, renamed);
    assert!(shows(&window, "Büro PC"));
    click(&mut window, "Rename…");
    click(&mut window, &reset);
    click(&mut window, "Save");
    assert_eq!(sent(&mut window), [set(None)]);
}

#[test]
fn a_service_without_names_does_not_offer_to_change_them() {
    let mut model = ready(Os::Mac);
    model.connected();
    for event in snapshot(Os::Mac) {
        if !matches!(event, FrontendEvent::DeviceNames { .. }) {
            model.event(event, Instant::now(), &mut vec![]);
        }
    }
    let mut window = open(model);
    click(&mut window, "This Mac");
    assert!(shows(&window, &device_names::unnamed(FP_OWN)));
    assert!(!shows(&window, "Rename…"));
}

#[test]
fn a_new_device_is_not_answered_by_a_click_meant_for_another() {
    const SETTLE: Duration = Duration::from_millis(1000);
    let pending = |fingerprints: &[&str]| {
        let pending = fingerprints.iter().map(|fp| (*fp).to_owned()).collect();
        with_status(Os::Mac, |s| s.pending = pending)
    };
    let waiting = |window: &Window| {
        let allow = window.query_all_by_label("Allow");
        let off: Vec<_> = allow.map(|n| n.accesskit_node().is_disabled()).collect();
        off
    };
    let mut window = open(ready(Os::Mac));
    window.state_mut().view.settle = SETTLE;
    window.state_mut().view.model.app(pending(&[FP_NEW]));
    window.step();
    assert_eq!(waiting(&window), [true]);
    click(&mut window, "Allow");
    assert_eq!(sent(&mut window), []);

    std::thread::sleep(SETTLE + Duration::from_millis(50));
    window.step();
    assert_eq!(waiting(&window), [false]);

    // another one comes in above it, and takes its place
    window
        .state_mut()
        .view
        .model
        .app(pending(&[FP_LAPTOP, FP_NEW]));
    window.step();
    assert_eq!(waiting(&window), [true, true]);
    std::thread::sleep(SETTLE + Duration::from_millis(50));
    window.step();
    assert_eq!(waiting(&window), [false, false]);
}

#[test]
fn a_new_device_is_ignored() {
    let mut model = ready(Os::Windows);
    model.app(with_status(Os::Windows, |s| {
        s.pending = vec![FP_NEW.into()]
    }));
    let mut window = open(model);
    click(&mut window, "Ignore");
    let message = ToApp::IgnoreDevice(FP_NEW.into());
    assert_eq!(sent(&mut window), [Effect::App(message)]);
    assert!(!shows(&window, "Ignore"));
}

#[test]
fn the_own_code_is_copied() {
    let mut window = on_page(Os::Mac, Page::Devices);
    click(&mut window, "This Mac");
    control(&window, "Copy").click();
    window.run_steps(3);
    assert_eq!(sent(&mut window), [Effect::Copy(FP_OWN.to_owned())]);
    assert!(shows(&window, "Copied"));
}

fn edited(window: &mut Window) -> Option<IncomingSettings> {
    let later = Instant::now() + Duration::from_secs(1);
    let View { model, out, .. } = &mut window.state_mut().view;
    model.send_settings(later, out);
    match sent(window).pop()? {
        Effect::Service(FrontendRequest::SetIncoming(settings)) => Some(settings),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_speed_is_dragged() {
    let mut window = on_page(Os::Mac, Page::Input);
    let slider = control(&window, "Pointer speed").rect();
    assert_eq!(edited(&mut window), None);
    window.drag_at(slider.center());
    window.run();
    window.hover_at(slider.right_center());
    window.run();
    // an old answer does not move it back
    event(&mut window, snapshot(Os::Mac).remove(2));
    window.drop_at(slider.right_center());
    window.run();
    let settings = edited(&mut window).unwrap();
    assert_eq!(settings.pointer_speed, 4.);
    // the rest is as it was
    assert_eq!(settings.scroll_speed, 1.5);

    click(&mut window, "Reset scroll speed");
    assert_eq!(edited(&mut window).unwrap().scroll_speed, 1.);
}

#[test]
fn a_speed_beyond_the_slider_is_shown_and_kept() {
    let mut window = on_page(Os::Mac, Page::Input);
    let settings = IncomingSettings {
        pointer_speed: 7.5,
        ..Default::default()
    };
    event(&mut window, FrontendEvent::Incoming(settings));
    assert!(shows(&window, "7.5×"));
    click(&mut window, "Reverse vertical scrolling");
    let settings = edited(&mut window).unwrap();
    assert!(settings.invert_scroll_vertical);
    assert_eq!(settings.pointer_speed, 7.5);
}

#[test]
fn drawing_a_speed_changes_nothing() {
    for speed in [1.33, 1.2, 0.8, 7.5, 0.1] {
        let mut window = on_page(Os::Mac, Page::Input);
        let settings = IncomingSettings {
            pointer_speed: speed,
            scroll_speed: speed,
            ..Default::default()
        };
        event(&mut window, FrontendEvent::Incoming(settings));
        window.run_steps(3);
        assert_eq!(edited(&mut window), None, "{speed}");
        assert!(sent(&mut window).is_empty(), "{speed}");
    }
}

#[test]
fn a_speed_moves_by_a_step_with_the_arrow_keys() {
    let mut window = on_page(Os::Mac, Page::Input);
    control(&window, "Pointer speed").focus();
    window.run();
    window.key_press(Key::ArrowRight);
    window.run();
    window.key_press(Key::ArrowRight);
    window.run();
    window.key_press(Key::ArrowLeft);
    window.run();
    assert_eq!(edited(&mut window).unwrap().pointer_speed, 1.05);
}

#[test]
fn modifier_keys() {
    use ModifierKey::*;
    let mut window = on_page(Os::Mac, Page::Input);
    click(&mut window, "Swap Control and Command");
    let remap = edited(&mut window).unwrap().remap;
    assert_eq!(remap, [(Ctrl, Meta), (Meta, Ctrl)].into());
    click(&mut window, "Reset modifier keys");
    assert!(edited(&mut window).unwrap().remap.is_empty());
    click(&mut window, "Option acts as");
    let choice = control(&window, "Command");
    choice.click();
    window.run();
    assert_eq!(edited(&mut window).unwrap().remap, [(Alt, Meta)].into());
}

#[test]
fn only_windows_scrolls_like_a_touchpad() {
    assert!(!shows(
        &on_page(Os::Mac, Page::Input),
        "Scroll like a touchpad"
    ));
    let mut window = on_page(Os::Windows, Page::Input);
    click(&mut window, "Scroll like a touchpad");
    assert!(!edited(&mut window).unwrap().touchpad_scroll);
}

#[test]
fn only_windows_offers_smoother_dragging() {
    assert!(!shows(&on_page(Os::Mac, Page::Input), "Smoother dragging"));
    let mut window = on_page(Os::Windows, Page::Input);
    click(&mut window, "Smoother dragging");
    assert!(edited(&mut window).unwrap().smooth_drag);
}

/// two devices that are on, and one that is off
fn several(os: Os) -> Model {
    let mut model = ready(os);
    let mac = device("studio-mac", Position::Top, true);
    let event = FrontendEvent::State(3, mac.config, mac.state);
    model.event(event, Instant::now(), &mut vec![]);
    model
}

/// this Mac, office-pc and second-pc next to each other
fn row(os: Os) -> Model {
    let mut model = ready(os);
    let mut second = device("second-pc", Position::Right, true);
    second.config.set_cell(Cell::new(2, 0));
    let event = FrontendEvent::State(4, second.config, second.state);
    model.event(event, Instant::now(), &mut vec![]);
    model
}

/// opens the dialog for these settings
fn syncing(mut model: Model) -> Window {
    model.page = Page::Input;
    let mut window = open(model);
    click(&mut window, "Sync settings…");
    window
}

fn is_checked(window: &Window, label: &str) -> bool {
    let toggled = control(window, label).accesskit_node().toggled();
    toggled == Some(egui::accesskit::Toggled::True)
}

fn is_off(window: &Window, label: &str) -> bool {
    control(window, label).accesskit_node().is_disabled()
}

/// the devices the settings were sent to, and the number of the request
fn synced(window: &mut Window) -> (u64, Vec<u64>) {
    let (id, _, targets) = synced_settings(window);
    (id, targets.iter().map(|t| t.client).collect())
}

fn synced_settings(window: &mut Window) -> (u64, IncomingSettings, Vec<SyncTarget>) {
    match sent(window).as_slice() {
        [
            Effect::Service(FrontendRequest::SyncIncoming {
                id,
                settings,
                targets,
            }),
        ] => (*id, settings.clone(), targets.clone()),
        other => panic!("{other:?}"),
    }
}

fn answer(window: &mut Window, id: u64, client: u64, result: SyncResult) {
    event(window, FrontendEvent::IncomingSynced { id, client, result });
}

#[test]
fn settings_are_synced_to_the_only_device_that_is_on() {
    let mut window = syncing(ready(Os::Windows));
    for text in [
        "1.5×",
        "Ctrl acts as Windows key\nWindows key acts as Ctrl",
        "Connected",
        "Off. Turn it on under Devices first.",
    ] {
        assert!(shows(&window, text), "{text}");
    }
    assert!(is_checked(&window, "office-pc"));
    assert!(!is_checked(&window, "192.0.2.31"));
    assert!(is_off(&window, "192.0.2.31"));
    click(&mut window, "Apply");
    let (id, settings, targets) = synced_settings(&mut window);
    // what was shown, and who it was shown for
    assert_eq!(settings.scroll_speed, 1.5);
    let pc = device("office-pc", Position::Right, true).config;
    assert_eq!(targets, [SyncTarget::new(1, &pc, None)]);
    assert!(shows(&window, "Applying…"));
    assert!(is_off(&window, "Apply"));

    // an answer to somebody else
    answer(&mut window, id + 1, 1, SyncResult::Refused);
    assert!(shows(&window, "Applying…"));
    answer(&mut window, id, 1, SyncResult::Applied);
    // the dialog has taken it, and there is nothing left to do
    assert_eq!(window.state_mut().view.model.take_synced(id, 1), None);
    assert!(!shows(&window, "Applying…") && !shows(&window, "Close"));
    assert!(sent(&mut window).is_empty());
}

#[test]
fn settings_go_to_the_device_that_is_shown_and_not_to_its_successor() {
    let mut window = syncing(ready(Os::Mac));
    let answers = |window: &mut Window, fingerprint: &str| {
        let mut pc = device("office-pc", Position::Right, true);
        pc.state.fingerprint = Some(fingerprint.to_owned());
        event(window, FrontendEvent::State(1, pc.config, pc.state));
    };
    // only known since the dialog is open
    answers(&mut window, FP_PC);
    click(&mut window, "Apply");
    let (id, _, targets) = synced_settings(&mut window);
    assert_eq!(targets[0].fingerprint.as_deref(), Some(FP_PC));
    answer(&mut window, id, 1, SyncResult::NotReachable);
    // another one answers at the address: it has to be chosen anew
    answers(&mut window, FP_LAPTOP);
    assert!(is_off(&window, "Apply"));
}

fn last_sync(received: bool, synced: &[&str], failed: &[&str], ago: Duration) -> FrontendEvent {
    let names = |names: &[&str]| names.iter().map(ToString::to_string).collect();
    let at = SystemTime::now() - ago;
    FrontendEvent::LastSync(LastSync {
        received,
        at: at.duration_since(UNIX_EPOCH).unwrap().as_secs(),
        synced: names(synced),
        failed: names(failed),
    })
}

#[test]
fn the_sidebar_tells_about_the_last_sync() {
    let mut window = open(ready(Os::Mac));
    assert!(!shows(&window, "Settings synced"));
    let at = |ago: Duration| {
        let at = SystemTime::now() - ago;
        // the tests are an hour ahead of UTC
        let minutes = at.duration_since(UNIX_EPOCH).unwrap().as_secs() / 60 + 60;
        format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60)
    };
    let ago = Duration::from_secs(600);
    let time = at(ago);
    event(&mut window, last_sync(true, &["office-pc"], &[], ago));
    assert!(shows(&window, "Settings synced"));
    assert!(shows(&window, &format!("At {time}, from office-pc")));
    let partly = last_sync(false, &["office-pc", "laptop"], &["studio-mac"], ago);
    event(&mut window, partly);
    assert!(shows(&window, &format!("At {time}, to office-pc, laptop")));
    assert!(shows(&window, "Not to studio-mac"));
    event(&mut window, last_sync(false, &[], &["studio-mac"], ago));
    assert!(shows(&window, "Settings not synced") && !shows(&window, "Settings synced"));
    assert!(shows(&window, &format!("At {time}, to studio-mac")));
    // "at 10:00" would be misleading the next day
    let long = Duration::from_secs(13 * 3600);
    event(&mut window, last_sync(true, &["office-pc"], &[], long));
    assert!(!shows(&window, "Settings synced"));
}

#[test]
fn several_devices_are_chosen_and_those_that_failed_tried_again() {
    let mut window = syncing(several(Os::Mac));
    assert!(!is_checked(&window, "office-pc") && !is_checked(&window, "studio-mac"));
    assert!(is_off(&window, "Apply"));
    click(&mut window, "office-pc");
    click(&mut window, "studio-mac");
    // a new list changes nothing
    event(&mut window, snapshot(Os::Mac).remove(0));
    let mac = device("studio-mac", Position::Top, true);
    event(&mut window, FrontendEvent::State(3, mac.config, mac.state));
    assert!(is_checked(&window, "office-pc"));
    // that one was gone for a moment
    click(&mut window, "studio-mac");
    click(&mut window, "Apply");
    let (id, clients) = synced(&mut window);
    assert_eq!(clients, [1, 3]);

    answer(&mut window, id, 1, SyncResult::Applied);
    assert!(shows(&window, "Applied") && shows(&window, "Applying…"));
    answer(&mut window, id, 3, SyncResult::TooOld);
    assert!(shows(&window, "Update Perry there first."));
    click(&mut window, "Try again");
    let (id, clients) = synced(&mut window);
    assert_eq!(clients, [3]);
    answer(&mut window, id, 3, SyncResult::NotReachable);
    let text = "Could not be reached. Is Perry running there, and have both devices allowed each \
                other?";
    assert!(shows(&window, text) && shows(&window, "Applied"));
    click(&mut window, "Close");
}

#[test]
fn a_service_that_does_not_answer_is_given_up_on() {
    let mut window = syncing(several(Os::Mac));
    window.state_mut().view.sync_wait = Duration::from_millis(300);
    // the dialog was opened with the wait it had then
    click(&mut window, "Cancel");
    click(&mut window, "Sync settings…");
    click(&mut window, "office-pc");
    click(&mut window, "Apply");
    let (id, _) = synced(&mut window);
    assert!(shows(&window, "Applying…"));
    // the window wakes up by itself
    let delay = |window: &Window| {
        let output = window.output();
        output
            .viewport_output
            .values()
            .map(|v| v.repaint_delay)
            .min()
    };
    assert!(delay(&window).unwrap() <= Duration::from_millis(300));

    std::thread::sleep(Duration::from_millis(350));
    window.step();
    let text = "Perry on this computer did not answer. Restart it or update it, then try again.";
    assert!(shows(&window, text) && !shows(&window, "Applying…"));
    // it can be tried again, and a late answer to the first does not count
    answer(&mut window, id, 1, SyncResult::Applied);
    assert!(shows(&window, text) && !shows(&window, "Applied"));
    click(&mut window, "Try again");
    let (again, clients) = synced(&mut window);
    assert_eq!((clients, again == id), (vec![1], false));
    answer(&mut window, again, 1, SyncResult::Applied);
    assert!(!shows(&window, "Close"));
}

#[test]
fn results_nobody_asks_for_are_dropped() {
    let mut window = syncing(ready(Os::Mac));
    click(&mut window, "Apply");
    let (id, _) = synced(&mut window);
    click(&mut window, "Close");
    assert_eq!(window.state_mut().view.model.take_synced(id, 1), None);
    // the answer is not kept for a dialog that is not there
    answer(&mut window, id, 1, SyncResult::Applied);
    assert_eq!(window.state_mut().view.model.take_synced(id, 1), None);
}

#[test]
fn an_edit_is_sent_before_it_is_synced() {
    let mut model = ready(Os::Mac);
    model.page = Page::Input;
    let mut window = open(model);
    click(&mut window, "Reverse vertical scrolling");
    click(&mut window, "Sync settings…");
    assert!(shows(&window, "Vertical"));
    click(&mut window, "Apply");
    match &sent(&mut window)[..] {
        [
            Effect::Service(FrontendRequest::SetIncoming(settings)),
            Effect::Service(FrontendRequest::SyncIncoming {
                settings: synced,
                targets,
                ..
            }),
        ] => {
            assert!(settings.invert_scroll_vertical);
            // the same that is shown
            assert_eq!(synced, settings);
            assert_eq!(targets.iter().map(|t| t.client).collect::<Vec<_>>(), [1]);
        }
        other => panic!("{other:?}"),
    }
    // not twice
    assert_eq!(edited(&mut window), None);
}

#[test]
fn a_checked_device_is_not_replaced_by_the_next_one_with_its_handle() {
    let mut window = syncing(several(Os::Mac));
    click(&mut window, "office-pc");
    let other = device("laptop", Position::Right, true);
    let state = FrontendEvent::State(1, other.config, other.state);
    event(&mut window, state);
    assert!(!shows(&window, "office-pc"));
    assert!(!is_checked(&window, "laptop"));
    assert!(is_off(&window, "Apply"));

    // nor does it get the answer
    click(&mut window, "laptop");
    click(&mut window, "Apply");
    let (id, _) = synced(&mut window);
    event(&mut window, snapshot(Os::Mac).remove(0));
    answer(&mut window, id, 1, SyncResult::Applied);
    assert!(shows(&window, "office-pc") && !shows(&window, "Applied"));

    event(&mut window, FrontendEvent::Enumerate(vec![]));
    assert!(!shows(&window, "Cancel") && !shows(&window, "Close"));
    assert!(is_off(&window, "Sync settings…"));
}

#[test]
fn a_device_that_is_switched_off_is_unchecked() {
    let mut window = syncing(ready(Os::Mac));
    assert!(is_checked(&window, "office-pc"));
    let pc = device("office-pc", Position::Right, false);
    event(&mut window, FrontendEvent::State(1, pc.config, pc.state));
    assert!(!is_checked(&window, "office-pc"));
    assert!(is_off(&window, "Apply"));
}

#[test]
fn syncing_ends_with_the_connection_to_the_service() {
    // while the window is hidden, it does not draw in between
    for hidden in [false, true] {
        let mut window = syncing(ready(Os::Mac));
        click(&mut window, "Apply");
        synced(&mut window);
        window.state_mut().view.model.disconnected();
        if !hidden {
            window.run();
            assert!(!shows(&window, "Applying…"));
        }
        let View { model, out, .. } = &mut window.state_mut().view;
        model.connected();
        for event in snapshot(Os::Mac) {
            model.event(event, Instant::now(), out);
        }
        window.run();
        assert!(!shows(&window, "Applying…"));
        assert!(shows(&window, "Pointer speed"));
    }
}

#[test]
fn general_settings() {
    let mut window = on_page(Os::Mac, Page::General);
    click(&mut window, "Share clipboard");
    click(&mut window, "Open Perry at login");
    click(&mut window, "Open config file");
    assert_eq!(
        sent(&mut window),
        [
            service(FrontendRequest::ShareClipboard(false)),
            Effect::App(ToApp::SetLaunchAtLogin(false)),
            Effect::App(ToApp::OpenConfig),
        ]
    );
    assert!(!shows(&window, "Permissions"), "nothing is missing");
    assert!(!shows(&window, "Allow input on UAC prompts"));

    let denied = ClipboardStatus::AccessDenied;
    event(&mut window, FrontendEvent::ClipboardStatus(denied));
    let approval = with_status(Os::Mac, |s| {
        s.launch_at_login = Some(LaunchAtLogin {
            enabled: false,
            needs_approval: true,
        });
        s.permissions = Some(Permissions {
            accessibility: true,
            input_monitoring: false,
            post_event: true,
        });
    });
    window.state_mut().view.model.app(approval);
    window.run();
    click(&mut window, "Open Settings…");
    click(&mut window, "Open Login Items…");
    click(&mut window, "Grant Input Monitoring…");
    click(&mut window, "Relaunch Perry");
    let expected = [
        ToApp::GrantClipboard,
        ToApp::OpenLoginItems,
        ToApp::GrantInputMonitoring,
        ToApp::Relaunch,
    ];
    assert_eq!(sent(&mut window), expected.map(Effect::App));
}

#[test]
fn what_is_wrong_with_the_clipboard() {
    let mut model = with_files(vec![], Some("No certificate."));
    model.page = Page::General;
    let mut window = open(model);
    assert!(shows(&window, "Only short texts can be pasted right now"));
    let off = ClipboardStatus::Disabled;
    event(&mut window, FrontendEvent::ClipboardStatus(off));
    window.run();
    assert!(!shows(&window, "Only short texts can be pasted right now"));
}

fn with_files(transfers: Vec<Transfer>, problem: Option<&str>) -> Model {
    let mut model = ready(Os::Mac);
    model.app(with_status(Os::Mac, |s| {
        s.files = Some(Files {
            enabled: true,
            problem: problem.map(str::to_owned),
            transfers,
        });
    }));
    model
}

fn seconds_ago(ago: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_secs() - ago
}

#[test]
fn dragging_files_is_switched_on_where_it_is_possible() {
    let title = "Drag files between devices";
    let mut window = on_page(Os::Mac, Page::General);
    click(&mut window, title);
    assert_eq!(
        sent(&mut window),
        [Effect::App(ToApp::SetDragFiles(true))],
        "and nothing to the service"
    );
    assert!(!shows(&on_page(Os::Windows, Page::General), title));

    let mut model = with_files(vec![], Some("It stopped unexpectedly."));
    model.page = Page::General;
    let mut window = open(model);
    assert!(shows(&window, "It stopped unexpectedly."));
    click(&mut window, title);
    assert_eq!(sent(&mut window), [Effect::App(ToApp::SetDragFiles(false))]);
}

fn with_sound(os: Os, sound: &Sound) -> Window {
    let mut model = known(os, None, &[(FP_PC, "Office PC")]);
    let sound = sound.clone();
    model.app(with_status(os, |status| status.sound = Some(sound)));
    model.page = Page::Audio;
    open(model)
}

#[test]
fn the_output_of_the_sound_is_chosen_for_each_device() {
    let own = "This Mac plays on";
    let mut sound = Sound::default();
    let mut window = with_sound(Os::Mac, &sound);
    assert!(!shows(&window, own));
    click(&mut window, "Share audio");
    assert_eq!(sent(&mut window), [Effect::App(ToApp::ShareSound(true))]);

    // there is nothing to choose without another device
    sound.settings.shared = true;
    let window = with_sound(Os::Mac, &sound);
    assert!(!shows(&window, own) && !shows(&window, "Microphones"));
    assert!(contains(&window, "No other device that shares audio"));

    sound.links = vec![SoundLink {
        device: FP_PC.to_owned(),
        ..Default::default()
    }];
    let mut window = with_sound(Os::Mac, &sound);
    choose(&mut window, own, "Office PC");
    let only = Output::Only(FP_PC.to_owned());
    let request = ToApp::PlaySoundOn(only.clone());
    assert_eq!(sent(&mut window), [Effect::App(request)]);
    choose(&mut window, "Office PC plays on", "Both");
    let request = ToApp::PlaySoundOf {
        device: FP_PC.to_owned(),
        on: Place::Everywhere,
    };
    assert_eq!(sent(&mut window), [Effect::App(request)]);
    assert!(!shows(&window, "Playing"));

    sound.settings.output = only;
    sound.links[0].output = Place::Everywhere;
    (sound.links[0].heard_there, sound.links[0].heard_here) = (true, true);
    sound.problem = Some("The sound cannot be played: no.".to_owned());
    let window = with_sound(Os::Mac, &sound);
    assert_eq!(window.query_all_by_label("Playing").count(), 2);
    assert!(contains(&window, "The sound cannot be played: no."));
    // what is chosen can be seen and changed while that device is away
    sound.links.clear();
    let mut window = with_sound(Os::Mac, &sound);
    assert!(contains(&window, "Not connected, so this Mac plays it."));
    choose(&mut window, own, "This Mac");
    let request = ToApp::PlaySoundOn(Output::Here);
    assert_eq!(sent(&mut window), [Effect::App(request)]);
}

#[test]
fn the_sidebar_tells_about_files_that_are_copied() {
    let copying = transfer(false, 3, TransferState::Copying { percent: 42 });
    let mut window = open(with_files(vec![copying], None));
    assert!(shows(&window, "Copying 3 files"));
    assert!(shows(&window, "to DESKTOP-4F7K2, 42%"));
    click(&mut window, "Cancel");
    assert_eq!(sent(&mut window), [Effect::App(ToApp::CancelTransfer(77))]);

    let at = seconds_ago(10);
    for (state, title, note) in [
        (
            TransferState::Copied { at, missing: 0 },
            "Copied 1 file",
            "from DESKTOP-4F7K2",
        ),
        (
            TransferState::Copied { at, missing: 2 },
            "Copied 1 file",
            "from DESKTOP-4F7K2. 2 files could not be read and are missing.",
        ),
        (
            TransferState::Failed {
                at,
                reason: "the connection to DESKTOP-4F7K2 was lost".to_owned(),
            },
            "Files not copied",
            "from DESKTOP-4F7K2: the connection to DESKTOP-4F7K2 was lost.",
        ),
        (
            TransferState::Cancelled { at },
            "Copying cancelled",
            "1 file from DESKTOP-4F7K2",
        ),
    ] {
        let window = open(with_files(vec![transfer(true, 1, state)], None));
        assert!(shows(&window, title), "{title}");
        assert!(shows(&window, note), "{note}");
        assert!(!shows(&window, "Cancel"));
    }
    let at = seconds_ago(1000);
    let old = transfer(true, 1, TransferState::Copied { at, missing: 0 });
    let window = open(with_files(vec![old], None));
    assert!(!shows(&window, "Copied 1 file"));
}

#[test]
fn many_transfers_leave_room_for_the_service() {
    let copying = |percent| transfer(true, 1, TransferState::Copying { percent });
    let at = seconds_ago(1);
    let done = |missing| transfer(true, 1, TransferState::Copied { at, missing });
    let all = (0..5).map(copying).chain([done(1), done(0)]).collect();
    let mut model = with_files(all, None);
    model.event(
        last_sync(false, &["Studio"], &[], Duration::from_secs(60)),
        Instant::now(),
        &mut vec![],
    );
    let window = open(model);
    assert!(shows(&window, "and 4 more"));
    assert_eq!(window.query_all_by_label("Copying 1 file").count(), 1);
    assert!(!shows(&window, "Copied 1 file"));
    assert!(!shows(&window, "Settings synced"));
    assert!(shows(&window, "Stop"));
}

#[test]
fn the_uac_helper() {
    let mut window = on_page(Os::Windows, Page::General);
    assert!(!shows(&window, "Accessibility"));
    let toggle = "Allow input on UAC prompts";
    click(&mut window, toggle);
    let mut change = |installed, running, busy| {
        let helper = UacHelper {
            installed,
            running,
            busy,
        };
        let message = with_status(Os::Windows, |s| s.uac_helper = Some(helper));
        window.state_mut().view.model.app(message);
        window.run();
        let repair = shows(&window, "Repair…");
        click(&mut window, if repair { "Repair…" } else { toggle });
    };
    change(false, false, false);
    change(true, false, false);
    // nothing to click now
    change(true, true, true);
    let expected = [
        ToApp::RemoveUacHelper,
        ToApp::InstallUacHelper,
        ToApp::InstallUacHelper,
    ];
    assert_eq!(sent(&mut window), expected.map(Effect::App));
}

#[test]
fn other_pcs_can_be_let_in() {
    let button = "Connect to other PCs: Allow…";
    let window = on_page(Os::Windows, Page::General);
    assert!(!shows(&window, button), "they are");
    for busy in [false, true] {
        let mut sound = Sound::default();
        sound.settings.shared = true;
        let mut model = ready(Os::Windows);
        model.app(with_status(Os::Windows, |status| {
            status.firewall = Some(Firewall { busy });
            status.sound = Some(sound);
        }));
        model.page = Page::Audio;
        let mut window = open(model);
        assert!(contains(
            &window,
            "see “Connect to other PCs” under General"
        ));
        click(&mut window, "General");
        click(&mut window, button);
        let request = (!busy).then_some(Effect::App(ToApp::OpenFirewall));
        assert_eq!(sent(&mut window), Vec::from_iter(request));
    }
}

#[test]
fn a_problem_comes_with_its_solution() {
    let mut model = ready(Os::Mac);
    model.app(with_status(Os::Mac, |s| s.error = Some("It broke".into())));
    let mut window = open(model);
    assert!(shows(&window, "It broke"));
    click(&mut window, "Show logs");
    assert_eq!(window.state().view.model.page, Page::Logs);
}

const LOG: &str = "\
[2026-12-15T09:14:02Z INFO  lan_mouse::service] connected to office-pc
[2026-12-15T09:14:05Z WARN  lan_mouse::dns] could not resolve laptop
[2026-12-15T09:14:09Z ERROR lan_mouse::connect] connection refused
";

#[test]
fn logs_are_filtered_and_copied() {
    let mut window = on_page(Os::Mac, Page::Logs);
    let log = &mut window.state_mut().view.log;
    log.update(Update::Reset(LOG.to_owned()));
    window.run();
    control(&window, "Search").focus();
    window.run();
    control(&window, "Search").type_text("RESOLVE");
    window.run();
    control(&window, "Copy").click();
    window.run_steps(3);
    let line = LOG.lines().nth(1).unwrap();
    assert_eq!(sent(&mut window), [Effect::Copy(format!("{line}\n"))]);
    window.run_steps(12);
    click(&mut window, "Open folder");
    click(&mut window, "Detailed logs");
    let expected = [ToApp::OpenLogFolder, ToApp::SetDetailedLogs(true)];
    assert_eq!(sent(&mut window), expected.map(Effect::App));
}

#[test]
fn the_app_log_is_followed_when_chosen() {
    let mut window = on_page(Os::Mac, Page::Logs);
    let file = |window: &Window| {
        let file = window.state().view.log_file()?.file_name()?;
        Some(file.to_string_lossy().into_owned())
    };
    assert_eq!(file(&window).as_deref(), Some("lan-mouse.log"));
    click(&mut window, "App");
    assert_eq!(file(&window).as_deref(), Some("perry.log"));
    // nothing is read for the other pages
    click(&mut window, "Back to General");
    assert_eq!(file(&window), None);
}

#[test]
fn escape_closes_what_is_in_front() {
    let mut window = on_page(Os::Mac, Page::Devices);
    choose(&mut window, "Above this Mac: empty", "Add a device…");
    let escape = |window: &mut Window| {
        window.key_down(Key::Escape);
        window.step();
        let closing = wants_to_close(window);
        window.key_up(Key::Escape);
        window.run();
        closing
    };
    assert!(!escape(&mut window));
    assert!(!shows(&window, "Cancel"));
    assert!(escape(&mut window));

    click(&mut window, "General");
    click(&mut window, "Show logs");
    control(&window, "Search").focus();
    window.run();
    assert!(!escape(&mut window));
    assert!(escape(&mut window));
    window.event(egui::Event::Key {
        key: Key::W,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    });
    window.step();
    assert!(wants_to_close(&window));
}

#[test]
fn an_idle_window_does_not_draw() {
    for page in [
        Page::Devices,
        Page::Input,
        Page::Audio,
        Page::Camera,
        Page::General,
        Page::Logs,
    ] {
        let mut window = on_page(Os::Mac, page);
        // `run` ends only when no further frame is wanted
        assert!(window.run() <= 2, "{page:?}");
    }
}

#[test]
fn microphones_are_offered_where_they_are_and_stopped_from_both_sides() {
    let own = "Microphone of this Mac shared with";
    let mut sound = Sound::default();
    sound.settings.shared = true;
    sound.links = vec![SoundLink {
        device: FP_PC.to_owned(),
        ..Default::default()
    }];
    let mut window = with_sound(Os::Mac, &sound);
    assert!(contains(
        &window,
        "Not shared. Turn it on in Perry on Office PC."
    ));
    assert!(!shows(&window, "Stop using"));
    choose(&mut window, own, "Office PC");
    let device = Access::Only(FP_PC.to_owned());
    let request = ToApp::OfferMicrophone(device.clone());
    assert_eq!(sent(&mut window), [Effect::App(request)]);

    sound.settings.microphone = device;
    let window = with_sound(Os::Mac, &sound);
    assert!(contains(&window, "Programs on Office PC cannot use it yet"));
    sound.links[0].virtual_microphone = Some(VirtualMicrophone::Steam);
    let window = with_sound(Os::Mac, &sound);
    assert!(contains(&window, "Steam Streaming Microphone"));
    sound.links[0].listens = true;
    let mut window = with_sound(Os::Mac, &sound);
    assert!(shows(&window, "On: Office PC is listening"));
    choose(&mut window, own, "No one");
    let request = ToApp::OfferMicrophone(Access::NoOne);
    assert_eq!(sent(&mut window), [Effect::App(request)]);

    // the one of the other device
    sound.links[0].microphone = Offer::Offered;
    sound.links[0].is_chosen = true;
    for os in [Os::Windows, Os::Mac] {
        let window = with_sound(os, &sound);
        assert!(contains(&window, "Needs the virtual microphone"));
        let install = "Virtual microphone: Install…";
        assert!(!shows(&window, install), "there is none for it");
        for (driver, button) in [
            (Driver::Missing, install),
            (Driver::Outdated, "Virtual microphone: Update…"),
        ] {
            sound.driver = driver;
            let mut window = with_sound(os, &sound);
            let warns = contains(&window, "All USB devices stop for a moment");
            assert_eq!(warns, os == Os::Windows && driver == Driver::Missing);
            click(&mut window, button);
            let request = ToApp::InstallVirtualMicrophone;
            assert_eq!(sent(&mut window), [Effect::App(request)]);
        }
        sound.busy = true;
        let mut window = with_sound(os, &sound);
        click(&mut window, "Virtual microphone: Update…");
        assert_eq!(sent(&mut window), []);
        (sound.busy, sound.driver) = (false, Driver::Unavailable);
    }
    // another one does as well, until Perry's own is installed
    sound.driver = Driver::Missing;
    sound.virtual_microphone = Some(VirtualMicrophone::BlackHole);
    let window = with_sound(Os::Mac, &sound);
    assert!(contains(&window, "choose “BlackHole 2ch”"));
    assert!(shows(&window, "Virtual microphone: Install…"));
    sound.driver = Driver::Installed;
    sound.virtual_microphone = Some(VirtualMicrophone::PerryOnWindows);
    let window = with_sound(Os::Windows, &sound);
    assert!(contains(&window, "choose “Microphone (Perry Microphone)”"));
    sound.virtual_microphone = Some(VirtualMicrophone::Perry);
    let mut window = with_sound(Os::Mac, &sound);
    assert!(contains(&window, "choose “Perry Microphone”"));
    assert!(!shows(&window, "Virtual microphone: Install…"));
    let stop = "Stop using the microphone of Office PC";
    click(&mut window, stop);
    let request = ToApp::StopMicrophoneOf(FP_PC.to_owned());
    assert_eq!(sent(&mut window), [Effect::App(request)]);
    // the programs here get that of another device
    sound.links[0].is_chosen = false;
    let mut window = with_sound(Os::Mac, &sound);
    assert!(shows(&window, "Not used on this Mac."));
    click(&mut window, "Use the microphone of Office PC");
    let request = ToApp::UseMicrophoneOf(FP_PC.to_owned());
    assert_eq!(sent(&mut window), [Effect::App(request)]);
    // nor is another one needed for it
    sound.driver = Driver::Missing;
    sound.virtual_microphone = None;
    let mut window = with_sound(Os::Mac, &sound);
    assert!(!shows(&window, "Virtual microphone: Install…"));
    click(&mut window, "Use the microphone of Office PC");
    let request = ToApp::UseMicrophoneOf(FP_PC.to_owned());
    assert_eq!(sent(&mut window), [Effect::App(request)]);
    sound.driver = Driver::Installed;
    sound.virtual_microphone = Some(VirtualMicrophone::Perry);
    let mut window = with_sound(Os::Mac, &sound);
    let remove = "Remove the virtual microphone…";
    click(&mut window, "General");
    click(&mut window, remove);
    let request = ToApp::RemoveVirtualMicrophone;
    assert_eq!(sent(&mut window), [Effect::App(request)]);
    sound.links[0].is_chosen = true;
    sound.links[0].microphone = Offer::InUse;
    let window = with_sound(Os::Mac, &sound);
    assert!(shows(&window, "On: a program here is listening"));
    sound.links[0].microphone = Offer::Locked;
    let window = with_sound(Os::Mac, &sound);
    assert!(contains(&window, "because it was locked"));

    // it can be taken back while that device is away
    sound.links.clear();
    let mut window = with_sound(Os::Mac, &sound);
    assert!(shows(&window, "Not connected"));
    choose(&mut window, own, "No one");
    let request = ToApp::OfferMicrophone(Access::NoOne);
    assert_eq!(sent(&mut window), [Effect::App(request)]);
}

fn with_camera(os: Os, camera: &Camera) -> Window {
    let mut model = known(os, None, &[(FP_PC, "DESKTOP-4F7K2"), (FP_LAPTOP, "Laptop")]);
    let camera = camera.clone();
    model.app(with_status(os, |status| status.camera = Some(camera)));
    model.page = Page::Camera;
    open(model)
}

const SYSTEMS: [(Os, &str); 2] = [(Os::Mac, "this Mac"), (Os::Windows, "this PC")];

/// cameras are shared, and there is one here and one other device
fn shared_camera() -> Camera {
    let mut camera = Camera::default();
    camera.settings.shared = Some(true);
    camera.here.is_there = true;
    camera.links = vec![CameraLink {
        device: FP_PC.to_owned(),
        virtual_camera: VirtualCamera::Missing,
        ..Default::default()
    }];
    camera
}

#[test]
fn cameras_have_a_page_of_their_own() {
    for (os, _) in SYSTEMS {
        let mut window = with_camera(os, &Camera::default());
        assert!(shows(&window, "Camera") && shows(&window, "Audio"));
        assert!(!shows(&window, "Cameras"));
        click(&mut window, "Share cameras");
        let request = ToApp::ShareCamera(true);
        assert_eq!(sent(&mut window), [Effect::App(request)]);
        click(&mut window, "Audio");
        assert!(!shows(&window, "Share cameras"));
        assert!(shows(&window, "Share audio"));

        let mut camera = shared_camera();
        camera.links.clear();
        let window = with_camera(os, &camera);
        assert!(contains(&window, "No other device that shares cameras"));
        assert!(!shows(&window, "Cameras"));
    }
}

#[test]
fn the_camera_of_every_computer_can_be_offered() {
    for (os, here) in SYSTEMS {
        let own = &format!("Camera of {here} shared with");
        let mut camera = shared_camera();
        camera.here.is_there = false;
        assert!(!shows(&with_camera(os, &camera), own), "it has none");
        camera.here.is_there = true;
        let mut window = with_camera(os, &camera);
        choose(&mut window, own, "DESKTOP-4F7K2");
        let device = Access::Only(FP_PC.to_owned());
        let request = ToApp::OfferCamera(device.clone());
        assert_eq!(sent(&mut window), [Effect::App(request)]);

        camera.settings.offered_to = device;
        let window = with_camera(os, &camera);
        assert!(contains(
            &window,
            "Programs on DESKTOP-4F7K2 cannot use it yet"
        ));
        for (there, name) in [
            (VirtualCamera::Perry, "Perry Camera"),
            (VirtualCamera::Obs, "OBS Virtual Camera"),
        ] {
            camera.links[0].virtual_camera = there;
            let window = with_camera(os, &camera);
            let text = format!("On DESKTOP-4F7K2, choose “{name}”");
            assert!(contains(&window, &text));
        }
        camera.links[0].films = true;
        camera.problem = Some("The camera of this computer cannot be used: no.".to_owned());
        let mut window = with_camera(os, &camera);
        assert!(shows(&window, "On: DESKTOP-4F7K2 is using it"));
        assert!(contains(&window, "cannot be used: no."));
        choose(&mut window, own, "No one");
        let request = ToApp::OfferCamera(Access::NoOne);
        assert_eq!(sent(&mut window), [Effect::App(request)]);
        camera.links.clear();
        let window = with_camera(os, &camera);
        assert!(shows(&window, "Not connected"));
    }
}

#[test]
fn several_devices_can_use_a_camera_and_one_is_chosen_here() {
    let mut camera = shared_camera();
    camera.here.virtual_camera = VirtualCamera::Perry;
    camera.links[0].virtual_camera = VirtualCamera::Perry;
    let laptop = CameraLink {
        device: FP_LAPTOP.to_owned(),
        ..camera.links[0].clone()
    };
    camera.links.push(laptop);
    for link in &mut camera.links {
        link.camera = Offer::Offered;
    }
    camera.links[1].is_chosen = true;
    let own = "Camera of this PC shared with";
    let mut window = with_camera(Os::Windows, &camera);
    choose(&mut window, own, "All devices");
    let request = ToApp::OfferCamera(Access::Everyone);
    assert_eq!(sent(&mut window), [Effect::App(request)]);
    assert!(shows(&window, "Stop using the camera of Laptop"));
    click(&mut window, "Use the camera of DESKTOP-4F7K2");
    let request = ToApp::UseCameraOf(FP_PC.to_owned());
    assert_eq!(sent(&mut window), [Effect::App(request)]);

    camera.settings.offered_to = Access::Everyone;
    let window = with_camera(Os::Windows, &camera);
    assert!(contains(&window, "while a program there is using it"));
    for link in &mut camera.links {
        link.films = true;
    }
    let window = with_camera(Os::Windows, &camera);
    let both = "On: DESKTOP-4F7K2 and Laptop are using it";
    assert!(shows(&window, both));
}

#[test]
fn the_virtual_camera_is_installed_when_there_is_a_use_for_it() {
    let mut camera = shared_camera();
    camera.here.virtual_camera = VirtualCamera::Missing;
    let window = with_camera(Os::Windows, &camera);
    assert!(contains(&window, "Not shared. Turn it on in Perry on"));
    let install = "Virtual camera: Install…";
    assert!(!shows(&window, install), "there is no use for it yet");
    camera.links[0].camera = Offer::Nothing;
    let window = with_camera(Os::Windows, &camera);
    assert!(contains(&window, "It has no camera."));
    assert!(!shows(&window, install), "there is no use for it");
    camera.links[0].camera = Offer::Offered;
    camera.links[0].is_chosen = true;
    for (os, state, button) in [
        (Os::Windows, VirtualCamera::Missing, install),
        (
            Os::Windows,
            VirtualCamera::Outdated,
            "Virtual camera: Update…",
        ),
        (Os::Mac, VirtualCamera::Missing, "Virtual camera: Get OBS…"),
        (
            Os::Mac,
            VirtualCamera::NotAllowed,
            "Virtual camera: Open Settings…",
        ),
    ] {
        camera.here.virtual_camera = state;
        let mut window = with_camera(os, &camera);
        assert!(contains(&window, "Needs the virtual camera"));
        click(&mut window, button);
        let request = ToApp::InstallVirtualCamera;
        assert_eq!(sent(&mut window), [Effect::App(request)]);
        camera.busy = true;
        let mut window = with_camera(os, &camera);
        click(&mut window, button);
        assert_eq!(sent(&mut window), []);
        camera.busy = false;
    }

    camera.here.virtual_camera = VirtualCamera::Perry;
    let mut window = with_camera(Os::Windows, &camera);
    assert!(contains(&window, "choose “Perry Camera”"));
    click(&mut window, "Stop using the camera of DESKTOP-4F7K2");
    let stop = ToApp::StopCameraOf(FP_PC.to_owned());
    assert_eq!(sent(&mut window), [Effect::App(stop)]);
    let remove = "Remove the virtual camera…";
    click(&mut window, "General");
    click(&mut window, remove);
    let request = Effect::App(ToApp::RemoveVirtualCamera);
    assert_eq!(sent(&mut window), [request]);
    camera.busy = true;
    let mut window = with_camera(Os::Windows, &camera);
    click(&mut window, "General");
    click(&mut window, remove);
    assert_eq!(sent(&mut window), []);
    camera.links[0].camera = Offer::InUse;
    let window = with_camera(Os::Windows, &camera);
    assert!(shows(&window, "On: a program here is using it"));
    camera.links[0].camera = Offer::Locked;
    let window = with_camera(Os::Windows, &camera);
    assert!(contains(&window, "because it was locked"));
    camera.here.virtual_camera = VirtualCamera::Obs;
    let mut window = with_camera(Os::Mac, &camera);
    click(&mut window, "General");
    assert!(!shows(&window, remove), "it is not Perry’s");
}

/// Not a test: like `window_shots`, how several devices are arranged.
#[test]
#[ignore = "draws pictures to look at"]
fn arrangement_shots() {
    let dir = std::env::var("PERRY_SHOTS").expect("PERRY_SHOTS is a directory");
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let named = |cells: &[(i32, i32)]| {
        let mut model = known(Os::Mac, None, &[(FP_PC, "Desktop")]);
        let names = [
            "Desktop",
            "Second desktop",
            "Living room",
            "Studio",
            "Laptop",
            "Office",
        ];
        for (i, ((x, y), name)) in cells.iter().zip(names).enumerate() {
            let mut pc = device(name, Position::Right, true);
            pc.config.set_cell(Cell::new(*x, *y));
            pc.state.ips.insert("192.0.2.20".parse().unwrap());
            pc.state.active_addr = Some("192.0.2.20:4242".parse().unwrap());
            pc.state.alive = i != 2;
            let handle = if i == 0 { 1 } else { i as u64 + 10 };
            let event = FrontendEvent::State(handle, pc.config, pc.state);
            model.event(event, Instant::now(), &mut vec![]);
        }
        model
    };
    let row = &[(1, 0), (2, 0)][..];
    let desk = &[(1, 0), (2, 0), (1, -1), (-1, 0), (2, 1)][..];
    let looks = [
        ("row-light", row, Theme::Light, [1100., 760.]),
        ("row-dark", row, Theme::Dark, [1100., 760.]),
        ("desk", desk, Theme::Dark, [1100., 900.]),
        ("gap", &[(1, 0), (3, 0)], Theme::Light, [1100., 760.]),
        ("small", desk, Theme::Light, [700., 800.]),
        ("none", &[], Theme::Light, [1100., 760.]),
    ];
    for (name, cells, theme, size) in looks {
        let mut model = named(cells);
        if cells.is_empty() {
            let none = FrontendEvent::Enumerate(vec![]);
            model.event(none, Instant::now(), &mut vec![]);
        }
        let mut window = open_as(
            model,
            &Look {
                theme,
                size,
                scale: 1.5,
            },
        );
        let save = |window: &mut Window, name: &str| {
            let image = window.render().unwrap();
            image.save(dir.join(format!("arrange-{name}.png"))).unwrap();
        };
        if cells.len() > 1 {
            click(&mut window, "Second desktop, right of Desktop");
        }
        save(&mut window, name);
        if name == "row-dark" {
            let label = "Second desktop, right of Desktop";
            // it is given in pixels
            let from = control(&window, label).rect().center() / 1.5;
            window.drag_at(from);
            window.run();
            window.hover_at(from + egui::vec2(-150., 75.));
            window.run();
            save(&mut window, "dragging");
        }
    }
}

/// Not a test: like `window_shots`, a Mac and a PC that share everything.
#[test]
#[ignore = "draws pictures to look at"]
fn shared_shots() {
    let dir = std::env::var("PERRY_SHOTS").expect("PERRY_SHOTS is a directory");
    for os in [Os::Mac, Os::Windows] {
        let is_mac = os == Os::Mac;
        let offer = if is_mac {
            Offer::Private
        } else {
            Offer::Offered
        };
        let access = match is_mac {
            true => Access::Only(FP_PC.to_owned()),
            false => Access::NoOne,
        };
        let sound = Sound {
            settings: SoundSettings {
                shared: true,
                microphone: access.clone(),
                ..Default::default()
            },
            links: vec![SoundLink {
                device: FP_PC.to_owned(),
                output: if is_mac { Place::Here } else { Place::Itself },
                heard_here: is_mac,
                microphone: offer,
                is_chosen: true,
                virtual_microphone: Some(VirtualMicrophone::Perry),
                ..Default::default()
            }],
            driver: Driver::Missing,
            ..Default::default()
        };
        let mut camera = shared_camera();
        camera.settings.offered_to = access;
        camera.here.is_there = is_mac;
        camera.links[0].camera = offer;
        camera.links[0].is_chosen = true;
        camera.links[0].virtual_camera = VirtualCamera::Perry;
        camera.here.virtual_camera = VirtualCamera::Perry;
        let pages = [
            ("devices", Page::Devices),
            ("audio", Page::Audio),
            ("camera", Page::Camera),
            ("input", Page::Input),
            ("general", Page::General),
        ];
        for ((name, page), theme) in pages
            .into_iter()
            .flat_map(|p| [Theme::Light, Theme::Dark].map(|t| (p, t)))
        {
            let other = if is_mac {
                "DESKTOP-4F7K2"
            } else {
                "MacBook Air"
            };
            let mut model = known(os, None, &[(FP_PC, other)]);
            model.event(FrontendEvent::Deleted(2), Instant::now(), &mut vec![]);
            let (sound, camera) = (sound.clone(), camera.clone());
            model.app(with_status(os, |status| {
                (status.sound, status.camera) = (Some(sound), Some(camera));
                status.files = Some(Files::default());
                status.firewall = (!is_mac).then_some(Firewall { busy: false });
            }));
            model.page = page;
            let look = Look {
                theme,
                ..Default::default()
            };
            let mut window = open_as(model, &look);
            let image = window.render().unwrap();
            let file = format!("{dir}/shared-{os:?}-{name}-{theme:?}.png");
            image.save(file).unwrap();
        }
    }
}

/// Not a test: draws all pages to look at them.
///
/// `PERRY_SHOTS=<dir> cargo test -p perry-tray window_shots -- --ignored`
#[test]
#[ignore = "draws pictures to look at"]
fn window_shots() {
    let dir = std::env::var("PERRY_SHOTS").expect("PERRY_SHOTS is a directory");
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let save = |window: &mut Window, name: &str| {
        let image = window.render().unwrap();
        image.save(dir.join(format!("{name}.png"))).unwrap();
    };
    let log: String = (0..40)
        .flat_map(|_| LOG.lines())
        .map(|line| format!("{line}\n"))
        .chain([
            "[2026-12-15T09:15:00Z DEBUG lan_mouse::capture] a long line that does not fit into \
             the window, because it says a lot about what happened while nobody was looking\n"
                .to_owned(),
        ])
        .collect();
    // one that was renamed, one that was not, and one nobody has connected to
    let devices = |os| {
        let mut model = known(os, None, &[(FP_PC, "Studio")]);
        let new = device("living-room.local", Position::Top, true);
        let event = FrontendEvent::State(3, new.config, new.state);
        model.event(event, Instant::now(), &mut vec![]);
        model
    };
    let pages = [
        ("devices", Page::Devices),
        ("input", Page::Input),
        ("general", Page::General),
        ("logs", Page::Logs),
    ];
    let shoot = |name: &str, mut model: Model, page: Page, look: &Look| {
        model.page = page;
        let mut window = open_as(model, look);
        let log_update = Update::Reset(log.clone());
        window.state_mut().view.log.update(log_update);
        window.run();
        save(&mut window, name);
    };
    let dark = |scale| Look {
        theme: Theme::Dark,
        scale,
        ..Default::default()
    };
    for (os, system) in [(Os::Mac, "mac"), (Os::Windows, "windows")] {
        for (name, page) in pages {
            let light = Look {
                scale: 2.,
                ..Default::default()
            };
            shoot(&format!("{system}-{name}-light"), devices(os), page, &light);
            shoot(
                &format!("{system}-{name}-dark"),
                devices(os),
                page,
                &dark(1.),
            );
            let tall = Look {
                size: [1100., 1000.],
                ..dark(2.)
            };
            shoot(&format!("{system}-{name}-tall"), devices(os), page, &tall);
            let narrow = Look {
                size: [900., 600.],
                scale: 2.,
                ..Default::default()
            };
            shoot(
                &format!("{system}-{name}-narrow"),
                devices(os),
                page,
                &narrow,
            );
        }
    }
    for (os, system) in [(Os::Mac, "mac"), (Os::Windows, "windows")] {
        for (suffix, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
            let sized = |size| Look {
                theme,
                scale: 2.,
                size,
            };
            let name = |what: &str| format!("{system}-names-{what}-{suffix}");
            let page = Page::Devices;
            let tall = sized([1100., 900.]);
            let waiting = |mut model: Model| {
                model.app(with_status(os, |s| s.pending = vec![FP_NEW.into()]));
                model
            };
            shoot(&name("page"), devices(os), page, &tall);
            shoot(&name("approve"), waiting(devices(os)), page, &tall);
            let own = "The computer under the big table";
            let wide = "WWWWWWWW WWWWWWWW MMMMMMMM MMMMM";
            // both call themselves the same
            let given = [(FP_PC, wide), (FP_LAPTOP, wide)];
            let long = || known(os, Some(own), &given);
            shoot(&name("long"), long(), page, &tall);
            let narrow = sized([700., 440.]);
            shoot(&name("narrow"), waiting(devices(os)), page, &narrow);
            let narrow = sized([700., 1000.]);
            shoot(&name("long-narrow"), waiting(long()), page, &narrow);
            for (what, own) in [("rename", None), ("rename-back", Some(own))] {
                let look = sized([1100., 760.]);
                let mut window = open_as(known(os, own, &[(FP_PC, "Studio")]), &look);
                let this = if os == Os::Mac { "This Mac" } else { "This PC" };
                control(&window, this).click_accesskit();
                window.run();
                control(&window, "Rename…").click_accesskit();
                window.run();
                save(&mut window, &name(what));
            }
            let mut model = long();
            model.page = Page::Input;
            let mut window = open_as(model, &sized([1100., 760.]));
            event(
                &mut window,
                last_sync(false, &[wide], &[own], Duration::from_secs(60)),
            );
            save(&mut window, &name("notice"));
            control(&window, "Sync settings…").click_accesskit();
            window.run();
            save(&mut window, &name("sync"));
        }
    }
    for (suffix, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
        let sized = |size| Look {
            theme,
            scale: 2.,
            size,
        };
        let at = seconds_ago(5);
        let copying = transfer(false, 3, TransferState::Copying { percent: 42 });
        let reason = "there is not enough space: 5.3 GB are needed, 1.2 GB are free".to_owned();
        let failed = transfer(true, 1, TransferState::Failed { at, reason });
        let copied = transfer(true, 3, TransferState::Copied { at, missing: 0 });
        let problem = Some("It stopped unexpectedly.");
        for (what, transfers, problem, size) in [
            ("copying", vec![copying.clone()], None, [1100., 800.]),
            ("copied", vec![copied], None, [1100., 760.]),
            ("failed", vec![failed.clone()], problem, [1100., 760.]),
            (
                "several",
                vec![failed, copying.clone(), copying.clone(), copying],
                None,
                [700., 440.],
            ),
        ] {
            let name = format!("mac-files-{what}-{suffix}");
            let model = with_files(transfers, problem);
            shoot(&name, model, Page::General, &sized(size));
        }
    }
    let changed = |os, change: &dyn Fn(&mut perry_tray::control::Status)| {
        let mut model = ready(os);
        model.app(with_status(os, change));
        model
    };
    let look = Look {
        scale: 2.,
        ..Default::default()
    };
    for (name, page) in pages {
        let stopped = changed(Os::Mac, &|s| s.service = Service::Stopped);
        shoot(&format!("state-stopped-{name}"), stopped, page, &look);
        let loading = Model::new(Os::Mac);
        shoot(&format!("state-loading-{name}"), loading, page, &look);
    }
    let pending = |s: &mut perry_tray::control::Status| s.pending = vec![FP_NEW.into()];
    let mut model = changed(Os::Mac, &pending);
    shoot("state-pending", model, Page::Devices, &look);
    shoot(
        "state-pending-dark",
        changed(Os::Windows, &pending),
        Page::Devices,
        &dark(2.),
    );
    let missing = changed(Os::Mac, &|s| {
        s.service = Service::NeedsPermission;
        s.permissions = Some(Permissions {
            accessibility: false,
            input_monitoring: false,
            post_event: false,
        });
        s.launch_at_login = Some(LaunchAtLogin {
            enabled: false,
            needs_approval: true,
        });
    });
    let tall = Look {
        size: [1100., 900.],
        ..dark(2.)
    };
    shoot("state-permission", missing, Page::General, &tall);
    let failed = changed(Os::Windows, &|s| {
        s.service = Service::Failed("the service ended with code 1, 3 times in a row".into());
        s.uac_helper = Some(UacHelper {
            installed: true,
            running: false,
            busy: false,
        });
    });
    shoot("state-failed", failed, Page::Devices, &look);
    let foreign = changed(Os::Windows, &|s| {
        s.service = Service::Foreign;
        s.error = Some("cannot open the config file: access is denied".into());
        s.uac_helper = Some(UacHelper {
            installed: true,
            running: false,
            busy: false,
        });
    });
    shoot("state-foreign", foreign, Page::General, &look);
    model = ready(Os::Mac);
    for event in [
        FrontendEvent::Enumerate(vec![]),
        FrontendEvent::AuthorizedUpdated(Default::default()),
    ] {
        model.event(event, Instant::now(), &mut vec![]);
    }
    shoot("state-empty", model, Page::Devices, &look);

    let dialogs: [(&str, &[&str]); 5] = [
        ("dialog-add", &["Above this Mac: empty", "Add a device…"]),
        ("menu-place", &["Above this Mac: empty"]),
        ("dialog-disallow", &["Don’t allow Office PC…"]),
        ("this-computer", &["This Mac"]),
        (
            "dialog-edit",
            &["192.0.2.31, not in use", "Change address…"],
        ),
    ];
    for (name, clicks) in dialogs {
        for (suffix, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
            let look = Look {
                theme,
                scale: 2.,
                ..Default::default()
            };
            let mut window = open_as(ready(Os::Mac), &look);
            for label in clicks {
                // the harness misses with the pointer unless the scale is 1
                control(&window, label).click_accesskit();
                window.run();
            }
            save(&mut window, &format!("{name}-{suffix}"));
        }
    }
    let mut model = ready(Os::Windows);
    model.page = Page::Input;
    let size = [1100., 900.];
    let look = Look {
        size,
        scale: 2.,
        ..Default::default()
    };
    let mut window = open_as(model, &look);
    control(&window, "Alt acts as").click_accesskit();
    window.run();
    save(&mut window, "menu-modifier");

    for (os, system) in [(Os::Mac, "mac"), (Os::Windows, "windows")] {
        for (suffix, theme) in [("light", Theme::Light), ("dark", Theme::Dark)] {
            let look = Look {
                theme,
                scale: 2.,
                ..Default::default()
            };
            let open = |mut model: Model| {
                model.page = Page::Input;
                let mut window = open_as(model, &look);
                control(&window, "Sync settings…").click_accesskit();
                window.run();
                window
            };
            let mut window = open(ready(os));
            save(&mut window, &format!("{system}-sync-one-{suffix}"));
            window = open(several(os));
            control(&window, "office-pc").click_accesskit();
            window.run();
            save(&mut window, &format!("{system}-sync-several-{suffix}"));
            window.set_size(egui::vec2(700., 440.));
            window.run();
            save(&mut window, &format!("{system}-sync-narrow-{suffix}"));
            window.set_size(look.size.into());
            window.run();
            control(&window, "studio-mac").click_accesskit();
            window.run();
            control(&window, "Apply").click_accesskit();
            window.run();
            save(&mut window, &format!("{system}-sync-progress-{suffix}"));
            let (id, _) = synced(&mut window);
            answer(&mut window, id, 1, SyncResult::Applied);
            answer(&mut window, id, 3, SyncResult::NotReachable);
            save(&mut window, &format!("{system}-sync-results-{suffix}"));
            let minute = Duration::from_secs(60);
            for (name, synced) in [
                ("done", last_sync(false, &["office-pc"], &[], minute)),
                ("received", last_sync(true, &["192.0.2.31"], &[], minute)),
                (
                    "partly",
                    last_sync(false, &["office-pc", "laptop"], &["studio-mac"], minute),
                ),
                ("failed", last_sync(false, &[], &["studio-mac"], minute)),
            ] {
                let mut model = ready(os);
                model.page = Page::Input;
                let mut window = open_as(model, &look);
                event(&mut window, synced);
                window.run();
                save(&mut window, &format!("{system}-notice-{name}-{suffix}"));
            }
        }
    }
}
