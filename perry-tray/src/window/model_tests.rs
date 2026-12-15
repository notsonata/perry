use std::{collections::HashMap, time::Instant};

use lan_mouse_ipc::{ClientConfig, ClientState, FrontendEvent, FrontendRequest, Position};
use perry_tray::{
    control::{Page, Service, ToApp, ToWindow},
    permissions::Permissions,
};

use super::{address::Address, model::*, testing::*};

fn requests(out: &mut Vec<Effect>) -> Vec<FrontendRequest> {
    let request = |effect| match effect {
        Effect::Service(request) => request,
        other => panic!("{other:?}"),
    };
    out.drain(..).map(request).collect()
}

#[test]
fn a_new_device_is_set_up_once_the_service_has_created_it() {
    let (mut model, mut out) = (ready(Os::Mac), vec![]);
    let now = Instant::now();
    let address = Address::parse("office-pc, 192.0.2.20").unwrap();
    model.add_device(address.clone(), Position::Left, &mut out);
    assert_eq!(requests(&mut out), [FrontendRequest::Create]);

    // somebody else's
    let other = device("other", Position::Top, true);
    model.event(
        FrontendEvent::Created(8, other.config, other.state),
        now,
        &mut out,
    );
    assert!(out.is_empty());

    let created = FrontendEvent::Created(9, ClientConfig::default(), ClientState::default());
    model.event(created.clone(), now, &mut out);
    assert_eq!(
        requests(&mut out),
        [
            FrontendRequest::UpdateHostname(9, address.hostname.clone()),
            FrontendRequest::UpdateFixIps(9, address.ips.clone()),
            FrontendRequest::UpdatePosition(9, Position::Left),
            FrontendRequest::Activate(9, true),
        ]
    );
    // only once
    model.event(created, now, &mut out);
    assert!(out.is_empty());
}

#[test]
fn a_device_that_could_not_be_added_is_reported() {
    let (mut model, mut out) = (ready(Os::Mac), vec![]);
    model.add_device(Address::parse("pc").unwrap(), Position::Left, &mut out);
    model.disconnected();
    let problem = model.problem().unwrap();
    assert_eq!(problem.fix, Fix::Dismiss);
    model.dismiss();
    assert_eq!(model.problem(), None);
    // and not added to the next service
    model.connected();
    out.clear();
    let created = FrontendEvent::Created(0, ClientConfig::default(), ClientState::default());
    model.event(created, Instant::now(), &mut out);
    assert!(out.is_empty());
}

#[test]
fn only_changes_of_an_address_are_sent() {
    let (model, mut out) = (ready(Os::Mac), vec![]);
    let same = Address::parse("office-pc").unwrap();
    model.change_address(1, &same, &mut out);
    assert!(out.is_empty());
    let more = Address::parse("office-pc, 192.0.2.9").unwrap();
    model.change_address(1, &more, &mut out);
    assert_eq!(
        requests(&mut out),
        [FrontendRequest::UpdateFixIps(1, more.ips.clone())]
    );
    // gone meanwhile
    model.change_address(77, &more, &mut out);
    assert!(out.is_empty());
}

#[test]
fn nothing_is_available_unless_the_service_runs_and_has_answered() {
    let mut model = Model::new(Os::Mac);
    assert_eq!(model.availability(), Availability::Wait("Loading…"));
    model.app(status(Os::Mac));
    assert_eq!(model.availability(), Availability::Wait("Connecting…"));
    model.connected();
    assert!(model.ready().is_none());
    model.event(
        FrontendEvent::Enumerate(vec![]),
        Instant::now(),
        &mut vec![],
    );
    assert!(model.ready().is_some());
    // stopped, but the connection has not noticed yet
    model.app(with_status(Os::Mac, |s| s.service = Service::Stopped));
    assert_eq!(model.availability(), Availability::Stopped);
    assert!(model.ready().is_none());
    // a permission is missing, whether it runs or not
    model.app(with_status(Os::Mac, |s| {
        s.service = Service::NeedsPermission
    }));
    assert!(model.ready().is_some());
    model.disconnected();
    assert_eq!(model.availability(), Availability::NeedsPermission);
}

#[test]
fn an_answered_request_stays_away_until_it_is_made_again() {
    let (mut model, mut out) = (ready(Os::Mac), vec![]);
    let waiting = || with_status(Os::Mac, |s| s.pending = vec![FP_NEW.to_owned()]);
    model.app(waiting());
    assert_eq!(model.pending(), [FP_NEW]);
    model.allow(FP_NEW, " Office PC ", &mut out);
    assert_eq!(
        requests(&mut out),
        [FrontendRequest::AuthorizeKey(
            "Office PC".into(),
            FP_NEW.into()
        )]
    );
    model.app(waiting());
    assert!(model.pending().is_empty());
    // the app has noticed; later the device was removed and asks again
    model.app(status(Os::Mac));
    model.app(waiting());
    assert_eq!(model.pending(), [FP_NEW]);
    // the answer may not have reached the service that is gone now
    model.ignore(FP_NEW, &mut out);
    assert_eq!(out, [Effect::App(ToApp::IgnoreDevice(FP_NEW.to_owned()))]);
    model.disconnected();
    assert_eq!(model.pending(), [FP_NEW]);
    // without a name there is still something to recognize it by
    out.clear();
    model.allow(FP_NEW, " ", &mut out);
    assert!(
        matches!(&requests(&mut out)[..], [FrontendRequest::AuthorizeKey(name, _)] if !name.trim().is_empty())
    );
}

#[test]
fn unsent_settings_are_sent_when_the_window_closes() {
    let (mut model, mut out) = (ready(Os::Mac), vec![]);
    let now = Instant::now();
    model.closing(now, &mut out);
    assert!(out.is_empty());
    let mut settings = model.ready().unwrap().input.get().unwrap().clone();
    settings.pointer_speed = 2.;
    model.edit_input(settings.clone(), now);
    model.closing(now, &mut out);
    assert_eq!(requests(&mut out), [FrontendRequest::SetIncoming(settings)]);
}

#[test]
fn edits_reach_the_service_before_it_is_ended() {
    let now = Instant::now();
    let mut model = ready(Os::Mac);
    let mut settings = model.ready().unwrap().input.get().unwrap().clone();
    let other = vec![Effect::App(ToApp::OpenConfig)];
    assert_eq!(model.in_order(now, other.clone()), other);

    settings.pointer_speed = 2.;
    model.edit_input(settings.clone(), now);
    let stop = Effect::App(ToApp::StopService);
    let ordered = model.in_order(now, vec![other[0].clone(), stop.clone()]);
    let request = Effect::Service(FrontendRequest::SetIncoming(settings));
    assert_eq!(
        ordered,
        [other[0].clone(), request, Effect::Flush, stop.clone()]
    );

    // sent once only, but what was sent before is still waited for
    let ordered = model.in_order(now, vec![stop.clone()]);
    assert_eq!(ordered, [Effect::Flush, stop]);
    for message in [
        ToApp::RestartService,
        ToApp::SetDetailedLogs(true),
        ToApp::Relaunch,
    ] {
        assert!(message.ends_service());
    }
}

#[test]
fn the_most_important_problem_is_shown() {
    let mut model = ready(Os::Mac);
    assert_eq!(model.problem(), None);
    model.event(
        FrontendEvent::Error("refused".into()),
        Instant::now(),
        &mut vec![],
    );
    let fix = |model: &Model| model.problem().unwrap().fix;
    assert_eq!(fix(&model), Fix::Dismiss);
    model.app(with_status(Os::Mac, |s| s.error = Some("e".into())));
    assert_eq!(fix(&model), Fix::ShowLogs);
    let grant = |accessibility, input_monitoring, post_event| {
        with_status(Os::Mac, |s| {
            s.error = Some("e".into());
            s.permissions = Some(Permissions {
                accessibility,
                input_monitoring,
                post_event,
            });
        })
    };
    model.app(grant(true, false, true));
    assert_eq!(fix(&model), Fix::App("Grant…", ToApp::GrantInputMonitoring));
    for message in [grant(false, false, true), grant(true, true, false)] {
        model.app(message);
        assert_eq!(fix(&model), Fix::App("Grant…", ToApp::GrantAccessibility));
    }
}

#[test]
fn connections() {
    let mut d = device("pc", Position::Left, false);
    assert_eq!(d.connection(), Connection::Off);
    d.state.active = true;
    assert_eq!(d.connection(), Connection::AddressNotFound);
    d.state.resolving = true;
    assert_eq!(d.connection(), Connection::LookingUp);
    d.state.ips.insert("192.0.2.1".parse().unwrap());
    assert_eq!(d.connection(), Connection::NotConnected);
    d.state.active_addr = Some("192.0.2.1:4242".parse().unwrap());
    assert_eq!(d.connection(), Connection::Connecting);
    d.state.alive = true;
    assert_eq!(d.connection(), Connection::Connected);
}

#[test]
fn a_new_device_is_suggested_where_there_is_room() {
    let mut model = ready(Os::Mac);
    // the one on the right is on
    assert_eq!(model.free_position(), Position::Left);
    assert_eq!(
        model.device_at(Position::Right, None).map(Device::name),
        Some("office-pc".to_owned())
    );
    assert!(model.device_at(Position::Right, Some(1)).is_none());
    model.event(
        FrontendEvent::Enumerate(vec![]),
        Instant::now(),
        &mut vec![],
    );
    assert_eq!(model.free_position(), Position::Right);
}

#[test]
fn show_brings_the_window_to_the_front() {
    let mut model = Model::new(Os::Mac);
    assert!(!model.app(status(Os::Mac)));
    assert!(model.app(ToWindow::Show(Some(Page::Logs))));
    assert!(model.app(ToWindow::Show(None)));
    assert_eq!(model.page, Page::Logs);
}

#[test]
fn allowed_devices_are_sorted_by_name() {
    let mut model = ready(Os::Mac);
    let keys = [("b", "Zoe"), ("c", "Attic"), ("a", "Attic")];
    let keys: HashMap<_, _> = keys
        .map(|(fp, name)| (fp.to_owned(), name.to_owned()))
        .into();
    let event = FrontendEvent::AuthorizedUpdated(keys);
    model.event(event, Instant::now(), &mut vec![]);
    let allowed = model.ready().unwrap().allowed.as_ref().unwrap();
    let order: Vec<_> = allowed.iter().map(|(_, fp)| fp.as_str()).collect();
    assert_eq!(order, ["a", "c", "b"]);
}

#[test]
fn fingerprints_in_two_lines() {
    assert_eq!(two_lines("aa:bb:cc:dd"), "aa:bb\ncc:dd");
    assert_eq!(two_lines("aa:bb:cc"), "aa:bb\ncc");
    assert_eq!(two_lines("aa"), "aa");
}
