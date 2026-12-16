use std::sync::Barrier;

use crate::support::*;
use proto::{answer, pane_request, session_request};

fn ensure_request() -> proto::request::Service {
    session(session_request::Request::EnsureQuickTerminal(
        session_request::EnsureQuickTerminal::default(),
    ))
}

fn ensured(asked: Asked) -> String {
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    match asked.answer.detail {
        Some(answer::Detail::QuickTerminal(quick)) => quick.pane,
        other => panic!("ensure replied with {other:?}"),
    }
}

#[test]
fn the_quick_terminal_cannot_adopt_a_helper() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let id = ensured(control.ask(ensure_request()));
    make(&mut control, create("p2", in_new_tab("t2")));
    make(&mut control, helper("h1", "p2", among_helpers("t3", "helpers")));
    let adopted = control.ask(pane(pane_request::Request::Adopt(pane_request::Adopt {
        pane: "h1".to_string(),
        parent: id,
        tab: "t4".to_string(),
        label: None,
    })));
    assert_eq!(adopted.outcome(), proto::Outcome::Refused);
    assert!(adopted.answer.reason.contains("quick terminal"), "{adopted:?}");
    let after = snapshot(&mut control);
    let helper = after.panes.iter().find(|pane| pane.pane == "h1").unwrap();
    assert_eq!(helper.parent.as_deref(), Some("p2"));
    assert!(after.tabs.iter().any(|tab| tab.tab == "t3"));
}

#[test]
fn one_quick_terminal_keeps_its_identity_through_handoff_and_restart() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let start = Barrier::new(2);
    let (first, second) = std::thread::scope(|scope| {
        let daemon = &daemon;
        let first = scope.spawn(|| {
            let mut control = daemon.connect();
            start.wait();
            control.ask(ensure_request())
        });
        start.wait();
        let second = control.ask(ensure_request());
        (first.join().expect("the first ensure finished"), second)
    });
    let id = ensured(control.ask(ensure_request()));
    let mut success = false;
    for reply in [first, second] {
        if reply.outcome() == proto::Outcome::Done {
            assert_eq!(ensured(reply), id);
            success = true;
        } else {
            assert_eq!(reply.outcome(), proto::Outcome::Refused);
            assert!(reply.answer.reason.contains("already starting"), "{reply:?}");
        }
    }
    assert!(success, "neither concurrent caller opened the pane");
    let before = snapshot(&mut control);
    assert_eq!(before.panes.len(), 1);
    assert_eq!(before.tabs.len(), 1);
    assert!(before.panes[0].quick_terminal && before.tabs[0].hidden);
    expect(
        &mut control,
        pane(pane_request::Request::Create(create("p2", beside(&id, proto::Side::Right)))),
        proto::Outcome::Refused,
    );
    let show = pane(pane_request::Request::Move(pane_request::Move {
        pane: id.clone(),
        placement: Some(in_new_tab("t2")),
    }));
    expect(&mut control, show, proto::Outcome::Refused);

    daemon.type_into(&id, "quick_terminal_test=kept; echo ready-$((6*7))");
    until_text(&mut control, &id, "ready-42");
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    let mut control = daemon.connect();
    assert_eq!(ensured(control.ask(ensure_request())), id);
    daemon.type_into(&id, "echo handoff-$quick_terminal_test");
    until_text(&mut control, &id, "handoff-kept");

    let mut control = crate::resume::restarted(&mut daemon, &mut control);
    assert_eq!(ensured(control.ask(ensure_request())), id);
    let restored = snapshot(&mut control);
    assert_eq!(restored.panes[0].callsign, before.panes[0].callsign);
    assert_eq!(restored.panes[0].directory, before.panes[0].directory);
    assert!(restored.tabs[0].hidden);
    daemon.type_into(&id, "echo restart-${quick_terminal_test:-new}");
    until_text(&mut control, &id, "restart-new");

    daemon.type_into(&id, "exit 3");
    until("the exited quick terminal to close", || snapshot(&mut control).panes.is_empty(), ());
    let next = ensured(control.ask(ensure_request()));
    assert_ne!(next, id);
    let held = snapshot(&mut control);
    assert_eq!(held.panes.len(), 1);
    assert_eq!(held.tabs.len(), 1);
    assert!(held.panes[0].quick_terminal && held.tabs[0].hidden);
}
