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

pub(crate) fn guards(operation: &str) -> api::Guards {
    api::Guards { operation: Some(operation.to_string()), ..api::Guards::default() }
}

pub(crate) fn line(pane: &str, text: &str, guards: api::Guards) -> api::request::Request {
    on_pane(Pane::Type(api::TypeText {
        pane: pane.to_string(),
        text: text.to_string(),
        guards: Some(guards),
        ..api::TypeText::default()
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

pub(crate) fn ended(daemon: &Daemon, operation: &str) -> [String; 4] {
    until_some(&format!("{operation} to end"), || endings(daemon, operation).into_iter().next())
}

pub(crate) fn ending(outcome: &str, reason: &str, guard: &str, step: &str) -> [String; 4] {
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

fn step(asked: &ApiAsked) -> &api::VerbEnding {
    asked.ending().unwrap_or_else(|| panic!("{:?}", asked.answer))
}

#[test]
fn a_line_still_queued_when_the_daemon_stops_ends_gave_up_restarted_once_it_starts_again() {
    let mut daemon = with_agent(&[], proto::AgentState::Working);
    let asked = daemon.api().ask(line("p1", "carry on", guards("carry-on")));
    assert!(asked.in_flight(), "{:?}", asked.answer);

    daemon.kill();
    daemon.restart();
    assert_eq!(ended(&daemon, "carry-on"), ending("gave_up", "restarted", "", "line"));
    assert_eq!(heard(&daemon, "carry on"), 0);
}

#[test]
fn a_line_done_before_a_restart_is_done_already_after_it_and_typed_once() {
    let mut daemon = Daemon::start_detecting();
    make(
        &mut daemon.connect(),
        proto::pane_request::Create {
            command: Some(format!("exec {}", daemon.agent_path().display())),
            ..create("p1", in_new_tab("t1"))
        },
    );
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    let mut api = daemon.api();
    api.ask(line("p1", "carry on", guards("carry-on")));
    assert_eq!(ended(&daemon, "carry-on"), ending("done", "", "", "line"));
    until("the fake agent to read the line", || heard(&daemon, "carry on") > 0, ());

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
    assert!(asked.in_flight(), "{:?}", asked.answer);

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    assert_eq!(ended(&daemon, "carry-on"), ending("refused", "guard", "state", "line"));
    assert_eq!(heard(&daemon, "carry on"), 0);
}

/// A guard on an episode is checked as the line is about to be typed, outside the pane's record.
/// One subscriber's events arrive in the order the daemon published them, so the last it heard
/// of the pane before the ending is what a client would be showing when the verb ended.
#[test]
fn a_line_refused_for_an_episode_leaves_the_panes_pending_before_its_ending_is_told() {
    let daemon = with_agent(&[], proto::AgentState::Working);
    let mut api = daemon.api();
    api.subscribe(&[api::Topic::Panes]);
    let expect = api::Expect { absent: vec!["rest".into()], ..api::Expect::default() };
    let guarded = api::Guards { expect: Some(expect), ..guards("late") };
    let asked = api.ask(line("p1", "carry on", guarded));
    assert!(asked.in_flight(), "{:?}", asked.answer);

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    let mut pending_last_told = None;
    let heard = api.event_matching("the line to end", |event| match &event.event {
        Some(api::event::Event::PaneChanged(changed)) => {
            if let Some(pane) = changed.pane.as_ref().filter(|pane| pane.pane == "p1") {
                pending_last_told = Some(pane.pending.clone());
            }
            false
        }
        Some(api::event::Event::IntentEnded(ended)) => ended.operation == "late",
        _ => false,
    });
    let Some(api::event::Event::IntentEnded(ended)) = heard.event else { unreachable!() };
    assert_eq!((ended.outcome.as_str(), ended.guard.as_str()), ("refused", "rest"), "{ended:?}");
    assert_eq!(pending_last_told, Some(Vec::new()));
}

#[test]
fn unless_pending_refuses_a_second_compaction_and_a_programs_own_replaces_the_first() {
    let daemon = with_agent(&[], proto::AgentState::Working);
    let mut api = daemon.api();
    let first = api.ask(compact("p1", "", guards("first")));
    assert!(first.in_flight(), "{:?}", first.answer);

    let unless = api::Guards { unless: vec!["pending".into()], ..guards("second") };
    let second = api.ask(compact("p1", "", unless));
    assert_eq!(second.answer.reason, "guard pending", "{:?}", second.answer);
    assert!(endings(&daemon, "first").is_empty(), "the first is still queued");

    let third = api.ask(compact("p1", "", guards("third")));
    assert!(third.in_flight(), "{:?}", third.answer);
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

/// A handoff waits for a journal that could be written: the daemon taking over reads it, and
/// would carry out what its caller was told did nothing.
#[test]
fn a_handoff_is_refused_while_a_journal_cannot_be_written() {
    let mut daemon = with_agent(&[], proto::AgentState::Idle);
    let instance = daemon.connect().welcome().instance;
    let journals = daemon.socket_path().with_extension("verbs");
    let aside = daemon.root().join("verbs-aside");
    std::fs::rename(&journals, &aside).unwrap();
    // A file where the directory goes, so that a line can be neither appended nor rewritten.
    std::fs::write(&journals, "").unwrap();
    let asked = daemon.api().ask(line("p1", "carry on", guards("carry-on")));
    let given_up = step(&asked);
    assert_eq!((given_up.outcome.as_str(), given_up.reason.as_str()), ("gave_up", "cannot"));

    let refused = daemon.replace(None);
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "{refused:?}");
    assert!(refused.reason.contains("its journal could not be written"), "{}", refused.reason);
    assert_eq!(daemon.connect().welcome().instance, instance, "the same daemon serves");

    std::fs::remove_file(&journals).unwrap();
    std::fs::rename(&aside, &journals).unwrap();
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let read = daemon.api().ask(read_operation("carry-on"));
    let told = operation_standing(&read).ending.as_ref();
    let told = told.unwrap_or_else(|| panic!("{:?}", read.answer));
    assert_eq!((told.outcome.as_str(), told.reason.as_str()), ("gave_up", "cannot"));
    assert_eq!(heard(&daemon, "carry on"), 0, "nothing was typed by either daemon");
}

fn about_operation(asked: api::api_request::Request) -> api::request::Request {
    api::request::Request::Api(api::ApiRequest { request: Some(asked) })
}

pub(crate) fn cancel(operation: &str) -> api::request::Request {
    about_operation(api::api_request::Request::Cancel(api::CancelOperation {
        operation: operation.to_string(),
    }))
}

pub(crate) fn read_operation(operation: &str) -> api::request::Request {
    about_operation(api::api_request::Request::Operation(api::ReadOperation {
        operation: operation.to_string(),
    }))
}

pub(crate) fn operation_standing(asked: &ApiAsked) -> &api::OperationStanding {
    match &asked.answer.detail {
        Some(api::answer::Detail::OperationStanding(standing)) => standing,
        _ => panic!("the answer says no operation's standing: {:?}", asked.answer),
    }
}

/// A program queues a compaction under an operation, asks again and is told it is still queued,
/// cancels it, and every subscriber hears it end `cancelled`; reading the operation then says
/// the same, and nothing is typed. The card had `api.operation` answer `none` after a cancel;
/// the design keeps the ending (`docs/contracts.md`, section 6.1), and this follows the design.
#[test]
fn a_cancelled_compaction_ends_cancelled_for_every_subscriber_and_for_its_operation() {
    let daemon = with_agent(&[], proto::AgentState::Working);
    let mut watcher = daemon.api();
    watcher.subscribe(&[api::Topic::Panes]);
    let mut program = daemon.api();

    let first = program.ask(compact("p1", "", guards("tidy")));
    assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);
    assert_eq!(first.standing().standing(), api::Standing::Queued);
    let submission = first.standing().submission;
    let again = program.ask(compact("p1", "", guards("tidy")));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.standing().standing(), api::Standing::Queued);

    let cancelled = program.ask(cancel("tidy"));
    assert_eq!(cancelled.outcome(), api::Outcome::Done, "{:?}", cancelled.answer);
    let heard = watcher.event_matching("the compaction to end", |event| {
        matches!(&event.event, Some(api::event::Event::IntentEnded(ended)) if ended.operation == "tidy")
    });
    let Some(api::event::Event::IntentEnded(ended)) = heard.event else { unreachable!() };
    assert_eq!(
        (ended.pane.as_str(), ended.verb.as_str(), ended.outcome.as_str(), ended.submission),
        ("p1", "compact", "cancelled", submission),
        "{ended:?}"
    );

    let read = program.ask(read_operation("tidy"));
    let ending = operation_standing(&read).ending.as_ref().expect("the operation's ending");
    assert_eq!(ending.outcome, "cancelled", "{:?}", read.answer);
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    assert_eq!(compactions_typed_once_idle(&daemon), 0, "a cancelled compaction is never typed");
}

/// How many compactions the agent took, once a line queued after them has been typed.
fn compactions_typed_once_idle(daemon: &Daemon) -> usize {
    let mut api = daemon.api();
    let probe = api.ask(line("p1", "probe", guards("probe")));
    assert_eq!(probe.outcome(), api::Outcome::Done, "{:?}", probe.answer);
    assert_eq!(ended(daemon, "probe"), ending("done", "", "", "line"));
    heard(daemon, "/compact")
}

/// A program that never subscribed learns how its compaction ended by reading its operation.
#[test]
fn a_program_that_never_subscribed_reads_its_compaction_done() {
    let daemon = with_agent(&[], proto::AgentState::Idle);
    let mut program = daemon.api();
    let unknown = program.ask(read_operation("tidy"));
    assert_eq!(operation_standing(&unknown).standing(), api::Standing::None);

    let asked = program.ask(compact("p1", "", guards("tidy")));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    until_some("the compaction to read done", || {
        let read = program.ask(read_operation("tidy"));
        (operation_standing(&read).standing() == api::Standing::Done).then_some(())
    });
    assert_eq!(heard(&daemon, "/compact"), 1);
}

/// A person's compaction of `p1` under `operation`, as `muster pane compact` asks for it.
fn compact_as_a_person(operation: &str) -> proto::request::Service {
    let guards = proto::pane_request::Guards {
        operation: Some(operation.to_string()),
        ..Default::default()
    };
    pane(proto::pane_request::Request::Compact(proto::pane_request::Compact {
        pane: "p1".to_string(),
        guards: Some(guards),
        ..Default::default()
    }))
}

pub(crate) fn journal(daemon: &Daemon, name: &str) -> String {
    let path = daemon.socket_path().with_extension("verbs").join(name);
    std::fs::read_to_string(path).unwrap_or_default()
}

fn a_person_is_answered_while_a_journal_is_held(fault: &str) {
    let daemon = with_agent(&[(FAULT, fault)], proto::AgentState::Working);
    let journals = daemon.socket_path().with_extension("verbs");
    std::fs::create_dir_all(&journals).unwrap();
    let hold = journals.join("asked.hold");
    std::fs::write(&hold, "").unwrap();
    daemon.api().send(line("p1", "carry on", guards("slow")));
    until_some("the journal to reach the hold", || {
        (journal(&daemon, "asked.hold") == "held").then_some(())
    });
    let mut control = daemon.connect();
    expect(&mut control, compact_as_a_person("tidy"), proto::Outcome::Done);
    make(&mut control, create("p2", in_new_tab("t2")));
    std::fs::remove_file(&hold).unwrap();
}

/// A person's request, which is bound under the session's lock, waits for no other verb's write.
#[test]
fn a_persons_request_is_answered_while_a_journal_is_written() {
    a_person_is_answered_while_a_journal_is_held("hold-at:sent");
}

#[test]
fn a_persons_request_is_answered_while_a_journal_is_rewritten() {
    a_person_is_answered_while_a_journal_is_held("fail-at:sent,hold-at:rewrite");
}

#[test]
fn a_persons_request_still_queued_when_the_daemon_stops_is_given_up_at_the_restart() {
    let mut daemon = with_agent(&[], proto::AgentState::Working);
    expect(&mut daemon.connect(), compact_as_a_person("tidy"), proto::Outcome::Done);
    until_some("the request to be written", || {
        journal(&daemon, "acting.log").contains("queued").then_some(())
    });
    daemon.kill();
    daemon.restart();
    assert_eq!(ended(&daemon, "tidy"), ending("gave_up", "restarted", "", "line"));
    assert_eq!(heard(&daemon, "/compact"), 0);
}

#[test]
fn a_persons_request_that_cannot_be_written_is_given_up_with_nothing_typed() {
    let daemon = with_agent(&[], proto::AgentState::Idle);
    let journals = daemon.socket_path().with_extension("verbs");
    std::fs::rename(&journals, daemon.root().join("verbs-aside")).unwrap();
    std::fs::write(&journals, "").unwrap();
    expect(&mut daemon.connect(), compact_as_a_person("tidy"), proto::Outcome::Done);
    assert_eq!(ended(&daemon, "tidy"), ending("gave_up", "cannot", "", "line"));
    assert_eq!(heard(&daemon, "/compact"), 0);
}

/// What waits to be written as a handoff begins is written before the new daemon reads it.
#[test]
fn a_persons_request_made_just_before_a_handoff_is_known_after_it() {
    let mut daemon = with_agent(&[], proto::AgentState::Working);
    expect(&mut daemon.connect(), compact_as_a_person("tidy"), proto::Outcome::Done);
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    assert_eq!(ended(&daemon, "tidy"), ending("gave_up", "restarted", "", "line"));
    let again = daemon.connect().ask(compact_as_a_person("tidy")).answer;
    assert_eq!(again.outcome(), proto::Outcome::Done, "a new try: {again:?}");
    until_some("the new try to be written", || {
        journal(&daemon, "asked.log").contains(r#""try_number":2"#).then_some(())
    });
}

/// A person's operations are their own: a program whose Hello gives the name `person` neither
/// reads nor cancels the compaction a person queued under the same operation.
#[test]
fn a_program_named_person_cannot_reach_a_persons_operation() {
    let daemon = with_agent(&[], proto::AgentState::Working);
    expect(&mut daemon.connect(), compact_as_a_person("tidy"), proto::Outcome::Done);
    let client = api::Client { name: "person".to_string(), version: String::new() };
    let mut program = Api::connect_as(daemon.socket_path(), client);
    let read = program.ask(read_operation("tidy"));
    assert_eq!(operation_standing(&read).standing(), api::Standing::None, "{:?}", read.answer);
    program.ask(cancel("tidy"));
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    until_some("the person's compaction to be typed", || {
        (heard(&daemon, "/compact") == 1).then_some(())
    });
}

/// A step whose record cannot be written is not taken: the verb ends `gave_up` with `cannot`,
/// having typed nothing, whichever line failed. A binding that could not be written is answered
/// at once; a line whose `started` could not be written ends as the try's ending.
#[test]
fn a_step_whose_record_cannot_be_written_is_not_taken() {
    let daemon = with_agent(&[(FAULT, "fail-at:binding")], proto::AgentState::Idle);
    let asked = daemon.api().ask(line("p1", "carry on", guards("unbound")));
    let step = step(&asked);
    assert_eq!((step.outcome.as_str(), step.reason.as_str()), ("gave_up", "cannot"));
    assert_eq!(heard(&daemon, "carry on"), 0);

    let daemon = with_agent(&[(FAULT, "fail-at:started")], proto::AgentState::Idle);
    daemon.api().send(line("p1", "carry on", guards("unstarted")));
    assert_eq!(ended(&daemon, "unstarted"), ending("gave_up", "cannot", "", "line"));
    assert_eq!(heard(&daemon, "carry on"), 0, "nothing was typed");

    let close = on_pane(Pane::Close(api::ClosePane {
        pane: "p1".to_string(),
        guards: Some(guards("unclosed")),
        ..api::ClosePane::default()
    }));
    let asked = daemon.api().ask(close);
    assert_eq!(asked.answer.reason, "gave_up cannot", "{:?}", asked.answer);
}

/// The try's binding is on the disk, and neither its send nor its ending could be written. The
/// journal is rewritten once it can be, so the next daemon does not carry out what its caller
/// was told did nothing.
#[test]
fn an_ending_that_could_not_be_written_reaches_the_journal_once_it_can_be() {
    let faults = "fail-at:sent,fail-at:ending";
    let daemon = with_agent(&[(FAULT, faults)], proto::AgentState::Idle);
    daemon.api().send(line("p1", "carry on", guards("unsent")));
    until_some("the journal to say the try was given up", || {
        let journal = daemon.socket_path().with_extension("verbs").join("asked.log");
        std::fs::read_to_string(journal).ok().filter(|journal| journal.contains("gave_up"))
    });
    assert_eq!(heard(&daemon, "carry on"), 0);
}

/// A line left unsent in the prompt is still being typed after its program was told `no_answer`.
/// The program's next try finds that work underway, and is told so at once.
#[test]
fn a_next_try_that_finds_its_line_still_being_typed_is_already_so() {
    let daemon = with_agent(&[], proto::AgentState::Idle);
    daemon.type_into("p1", "heedless");
    until_some("the agent to start discarding Returns", || {
        (heard(&daemon, "heedless") == 1).then_some(())
    });
    let mut program = daemon.api();
    let hurried = api::Guards { give_up_after_ms: 8_000, ..guards("carry-on") };
    let asked = program.ask(line("p1", "carry on", hurried));
    assert!(asked.in_flight(), "{:?}", asked.answer);
    assert_eq!(ended(&daemon, "carry-on"), ending("unknown", "no_answer", "", "line"));

    let again = program.ask(line("p1", "carry on", guards("carry-on")));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.standing().standing(), api::Standing::Started);
    assert!(again.standing().submission > asked.standing().submission, "{:?}", again.answer);
}
