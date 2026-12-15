//! The API's panes topic (MIP-10 section 4, Fencil: public-api-subscription-events-and-budgets):
//! every pane in the snapshot, and an event when one
//! appears, changes in something a client reads, or closes.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::attribution::until_reported;
use crate::persistence::until_saved;
use crate::resume::{reported, restarted};
use crate::support::*;
use api::event::Event;
use muster_harness::Input;
use proto::input_event::{self, Input as Typed};
use proto::pane_request;

/// How long a new pane may have an agent still to come, before its shell is at rest.
const AGENT_TO_COME: Duration = Duration::from_secs(30);

/// How long after a plugin changes its stored state the daemon saves it.
const PLUGIN_SAVES: Duration = Duration::from_secs(1);

fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).expect("the clock is past 1970");
    u64::try_from(since.as_millis()).expect("milliseconds fit")
}

fn subscribed(daemon: &Daemon) -> (Api, api::Snapshot) {
    let mut api = daemon.api();
    let snapshot = api.subscribe(&[api::Topic::Panes]).snapshot().clone();
    (api, snapshot)
}

fn in_snapshot<'a>(snapshot: &'a api::Snapshot, pane: &str) -> &'a api::Pane {
    let found = snapshot.panes.iter().find(|held| held.pane == pane);
    found.unwrap_or_else(|| panic!("the snapshot holds no {pane}: {snapshot:?}"))
}

/// The pane a pane event carries, appeared or changed.
fn carried(event: &api::Event) -> Option<&api::Pane> {
    match event.event.as_ref()? {
        Event::PaneAppeared(api::PaneAppeared { pane })
        | Event::PaneChanged(api::PaneChanged { pane }) => pane.as_deref(),
        _ => None,
    }
}

fn changed_to(api: &mut Api, pane: &str, state: api::PaneState) -> api::Pane {
    let event = api.event_matching(&format!("{pane} to change to {state:?}"), |event| {
        matches!(&event.event, Some(Event::PaneChanged(_)))
            && carried(event).is_some_and(|held| held.pane == pane && held.state() == state)
    });
    carried(&event).cloned().expect("a changed pane")
}

#[test]
fn a_client_sees_a_pane_appear_change_state_and_close() {
    let daemon = Daemon::start_detecting();
    let (mut api, snapshot) = subscribed(&daemon);
    assert!(snapshot.panes.is_empty(), "{snapshot:?}");
    let mut control = daemon.connect();

    make(&mut control, create("p1", in_new_tab("t1")));
    let appeared = api.event_matching("p1 to appear", |event| {
        matches!(&event.event, Some(Event::PaneAppeared(_)))
    });
    let p1 = carried(&appeared).expect("the pane");
    assert_eq!(p1.pane, "p1");
    assert!(p1.callsign.is_some() && !p1.directory.is_empty(), "{p1:?}");
    assert_eq!(
        (p1.state(), p1.harness.as_deref(), p1.hidden),
        (api::PaneState::Unknown, None, false)
    );
    assert_eq!(p1.source, appeared.source, "a pane names the daemon its event came from");

    daemon.run_agent("p1");
    changed_to(&mut api, "p1", api::PaneState::Idle);
    let before = now_ms();
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let after = now_ms();
    let working = changed_to(&mut api, "p1", api::PaneState::Working);
    assert_eq!(working.harness.as_deref(), Some("claude"));
    assert!(
        working.state_since_ms.is_some_and(|since| (before..=after).contains(&since)),
        "the agent went to work between {before} and {after}, and the API says {:?}",
        working.state_since_ms
    );

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    api.event_matching(
        "p1 to close",
        |event| matches!(&event.event, Some(Event::PaneClosed(closed)) if closed.pane == "p1"),
    );
}

/// What an agent says about itself, and what made it, reach the snapshot as typed fields.
#[test]
fn a_snapshot_carries_what_a_pane_says_and_who_made_it() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let report = pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        context_used: Some(42.0),
        context_tokens_update: Some(pane_request::report::ContextTokensUpdate::ContextTokens(
            420_000,
        )),
        model: Some("Opus".to_string()),
        effort: Some("xhigh".to_string()),
        cost_usd: Some(1.25),
        waiting: Some("a build".to_string()),
        session: Some("s-1".to_string()),
        ..Default::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);
    make(&mut control, helper("p2", "p1", in_new_hidden_tab("t2")));

    let (_api, snapshot) = subscribed(&daemon);

    let p1 = in_snapshot(&snapshot, "p1");
    let facts = p1.facts.clone().unwrap_or_default();
    assert_eq!(
        (
            facts.context_used,
            facts.context_tokens,
            facts.model.as_str(),
            facts.effort.as_str(),
            facts.cost_usd
        ),
        (Some(42.0), Some(420_000), "Opus", "xhigh", Some(1.25)),
        "{p1:?}"
    );
    assert_eq!(p1.wait.as_ref().map(|wait| wait.reason.as_str()), Some("a build"));
    assert_eq!(p1.session.as_deref(), Some("s-1"));
    assert!(p1.session_transcript.is_none());
    assert_eq!(p1.state(), api::PaneState::Waiting, "idle, having said what it waits on");
    assert_eq!(p1.adapter(), api::Adapter::Reporting);
    let p2 = in_snapshot(&snapshot, "p2");
    assert_eq!((p2.parent.as_deref(), p2.hidden), (Some("p1"), true), "{p2:?}");
}

pub(crate) fn transcript_arguments(session: &str, directory: &str, path: &str) -> String {
    format!(
        "--agent claude --session-id {session} --session-transcript {path} \
         --session-directory {directory}"
    )
}

pub(crate) fn current_pane(daemon: &Daemon, pane: &str) -> api::Pane {
    in_snapshot(&subscribed(daemon).1, pane).clone()
}

#[test]
fn a_session_transcript_requires_the_panes_hook_and_directory() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let (mut api, initial) = subscribed(&daemon);
    let cwd = &in_snapshot(&initial, "p1").directory;
    let path = "/transcripts/hook.jsonl";
    let args = transcript_arguments("s-1", &format!("{cwd}/./"), path);

    daemon.type_into("p1", &format!("hook {args}"));
    assert_eq!(until_reported(&daemon, 1)[0], "hook 0");
    let expected = api::SessionTranscript {
        session_id: "s-1".into(),
        path: path.into(),
        directory: cwd.clone(),
    };
    let changed = api.event_matching("the session transcript", |event| {
        carried(event).is_some_and(|p| p.session_transcript.is_some())
    });
    let changed = carried(&changed).unwrap();
    assert_eq!(changed.session.as_deref(), Some("s-1"));
    assert_eq!(changed.session_transcript.as_ref(), Some(&expected));
    assert_eq!(current_pane(&daemon, "p1").session_transcript, Some(expected.clone()));

    daemon.type_into("p1", &format!("hook {args}"));
    assert_eq!(until_reported(&daemon, 2)[1], "hook 0");
    let barrier = api.ask(read_pane("p1", None));
    assert!(barrier.events.iter().all(|event| carried(event).is_none()), "{:?}", barrier.events);

    for (index, (source, directory, path, status)) in [
        ("hook", "/wrong-cwd", "/transcripts/wrong.jsonl", "hook 0"),
        ("hook", cwd.as_str(), "relative.jsonl", "hook 0"),
        ("nested", cwd.as_str(), "/transcripts/nested.jsonl", "nested 1"),
    ]
    .into_iter()
    .enumerate()
    {
        let args = transcript_arguments("s-1", directory, path);
        daemon.type_into("p1", &format!("{source} {args}"));
        assert_eq!(until_reported(&daemon, index + 3)[index + 2], status);
        assert_eq!(current_pane(&daemon, "p1").session_transcript, Some(expected.clone()));
    }

    // A control client can report the session ID, as before.
    let report = pane_request::Report {
        pane: "p1".into(),
        harness: "claude".into(),
        session: Some("s-2".into()),
        session_transcript: Some(proto::SessionTranscript {
            session_id: "s-2".into(),
            path: "/transcripts/unattributed.jsonl".into(),
            directory: cwd.clone(),
        }),
        ..Default::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);
    let replaced = api.event_matching("the next session", |event| {
        carried(event).is_some_and(|p| p.session.as_deref() == Some("s-2"))
    });
    assert!(carried(&replaced).unwrap().session_transcript.is_none());

    let args = transcript_arguments("s-3", cwd, path);
    daemon.type_into("p1", &format!("hook {args}"));
    assert_eq!(until_reported(&daemon, 6)[5], "hook 0");
    assert!(current_pane(&daemon, "p1").session_transcript.is_some());
    daemon.type_into("p1", "hook --agent claude --context-cleared");
    assert_eq!(until_reported(&daemon, 7)[6], "hook 0");
    assert!(current_pane(&daemon, "p1").session_transcript.is_none());
}

#[test]
fn a_live_handoff_keeps_provenance_and_a_cold_restart_gets_a_new_report() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let cwd = current_pane(&daemon, "p1").directory;
    let args = transcript_arguments("s-1", &cwd, "/transcripts/live.jsonl");
    daemon.type_into("p1", &format!("hook {args}"));
    assert_eq!(until_reported(&daemon, 1)[0], "hook 0");
    let kept = current_pane(&daemon, "p1").session_transcript.expect("reported provenance");
    until_saved(&daemon, "s-1");

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert_eq!(current_pane(&daemon, "p1").session_transcript, Some(kept.clone()));

    let mut control = daemon.connect();
    let _control = restarted(&mut daemon, &mut control);
    daemon.until_agent("p1", proto::AgentState::Idle);
    let resumed = current_pane(&daemon, "p1");
    assert_eq!(resumed.session.as_deref(), Some("s-1"));
    assert!(resumed.session_transcript.is_none());

    daemon.type_into("p1", &format!("hook {args}"));
    assert_eq!(until_reported(&daemon, 2)[1], "hook 0");
    assert_eq!(current_pane(&daemon, "p1").session_transcript, Some(kept));
    let next = daemon.root().join("project");
    std::fs::create_dir(&next).unwrap();
    let next = canonical(&next).display().to_string();
    daemon.type_into("p1", &format!("cd {next}"));
    until("the agent to change directory", || current_pane(&daemon, "p1").directory == next, ());
    assert!(current_pane(&daemon, "p1").session_transcript.is_none());

    let args = transcript_arguments("s-1", &next, "/transcripts/live.jsonl");
    daemon.type_into("p1", &format!("hook {args}"));
    assert_eq!(until_reported(&daemon, 3)[2], "hook 0");
    assert!(current_pane(&daemon, "p1").session_transcript.is_some());
    daemon.type_into("p1", "quit");
    until("the agent to leave", || current_pane(&daemon, "p1").harness.is_none(), ());
    assert!(current_pane(&daemon, "p1").session_transcript.is_none());
}

/// A pane is made before it is placed, and a client hears of it once it is in its tab, so a helper
/// made into a hidden tab never reads as shown.
#[test]
fn a_helper_made_hidden_appears_hidden() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let (mut api, _) = subscribed(&daemon);

    make(&mut control, helper("p2", "p1", in_new_hidden_tab("t2")));

    let appeared = api.event_matching("p2 to appear", |event| {
        matches!(&event.event, Some(Event::PaneAppeared(_)))
            && carried(event).is_some_and(|held| held.pane == "p2")
    });
    let p2 = carried(&appeared).expect("the pane");
    assert!(p2.hidden, "a hidden helper appeared as shown: {p2:?}");
}

/// A harness redraws its title while it works, so a title is carried but never news on its own.
/// Proved without waiting: every pane event up to the rename that followed a new title changed
/// something else, and the rename's carries the title.
#[test]
fn a_title_alone_raises_no_event_and_the_next_one_carries_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let (mut api, subscribed_to) = subscribed(&daemon);
    let mut last = in_snapshot(&subscribed_to, "p1").clone();

    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "p1",
        Typed::Send(input_event::Send {
            text: "printf '\\033]0;spun\\007'".to_string(),
            enter: true,
            ..Default::default()
        }),
    );
    until(
        "the daemon to hold p1's new title",
        || {
            snapshot(&mut control)
                .panes
                .iter()
                .any(|held| held.pane == "p1" && held.title == "spun")
        },
        || "it never did".to_string(),
    );
    let rename = pane_request::Rename { pane: "p1".to_string(), name: Some("named".to_string()) };
    expect(&mut control, pane(pane_request::Request::Rename(rename)), proto::Outcome::Done);

    loop {
        let event = api.event_matching("a pane event", |event| carried(event).is_some());
        let now = carried(&event).cloned().expect("a pane");
        assert_ne!(
            api::Pane { title: last.title.clone(), ..now.clone() },
            last,
            "an event changed nothing but the title"
        );
        if now.name.as_deref() == Some("named") {
            assert_eq!(now.title, "spun", "the rename's event lost the title: {now:?}");
            break;
        }
        last = now;
    }
}

/// A resumed agent still in the same state keeps the date the previous daemon recorded.
#[test]
fn a_restarted_daemon_keeps_when_the_resumed_agent_came_to_rest() {
    let (mut daemon, mut control) = reported("", "s-1");
    let before = current_pane(&daemon, "p1");
    assert!(before.rest.is_some(), "{before:?}");
    let _control = restarted(&mut daemon, &mut control);
    daemon.until_agent("p1", proto::AgentState::Idle);

    let (mut api, snapshot) = subscribed(&daemon);
    let p1 = in_snapshot(&snapshot, "p1");
    assert_eq!(p1.state(), api::PaneState::Idle, "{p1:?}");
    assert_eq!(p1.state_since_ms, before.state_since_ms);
    assert_eq!(p1.rest, before.rest);

    daemon.set_agent_state("p1", proto::AgentState::Working);
    let working = changed_to(&mut api, "p1", api::PaneState::Working);
    assert!(working.state_since_ms.is_some(), "a change the daemon saw has a time: {working:?}");
}

#[test]
fn a_handoff_keeps_since_for_the_next_subscription() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let (_api, before) = subscribed(&daemon);
    let since = in_snapshot(&before, "p1").state_since_ms;
    assert!(since.is_some(), "{before:?}");

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let (_api, after) = subscribed(&daemon);
    assert_eq!(in_snapshot(&after, "p1").state_since_ms, since, "the handoff lost when work began");
}

#[test]
fn rest_spans_done_and_idle_and_is_kept_through_handoff() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let (mut api, initial) = subscribed(&daemon);
    let p1 = in_snapshot(&initial, "p1");
    assert_eq!(p1.state(), api::PaneState::Idle);
    let first = p1.rest.expect("an idle agent is at rest");

    daemon.set_agent_state("p1", proto::AgentState::Working);
    let working = changed_to(&mut api, "p1", api::PaneState::Working);
    assert_eq!(working.rest, None, "{working:?}");

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    let done = changed_to(&mut api, "p1", api::PaneState::Done);
    let finished = done.rest.expect("a finished agent is at rest");
    assert!(finished.number > first.number);
    assert_eq!(Some(finished.since_ms), done.state_since_ms);

    let since_ms = done.state_since_ms.expect("a state has a time");
    until("the clock to move past the finish", || now_ms() > since_ms, ());
    let seen = pane(pane_request::Request::Seen(pane_request::Seen { panes: vec!["p1".into()] }));
    expect(&mut control, seen, proto::Outcome::Done);
    let idle = changed_to(&mut api, "p1", api::PaneState::Idle);
    assert!(idle.state_since_ms > done.state_since_ms);
    assert_eq!(idle.rest, Some(finished));

    let wait = pane_request::Report {
        pane: "p1".into(),
        waiting: Some("a build".into()),
        ..Default::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(wait)), proto::Outcome::Done);
    let waiting = changed_to(&mut api, "p1", api::PaneState::Waiting);
    assert_eq!(waiting.rest, None);
    let declared = waiting.wait.expect("the declared wait");
    assert_eq!(declared.reason, "a build");
    assert_eq!(declared.source(), api::pane_wait::Source::Declared);

    let clear_wait = pane_request::Report {
        pane: "p1".into(),
        waiting: Some(String::new()),
        ..Default::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(clear_wait)), proto::Outcome::Done);
    let after_wait = changed_to(&mut api, "p1", api::PaneState::Idle);
    let rested = after_wait.rest.expect("the agent returned to rest");
    assert!(rested.number > finished.number);
    assert_eq!(after_wait.wait, None);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let (_api, after_handoff) = subscribed(&daemon);
    assert_eq!(in_snapshot(&after_handoff, "p1").rest, Some(rested));
}

#[test]
fn a_late_compaction_report_corrects_the_turn_handed_over() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let mut create_pane = create("p1", in_new_tab("t1"));
    create_pane.command = Some(daemon.agent_path().display().to_string());
    make(&mut control, create_pane);
    daemon.until_agent("p1", proto::AgentState::Idle);

    let report = pane_request::Report {
        pane: "p1".into(),
        harness: "claude".into(),
        state: Some(proto::AgentState::Working.into()),
        ..Default::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(report.clone())), proto::Outcome::Done);
    let turn = until_some("the untyped turn", || current_pane(&daemon, "p1").turn);
    assert_eq!(turn.by(), api::pane_turn::By::Unknown);
    assert!(current_pane(&daemon, "p1").work.is_some());

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert_eq!(current_pane(&daemon, "p1").turn, Some(turn));
    let compacting = pane_request::Report { compacting: true, state: None, ..report };
    expect(
        &mut daemon.connect(),
        pane(pane_request::Request::Report(compacting)),
        proto::Outcome::Done,
    );
    let corrected = current_pane(&daemon, "p1");
    assert_eq!(
        corrected.turn,
        Some(api::PaneTurn { by: api::pane_turn::By::Chore.into(), ..turn })
    );
    assert_eq!(corrected.work, None);
}

/// Passes the time in which an agent may come to `pane`, and returns the rest its shell is then at.
fn until_at_rest(daemon: &Daemon, pane: &str) -> api::PaneEpisode {
    daemon.advance(AGENT_TO_COME);
    until_some("the daemon to see the shell at rest", || {
        let shell = current_pane(daemon, pane);
        shell.rest.filter(|_| shell.state_source() == api::StateSource::Process)
    })
}

#[test]
fn a_shells_rest_episode_survives_restart_and_handoff() {
    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let rested = until_at_rest(&daemon, "p1");
    let p1 = current_pane(&daemon, "p1");
    assert_eq!(p1.harness, None);
    assert_eq!(p1.in_reach, None);
    assert_eq!(p1.can, None);
    until_saved(&daemon, "\"rest\"");
    let _control = restarted(&mut daemon, &mut control);
    assert_eq!(until_at_rest(&daemon, "p1"), rested);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    daemon.settle();
    assert_eq!(current_pane(&daemon, "p1").rest, Some(rested));
}

#[test]
fn a_pane_closed_last_record_includes_the_latest_accepted_input() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        (
            "init.lua",
            r#"muster.on("pane.closed", function(ev) muster.store:set("input", ev.last.last_input_at_ms or "missing") end)"#,
        ),
    ];
    let daemon =
        Daemon::start_held_with_plugins(env!("CARGO_BIN_EXE_muster-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_at_rest(&daemon, "p1");
    assert_eq!(current_pane(&daemon, "p1").last_input_at_ms, None);
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "p1",
        Typed::Send(input_event::Send { text: "quiet text".into(), ..Default::default() }),
    );
    until_text(&mut control, "p1", "quiet text");
    let accepted = current_pane(&daemon, "p1").last_input_at_ms.unwrap();
    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    daemon.advance(PLUGIN_SAVES);
    let state = crate::plugins::saved_when(&daemon, "fixture", "the close listener", |file| {
        !file["global"]["input"].is_null()
    });
    assert_eq!(state["global"]["input"].as_u64(), Some(accepted));
}

#[test]
fn last_input_at_ms_updates_on_accepted_input_and_survives_handoff() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        (
            "init.lua",
            r#"
muster.on("pane.changed", function() muster.store:set("heard", true) end)
muster.action("arm", { title = "Start observing input", pane = "required" }, function()
  muster.store:delete("heard")
  return {}
end)
muster.action("inspect", { title = "Inspect accepted input", pane = "required" }, function(ctx)
  assert(not muster.store:get("heard"), "typing published pane.changed")
  return { text = tostring(ctx.pane.last_input_at_ms) }
end)
"#,
        ),
    ];
    let mut daemon =
        Daemon::start_held_with_plugins(env!("CARGO_BIN_EXE_muster-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let rested = until_at_rest(&daemon, "p1");
    let run = |name: &str| {
        let result = daemon.api().ask(api::request::Request::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunAction(api::RunPluginAction {
                action: format!("fixture.{name}"),
                pane: Some("p1".to_string()),
                ..Default::default()
            })),
        }));
        let Some(api::answer::Detail::PluginActionOutcome(result)) = result.answer.detail else {
            panic!("the plugin did not answer: {:?}", result.answer);
        };
        assert_eq!(result.exit, 0, "{}", result.stderr);
        result
    };
    plugins_settled(&mut control, "fixture");
    run("arm");
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);
    let (mut api, before) = subscribed(&daemon);
    assert_eq!(in_snapshot(&before, "p1").last_input_at_ms, None, "no input accepted yet");

    daemon.advance(Duration::from_secs(1));
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "p1",
        Typed::Send(input_event::Send {
            text: "muster-accepted-input".to_string(),
            ..Default::default()
        }),
    );
    until_text(&mut control, "p1", "muster-accepted-input");
    let recorded = current_pane(&daemon, "p1").last_input_at_ms.expect("snapshot carries input");
    assert_eq!(recorded, rested.since_ms + 1000, "dated a second after the shell came to rest");
    let barrier = api.ask(read_pane("p1", None));
    assert!(barrier.events.iter().all(|event| carried(event).is_none()), "{:?}", barrier.events);
    plugins_settled(&mut control, "fixture");
    assert_eq!(run("inspect").stdout, recorded.to_string());

    let quiet = pane(pane_request::Request::Quiet(pane_request::Quiet {
        pane: "p1".to_string(),
        quiet: true,
    }));
    let asked = expect(&mut watcher, quiet, proto::Outcome::Done);
    let changes: Vec<_> = asked
        .events
        .iter()
        .filter_map(|event| match &event.event {
            Some(proto::event::Event::PaneChanged(change)) => change.pane.as_ref(),
            _ => None,
        })
        .collect();
    assert_eq!(changes.len(), 1, "typing published another pane change: {changes:?}");
    assert!(changes[0].quiet);
    assert_eq!(changes[0].last_input_at_ms, Some(recorded));
    let quiet_event = api.event_matching("p1 to become quiet with its input timestamp", |event| {
        carried(event).is_some_and(|p| p.pane == "p1" && p.quiet && p.last_input_at_ms.is_some())
    });
    assert_eq!(carried(&quiet_event).unwrap().last_input_at_ms, Some(recorded));

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let (_api, after_handoff) = subscribed(&daemon);
    assert_eq!(
        in_snapshot(&after_handoff, "p1").last_input_at_ms,
        Some(recorded),
        "handoff lost last_input_at_ms"
    );
}

#[test]
fn metadata_change_preserves_the_latest_accepted_input() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");

    let mut input = Input::connect(daemon.socket_path());
    for text in ["muster-accepted", "-input"] {
        input.send(
            "p1",
            Typed::Send(input_event::Send { text: text.to_string(), ..Default::default() }),
        );
        until_text(&mut control, "p1", text);
    }

    let (mut api, snap) = subscribed(&daemon);
    let snap_ts =
        in_snapshot(&snap, "p1").last_input_at_ms.expect("snapshot carries live timestamp");

    let quiet = pane(pane_request::Request::Quiet(pane_request::Quiet {
        pane: "p1".to_string(),
        quiet: true,
    }));
    expect(&mut control, quiet, proto::Outcome::Done);
    let changed = api.event_matching("p1 to become quiet", |event| {
        carried(event).is_some_and(|p| p.pane == "p1" && p.quiet)
    });
    let after_ts =
        carried(&changed).unwrap().last_input_at_ms.expect("quiet event keeps timestamp");
    assert!(
        after_ts >= snap_ts,
        "quiet change rolled last_input_at_ms back from {snap_ts} to {after_ts}"
    );
}

/// A plain shell's pane is announced with the state source detection's first look will give it,
/// so that look is no event of its own: a subscriber that has heard the pane appear hears
/// nothing more of it until something changes. A pane started with an agent can have a hook or
/// the screen report first, which is a real change and is announced.
#[test]
fn a_plain_shells_pane_appears_with_its_state_source_and_no_change_follows() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let (mut api, _) = subscribed(&daemon);

    make(&mut control, create("p1", in_new_tab("t1")));
    let appeared = api.event_matching("p1 to appear", |event| {
        matches!(&event.event, Some(Event::PaneAppeared(_)))
            && carried(event).is_some_and(|held| held.pane == "p1")
    });
    let p1 = carried(&appeared).expect("the pane");
    assert_eq!(p1.state_source(), api::StateSource::Process, "{p1:?}");

    // Output for detection to look at, then a rename to mark where to stop listening.
    until_text(&mut control, "p1", "$");
    Input::connect(daemon.socket_path()).send(
        "p1",
        Typed::Send(input_event::Send {
            text: "echo looked-at".to_string(),
            enter: true,
            ..Default::default()
        }),
    );
    until_text(&mut control, "p1", "looked-at");
    let rename = pane_request::Rename { pane: "p1".to_string(), name: Some("named".to_string()) };
    expect(&mut control, pane(pane_request::Request::Rename(rename)), proto::Outcome::Done);

    let next = api.event_matching("p1's next event", |event| {
        carried(event).is_some_and(|held| held.pane == "p1")
    });
    let now = carried(&next).expect("the pane");
    assert_eq!(now.name.as_deref(), Some("named"), "an event came before the rename: {now:?}");
}
