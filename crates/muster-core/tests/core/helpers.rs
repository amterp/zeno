//! Which makers a window may tell other machines have closed.

use crate::support::backend::read_snapshot;
use muster_core::composition::DaemonId;
use muster_core::helpers::closed_makers;
use muster_core::mirror::backend::{Closing, PaneId};
use muster_core::mirror::{BackendEvent, Mirror};
use serde_json::{Value, json};

#[test]
fn a_maker_no_machine_holds_has_closed() {
    assert_eq!(
        closed([("laptop", Some(helper_of("maker"))), ("devenv", Some(holding("other")))]),
        ["laptop: maker"]
    );
}

#[test]
fn a_maker_another_machine_holds_has_not_closed() {
    assert!(
        closed([("laptop", Some(helper_of("maker"))), ("devenv", Some(holding("maker")))])
            .is_empty()
    );
}

#[test]
fn a_maker_in_no_tab_yet_has_not_closed() {
    let opened = mirror(&json!({ "panes": [{ "id": "maker" }] }));
    assert!(
        closed([("laptop", Some(helper_of("maker"))), ("devenv", Some(opened))]).is_empty(),
        "a pane is opened before its tab's tree names it"
    );
}

#[test]
fn a_maker_may_be_on_a_machine_that_cannot_say_all_it_holds() {
    let cases: [(&str, Option<Mirror>); 5] = [
        ("not attached yet", None),
        ("attached, with no snapshot yet", Some(Mirror::new())),
        ("restoring", Some(mirror(&json!({ "restoring": true })))),
        ("stopping", {
            let mut stopping = holding("maker");
            stopping.apply(BackendEvent::Stopping);
            stopping.apply(BackendEvent::PaneClosed(PaneId::new("maker"), None, None));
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
            closed([("laptop", Some(helper_of("maker"))), ("devenv", devenv)]).is_empty(),
            "a machine {state}"
        );
    }
}

/// The price of never taking an unreached machine's maker for closed: a maker that did close, on
/// a machine that answers, waits for one that does not. It ends when that machine answers or is
/// taken out of the config.
#[test]
fn a_machine_off_for_good_holds_back_a_maker_that_closed_on_another() {
    let laptop = || ("laptop", Some(helper_of("maker")));
    let devenv = || ("devenv", Some(holding("other")));
    assert!(closed([laptop(), devenv(), ("off", None)]).is_empty());
    assert_eq!(closed([laptop(), devenv()]), ["laptop: maker"]);
}

#[test]
fn a_machine_already_told_is_not_told_again() {
    let mut told = helper_of("maker");
    let mut helper = told.pane(&PaneId::new("helper")).expect("the helper is held").clone();
    helper.maker_closed = true;
    told.apply(BackendEvent::PaneChanged(helper));
    assert!(closed([("laptop", Some(told))]).is_empty());
}

#[test]
fn each_machine_with_helpers_of_a_closed_maker_is_told_once() {
    let two = mirror(&json!({
        "tabs": [{ "id": "t", "root": { "axis": "columns", "first": "h1", "second": "h2" } }],
        "panes": [{ "id": "h1", "maker": "maker" }, { "id": "h2", "maker": "maker" }]
    }));
    assert_eq!(
        closed([("laptop", Some(two)), ("devenv", Some(helper_of("maker")))]),
        ["devenv: maker", "laptop: maker"]
    );
}

#[test]
fn a_closed_maker_its_machine_remembers_is_told_by_name() {
    let mut snapshot = read_snapshot(&json!({
        "closed": [{ "id": "maker", "callsign": "otter", "closedAtMs": 5, "untilMs": 20 }]
    }));
    snapshot.closed[0].closing = Some(3);
    let mut devenv = Mirror::new();
    devenv.bootstrap(snapshot);
    let (laptop_id, devenv_id) = (DaemonId::new("laptop"), DaemonId::new("devenv"));
    let laptop = helper_of("maker");
    let machines = [(&laptop_id, Some(&laptop)), (&devenv_id, Some(&devenv))];

    let told = closed_makers(machines, 10);
    assert_eq!(told[0].called.as_deref(), Some("otter"));
    assert_eq!(told[0].closing, Some(Closing { number: 3, at_ms: 5 }));

    let told = closed_makers(machines, 30);
    assert_eq!((told[0].called.as_deref(), told[0].closing), (None, None), "no longer remembered");
}

/// Which machines are told of which makers, as `machine: maker`.
fn closed<const N: usize>(machines: [(&str, Option<Mirror>); N]) -> Vec<String> {
    let machines = machines.map(|(id, mirror)| (DaemonId::new(id), mirror));
    closed_makers(machines.iter().map(|(id, mirror)| (id, mirror.as_ref())), 0)
        .into_iter()
        .map(|closed| format!("{}: {}", closed.untold, closed.maker))
        .collect()
}

fn helper_of(maker: &str) -> Mirror {
    mirror(&json!({
        "tabs": [{ "id": "t", "root": "helper" }],
        "panes": [{ "id": "helper", "maker": maker }]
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
