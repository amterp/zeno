//! A verb ends once, whatever the daemon does meanwhile (`docs/contracts.md`, sections 4.2 to
//! 4.5): its binding and its record are written before the step each covers, so a daemon that
//! stops between the two knows, when it starts again, what it had done.
//!
//! Driven through the API, whose requests bind an operation as a plugin's intent does. How a try
//! ended is read from the daemon's log, since a repeat under the operation begins another try.

use api::pane_request::Request as Pane;
use serde_json::Value;

use crate::support::*;

const FAULT: &str = "MUSTER_DAEMON_VERBS_FAULT";

fn guards(operation: &str) -> api::Guards {
    api::Guards { operation: Some(operation.to_string()), ..api::Guards::default() }
}

fn line(pane: &str, text: &str, guards: api::Guards) -> api::request::Request {
    on_pane(Pane::TypeWhenReady(api::TypeWhenReady {
        pane: pane.to_string(),
        text: text.to_string(),
        guards: Some(guards),
        ..api::TypeWhenReady::default()
    }))
}

fn compact(pane: &str, then: &str, guards: api::Guards) -> api::request::Request {
    on_pane(Pane::Compact(api::CompactAgent {
        pane: pane.to_string(),
        then: then.to_string(),
        guards: Some(guards),
        ..api::CompactAgent::default()
    }))
}

/// How each try under `operation` ended, in order: its outcome, reason, guard and step.
fn endings(daemon: &Daemon, operation: &str) -> Vec<[String; 4]> {
    std::fs::read_to_string(daemon.root().join("daemon.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|record| record["event"] == "verb.ended" && record["operation"] == operation)
        .map(|record| {
            ["outcome", "reason", "guard", "step"]
                .map(|field| record[field].as_str().unwrap_or_default().to_string())
        })
        .collect()
}

fn ended(daemon: &Daemon, operation: &str) -> [String; 4] {
    until_some(&format!("{operation} to end"), || endings(daemon, operation).into_iter().next())
}

fn ending(outcome: &str, reason: &str, guard: &str, step: &str) -> [String; 4] {
    [outcome, reason, guard, step].map(str::to_string)
}

fn heard(daemon: &Daemon, line: &str) -> usize {
    let heard = std::fs::read_to_string(daemon.root().join("home/fake-agent-heard"));
    heard.unwrap_or_default().lines().filter(|heard| *heard == line).count()
}

/// A daemon with an agent in `p1`, idle or at work.
fn with_agent(environment: &[(&str, &str)], state: proto::AgentState) -> Daemon {
    let daemon = Daemon::start_detecting_with(environment);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", state);
    daemon
}

fn step(asked: &ApiAsked) -> &api::IntentStep {
    asked.intent_outcome().steps.first().unwrap_or_else(|| panic!("{:?}", asked.answer))
}

#[test]
fn a_line_still_queued_when_the_daemon_stops_ends_gave_up_restarted_once_it_starts_again() {
    let mut daemon = with_agent(&[], proto::AgentState::Working);
    let asked = daemon.api().ask(line("p1", "carry on", guards("carry-on")));
    assert!(asked.intent_outcome().pending, "{:?}", asked.answer);

    daemon.kill();
    daemon.restart();
    assert_eq!(ended(&daemon, "carry-on"), ending("gave_up", "restarted", "", "line"));
    assert_eq!(heard(&daemon, "carry on"), 0);
}

#[test]
fn a_line_done_before_a_restart_is_done_already_after_it_and_typed_once() {
    let mut daemon = with_agent(&[], proto::AgentState::Idle);
    let mut api = daemon.api();
    api.ask(line("p1", "carry on", guards("carry-on")));
    assert_eq!(ended(&daemon, "carry-on"), ending("done", "", "", "line"));

    daemon.kill();
    daemon.restart();
    let again = daemon.api().ask(line("p1", "carry on", guards("carry-on")));
    let step = step(&again);
    assert_eq!((step.outcome.as_str(), step.already), ("done", true), "{:?}", again.answer);
    assert_eq!(heard(&daemon, "carry on"), 1);
    assert_eq!(endings(&daemon, "carry-on").len(), 1, "a repeat of a done use begins no try");
}

/// The daemon stops as soon as `record` is on the disk, and starts again without the fault.
fn stopped_after(record: &str, state: proto::AgentState, asked: api::request::Request) -> Daemon {
    let mut daemon = with_agent(&[(FAULT, &format!("exit-after:{record}"))], state);
    daemon.api().send(asked);
    daemon.wait_for_exit();
    daemon.set_environment(FAULT, None);
    daemon.restart();
    daemon
}

#[test]
fn a_try_bound_and_never_sent_is_carried_out_by_the_daemon_that_starts_next() {
    let asked = line("p1", "carry on", guards("carry-on"));
    let daemon = stopped_after("binding", proto::AgentState::Idle, asked);
    // The agent went with the daemon, so the try that is carried out finds none: what matters
    // is that it was, and was not ended for the restart.
    assert_eq!(ended(&daemon, "carry-on"), ending("refused", "no_agent", "", "line"));
    assert_eq!(endings(&daemon, "carry-on").len(), 1);
}

#[test]
fn a_line_recorded_as_started_and_not_typed_is_unknown_after_a_restart() {
    let asked = line("p1", "carry on", guards("carry-on"));
    let daemon = stopped_after("started", proto::AgentState::Idle, asked);
    assert_eq!(ended(&daemon, "carry-on"), ending("unknown", "interrupted", "", "line"));
    assert_eq!(heard(&daemon, "carry on"), 0, "the record came before the write");
    assert_eq!(endings(&daemon, "carry-on").len(), 1);
}

#[test]
fn an_ending_recorded_and_not_told_is_told_by_the_daemon_that_starts_next() {
    let asked = line("p1", "carry on", guards("carry-on"));
    let daemon = stopped_after("ended", proto::AgentState::Idle, asked);
    assert_eq!(ended(&daemon, "carry-on"), ending("done", "", "", "line"));
    assert_eq!(heard(&daemon, "carry on"), 1);

    let again = daemon.api().ask(line("p1", "carry on", guards("carry-on")));
    assert!(step(&again).already, "{:?}", again.answer);
    assert_eq!(heard(&daemon, "carry on"), 1);
}

#[test]
fn a_compaction_taken_whose_prompt_was_not_typed_gives_its_prompt_up_at_a_restart() {
    let asked = compact("p1", "read brief.md", guards("handover"));
    let daemon = stopped_after("then", proto::AgentState::Idle, asked);
    assert_eq!(ended(&daemon, "handover"), ending("gave_up", "restarted", "", "then"));
    assert_eq!(heard(&daemon, "read brief.md"), 0);
}

#[test]
fn a_guard_that_fails_as_the_work_is_taken_up_refuses_it_and_types_nothing() {
    let daemon = with_agent(&[], proto::AgentState::Idle);
    let expect = api::Expect { session: Some("another".into()), ..api::Expect::default() };
    let guarded = api::Guards { expect: Some(expect), ..guards("carry-on") };
    let asked = daemon.api().ask(line("p1", "carry on", guarded));
    assert_eq!(asked.outcome(), api::Outcome::Refused, "{:?}", asked.answer);
    assert_eq!(asked.answer.reason, "guard session");
    let step = step(&asked);
    assert_eq!((step.reason.as_str(), step.guard.as_str()), ("guard", "session"));
    assert_eq!(heard(&daemon, "carry on"), 0);
}

#[test]
fn a_guard_that_held_when_the_line_was_queued_and_fails_before_it_is_typed_refuses_it() {
    let daemon = with_agent(&[], proto::AgentState::Working);
    let expect = api::Expect { state: Some("working".into()), ..api::Expect::default() };
    let guarded = api::Guards { expect: Some(expect), ..guards("carry-on") };
    let asked = daemon.api().ask(line("p1", "carry on", guarded));
    assert!(asked.intent_outcome().pending, "{:?}", asked.answer);

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    assert_eq!(ended(&daemon, "carry-on"), ending("refused", "guard", "state", "line"));
    assert_eq!(heard(&daemon, "carry on"), 0);
}

#[test]
fn unless_pending_refuses_a_second_compaction_and_a_programs_own_replaces_the_first() {
    let daemon = with_agent(&[], proto::AgentState::Working);
    let mut api = daemon.api();
    let first = api.ask(compact("p1", "", guards("first")));
    assert!(first.intent_outcome().pending, "{:?}", first.answer);

    let unless = api::Guards { unless: vec!["pending".into()], ..guards("second") };
    let second = api.ask(compact("p1", "", unless));
    assert_eq!(second.answer.reason, "guard pending", "{:?}", second.answer);
    assert!(endings(&daemon, "first").is_empty(), "the first is still queued");

    let third = api.ask(compact("p1", "", guards("third")));
    assert!(third.intent_outcome().pending, "{:?}", third.answer);
    assert_eq!(ended(&daemon, "first"), ending("superseded", "", "", "line"));
}

#[test]
fn a_handoff_keeps_what_each_operation_came_to() {
    let mut daemon = with_agent(&[], proto::AgentState::Idle);
    daemon.api().ask(line("p1", "carry on", guards("carry-on")));
    assert_eq!(ended(&daemon, "carry-on"), ending("done", "", "", "line"));

    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let again = daemon.api().ask(line("p1", "carry on", guards("carry-on")));
    assert!(step(&again).already, "{:?}", again.answer);
    assert_eq!(heard(&daemon, "carry on"), 1);
}
