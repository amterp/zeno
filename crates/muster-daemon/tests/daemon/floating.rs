use crate::persistence::{state_file, stop, until_restored, until_saved};
use crate::reopen::reopened;
use crate::support::*;
use proto::pane_request::{self, set_floating::Change};
use proto::{placement, tab_request};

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

    expect(&mut control, set("b", Change::Bounds(bounds(0.1))), proto::Outcome::Done);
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
    assert_eq!(layout(&mut control, "work"), original);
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
    expect(&mut control, set("a", Change::Front(true)), proto::Outcome::Done);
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
    assert!(written(&state_file(&daemon)).contains("\"version\": 5"));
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
    let set_layout = |floating, root, generation, based_on| {
        tab(tab_request::Request::SetTree(tab_request::SetTree {
            tab: "work".to_string(),
            root,
            zoomed: None,
            floating,
            generation,
            based_on,
        }))
    };
    let old = set_layout(None, Some(tree("a")), 1, 0);
    let duplicate = set_layout(original.floating.clone(), Some(tree("a")), 1, 0);
    expect(&mut control, old, proto::Outcome::Refused);
    expect(&mut control, duplicate, proto::Outcome::Refused);
    assert_eq!(layout(&mut control, "work"), original);

    let foreign = Some(tree("~b@devenv"));
    expect(
        &mut control,
        set_layout(original.floating.clone(), foreign.clone(), 1, 0),
        proto::Outcome::Done,
    );
    expect(&mut control, set("a", Change::Minimized(true)), proto::Outcome::Refused);
    assert_eq!(layout(&mut control, "work").root, foreign);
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
