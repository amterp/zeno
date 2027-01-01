//! A pane closed by mistake, brought back: under its id, callsign and name, in its directory and
//! its place, running its agent's session again (`PaneRequest.Reopen`).

use crate::context_changes::run_report_hook;
use crate::detection::claude_code_hook;
use crate::persistence::{record, stop, until_restored};
use crate::resume::reported;
use crate::support::*;
use proto::{pane_request, session_request, tab_request};
use std::time::Duration;

/// How long a pane with no agent may still be getting one, before its shell is at rest.
const AGENT_TO_COME: Duration = Duration::from_secs(30);

/// How long a helper whose parent closed is at rest before it closes (`helpers.settle`).
const HELPER_SETTLES: Duration = Duration::from_secs(10);

pub(crate) fn reopen_request(pane: &str, tab: &str) -> proto::request::Service {
    pane_request_of(pane_request::Request::Reopen(pane_request::Reopen {
        pane: pane.to_string(),
        tab: tab.to_string(),
    }))
}

fn pane_request_of(request: pane_request::Request) -> proto::request::Service {
    pane(request)
}

/// Reopens `pane` and insists it came back, saying how.
#[track_caller]
pub(crate) fn reopened(control: &mut Control, pane: &str, tab: &str) -> proto::Reopened {
    match expect(control, reopen_request(pane, tab), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Reopened(reopened)) => reopened,
        other => panic!("a reopen answered with {other:?}"),
    }
}

fn rename(control: &mut Control, pane: &str, label: &str) {
    let rename = pane_request::Rename { pane: pane.to_string(), name: Some(label.to_string()) };
    expect(control, pane_request_of(pane_request::Request::Rename(rename)), proto::Outcome::Done);
}

pub(crate) fn close(control: &mut Control, pane: &str) {
    expect(control, close_request(pane), proto::Outcome::Done);
}

pub(crate) fn set_reopen_closed(control: &mut Control, minutes: u32) {
    let set = proto::SetReopenClosed { minutes };
    let request = session(session_request::Request::SetReopenClosed(set));
    expect(control, request, proto::Outcome::Done);
}

fn callsign(snapshot: &proto::Snapshot, pane: &str) -> String {
    record(snapshot, pane).callsign.clone().expect("every pane has a callsign")
}

#[test]
fn a_closed_pane_comes_back_under_its_id_callsign_and_name_where_it_was() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let directory = daemon.root().join("work");
    std::fs::create_dir_all(&directory).unwrap();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(
        &mut control,
        pane_request::Create {
            directory: Some(directory.display().to_string()),
            ..create("p2", beside("p1", proto::Side::Down))
        },
    );
    make(&mut control, create("p3", beside("p1", proto::Side::Right)));
    rename(&mut control, "p2", "builder");
    let shape = tab_shape(&mut control, "t1");
    let otter = callsign(&snapshot(&mut control), "p2");

    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    let closing = expect(&mut control, close_request("p2"), proto::Outcome::Done);
    let events = events_until_from(&mut control, closing.events, "p2 to close", |events| {
        events.iter().any(|event| named(event) == "pane_closed:p2")
    });
    let remembered = events.iter().find_map(|event| match &event.event {
        Some(proto::event::Event::PaneClosed(closed)) if closed.pane == "p2" => {
            closed.remembered.clone()
        }
        _ => None,
    });
    let remembered = remembered.expect("the close says the pane is remembered");
    assert_eq!(remembered.callsign, otter);
    assert_eq!(remembered.name.as_deref(), Some("builder"));
    assert!(remembered.until_ms > remembered.closed_at_ms);
    let listed = snapshot(&mut control).closed;
    assert_eq!(listed.iter().map(|closed| closed.pane.as_str()).collect::<Vec<_>>(), ["p2"]);

    let back = reopened(&mut control, &otter, "t9");

    assert_eq!(back.pane, "p2", "found by its callsign");
    assert_eq!(back.callsign, otter);
    assert_eq!((back.tab.as_str(), back.made_tab, back.resumed), ("t1", false, false));
    assert_eq!(tab_shape(&mut control, "t1"), shape, "back where it was");
    let snapshot = snapshot(&mut control);
    let p2 = record(&snapshot, "p2");
    assert_eq!(p2.name.as_deref(), Some("builder"));
    assert_eq!(canonical(std::path::Path::new(&p2.directory)), canonical(&directory));
    assert!(snapshot.closed.is_empty(), "a reopened pane is no longer remembered");
    let again = expect(&mut control, reopen_request("p2", "t9"), proto::Outcome::NotThere);
    assert!(again.answer.reason.contains("reopened already"), "{}", again.answer.reason);
}

#[test]
fn a_pane_alone_in_its_tab_comes_back_in_a_new_tab_named_as_its_old_one() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let label = proto::Label { text: Some("work".to_string()), generation: 2 };
    let rename = tab_request::Rename { tab: "t1".to_string(), label: Some(label) };
    expect(&mut control, tab(tab_request::Request::Rename(rename)), proto::Outcome::Done);
    expect(&mut control, tab_color("t1", Some("green"), 1), proto::Outcome::Done);
    expect(&mut control, pane_color("p1", Some("cyan")), proto::Outcome::Done);
    close(&mut control, "p1");

    let back = reopened(&mut control, "p1", "t2");

    assert_eq!((back.tab.as_str(), back.made_tab), ("t2", true));
    let snapshot = snapshot(&mut control);
    let t2 = snapshot.tabs.iter().find(|tab| tab.tab == "t2").expect("the new tab");
    assert_eq!(t2.label.as_ref().and_then(|label| label.text.as_deref()), Some("work"));
    assert_eq!(t2.color.as_ref().and_then(|color| color.value.as_deref()), Some("green"));
    assert_eq!(record(&snapshot, "p1").color.as_deref(), Some("cyan"));
}

/// A tab of `[p1|[p2/p3]]`, called "work", closed whole.
fn closed_tab(control: &mut Control) {
    make(control, create("p1", in_new_tab("t1")));
    make(control, create("p2", beside("p1", proto::Side::Right)));
    make(control, create("p3", beside("p2", proto::Side::Down)));
    let label = proto::Label { text: Some("work".to_string()), generation: 2 };
    let rename = tab_request::Rename { tab: "t1".to_string(), label: Some(label) };
    expect(control, tab(tab_request::Request::Rename(rename)), proto::Outcome::Done);
    assert_eq!(tab_shape(control, "t1"), "[p1|[p2/p3 0.50] 0.50]");
    let close = tab_request::Close { tab: "t1".to_string() };
    expect(control, tab(tab_request::Request::Close(close)), proto::Outcome::Done);
    assert_eq!(snapshot(control).closed.len(), 3);
}

/// The first pane back brings a closed tab with it, and the others go back into that one beside
/// the panes they were beside, whichever comes first.
#[test]
fn the_panes_of_a_closed_tab_come_back_together() {
    for order in [["p1", "p2", "p3"], ["p3", "p2", "p1"], ["p2", "p1", "p3"]] {
        let daemon = daemon();
        let mut control = daemon.connect();
        closed_tab(&mut control);

        let went = order.map(|pane| {
            let back = reopened(&mut control, pane, &format!("t-{pane}"));
            (back.tab, back.made_tab)
        });

        let first = format!("t-{}", order[0]);
        let expected = [(first.clone(), true), (first.clone(), false), (first.clone(), false)];
        assert_eq!(went, expected, "reopened in the order {order:?}");
        assert_eq!(
            tab_shape(&mut control, &first),
            "[p1|[p2/p3 0.50] 0.50]",
            "reopened in the order {order:?}"
        );
        let snapshot = snapshot(&mut control);
        assert_eq!(snapshot.tabs.len(), 1, "{:?}", snapshot.tabs);
        assert_eq!(
            snapshot.tabs[0].label.as_ref().and_then(|label| label.text.as_deref()),
            Some("work")
        );
    }
}

#[test]
fn the_panes_of_a_closed_tab_come_back_together_across_a_restart() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    closed_tab(&mut control);
    assert!(reopened(&mut control, "p3", "t2").made_tab);
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);

    assert_eq!(reopened(&mut control, "p2", "t3").tab, "t2");
    assert_eq!(reopened(&mut control, "p1", "t4").tab, "t2");

    assert_eq!(tab_shape(&mut control, "t2"), "[p1|[p2/p3 0.50] 0.50]");
}

/// Each was asked for while the other was still starting, so neither found the other's tab.
#[test]
fn two_panes_of_a_closed_tab_reopened_at_once_share_a_tab() {
    let daemon = daemon();
    let mut control = daemon.connect();
    closed_tab(&mut control);
    let mut other = daemon.connect();

    let (one, two) = std::thread::scope(|scope| {
        let one = scope.spawn(|| reopened(&mut control, "p2", "t2"));
        let two = scope.spawn(|| reopened(&mut other, "p3", "t3"));
        (one.join().unwrap(), two.join().unwrap())
    });

    assert_eq!(one.tab, two.tab, "each came back in a tab of its own");
    assert_eq!(tab_shape(&mut control, &one.tab), "[p2/p3 0.50]");
}

#[test]
fn an_agent_comes_back_in_its_session_with_its_flags() {
    let (daemon, mut control) = reported("--model opus --effort high 'the first prompt'", "s-1");
    close(&mut control, "p1");

    let back = reopened(&mut control, "p1", "t2");

    assert!(back.resumed);
    let command = until_some("p1 to come back running its agent", || {
        record(&snapshot(&mut control), "p1").command.clone()
    });
    assert!(
        command.ends_with("claude --model opus --effort high --resume s-1"),
        "resumed as {command:?}"
    );
    assert_eq!(record(&snapshot(&mut control), "p1").session.as_deref(), Some("s-1"));
    daemon.until_agent("p1", proto::AgentState::Idle);
}

#[test]
fn claude_codes_stop_recovers_the_session_when_session_start_was_missed() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent_with_arguments("p1", "--model opus");
    assert_eq!(record(&snapshot(&mut control), "p1").session, None);

    let hooks = include_str!("../../../../corpus/claude-code-2.1.318/background-hooks.jsonl");
    let recorded_hook = |event: &str| {
        hooks
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|hook| hook["hook_event_name"] == event)
            .unwrap()
    };
    let stop = recorded_hook("Stop");
    let session = stop["session_id"].as_str().unwrap();
    run_report_hook(&claude_code_hook("Stop").1, &stop, &daemon);

    let mut subagent_stop = recorded_hook("SubagentStop");
    subagent_stop["session_id"] = "subagent-session".into();
    run_report_hook(&claude_code_hook("SubagentStop").1, &subagent_stop, &daemon);
    close(&mut control, "p1");

    let back = reopened(&mut control, "p1", "t2");
    assert!(back.resumed, "Stop should make the session resumable");
    let command = until_some("p1 to come back running its agent", || {
        record(&snapshot(&mut control), "p1").command.clone()
    });
    assert!(
        command.ends_with(&format!("claude --model opus --resume {session}")),
        "resumed as {command:?}"
    );
}

/// What ran in the pane is gone before it starts again, even a program that ignores the hang-up
/// a close sends: a resumed session must not start beside the agent still writing to it.
#[test]
fn a_pane_starts_again_only_once_what_ran_in_it_has_ended() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let pid = daemon.root().join("pid");
    make(
        &mut control,
        pane_request::Create {
            command: Some(format!(
                "sh -c 'trap \"\" HUP; echo $$ > {}; exec sleep 60'",
                pid.display()
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    let pid = written(&pid);
    close(&mut control, "p1");

    reopened(&mut control, "p1", "t2");

    assert_eq!(process_state(&pid), "", "the program that ignored its hang-up is gone");
}

#[test]
fn a_reopened_pane_has_the_scrollback_it_closed_with() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut input = zeno_harness::Input::connect(daemon.socket_path());
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    input.send(
        "p2",
        proto::input_event::Input::Send(proto::input_event::Send {
            text: "echo printed-''before".to_string(),
            enter: true,
            ..Default::default()
        }),
    );
    until_text(&mut control, "p2", "printed-before\n");
    close(&mut control, "p2");

    reopened(&mut control, "p2", "t9");
    let text = read_text(&mut control, "p2", 0, 0).text;
    assert!(text.contains("printed-before\n"), "{text:?}");
}

#[test]
fn a_closed_pane_is_remembered_across_a_restart() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    let otter = callsign(&snapshot(&mut control), "p2");
    close(&mut control, "p2");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    let restored = until_restored(&mut control, 1);
    assert_eq!(restored.closed.len(), 1);

    let back = reopened(&mut control, "p2", "t9");

    assert_eq!((back.callsign, back.tab.as_str()), (otter, "t1"));
    assert_eq!(tab_shape(&mut control, "t1"), "[p1|p2 0.50]");
}

#[test]
fn nothing_is_remembered_with_the_setting_at_zero_nor_a_pane_whose_program_ended() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(
        &mut control,
        pane_request::Create {
            command: Some("exit".to_string()),
            ..create("p2", in_new_tab("t2"))
        },
    );
    until_some("p2 to end on its own", || {
        snapshot(&mut control).panes.iter().all(|pane| pane.pane != "p2").then_some(())
    });
    set_reopen_closed(&mut control, 0);
    close(&mut control, "p1");

    assert!(snapshot(&mut control).closed.is_empty());
    expect(&mut control, reopen_request("p1", "t3"), proto::Outcome::NotThere);
    expect(&mut control, reopen_request("p2", "t3"), proto::Outcome::NotThere);
}

/// A closed parent and its helper end up joined again whichever is reopened first, the helper
/// quiet again as it was before its parent closed.
#[test]
fn a_parent_and_its_helpers_are_joined_again_in_either_order() {
    for helper_closes_too in [false, true] {
        let daemon = daemon();
        let mut control = daemon.connect();
        make(&mut control, create("m1", in_new_tab("t1")));
        make(
            &mut control,
            pane_request::Create {
                quiet: true,
                ..helper("h1", "m1", among_helpers("t2", "🤖 m1's helpers"))
            },
        );
        close(&mut control, "m1");
        let h1 = record(&snapshot(&mut control), "h1").clone();
        assert!(h1.parent_closed && !h1.quiet, "a helper left alone asks for the person");
        if helper_closes_too {
            close(&mut control, "h1");
        }

        reopened(&mut control, "m1", "t3");
        if helper_closes_too {
            reopened(&mut control, "h1", "t4");
        }

        let snapshot = snapshot(&mut control);
        let h1 = record(&snapshot, "h1");
        assert!(!h1.parent_closed, "joined again (helper closed too: {helper_closes_too})");
        assert!(h1.quiet, "quiet again (helper closed too: {helper_closes_too})");
        let holding = |tab: &&proto::Tab| tab.root.as_ref().is_some_and(|root| shape(root) == "h1");
        let helpers = snapshot.tabs.iter().find(holding);
        assert!(helpers.is_some_and(|tab| tab.hidden), "in a hidden tab of its own: {snapshot:?}");
    }
}

/// A parent closed with its helpers at every depth, deepest first, comes back joined to them
/// whichever end is reopened first, with each reopen sent as soon as the last is answered.
#[test]
fn a_parent_closed_with_its_helpers_deepest_first_comes_back_joined_in_either_order() {
    for parent_first in [true, false] {
        let daemon = daemon();
        let mut control = daemon.connect();
        make(&mut control, create("m1", in_new_tab("t1")));
        make(
            &mut control,
            pane_request::Create {
                quiet: true,
                ..helper("h1", "m1", among_helpers("t2", "🤖 m1's helpers"))
            },
        );
        make(
            &mut control,
            pane_request::Create {
                quiet: true,
                ..helper("h2", "h1", among_helpers("t3", "🤖 h1's helpers"))
            },
        );
        for pane in ["h2", "h1", "m1"] {
            close(&mut control, pane);
        }

        let order = if parent_first { ["m1", "h1", "h2"] } else { ["h2", "h1", "m1"] };
        for (index, pane) in order.into_iter().enumerate() {
            reopened(&mut control, pane, &format!("t{}", 10 + index));
        }

        let snapshot = snapshot(&mut control);
        for (pane, parent) in [("h1", "m1"), ("h2", "h1")] {
            let record = record(&snapshot, pane);
            assert_eq!(record.parent.as_deref(), Some(parent));
            assert!(!record.parent_closed, "{pane} joined again (parent first: {parent_first})");
            assert!(record.quiet, "{pane} quiet again (parent first: {parent_first})");
        }
        assert!(snapshot.closed.is_empty(), "every one reopened: {:?}", snapshot.closed);
    }
}

/// A helper reopened while its parent, closed on the same machine, has not been asks for the person
/// as its parent's close would have left it.
#[test]
fn a_helper_reopened_before_its_parent_asks_for_the_person_until_its_parent_is_back() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("m1", in_new_tab("t1")));
    make(
        &mut control,
        pane_request::Create {
            quiet: true,
            ..helper("h1", "m1", among_helpers("t2", "🤖 m1's helpers"))
        },
    );
    close(&mut control, "h1");
    close(&mut control, "m1");

    reopened(&mut control, "h1", "t3");
    let h1 = record(&snapshot(&mut control), "h1").clone();
    assert!(h1.parent_closed && !h1.quiet, "left as its parent's close leaves a helper: {h1:?}");

    reopened(&mut control, "m1", "t4");
    let h1 = record(&snapshot(&mut control), "h1").clone();
    assert!(!h1.parent_closed && h1.quiet, "taken back by its parent: {h1:?}");
}

fn quiet_helper(control: &mut Control, pane: &str, parent: &str, tab: &str) {
    let placement = among_helpers(tab, &format!("🤖 {parent}'s helpers"));
    make(control, pane_request::Create { quiet: true, ..helper(pane, parent, placement) });
}

/// The panes the daemon remembers closing, each of `helpers` among them as closed with its parent.
fn closed_with_parent(control: &mut Control, helpers: &[&str]) -> Vec<proto::ClosedPane> {
    let closed = snapshot(control).closed;
    for helper in helpers {
        let with_parent =
            |closed: &proto::ClosedPane| closed.pane == *helper && closed.closed_with_parent;
        assert!(
            closed.iter().any(with_parent),
            "{helper} did not close with its parent: {closed:?}"
        );
    }
    closed
}

/// Passes the time in which an idle helper whose parent has closed closes too, and then the same for
/// a helper of its own.
pub(crate) fn pass_until_idle_helpers_close(daemon: &Daemon, control: &mut Control) {
    daemon.advance(AGENT_TO_COME);
    until(
        "every pane to come to rest",
        || snapshot(control).panes.iter().all(|pane| pane.rest.is_some()),
        (),
    );
    daemon.advance(HELPER_SETTLES);
    daemon.advance(HELPER_SETTLES);
}

/// Reopening a parent brings back the helpers its daemon closed with it, and theirs, with no
/// request for any of them: each its parent's quiet helper again, hidden among its helpers.
#[test]
fn a_reopened_parent_brings_back_the_helpers_that_closed_with_it() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("k1", in_new_tab("t0")));
    make(&mut control, create("m1", in_new_tab("t1")));
    quiet_helper(&mut control, "h1", "m1", "t2");
    let beside_h1 = beside("h1", proto::Side::Right);
    make(&mut control, pane_request::Create { quiet: true, ..helper("h2", "m1", beside_h1) });
    quiet_helper(&mut control, "h3", "h1", "t3");

    close(&mut control, "m1");
    pass_until_idle_helpers_close(&daemon, &mut control);
    let closed = closed_with_parent(&mut control, &["h1", "h2", "h3"]);
    let parent = closed.iter().find(|closed| closed.pane == "m1").expect("the parent, remembered");
    assert!(!parent.closed_with_parent, "somebody closed the parent");
    assert_ne!(closed[0].pane, "m1", "a helper closed last: {closed:?}");

    reopened(&mut control, "m1", "t10");
    let snapshot = until_some("the helpers to come back with their parent", || {
        let snapshot = snapshot(&mut control);
        (snapshot.panes.len() == 5).then_some(snapshot)
    });
    for (pane, parent) in [("h1", "m1"), ("h2", "m1"), ("h3", "h1")] {
        let record = record(&snapshot, pane);
        assert_eq!(record.parent.as_deref(), Some(parent));
        assert!(
            !record.parent_closed && record.quiet,
            "{pane} is a quiet helper again: {record:?}"
        );
    }
    assert!(snapshot.closed.is_empty(), "every one reopened: {:?}", snapshot.closed);
    let holding = |pane: &str| {
        let holds =
            |tab: &&proto::Tab| tab.root.as_ref().is_some_and(|root| shape(root).contains(pane));
        snapshot.tabs.iter().find(holds).expect("a tab holding it")
    };
    assert_eq!(holding("h1").tab, holding("h2").tab, "m1's helpers share a tab again");
    assert!(holding("h1").hidden && holding("h3").hidden);

    // Back with their parent, they are not closed for being idle.
    pass_until_idle_helpers_close(&daemon, &mut control);
    assert_eq!(crate::support::snapshot(&mut control).panes.len(), 5);
}

/// A helper reopened by itself, its parent still closed, was asked for: it does not close again
/// for being idle, through a restart too, and its parent takes it back when reopened.
#[test]
fn a_helper_reopened_without_its_parent_is_kept() {
    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("k1", in_new_tab("t0")));
    make(&mut control, create("m1", in_new_tab("t1")));
    quiet_helper(&mut control, "h1", "m1", "t2");
    close(&mut control, "m1");
    pass_until_idle_helpers_close(&daemon, &mut control);
    closed_with_parent(&mut control, &["h1"]);

    reopened(&mut control, "h1", "t10");
    pass_until_idle_helpers_close(&daemon, &mut control);
    let h1 = record(&snapshot(&mut control), "h1").clone();
    assert!(h1.parent_closed && !h1.quiet, "open, and asking for the person: {h1:?}");

    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    pass_until_idle_helpers_close(&daemon, &mut control);
    assert!(record(&snapshot(&mut control), "h1").parent_closed, "kept through a restart");

    reopened(&mut control, "m1", "t11");
    let h1 = record(&snapshot(&mut control), "h1").clone();
    assert!(!h1.parent_closed && h1.quiet, "taken back by its parent: {h1:?}");
}

/// A callsign another pane took as its name while the pane was closed is not given back, since
/// it would then mean two panes; the pane is drawn another.
#[test]
fn a_pane_whose_callsign_was_taken_meanwhile_comes_back_with_another() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    let otter = callsign(&snapshot(&mut control), "p2");
    close(&mut control, "p2");
    rename(&mut control, "p1", &otter);

    let back = reopened(&mut control, "p2", "t9");

    assert_eq!(back.callsign_taken.as_deref(), Some(otter.as_str()));
    assert_ne!(back.callsign, otter);
    assert_eq!(callsign(&snapshot(&mut control), "p2"), back.callsign);
}

#[test]
fn a_pane_never_closed_here_is_not_there_to_reopen() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let refused = expect(&mut control, reopen_request("nobody", "t2"), proto::Outcome::NotThere);
    assert!(refused.answer.reason.contains("nobody"), "{}", refused.answer.reason);
}

/// A reopen waiting for a program that ignores its hang-up holds up nothing else asked on its
/// connection, and the name the pane is coming back under counts as taken meanwhile: a pane
/// reopened beside it is not given that name as its callsign.
#[test]
fn a_reopen_still_waiting_holds_up_no_request_and_keeps_its_name() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let deaf = daemon.root().join("deaf");
    make(
        &mut control,
        pane_request::Create {
            command: Some(format!(
                "sh -c 'trap \"\" HUP; echo $$ > {}; exec sleep 60'",
                deaf.display()
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    written(&deaf);
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    let otter = callsign(&snapshot(&mut control), "p2");
    close(&mut control, "p2");
    rename(&mut control, "p1", &otter);
    close(&mut control, "p1");

    let reopening = control.send(reopen_request("p1", "t8"));
    let set = proto::SetReopenClosed { minutes: 60 };
    let behind = control.send(session(session_request::Request::SetReopenClosed(set)));
    let first = next_answer(&mut control);
    let back = reopened(&mut daemon.connect(), "p2", "t9");
    let last = next_answer(&mut control);

    assert_eq!(first.id, behind, "the request sent behind the reopen was answered first");
    assert_eq!((last.id, last.outcome()), (reopening, proto::Outcome::Done), "{}", last.reason);
    assert_eq!(back.callsign_taken.as_deref(), Some(otter.as_str()));
    assert_ne!(back.callsign, otter);
}

/// A handoff passes on what a closed pane's close is still ending, so a reopen on the new daemon
/// waits for it as the old one would have.
#[test]
fn a_reopen_after_a_handoff_waits_for_what_the_pane_ran_to_end() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let pid = daemon.root().join("pid");
    make(
        &mut control,
        pane_request::Create {
            command: Some(format!(
                "sh -c 'trap \"\" HUP; echo $$ > {}; exec sleep 60'",
                pid.display()
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    let pid = written(&pid);
    close(&mut control, "p1");
    let handed = daemon.replace(None);
    assert_eq!(handed.outcome(), proto::Outcome::Done, "{}", handed.reason);

    reopened(&mut daemon.connect(), "p1", "t2");

    assert_eq!(process_state(&pid), "", "the program that ignored its hang-up is gone");
}

/// The next answer on `control`, passing over events.
fn next_answer(control: &mut Control) -> proto::Answer {
    loop {
        match control.next_message(zeno_harness::PATIENCE) {
            Some(proto::control_message::Message::Answer(answer)) => return answer,
            Some(_) => {}
            None => panic!("no answer arrived within {:?}", zeno_harness::PATIENCE),
        }
    }
}
