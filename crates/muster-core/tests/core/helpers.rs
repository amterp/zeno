//! Which parents a window may tell other machines have closed.

use crate::support::backend::read_snapshot;
use muster_core::composition::DaemonId;
use muster_core::helpers::closed_parents;
use muster_core::mirror::backend::{Closing, PaneId};
use muster_core::mirror::{BackendEvent, Mirror};
use serde_json::{Value, json};

#[test]
fn a_parent_no_machine_holds_has_closed() {
    assert_eq!(
        closed([("laptop", Some(helper_of("parent"))), ("devenv", Some(holding("other")))]),
        ["laptop: parent"]
    );
}

#[test]
fn a_parent_another_machine_holds_has_not_closed() {
    assert!(
        closed([("laptop", Some(helper_of("parent"))), ("devenv", Some(holding("parent")))])
            .is_empty()
    );
}

#[test]
fn a_parent_in_no_tab_yet_has_not_closed() {
    let opened = mirror(&json!({ "panes": [{ "id": "parent" }] }));
    assert!(
        closed([("laptop", Some(helper_of("parent"))), ("devenv", Some(opened))]).is_empty(),
        "a pane is opened before its tab's tree names it"
    );
}

#[test]
fn a_parent_may_be_on_a_machine_that_cannot_say_all_it_holds() {
    let cases: [(&str, Option<Mirror>); 5] = [
        ("not attached yet", None),
        ("attached, with no snapshot yet", Some(Mirror::new())),
        ("restoring", Some(mirror(&json!({ "restoring": true })))),
        ("stopping", {
            let mut stopping = holding("parent");
            stopping.apply(BackendEvent::Stopping);
            stopping.apply(BackendEvent::PaneClosed(PaneId::new("parent"), None, None));
            Some(stopping)
        }),
        ("out of reach", {
            let mut stale = holding("other");
            stale.mark_stale("quiet");
            Some(stale)
        }),
    ];
    for (state, devenv) in cases {
        assert!(
            closed([("laptop", Some(helper_of("parent"))), ("devenv", devenv)]).is_empty(),
            "a machine {state}"
        );
    }
}

/// The price of never taking an unreached machine's parent for closed: a parent that did close, on
/// a machine that answers, waits for one that does not. It ends when that machine answers or is
/// taken out of the config.
#[test]
fn a_machine_off_for_good_holds_back_a_parent_that_closed_on_another() {
    let laptop = || ("laptop", Some(helper_of("parent")));
    let devenv = || ("devenv", Some(holding("other")));
    assert!(closed([laptop(), devenv(), ("off", None)]).is_empty());
    assert_eq!(closed([laptop(), devenv()]), ["laptop: parent"]);
}

#[test]
fn a_machine_already_told_is_not_told_again() {
    let mut told = helper_of("parent");
    let mut helper = told.pane(&PaneId::new("helper")).expect("the helper is held").clone();
    helper.parent_closed = true;
    told.apply(BackendEvent::PaneChanged(helper));
    assert!(closed([("laptop", Some(told))]).is_empty());
}

#[test]
fn each_machine_with_helpers_of_a_closed_parent_is_told_once() {
    let two = mirror(&json!({
        "tabs": [{ "id": "t", "root": { "axis": "columns", "first": "h1", "second": "h2" } }],
        "panes": [{ "id": "h1", "parent": "parent" }, { "id": "h2", "parent": "parent" }]
    }));
    assert_eq!(
        closed([("laptop", Some(two)), ("devenv", Some(helper_of("parent")))]),
        ["devenv: parent", "laptop: parent"]
    );
}

#[test]
fn a_closed_parent_its_machine_remembers_is_told_by_name() {
    let mut snapshot = read_snapshot(&json!({
        "closed": [{ "id": "parent", "callsign": "otter", "closedAtMs": 5, "untilMs": 20 }]
    }));
    snapshot.closed[0].closing = Some(3);
    let mut devenv = Mirror::new();
    devenv.bootstrap(snapshot);
    let (laptop_id, devenv_id) = (DaemonId::new("laptop"), DaemonId::new("devenv"));
    let laptop = helper_of("parent");
    let machines = [(&laptop_id, Some(&laptop)), (&devenv_id, Some(&devenv))];

    let told = closed_parents(machines, 10);
    assert_eq!(told[0].called.as_deref(), Some("otter"));
    assert_eq!(told[0].closing, Some(Closing { number: 3, at_ms: 5 }));

    let told = closed_parents(machines, 30);
    assert_eq!((told[0].called.as_deref(), told[0].closing), (None, None), "no longer remembered");
}

/// Which machines are told of which parents, as `machine: parent`.
fn closed<const N: usize>(machines: [(&str, Option<Mirror>); N]) -> Vec<String> {
    let machines = machines.map(|(id, mirror)| (DaemonId::new(id), mirror));
    closed_parents(machines.iter().map(|(id, mirror)| (id, mirror.as_ref())), 0)
        .into_iter()
        .map(|closed| format!("{}: {}", closed.untold, closed.parent))
        .collect()
}

fn helper_of(parent: &str) -> Mirror {
    mirror(&json!({
        "tabs": [{ "id": "t", "root": "helper" }],
        "panes": [{ "id": "helper", "parent": parent }]
    }))
}

fn holding(pane: &str) -> Mirror {
    mirror(&json!({ "tabs": [{ "id": "t", "root": pane }], "panes": [{ "id": pane }] }))
}

fn mirror(given: &Value) -> Mirror {
    let mut mirror = Mirror::new();
    mirror.bootstrap(read_snapshot(given));
    mirror
}
