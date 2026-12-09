//! Agent states are the reason this project exists, so reading one wrongly is not a
//! display bug. Cases and their reasoning live in corpus/conformance/agent-state.json.

use conformance::{Conformance, fields};
use muster_core::mirror::PendingCompaction;
use muster_core::{AgentState, Until};
use serde_json::{Value, json};

#[test]
fn agent_state_conformance() {
    let corpus = Conformance::load("agent-state.json");

    let ran = corpus.run(|given| {
        let backend = given.get("backendValue").and_then(Value::as_str).unwrap_or("");
        Ok(fields([("state", Some(json!(AgentState::from_backend(backend).as_str())))]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn every_state_is_in_the_corpus() {
    // A state added to the enum and not to the corpus would be a state no case covers, in
    // the one vocabulary the whole product is about. The corpus is the definition; this
    // asserts the definition is complete rather than merely consistent.
    let corpus = Conformance::load("agent-state.json");
    let covered: Vec<&str> = corpus
        .cases
        .iter()
        .filter_map(|case| case.expect.get("state").and_then(Value::as_str))
        .collect();

    for state in AgentState::ALL {
        assert!(
            covered.contains(&state.as_str()),
            "no corpus case expects `{}`, so nothing pins how it is read",
            state.as_str()
        );
    }
}

#[test]
fn counts_as_conformance() {
    let corpus = Conformance::load("agent-state-counts-as.json");

    let ran = corpus.run(|given| {
        let word = |key: &str| given.get(key).and_then(Value::as_str).unwrap_or("");
        let (state, wanted) =
            (AgentState::from_backend(word("state")), AgentState::from_backend(word("wanted")));
        Ok(fields([("counts", Some(json!(state.counts_as(wanted))))]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn an_idle_agent_waiting_on_its_own_work_reads_waiting() {
    let pane = |state: &str, waiting: Option<&str>| {
        crate::support::backend::read_pane(&json!({
            "id": "p1",
            "agentState": state,
            "cwd": "/src",
            "facts": { "waiting": waiting },
        }))
        .presented_state()
    };
    assert_eq!(pane("idle", Some("the full gate")), AgentState::Waiting);
    assert_eq!(pane("idle", None), AgentState::Idle);
    // A wait is shown only once the agent has stopped: while it works, it is working.
    assert_eq!(pane("working", Some("the full gate")), AgentState::Working);
    assert_eq!(pane("blocked", Some("the full gate")), AgentState::Blocked);
}

#[test]
fn a_wait_on_context_is_met_by_a_report_at_least_that_full() {
    let until = Until::parse(&["idle".to_string()], Some(80.0)).unwrap();
    assert!(until.is_wait());
    assert!(until.met(AgentState::Working, Some(80.0)));
    assert!(until.met(AgentState::Working, Some(93.5)));
    assert!(!until.met(AgentState::Working, Some(79.9)));
    // A harness that never says its context meets it only by its state.
    assert!(!until.met(AgentState::Working, None));
    assert!(until.met(AgentState::Done, None));
    assert_eq!(until.spelled(), "idle or at 80% context");

    let context_alone = Until::parse(&[], Some(50.0)).unwrap();
    assert!(context_alone.is_wait());
    assert!(!context_alone.met(AgentState::Idle, Some(10.0)));
    // What a pane said before its machine stopped answering is no report of the present.
    assert!(!context_alone.met(AgentState::Unreachable, Some(85.0)));
    assert!(!Until::parse(&[], None).unwrap().is_wait());
}

/// The daemon types a queued compaction, and the prompt to follow it, at the agent's next rest,
/// so an agent at rest with one queued is about to work, not where a wait for rest is going.
#[test]
fn a_wait_for_rest_is_not_met_while_a_compaction_is_queued() {
    use PendingCompaction::{FollowUp, Nothing, Queued};
    let words = ["idle", "done", "waiting", "blocked"].map(ToString::to_string);
    let until = Until::parse(&words, None).unwrap();
    for queued in [Queued, FollowUp] {
        for resting in [AgentState::Idle, AgentState::Done, AgentState::Waiting] {
            assert!(!until.met_displayed(resting, None, None, queued), "{resting:?} {queued:?}");
            assert!(until.met_displayed(resting, None, None, Nothing), "{resting:?}");
        }
        assert!(until.met_displayed(AgentState::Blocked, None, None, queued), "a dialog");
    }
    let context = Until::parse(&["idle".to_string()], Some(50.0)).unwrap();
    assert!(context.met_displayed(AgentState::Idle, None, Some(60.0), Queued), "its context");
}

#[test]
fn a_wait_nothing_can_meet_is_refused() {
    let refused = |words: &[&str], context: Option<f32>| {
        let words: Vec<String> = words.iter().map(ToString::to_string).collect();
        Until::parse(&words, context).unwrap_err()
    };
    assert!(refused(&["idel"], None).contains("`idel` is not a state"));
    assert!(refused(&[], Some(0.0)).contains("more than 0"));
    assert!(refused(&[], Some(101.0)).contains("at most 100"));
    assert!(refused(&[], Some(f32::NAN)).contains("percent"));
    // A pane whose machine goes away already ends a wait on it, so this could never be met.
    assert!(refused(&["unreachable"], None).contains("unanswered"));
    assert!(
        !refused(&["idel"], None).contains("unreachable"),
        "a state nothing can wait for was offered to somebody who mistyped one"
    );
}

/// `reading` waits for a stuck pane to read its input again: met by every state but stuck, so a
/// pane not stuck meets it at once, and never stranded by a pane getting stuck, which every other
/// wait still is (kan a_2dmIFLTi2).
#[test]
fn a_wait_for_reading_is_met_once_a_stuck_pane_reads_again() {
    let reading = Until::parse(&["reading".to_string()], None).unwrap();
    assert!(reading.is_wait());
    for state in [AgentState::Working, AgentState::Blocked, AgentState::Idle, AgentState::Unknown] {
        assert!(reading.met(state, None), "{state:?}");
    }
    assert!(!reading.met(AgentState::Stuck, None));
    assert!(!reading.met(AgentState::Unreachable, None));
    assert!(!reading.stranded(AgentState::Stuck));
    assert_eq!(reading.spelled(), "reading");

    let idle = Until::parse(&["idle".to_string()], None).unwrap();
    assert!(idle.stranded(AgentState::Stuck), "a wait that did not ask still ends refused");
    assert!(idle.stranded_because("p1", None).contains("--until reading"));
}

/// What a compaction queued for an agent waits for, in the words `muster window` and `pane
/// compact` both use, naming sub-agents only while they can hold a turn open.
#[test]
fn a_queued_line_waits_for_what_holds_the_agent_and_names_its_sub_agents() {
    assert_eq!(AgentState::Working.line_waits_for(0), "its turn to end");
    assert_eq!(AgentState::Working.line_waits_for(1), "its 1 sub-agent and its turn to end");
    assert_eq!(AgentState::Working.line_waits_for(3), "its 3 sub-agents and its turn to end");
    assert_eq!(AgentState::Idle.line_waits_for(2), "an empty prompt", "sub-agents at idle");
    assert_eq!(AgentState::Blocked.line_waits_for(0), "an answer to its dialog");
}

#[test]
fn a_wait_on_a_non_agent_pane_follows_osc_7501_displayed_state_including_error() {
    let done_or_error = Until::parse(&["done".to_string(), "error".to_string()], None).unwrap();
    assert!(done_or_error.is_wait());
    assert_eq!(done_or_error.spelled(), "done or error");

    assert!(!done_or_error.met_displayed(
        AgentState::Unknown,
        None,
        None,
        PendingCompaction::Nothing
    ));
    assert!(!done_or_error.met_displayed(
        AgentState::Unknown,
        Some("working"),
        None,
        PendingCompaction::Nothing
    ));
    assert!(done_or_error.met_displayed(
        AgentState::Unknown,
        Some("done"),
        None,
        PendingCompaction::Nothing
    ));
    assert!(done_or_error.met_displayed(
        AgentState::Unknown,
        Some("error"),
        None,
        PendingCompaction::Nothing
    ));
    // Unreachable never satisfies a wait, even if a stale display state was cached.
    assert!(!done_or_error.met_displayed(
        AgentState::Unreachable,
        Some("error"),
        None,
        PendingCompaction::Nothing
    ));

    // `idle` is also met by OSC 7501 `done`, not by `error`.
    let idle = Until::parse(&["idle".to_string()], None).unwrap();
    assert!(idle.met_displayed(
        AgentState::Unknown,
        Some("done"),
        None,
        PendingCompaction::Nothing
    ));
    assert!(!idle.met_displayed(
        AgentState::Unknown,
        Some("error"),
        None,
        PendingCompaction::Nothing
    ));

    // Detector-only path (`display_state = None`, used for recognized agents) ignores `error`.
    let error_only = Until::parse(&["error".to_string()], None).unwrap();
    assert!(error_only.is_wait());
    assert!(!error_only.met(AgentState::Idle, None));
    assert!(error_only.met_displayed(
        AgentState::Unknown,
        Some("error"),
        None,
        PendingCompaction::Nothing
    ));
}
