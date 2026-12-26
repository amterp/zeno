//! A helper handed to another pane (`PaneRequest.Adopt`): it becomes that pane's helper, joins
//! its other helpers when it was among its old parent's, and closes with its new parent.

use crate::persistence::{record, stop, until_restored};
use crate::reopen::{close, pass_until_idle_helpers_close, reopened};
use crate::support::*;
use proto::pane_request;

fn adopt_request(helper: &str, parent: &str, tab: &str) -> proto::request::Service {
    pane(pane_request::Request::Adopt(pane_request::Adopt {
        pane: helper.to_string(),
        parent: parent.to_string(),
        tab: tab.to_string(),
        label: Some(proto::Label { text: Some(format!("{parent}'s helpers")), generation: 1 }),
    }))
}

#[track_caller]
fn adopt(control: &mut Control, pane: &str, parent: &str, tab: &str) {
    expect(control, adopt_request(pane, parent, tab), proto::Outcome::Done);
}

fn quiet_helper(control: &mut Control, pane: &str, parent: &str, tab: &str) {
    let placement = among_helpers(tab, &format!("{parent}'s helpers"));
    make(control, pane_request::Create { quiet: true, ..helper(pane, parent, placement) });
}

/// The tab holding `pane`.
fn holding<'a>(snapshot: &'a proto::Snapshot, pane: &str) -> &'a proto::Tab {
    let holds =
        |tab: &&proto::Tab| tab.root.as_ref().is_some_and(|root| shape(root).contains(pane));
    snapshot.tabs.iter().find(holds).unwrap_or_else(|| panic!("no tab holds {pane}"))
}

fn tab_names(snapshot: &proto::Snapshot) -> Vec<&str> {
    snapshot.tabs.iter().map(|tab| tab.tab.as_str()).collect()
}

/// Two parents, each in a tab of its own, and a quiet helper of the first in its hidden tab `t3`.
fn two_parents_and_a_helper(control: &mut Control) {
    make(control, create("m1", in_new_tab("t1")));
    make(control, create("m2", in_new_tab("t2")));
    quiet_helper(control, "h1", "m1", "t3");
}

#[test]
fn a_fork_reporting_its_originals_session_name_keeps_the_originals_helpers_with_it() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    two_parents_and_a_helper(&mut control);
    for (id, session) in [("m1", "original"), ("m2", "fork")] {
        daemon.run_agent(id);
        let report = pane_request::Report {
            pane: id.into(),
            harness: "claude".into(),
            session: Some(session.into()),
            session_name: Some("Shared title".into()),
            ..Default::default()
        };
        expect(&mut control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);
    }

    close(&mut control, "m2");
    let held = snapshot(&mut control);
    let helper = record(&held, "h1");
    assert_eq!(helper.parent.as_deref(), Some("m1"));
    assert!(!helper.parent_closed);
}

/// A hidden helper handed to another pane moves into a hidden tab made for that pane's helpers,
/// and the tab it shared with no one closes. The new parent is written down, so a restart keeps
/// it.
#[test]
fn a_hidden_helper_moves_among_its_new_parents_helpers_and_keeps_it_through_a_restart() {
    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    two_parents_and_a_helper(&mut control);

    adopt(&mut control, "h1", "m2", "t4");
    let after = snapshot(&mut control);
    let h1 = record(&after, "h1");
    assert_eq!(h1.parent.as_deref(), Some("m2"));
    assert!(h1.quiet && !h1.parent_closed, "{h1:?}");
    let tab = holding(&after, "h1");
    assert_eq!(tab.tab, "t4");
    assert!(tab.hidden, "{tab:?}");
    assert_eq!(tab.label.as_ref().and_then(|label| label.text.as_deref()), Some("m2's helpers"));
    assert_eq!(tab_names(&after), ["t1", "t2", "t4"], "t3 closed once empty");

    stop(&mut daemon, &mut control);
    daemon.restart();
    control = daemon.connect();
    let restored = until_restored(&mut control, 3);
    assert_eq!(record(&restored, "h1").parent.as_deref(), Some("m2"));
    assert_eq!(holding(&restored, "h1").tab, "t4");
}

/// Handed to a pane that has helpers already, a helper joins their tab, after them.
#[test]
fn an_adopted_helper_joins_its_new_parents_other_helpers() {
    let daemon = daemon();
    let mut control = daemon.connect();
    two_parents_and_a_helper(&mut control);
    quiet_helper(&mut control, "h2", "m2", "t4");

    adopt(&mut control, "h1", "m2", "t5");
    let after = snapshot(&mut control);
    let tab = holding(&after, "h1");
    assert_eq!(tab.tab, "t4");
    assert_eq!(shape(tab.root.as_ref().expect("a tiled tab")), "[h2|h1 0.50]");
    assert_eq!(tab_names(&after), ["t1", "t2", "t4"]);
}

/// A helper somebody put beside a pane of theirs stays there when its parent changes.
#[test]
fn a_helper_in_a_tab_somebody_arranged_stays_where_it_is() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("m1", in_new_tab("t1")));
    make(&mut control, create("m2", in_new_tab("t2")));
    make(&mut control, helper("h1", "m1", beside("m1", proto::Side::Right)));

    adopt(&mut control, "h1", "m2", "t3");
    let after = snapshot(&mut control);
    assert_eq!(record(&after, "h1").parent.as_deref(), Some("m2"));
    assert_eq!(holding(&after, "h1").tab, "t1");
    assert_eq!(tab_names(&after), ["t1", "t2"]);
}

/// A hidden tab spanning machines is somebody's arrangement, whatever this daemon's part of it
/// holds: a helper alone in its part stays there when its parent changes.
#[test]
fn a_helper_in_a_hidden_tab_spanning_machines_stays_where_it_is() {
    let daemon = daemon();
    let mut control = daemon.connect();
    two_parents_and_a_helper(&mut control);
    let spanning = "[h1|~r1@devenv 0.50]";
    expect(&mut control, set_tree_request("t3", spanning, 2, 0), proto::Outcome::Done);

    adopt(&mut control, "h1", "m2", "t4");
    let after = snapshot(&mut control);
    assert_eq!(record(&after, "h1").parent.as_deref(), Some("m2"));
    let tab = holding(&after, "h1");
    assert_eq!(tab.tab, "t3");
    assert_eq!(shape(tab.root.as_ref().expect("a tiled tab")), spanning);
    assert_eq!(tab_names(&after), ["t1", "t2", "t3"]);
}

/// A helper whose parent closed, handed to an open pane, is that pane's quiet helper again: it
/// does not close for being idle, its new parent's close orphans it, and its old parent's
/// reopening does not take it back.
#[test]
fn an_orphan_handed_to_an_open_pane_is_its_quiet_helper_and_closes_only_with_it() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    two_parents_and_a_helper(&mut control);
    close(&mut control, "m1");
    let orphaned = snapshot(&mut control);
    let h1 = record(&orphaned, "h1");
    assert!(h1.parent_closed && !h1.quiet && h1.orphan.is_some(), "{h1:?}");

    adopt(&mut control, "h1", "m2", "t4");
    let h1 = record(&snapshot(&mut control), "h1").clone();
    assert_eq!(h1.parent.as_deref(), Some("m2"));
    assert!(!h1.parent_closed && h1.quiet && h1.orphan.is_none(), "{h1:?}");
    pass_until_idle_helpers_close(&daemon, &mut control);
    assert!(snapshot(&mut control).panes.iter().any(|pane| pane.pane == "h1"), "h1 stays open");
    reopened(&mut control, "m1", "t9");
    assert_eq!(record(&snapshot(&mut control), "h1").parent.as_deref(), Some("m2"));

    close(&mut control, "m2");
    let h1 = record(&snapshot(&mut control), "h1").clone();
    assert!(h1.parent_closed, "closing its new parent orphans it: {h1:?}");
}

/// A pane is adopted only as a helper, and only by a pane that is not itself, nor one of its own
/// helpers, nor closed. Naming its parent again changes nothing.
#[test]
fn adopting_is_refused_for_a_pane_that_is_no_helper_and_a_parent_that_cannot_take_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    two_parents_and_a_helper(&mut control);
    quiet_helper(&mut control, "h2", "h1", "t4");
    make(&mut control, create("m3", in_new_tab("t5")));
    close(&mut control, "m3");

    let refused = |control: &mut Control, pane: &str, parent: &str| {
        expect(control, adopt_request(pane, parent, "t9"), proto::Outcome::Refused).answer.reason
    };
    assert!(refused(&mut control, "m2", "m1").contains("no helper"));
    assert!(refused(&mut control, "h1", "h1").contains("its own helper"));
    assert!(refused(&mut control, "h1", "h2").contains("is a helper of"));
    assert!(refused(&mut control, "h1", "m3").contains("has closed"));
    expect(&mut control, adopt_request("p9", "m2", "t9"), proto::Outcome::NotThere);
    expect(&mut control, adopt_request("h1", "m1", "t9"), proto::Outcome::AlreadySo);
    let after = snapshot(&mut control);
    assert_eq!(record(&after, "h1").parent.as_deref(), Some("m1"));
    assert_eq!(holding(&after, "h1").tab, "t3");
}
