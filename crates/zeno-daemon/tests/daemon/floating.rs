use crate::persistence::{state_file, stop, until_restored, until_saved};
use crate::reopen::reopened;
use crate::support::*;
use proto::pane_request::{self, set_floating::Change};
use proto::{placement, tab_request};
use zeno_daemon_proto::connection;

fn bounds(x_fraction: f32) -> proto::FloatingBounds {
    proto::FloatingBounds { x_fraction, y_fraction: 0.2, width_fraction: 0.6, height_fraction: 0.6 }
}

fn set(name: &str, change: Change) -> proto::request::Service {
    pane(pane_request::Request::SetFloating(pane_request::SetFloating {
        pane: name.to_string(),
        tab: Some("work".to_string()),
        change: Some(change),
    }))
}

fn layout(control: &mut Control, name: &str) -> proto::Tab {
    snapshot(control).tabs.into_iter().find(|tab| tab.tab == name).expect("the tab is present")
}

#[test]
fn resizing_a_float_changes_its_bounds_without_touching_the_split_tree() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, create("b", beside("a", proto::Side::Down)));
    let bounds = proto::FloatingBounds {
        x_fraction: 0.25,
        y_fraction: 0.125,
        width_fraction: 0.5,
        height_fraction: 0.5,
    };
    expect(&mut control, set("b", Change::Float(bounds)), proto::Outcome::Done);
    let before = layout(&mut control, "work");
    let resize = |side, fraction| {
        pane(pane_request::Request::Resize(pane_request::Resize {
            pane: "b".into(),
            direction: side,
            fraction: Some(fraction),
        }))
    };
    for (side, fraction, outcome, width_fraction, height_fraction) in [
        (proto::Side::Right, 0.125, proto::Outcome::Done, 0.625, 0.5),
        (proto::Side::Down, 0.125, proto::Outcome::Done, 0.625, 0.625),
        (proto::Side::Left, 0.125, proto::Outcome::Done, 0.5, 0.625),
        (proto::Side::Up, 0.5, proto::Outcome::Done, 0.5, 0.125),
        (proto::Side::Up, 0.5, proto::Outcome::Done, 0.5, 0.1),
        (proto::Side::Up, 0.5, proto::Outcome::AlreadySo, 0.5, 0.1),
        (proto::Side::Right, 0.5, proto::Outcome::Done, 0.75, 0.1),
        (proto::Side::Right, 0.5, proto::Outcome::AlreadySo, 0.75, 0.1),
    ] {
        expect(&mut control, resize(side.into(), fraction), outcome);
        let after = layout(&mut control, "work");
        assert_eq!(after.root, before.root);
        assert_eq!(after.layout_generation, before.layout_generation);
        let floated = &after.floating.unwrap().panes[0];
        assert_eq!(
            floated.bounds,
            Some(proto::FloatingBounds { width_fraction, height_fraction, ..bounds })
        );
        assert_eq!(floated.tiled, before.floating.as_ref().unwrap().panes[0].tiled);
    }
    assert_eq!(layout(&mut control, "work").local_float_revision, before.local_float_revision + 6);
}

#[test]
fn floating_from_a_split_and_returning_keeps_its_neighbours_and_ratio() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, create("b", beside("a", proto::Side::Down)));
    make(&mut control, create("c", beside("a", proto::Side::Right)));
    let original = layout(&mut control, "work");

    expect(&mut control, set("b", Change::Float(bounds(0.2))), proto::Outcome::Done);
    let floated = layout(&mut control, "work");
    let floating = floated.floating.as_ref().unwrap();
    assert_eq!(floating.panes[0].bounds, Some(bounds(0.2)));
    assert_eq!(floating.panes[0].tiled.as_ref().unwrap().leaves, ["a", "c"]);
    let split = create_request(create("cannot-split", beside("b", proto::Side::Down)));
    expect(&mut control, split, proto::Outcome::Refused);

    expect(
        &mut control,
        pane(pane_request::Request::Move(pane_request::Move {
            pane: "b".to_string(),
            placement: Some(proto::Placement {
                r#where: Some(placement::Where::Beside(placement::Beside {
                    pane: "a".to_string(),
                    floating: Some(bounds(0.1)),
                    ..Default::default()
                })),
            }),
        })),
        proto::Outcome::Done,
    );
    expect(&mut control, set("b", Change::Minimized(true)), proto::Outcome::Done);
    expect(&mut control, set("b", Change::Minimized(true)), proto::Outcome::AlreadySo);
    expect(&mut control, set("b", Change::Bounds(bounds(f32::NAN))), proto::Outcome::Refused);
    let minimized = layout(&mut control, "work");
    assert_eq!(minimized.root, floated.root);
    assert_eq!(minimized.layout_generation, original.layout_generation);
    let floating = minimized.floating.unwrap();
    assert_eq!(floating.panes[0].bounds, Some(bounds(0.1)));
    assert!(floating.panes[0].minimized);

    expect(
        &mut control,
        set("b", Change::Tile(pane_request::set_floating::Tile {})),
        proto::Outcome::Done,
    );
    let tiled = layout(&mut control, "work");
    assert_eq!(tiled.root, original.root);
    assert_eq!(tiled.layout_generation, original.layout_generation);
    assert!(tiled.floating.as_ref().is_none_or(|floats| floats.panes.is_empty()));
    assert!(tiled.local_float_revision > original.local_float_revision);
    expect(&mut control, close_request("b"), proto::Outcome::Done);
    reopened(&mut control, "b", "reopened");
    assert_eq!(layout(&mut control, "work"), tiled);
}

#[test]
fn a_float_only_tab_survives_restart_handoff_and_close_then_reopen() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let alone = proto::Placement {
        r#where: Some(placement::Where::NewTab(placement::NewTab {
            tab: "work".to_string(),
            floating: Some(bounds(0.1)),
            ..Default::default()
        })),
    };
    make(&mut control, create("a", alone));
    let overlay = proto::Placement {
        r#where: Some(placement::Where::Beside(placement::Beside {
            pane: "a".to_string(),
            floating: Some(bounds(0.2)),
            ..Default::default()
        })),
    };
    make(&mut control, create("b", overlay));
    let front = Change::StackPosition(proto::StackPosition::Front.into());
    let back = Change::StackPosition(proto::StackPosition::Back.into());
    expect(&mut control, set("a", front), proto::Outcome::Done);
    expect(&mut control, set("a", back), proto::Outcome::Done);
    let lowered = layout(&mut control, "work").floating.unwrap();
    assert_eq!(lowered.panes[0].bounds, Some(bounds(0.1)));
    assert_eq!(lowered.panes[1].bounds, Some(bounds(0.2)));
    expect(&mut control, set("a", front), proto::Outcome::Done);
    expect(&mut control, set("a", Change::Minimized(true)), proto::Outcome::Done);
    let original = layout(&mut control, "work");
    let floating = original.floating.as_ref().unwrap();
    assert!(original.root.is_none());
    assert_eq!(floating.panes[0].bounds, Some(bounds(0.2)));
    assert_eq!(floating.panes[1].bounds, Some(bounds(0.1)));
    assert!(floating.panes[1].minimized);

    until_saved(&daemon, "\"version\": 5");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    assert_eq!(layout(&mut control, "work"), original);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    assert_eq!(layout(&mut control, "work"), original);

    expect(&mut control, close_request("a"), proto::Outcome::Done);
    reopened(&mut control, "a", "reopened");
    assert_eq!(layout(&mut control, "work"), original);

    expect(&mut control, close_request("a"), proto::Outcome::Done);
    expect(&mut control, close_request("b"), proto::Outcome::Done);
    assert!(snapshot(&mut control).tabs.is_empty());
    stop(&mut daemon, &mut control);
    let saved: serde_json::Value = serde_json::from_str(&written(&state_file(&daemon))).unwrap();
    assert_eq!(saved["version"], 5);
    assert!(saved["tabs"].as_array().unwrap().is_empty());
    assert_eq!(saved["closed_panes"].as_array().unwrap().len(), 2);
    daemon.restart();
    let mut control = daemon.connect();
    let back = reopened(&mut control, "a", "reopened");
    let reopened = layout(&mut control, &back.tab);
    assert!(reopened.root.is_none());
    assert_eq!(reopened.floating.unwrap().panes, floating.panes[1..]);
}

#[test]
fn a_spanning_write_cannot_drop_a_float_or_count_it_twice() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    expect(&mut control, set("a", Change::Float(bounds(0.2))), proto::Outcome::Done);
    let original = layout(&mut control, "work");
    let set_layout = |floating, root, generation, based_on, based_on_local_float_revision| {
        tab(tab_request::Request::SetTree(tab_request::SetTree {
            tab: "work".to_string(),
            root,
            zoomed: None,
            zoomed_panes: Vec::new(),
            floating,
            generation,
            based_on,
            based_on_local_float_revision,
        }))
    };
    let old = set_layout(None, Some(tree("a")), 1, 0, 0);
    let duplicate =
        set_layout(original.floating.clone(), Some(tree("a")), 1, 0, original.local_float_revision);
    let stale = set_layout(
        Some(proto::FloatingPanes::default()),
        Some(tree("[a|~b@devenv 0.50]")),
        1,
        0,
        0,
    );
    expect(&mut control, old, proto::Outcome::Refused);
    expect(&mut control, duplicate, proto::Outcome::Refused);
    expect(&mut control, stale, proto::Outcome::Refused);
    assert_eq!(layout(&mut control, "work"), original);

    let foreign = Some(tree("~b@devenv"));
    expect(
        &mut control,
        set_layout(original.floating.clone(), foreign.clone(), 1, 0, original.local_float_revision),
        proto::Outcome::Done,
    );
    expect(&mut control, set("a", Change::Minimized(true)), proto::Outcome::Refused);
    assert_eq!(layout(&mut control, "work").root, foreign);
}

#[test]
fn a_client_without_floating_support_cannot_close_a_tab_that_holds_floats() {
    use std::os::unix::net::UnixStream;
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, create("b", beside("a", proto::Side::Down)));
    let mut old = UnixStream::connect(daemon.socket_path()).unwrap();
    let hello = proto::Hello {
        protocol: Some(proto::Version { major: 1, minor: 19 }),
        kind: proto::ConnectionKind::Control.into(),
        client: "previous release".to_string(),
    };
    connection::send(&mut old, &hello).unwrap();
    let answer = connection::receive::<proto::HelloAnswer>(&mut old).unwrap().unwrap();
    assert!(matches!(answer.answer, Some(proto::hello_answer::Answer::Welcome(_))));
    expect(&mut control, set("b", Change::Float(bounds(0.2))), proto::Outcome::Done);
    let close = tab(tab_request::Request::Close(tab_request::Close { tab: "work".to_string() }));
    for service in [close, subscribe_request()] {
        connection::send(&mut old, &proto::Request { id: 1, service: Some(service) }).unwrap();
        let reply = connection::receive::<proto::ControlMessage>(&mut old).unwrap().unwrap();
        let Some(proto::control_message::Message::Answer(answer)) = reply.message else {
            panic!("expected an answer, got {reply:?}");
        };
        assert_eq!(answer.outcome(), proto::Outcome::Refused);
        assert!(answer.reason.contains("cannot see"));
    }
    assert_eq!(snapshot(&mut control).panes.len(), 2);
}

#[test]
fn a_hidden_float_keeps_its_bounds_if_its_old_tab_has_closed() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, create("b", beside("a", proto::Side::Right)));
    expect(&mut control, set("b", Change::Float(bounds(0.2))), proto::Outcome::Done);
    let hidden =
        placement::NewTab { tab: "parked".to_string(), hidden: true, ..Default::default() };
    let moved = pane_request::Move {
        pane: "b".to_string(),
        placement: Some(proto::Placement { r#where: Some(placement::Where::NewTab(hidden)) }),
    };
    expect(&mut control, pane(pane_request::Request::Move(moved)), proto::Outcome::Done);
    expect(&mut control, close_request("a"), proto::Outcome::Done);
    assert!(layout(&mut control, "parked").hidden);

    until_saved(&daemon, "\"version\": 5");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    let show = tab_request::SetHidden { tab: "parked".to_string(), hidden: false, label: None };
    expect(&mut control, tab(tab_request::Request::SetHidden(show)), proto::Outcome::Done);
    let shown = layout(&mut control, "parked");
    assert!(!shown.hidden);
    assert!(shown.root.is_none());
    assert_eq!(shown.floating.unwrap().panes[0].bounds, Some(bounds(0.2)));
}

#[test]
fn reopening_a_hidden_float_preserves_its_return_to_the_original_tab() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, create("b", beside("a", proto::Side::Right)));
    expect(&mut control, set("b", Change::Float(bounds(0.2))), proto::Outcome::Done);
    expect(&mut control, set("b", Change::Minimized(true)), proto::Outcome::Done);
    let parked =
        placement::NewTab { tab: "parked".to_string(), hidden: true, ..Default::default() };
    expect(
        &mut control,
        pane(pane_request::Request::Move(pane_request::Move {
            pane: "b".to_string(),
            placement: Some(proto::Placement { r#where: Some(placement::Where::NewTab(parked)) }),
        })),
        proto::Outcome::Done,
    );
    expect(&mut control, close_request("b"), proto::Outcome::Done);
    let back = reopened(&mut control, "b", "return");
    assert!(layout(&mut control, &back.tab).hidden);
    expect(
        &mut control,
        tab(tab_request::Request::SetHidden(tab_request::SetHidden {
            tab: back.tab,
            hidden: false,
            label: None,
        })),
        proto::Outcome::Done,
    );
    let shown = layout(&mut control, "work");
    assert_eq!(shown.root, Some(tree("a")));
    let floating = shown.floating.unwrap();
    assert_eq!(floating.panes[0].bounds, Some(bounds(0.2)));
    assert!(!floating.panes[0].minimized);
}
