//! Driving a pane through the API (MIP-10, section 5; Fencil: shared-verbs): typing into it with
//! the read-back
//! `zeno pane send --confirm` makes, closing it, and compacting and restarting its agent.

use crate::restart::reported;
use crate::support::*;
use api::event::Event;
use api::pane_request::Request as Pane;
use zeno_harness::Input;

fn send(pane: &str, text: &str, confirm: bool) -> api::request::Request {
    on_pane(Pane::Send(api::SendToPane {
        pane: pane.to_string(),
        text: text.to_string(),
        enter: true,
        confirm,
        ..api::SendToPane::default()
    }))
}

fn close(pane: &str) -> api::request::Request {
    on_pane(Pane::Close(api::ClosePane { pane: pane.to_string(), ..api::ClosePane::default() }))
}

fn compact(pane: &str, focus: &str) -> api::request::Request {
    on_pane(Pane::Compact(api::CompactAgent {
        pane: pane.to_string(),
        focus: focus.to_string(),
        ..api::CompactAgent::default()
    }))
}

fn clear(pane: &str, then: &str) -> api::request::Request {
    on_pane(Pane::Clear(api::ClearAgent {
        pane: pane.to_string(),
        then: then.to_string(),
        ..api::ClearAgent::default()
    }))
}

fn under(operation: &str) -> api::Guards {
    api::Guards { operation: Some(operation.to_string()), ..api::Guards::default() }
}

fn type_text(pane: &str, text: &str, operation: &str) -> api::request::Request {
    on_pane(Pane::Type(api::TypeText {
        pane: pane.to_string(),
        text: text.to_string(),
        guards: Some(under(operation)),
        ..api::TypeText::default()
    }))
}

fn steps(asked: &ApiAsked) -> Vec<(String, String, String)> {
    asked
        .ending()
        .iter()
        .map(|step| (step.step.clone(), step.outcome.clone(), step.reason.clone()))
        .collect()
}

fn restart(pane: &str) -> api::request::Request {
    on_pane(Pane::Restart(api::RestartAgent { pane: pane.to_string(), ..Default::default() }))
}

pub(crate) fn refused_as(asked: &ApiAsked, refusal: api::Refusal) {
    assert_eq!((asked.outcome(), asked.refusal()), (api::Outcome::Refused, refusal), "{asked:?}");
}

/// The card's proof: a program makes a shell pane, types into it and is told the text arrived,
/// reads what it printed, and closes it, hearing the close before the answer and knowing it as
/// its own.
#[test]
fn a_client_makes_a_shell_types_into_it_reads_the_confirmation_and_closes_it() {
    let daemon = daemon();
    let mut api = daemon.api();
    api.subscribe(&[api::Topic::Panes]);
    let made = api
        .ask(new_pane(api::NewPane { operation: "op-1".to_string(), ..api::NewPane::default() }));
    let Some(api::answer::Detail::Made(made)) = made.answer.detail else {
        panic!("pane.new answered {:?}", made.answer)
    };
    let mut control = daemon.connect();
    until_text(&mut control, &made.pane, "$");

    let typed = api.ask(send(&made.pane, "echo driven-$((6*7))", true));
    assert_eq!(typed.outcome(), api::Outcome::Done, "{:?}", typed.answer);
    until_some("the pane to print what it was sent", || {
        let read = api.ask(read_pane(&made.pane, None));
        read.pane_text().text.lines().any(|row| row.trim_end() == "driven-42").then_some(())
    });

    let closed = api.ask(close(&made.pane));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
    let heard = closed.events.iter().find(
        |event| matches!(&event.event, Some(Event::PaneClosed(gone)) if gone.pane == made.pane),
    );
    let heard = heard.unwrap_or_else(|| panic!("no close before the answer: {:?}", closed.events));
    assert_eq!(heard.correlation, closed.answer.correlation, "the close is the request's own");

    refused_as(&api.ask(close(&made.pane)), api::Refusal::NotFound);
}

/// Turns echo off, reads one line, prints its first 600 characters, and reads nothing again.
/// The pane shows `taking-42` only once echo is off, since the command as typed says `$((6*7))`.
fn takes_the_start_of_a_line() -> String {
    format!(
        r#"{}; echo taking-$((6*7)); IFS= read -r line; printf '%.600s\n' "$line"; sleep 600"#,
        zeno_harness::stty("-echo")
    )
}

/// A pane that takes only the start of a line shows only that much of it: the confirmed send is
/// refused for it, while one not asked to confirm is done once it is handed to the pane, whatever
/// became of it.
#[test]
fn a_confirmed_send_the_pane_does_not_take_is_refused() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let mut api = daemon.api();
    assert_eq!(
        api.ask(send("p1", &takes_the_start_of_a_line(), false)).outcome(),
        api::Outcome::Done
    );
    until_text(&mut control, "p1", "taking-42");

    let long = format!("{}end", "x".repeat(700));
    let confirmed = api.ask(send("p1", &long, true));
    refused_as(&confirmed, api::Refusal::Unspecified);
    assert!(confirmed.answer.reason.contains("only its start shows"), "{:?}", confirmed.answer);

    // Nothing reads the pane or echoes what it is sent now, so this never shows either.
    assert_eq!(api.ask(send("p1", "echo held", false)).outcome(), api::Outcome::Done);
    refused_as(&api.ask(send("p1", "echo held", true)), api::Refusal::Unspecified);
}

#[test]
fn a_confirmed_api_send_checks_canonical_input_before_it_can_echo() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(format!(
                "{}; echo receiving; exec cat",
                zeno_harness::stty("icanon icrnl -inlcr -igncr echo")
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    until_text(&mut control, "p1", "receiving");

    let mut api = daemon.api();
    let limit_bytes = if cfg!(target_os = "macos") { 1024 } else { 4096 };
    let oversized = format!("{}tail", "x".repeat(limit_bytes));
    let rejected = api.ask(send("p1", &oversized, true));
    refused_as(&rejected, api::Refusal::Unspecified);
    let expected = format!("at most {limit_bytes} bytes per line including its terminator");
    assert!(rejected.answer.reason.contains(&expected), "{rejected:?}");
    assert!(!api.ask(read_pane("p1", None)).pane_text().text.contains("tail"));

    let fits = format!("{}fits", "x".repeat(limit_bytes - 5));
    let accepted = api.ask(send("p1", &fits, true));
    assert_eq!(accepted.outcome(), api::Outcome::Done, "{accepted:?}");

    let forced = api.ask(on_pane(Pane::Send(api::SendToPane {
        pane: "p1".to_string(),
        text: oversized,
        force: true,
        ..api::SendToPane::default()
    })));
    assert_eq!(forced.outcome(), api::Outcome::Done, "{forced:?}");
}

/// A close made on one connection is heard on another as nobody's request of its own.
#[test]
fn another_connection_hears_a_close_with_no_correlation() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut watching = daemon.api();
    watching.subscribe(&[api::Topic::Panes]);

    let mut acting = daemon.api();
    assert_eq!(acting.ask(close("p1")).outcome(), api::Outcome::Done);

    let heard = watching.event_matching(
        "p1 to close",
        |event| matches!(&event.event, Some(Event::PaneClosed(gone)) if gone.pane == "p1"),
    );
    assert_eq!(heard.correlation, "");
}

#[test]
fn a_send_that_cannot_be_typed_is_refused_with_a_code_and_types_nothing() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let mut api = daemon.api();

    let nothing = on_pane(Pane::Send(api::SendToPane {
        pane: "p1".to_string(),
        ..api::SendToPane::default()
    }));
    refused_as(&api.ask(nothing), api::Refusal::Invalid);
    let unread_key = on_pane(Pane::Send(api::SendToPane {
        pane: "p1".to_string(),
        keys: vec!["down".to_string(), "no-such-key".to_string()],
        ..api::SendToPane::default()
    }));
    refused_as(&api.ask(unread_key), api::Refusal::Invalid);
    refused_as(&api.ask(send("p9", "hello", false)), api::Refusal::NotFound);

    // Somebody's draft in the agent's prompt, which a Return would send with whatever was added.
    Input::connect(daemon.socket_path()).send(
        "p1",
        proto::input_event::Input::Send(proto::input_event::Send {
            text: "half typed".to_string(),
            ..Default::default()
        }),
    );
    until_some("the prompt to hold the draft", || prompt_holds(&mut control));
    let into_draft = api.ask(send("p1", "do the thing", true));
    refused_as(&into_draft, api::Refusal::Unspecified);
    assert!(into_draft.answer.reason.contains("half typed"), "{:?}", into_draft.answer);
    assert_eq!(prompt_holds(&mut control).as_deref(), Some("half typed"), "nothing was added");
}

fn prompt_holds(control: &mut Control) -> Option<String> {
    let read = pane(proto::pane_request::Request::Read(proto::pane_request::Read {
        pane: "p1".to_string(),
        last: 1,
        prompt: true,
        ..Default::default()
    }));
    match expect(control, read, proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Text(text)) => text.prompt,
        other => panic!("a read answered with {other:?}"),
    }
}

#[test]
fn a_compaction_asked_through_the_api_is_typed_once_the_agent_is_idle() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let mut api = daemon.api();

    refused_as(&api.ask(compact("p1", "keep\nthe notes")), api::Refusal::Invalid);
    refused_as(&api.ask(compact("p2", "")), api::Refusal::Unspecified);
    refused_as(&api.ask(compact("p9", "")), api::Refusal::NotFound);
    let asked = api.ask(compact("p1", "keep the parser notes"));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    let heard = daemon.root().join("home/fake-agent-heard");
    until_some("the agent to read its compaction", || {
        let heard = std::fs::read_to_string(&heard).unwrap_or_default();
        heard.lines().any(|line| line == "/compact keep the parser notes").then_some(())
    });
}

#[test]
fn a_clear_asked_through_the_api_is_typed_once_the_agent_is_idle() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let mut api = daemon.api();

    refused_as(&api.ask(clear("p1", "two\0lines")), api::Refusal::Invalid);
    refused_as(&api.ask(clear("p2", "")), api::Refusal::Unspecified);
    refused_as(&api.ask(clear("p9", "")), api::Refusal::NotFound);
    let asked = api.ask(clear("p1", "read brief.md"));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    let heard = daemon.root().join("home/fake-agent-heard");
    until_some("the agent to read its clear and then its prompt", || {
        let heard = std::fs::read_to_string(&heard).unwrap_or_default();
        let lines: Vec<&str> = heard.lines().collect();
        let cleared = lines.iter().position(|line| *line == "/clear")?;
        lines[cleared..].contains(&"read brief.md").then_some(())
    });
}

/// A plugin's intent asked for as a request is answered once its work is taken up, and a repeat
/// under the same operation is answered from its binding, typing nothing twice.
#[test]
fn a_line_typed_when_ready_is_pending_until_the_agent_takes_it_and_a_repeat_is_typed_once() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let mut api = daemon.api();
    api.subscribe(&[api::Topic::Panes]);

    let asked = api.ask(type_text("p1", "carry on with the parser", "carry-on"));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    assert!(asked.in_flight() && steps(&asked).is_empty(), "{:?}", asked.answer);
    assert!(
        asked.events.iter().any(|event| {
            matches!(&event.event, Some(Event::PaneChanged(changed))
            if changed.pane.as_ref().is_some_and(|pane| pane.pane == "p1"
                && pane.pending == [api::PanePending::Line as i32]))
        }),
        "the queued line was not published before its answer: {:?}",
        asked.events
    );
    let again = api.ask(type_text("p1", "carry on with the parser", "carry-on"));
    assert!(again.in_flight(), "{:?}", again.answer);

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    api.event_matching("the taken line to leave pending", |event| {
        matches!(&event.event, Some(Event::PaneChanged(changed))
            if changed.pane.as_ref().is_some_and(|pane| pane.pane == "p1" && pane.pending.is_empty()))
    });
    let heard = daemon.root().join("home/fake-agent-heard");
    until_some("the agent to read its line", || {
        let heard = std::fs::read_to_string(&heard).unwrap_or_default();
        heard.lines().any(|line| line == "carry on with the parser").then_some(())
    });
    let ended = until_some("the line to end", || {
        let asked = api.ask(type_text("p1", "carry on with the parser", "carry-on"));
        (!asked.in_flight()).then_some(asked)
    });
    assert_eq!(steps(&ended), vec![("line".into(), "done".into(), String::new())]);
    let again = api.ask(type_text("p1", "carry on with the parser", "carry-on"));
    assert!(again.ending().is_some_and(|ending| ending.already), "{:?}", again.answer);
    let heard = std::fs::read_to_string(&heard).unwrap_or_default();
    assert_eq!(heard.lines().filter(|line| *line == "carry on with the parser").count(), 1);

    refused_as(&api.ask(type_text("p9", "hello", "elsewhere")), api::Refusal::NotFound);
    let reused = api.ask(type_text("p9", "hello", "carry-on"));
    refused_as(&reused, api::Refusal::OperationReused);
    assert_eq!(reused.answer.reason, "operation_reused");
}

/// A compaction with a prompt after it ends once, when the prompt has been taken.
#[test]
fn a_compaction_with_a_prompt_after_it_ends_once_at_its_prompt() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let mut api = daemon.api();
    let compact = || {
        on_pane(Pane::Compact(api::CompactAgent {
            pane: "p1".to_string(),
            then: "read brief.md".to_string(),
            guards: Some(under("handover")),
            ..api::CompactAgent::default()
        }))
    };
    let asked = api.ask(compact());
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let ended = until_some("the compaction to end", || {
        let asked = api.ask(compact());
        (!asked.in_flight()).then_some(asked)
    });
    assert_eq!(steps(&ended), vec![("then".to_string(), "done".to_string(), String::new())]);
    let heard = std::fs::read_to_string(daemon.root().join("home/fake-agent-heard")).unwrap();
    assert_eq!(heard.lines().filter(|line| line.starts_with("/compact")).count(), 1, "{heard}");
}

#[test]
fn a_restart_through_the_api_resumes_the_agent_and_says_what_it_typed() {
    let (daemon, _control) = reported(&[], "--model opus", "s-1");
    let mut api = daemon.api();

    let asked = api.ask(restart("p1"));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let restarted = asked.restarted();
    assert!(restarted.typed.ends_with("--model' 'opus' '--resume' 's-1'"), "{restarted:?}");
    assert!(!restarted.killed, "{restarted:?}");
    daemon.until_agent("p1", proto::AgentState::Idle);

    let reserved = on_pane(Pane::Restart(api::RestartAgent {
        pane: "p1".to_string(),
        env: [("ZENO_PANE".to_string(), "p2".to_string())].into(),
    }));
    refused_as(&api.ask(reserved), api::Refusal::Invalid);
    refused_as(&api.ask(restart("p9")), api::Refusal::NotFound);
}

#[test]
fn an_agent_with_no_session_to_resume_is_left_running() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let mut api = daemon.api();

    let asked = api.ask(restart("p1"));
    refused_as(&asked, api::Refusal::Unspecified);
    let p1 = snapshot(&mut control).panes.into_iter().find(|record| record.pane == "p1");
    assert_eq!(p1.and_then(|record| record.harness).as_deref(), Some("claude"), "{asked:?}");
}

/// While a handoff is under way, closing, compacting and restarting are turned away as
/// UNAVAILABLE, as a new pane is, so a program asks again rather than giving up; nothing was done,
/// and the pane closes on the daemon that took over.
#[test]
fn during_a_handoff_acting_on_a_pane_is_unavailable_and_does_nothing() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold")]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut api = daemon.api();

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    for request in [close("p1"), compact("p1", ""), restart("p1")] {
        refused_as(&api.ask(request), api::Refusal::Unavailable);
    }
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let closed = daemon.api().ask(close("p1"));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
}

/// A restart through the API keeps its variables with the pane's resume, as one the CLI asks for
/// does, and a later restart with none replaces them.
#[test]
fn a_restart_through_the_api_keeps_its_environment_for_the_resume() {
    let (daemon, mut control) = reported(&[], "--model opus", "s-7");
    let mut api = daemon.api();
    let state = crate::persistence::state_file(&daemon);
    let resumed = |control: &mut Control| {
        let report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            session: Some("s-7".to_string()),
            ..Default::default()
        };
        expect(control, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    };

    let with_proxy = on_pane(Pane::Restart(api::RestartAgent {
        pane: "p1".to_string(),
        env: [("HTTPS_PROXY".to_string(), "http://proxy:3128".to_string())].into(),
    }));
    let asked = api.ask(with_proxy);
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    daemon.until_agent("p1", proto::AgentState::Idle);
    resumed(&mut control);
    until("the variable kept with the resume", || written(&state).contains("HTTPS_PROXY"), ());

    let asked = api.ask(restart("p1"));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    daemon.until_agent("p1", proto::AgentState::Idle);
    resumed(&mut control);
    until("a restart with none to replace it", || !written(&state).contains("HTTPS_PROXY"), ());
}

fn close_with_parent(pane: &str, operation: &str) -> api::request::Request {
    on_pane(Pane::Close(api::ClosePane {
        pane: pane.to_string(),
        guards: Some(under(operation)),
        with_parent: true,
        ..Default::default()
    }))
}

/// A close with guards and no `with_parent` is the close verb: a guard that fails closes
/// nothing, and one that holds closes the pane, which a repeat under the operation answers from.
#[test]
fn a_plain_close_with_guards_closes_the_pane_only_while_they_hold() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut api = daemon.api();
    let open = |control: &mut Control| snapshot(control).panes.iter().any(|pane| pane.pane == "p1");
    let close = |operation: &str, session: Option<&str>| {
        let expect = api::Expect { session: session.map(str::to_string), ..api::Expect::default() };
        on_pane(Pane::Close(api::ClosePane {
            pane: "p1".to_string(),
            guards: Some(api::Guards { expect: Some(expect), ..under(operation) }),
            with_parent: false,
            ..Default::default()
        }))
    };

    let stale = api.ask(close("close-stale", Some("a session it never had")));
    assert_eq!(stale.outcome(), api::Outcome::Refused, "{:?}", stale.answer);
    assert!(stale.answer.reason.contains("session"), "{:?}", stale.answer);
    assert!(open(&mut control), "still open");

    let closed = api.ask(close("close-p1", None));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
    assert!(!open(&mut control), "closed");
    let again = api.ask(close("close-p1", None));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
}

/// A program closes a helper with its parent as a plugin's close `with_parent` does: refused `busy`
/// while the parent runs, then closed once it has, and answered from the operation when asked
/// again.
#[test]
fn a_close_with_its_parent_waits_for_the_parent_to_close_first() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, helper("h1", "p1", in_new_tab("t2")));
    daemon.run_agent("h1");
    let mut api = daemon.api();

    let early = api.ask(close_with_parent("h1", "orphan-early"));
    assert_eq!(early.outcome(), api::Outcome::Refused, "{:?}", early.answer);
    assert_eq!(early.answer.reason, "busy");

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    let stale_expect = api::Expect { session: Some("s-wrong".into()), ..api::Expect::default() };
    let stale = api.ask(on_pane(Pane::Close(api::ClosePane {
        pane: "h1".into(),
        guards: Some(api::Guards { expect: Some(stale_expect), ..under("orphan-stale") }),
        with_parent: true,
        ..Default::default()
    })));
    assert_eq!(stale.outcome(), api::Outcome::Refused, "{:?}", stale.answer);
    assert!(stale.answer.reason.contains("session"), "{:?}", stale.answer);
    let closed = api.ask(close_with_parent("h1", "orphan"));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
    let gone = snapshot(&mut control).closed;
    assert!(gone.iter().any(|pane| pane.pane == "h1" && pane.closed_with_parent), "{gone:?}");
    let again = api.ask(close_with_parent("h1", "orphan"));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
}
