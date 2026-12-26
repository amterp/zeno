//! A prompt a person hands an agent to be typed once it is ready: a send held until the agent is
//! idle at an empty prompt (`Send.when_idle`), and a new pane's first prompt (`Create.prompt`).
//! Both are answered once the daemon holds them, and typed as a plugin's ready line is.

use serde_json::Value;
use std::time::Duration;

use crate::support::*;

fn held_send(pane: &str, text: &str) -> proto::request::Service {
    on_send(proto::pane_request::Send {
        pane: pane.to_string(),
        text: text.to_string(),
        when_idle: true,
        ..proto::pane_request::Send::default()
    })
}

fn on_send(send: proto::pane_request::Send) -> proto::request::Service {
    pane(proto::pane_request::Request::Send(send))
}

/// How many times the fake agent has read `line`.
fn heard(daemon: &Daemon, line: &str) -> usize {
    let heard = std::fs::read_to_string(daemon.root().join("home/fake-agent-heard"));
    heard.unwrap_or_default().lines().filter(|heard| *heard == line).count()
}

fn until_heard(daemon: &Daemon, line: &str) {
    until_some(&format!("the agent to read {line:?}"), || (heard(daemon, line) > 0).then_some(()));
}

/// The daemon's log records of `event`.
fn logged(daemon: &Daemon, event: &str) -> Vec<Value> {
    std::fs::read_to_string(daemon.root().join("daemon.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|record| record["event"] == event)
        .collect()
}

/// A pane `p1` running the fake agent, in `state`.
fn with_agent(state: proto::AgentState) -> Daemon {
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", state);
    daemon
}

/// A pane `p1` made to run the fake agent, with `prompt` as its first prompt.
fn made_with_prompt(daemon: &Daemon, arguments: &str, prompt: &str) {
    let command = format!("{}{arguments}", daemon.agent_path().display());
    let create = proto::pane_request::Create {
        command: Some(command),
        prompt: Some(prompt.to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut daemon.connect(), create);
}

#[test]
fn a_send_held_while_its_agent_works_is_typed_once_the_agent_is_idle() {
    let daemon = with_agent(proto::AgentState::Working);
    let mut control = daemon.connect();
    expect(&mut control, held_send("p1", "carry on with the parser"), proto::Outcome::Done);
    assert_eq!(heard(&daemon, "carry on with the parser"), 0, "typed into an agent at work");

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    until_heard(&daemon, "carry on with the parser");
    assert_eq!(heard(&daemon, "carry on with the parser"), 1);
}

#[test]
fn a_send_of_several_lines_arrives_whole() {
    let daemon = with_agent(proto::AgentState::Idle);
    let mut control = daemon.connect();
    let text = "first, read the brief\nthen plan the work\nthen report back";
    expect(&mut control, held_send("p1", text), proto::Outcome::Done);
    until_heard(&daemon, "then report back");
    for line in text.lines() {
        assert_eq!(heard(&daemon, line), 1, "{line:?}");
    }
}

#[test]
fn a_held_send_is_refused_when_nothing_could_take_it() {
    let daemon = with_agent(proto::AgentState::Working);
    let mut control = daemon.connect();
    make(&mut control, create("p2", in_new_tab("t2")));

    let shell = expect(&mut control, held_send("p2", "hello"), proto::Outcome::Refused);
    assert!(shell.answer.reason.contains("runs no agent"), "{}", shell.answer.reason);

    let blank = expect(&mut control, held_send("p1", "  \n "), proto::Outcome::Refused);
    assert!(blank.answer.reason.contains("empty"), "{}", blank.answer.reason);

    let keys = on_send(proto::pane_request::Send {
        pane: "p1".to_string(),
        text: "hello".to_string(),
        keys: vec!["down".to_string()],
        when_idle: true,
        ..proto::pane_request::Send::default()
    });
    let keys = expect(&mut control, keys, proto::Outcome::Refused);
    assert!(keys.answer.reason.contains("no other keys"), "{}", keys.answer.reason);

    expect(&mut control, held_send("p1", "first"), proto::Outcome::Done);
    let second = expect(&mut control, held_send("p1", "second"), proto::Outcome::Refused);
    assert!(second.answer.reason.contains("already has a line"), "{}", second.answer.reason);

    expect(&mut control, held_send("p9", "hello"), proto::Outcome::NotThere);
}

#[test]
fn a_first_prompt_is_typed_once_the_agent_it_starts_is_idle() {
    let daemon = Daemon::start_detecting();
    made_with_prompt(&daemon, "", "read brief.md and start");
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    until_heard(&daemon, "read brief.md and start");
    assert_eq!(heard(&daemon, "read brief.md and start"), 1);
}

#[test]
fn a_first_prompt_waits_out_a_startup_dialog() {
    let daemon = Daemon::start_detecting();
    made_with_prompt(&daemon, " dialog", "read brief.md and start");
    daemon.until_agent_started("p1", proto::AgentState::Blocked);
    assert_eq!(heard(&daemon, "read brief.md and start"), 0, "typed into a dialog");

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    until_heard(&daemon, "read brief.md and start");
    assert_eq!(heard(&daemon, "read brief.md and start"), 1);
}

#[test]
fn a_first_prompt_that_opens_a_dialog_was_taken() {
    let daemon = Daemon::start_held();
    made_with_prompt(&daemon, "", "blocked");
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    daemon.advance(Duration::from_secs(1));
    until_heard(&daemon, "blocked");
    daemon.until_agent("p1", proto::AgentState::Blocked);
    daemon.advance(Duration::from_secs(6));
    assert_eq!(logged(&daemon, "plugin.line.taken").len(), 1);
    assert!(logged(&daemon, "pane.prompt.dropped").is_empty());
}

#[test]
fn a_first_prompt_waits_for_a_rename_to_reach_the_agent() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let create = proto::pane_request::Create {
        command: Some(format!("{} dialog unechoed", daemon.agent_path().display())),
        prompt: Some("read brief.md and start".to_string()),
        name: Some("builder".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    daemon.until_agent_started("p1", proto::AgentState::Blocked);
    daemon.type_into("p1", "deaf 600");
    until_text(&mut control, "p1", "tick 1");
    daemon.end_turn_unasked();
    daemon.until_agent("p1", proto::AgentState::Idle);

    daemon.advance(Duration::from_secs(3));
    assert_eq!(logged(&daemon, "session.name.typed").len(), 1);
    daemon.advance(Duration::from_secs(1));
    daemon.advance(Duration::from_secs(2));
    assert_eq!(logged(&daemon, "plugin.line.typed").len(), 0, "queued behind an unobserved rename");

    daemon.hear_again_unasked();
    until_heard(&daemon, "/rename builder");
    until_text(&mut control, "p1", "tick 2");
    daemon.advance(Duration::from_secs(1));
    until_heard(&daemon, "read brief.md and start");
    assert_eq!(heard(&daemon, "read brief.md and start"), 1);
}

#[test]
fn a_first_prompt_is_dropped_when_someone_starts_the_first_turn() {
    let daemon = Daemon::start_held();
    made_with_prompt(&daemon, " dialog", "read brief.md and start");
    daemon.until_agent_started("p1", proto::AgentState::Blocked);
    daemon.set_agent_state("p1", proto::AgentState::Idle);

    daemon.set_agent_state("p1", proto::AgentState::Working);
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    daemon.advance(Duration::from_secs(4));
    assert_eq!(logged(&daemon, "pane.prompt.dropped").len(), 1);
    assert_eq!(logged(&daemon, "plugin.line.typed").len(), 0);
}

#[test]
fn a_first_prompt_is_dropped_and_said_when_its_pane_closes_first() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let create = proto::pane_request::Create {
        command: Some("sleep 600".to_string()),
        prompt: Some("never typed".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    let dropped = until_some("the first prompt to be said dropped", || {
        logged(&daemon, "pane.prompt.dropped").into_iter().next()
    });
    assert_eq!(dropped["pane"], "p1");
    assert_eq!(dropped["asker"], "first_prompt");
}

#[test]
fn a_first_prompt_without_a_command_or_with_nothing_in_it_makes_no_pane() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let bare = proto::pane_request::Create {
        prompt: Some("hello".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    let refused = expect(&mut control, create_request(bare), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("no command"), "{}", refused.answer.reason);

    let blank = proto::pane_request::Create {
        command: Some("sleep 600".to_string()),
        prompt: Some(" \n".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    let refused = expect(&mut control, create_request(blank), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("empty"), "{}", refused.answer.reason);
    assert!(snapshot(&mut control).panes.is_empty());
}

#[test]
fn a_first_prompt_is_dropped_when_its_run_command_exits_before_an_agent_starts() {
    for command in ["false", "true"] {
        let daemon = Daemon::start_detecting();
        let mut control = daemon.connect();
        let create = proto::pane_request::Create {
            command: Some(command.to_string()),
            prompt: Some("initial task".to_string()),
            ..create("p1", in_new_tab("t1"))
        };
        make(&mut control, create);
        let dropped = until_some("the first prompt to be dropped when --run ends", || {
            logged(&daemon, "pane.prompt.dropped").into_iter().next()
        });
        assert_eq!(dropped["pane"], "p1");
        assert_eq!(dropped["asker"], "first_prompt");

        // Starting an agent manually in the shell afterwards must not receive the dropped prompt.
        daemon.run_agent("p1");
        daemon.type_into("p1", "sentinel");
        until_heard(&daemon, "sentinel");
        assert_eq!(
            heard(&daemon, "initial task"),
            0,
            "dropped first prompt from `--run {command}` was typed into a later agent"
        );
    }
}

#[test]
fn a_first_prompt_is_kept_when_restarting_the_agent_ends_its_run_command() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let create = proto::pane_request::Create {
        command: Some(format!("{} dialog --model opus", daemon.agent_path().display())),
        prompt: Some("initial task".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    daemon.until_agent_started("p1", proto::AgentState::Blocked);
    assert_eq!(heard(&daemon, "initial task"), 0, "typed while blocked");

    // Report a session so the agent can be restarted while the first prompt is still held.
    let report = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        session: Some("s-first-prompt".to_string()),
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    crate::persistence::until_saved(&daemon, "s-first-prompt");

    // Restarting ends the `--run` command (emitting RunEnded) and resumes the agent in its
    // session without `dialog`, so it starts idle and should receive the held first prompt.
    let restart = proto::pane_request::Restart {
        pane: "p1".to_string(),
        env: std::collections::HashMap::new(),
        refuse_with_draft: false,
    };
    expect(
        &mut control,
        pane(proto::pane_request::Request::Restart(restart)),
        proto::Outcome::Done,
    );

    daemon.until_agent("p1", proto::AgentState::Idle);
    until_heard(&daemon, "initial task");
    assert_eq!(heard(&daemon, "initial task"), 1);
    assert!(logged(&daemon, "pane.prompt.dropped").is_empty());
}

/// A pane at its shell, still holding its first prompt: its agent was restarted while at a startup
/// dialog, and the resume started nothing. The agent can be started by hand again.
fn prompt_held_after_a_failed_restart() -> (Daemon, Control) {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let create = proto::pane_request::Create {
        command: Some(format!("{} dialog --model opus", daemon.agent_path().display())),
        prompt: Some("initial task".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    daemon.until_agent_started("p1", proto::AgentState::Blocked);

    let report = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        session: Some("s-gone-prompt".to_string()),
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    crate::persistence::until_saved(&daemon, "s-gone-prompt");

    // Remove the fake agent before restarting so the typed resume command fails at the shell.
    let program = daemon.agent_path();
    let agent = std::fs::read_link(&program).expect("the fake agent is a link");
    std::fs::remove_file(&program).expect("the test removes the agent's program");
    let restart = proto::pane_request::Restart {
        pane: "p1".to_string(),
        env: std::collections::HashMap::new(),
        refuse_with_draft: false,
    };
    expect(
        &mut control,
        pane(proto::pane_request::Request::Restart(restart)),
        proto::Outcome::Done,
    );
    until_some("the shell to say the resume started nothing", || {
        let screen = screen_text(&mut control, "p1");
        (screen.contains("not found") || screen.contains("No such file")).then_some(())
    });
    std::os::unix::fs::symlink(&agent, &program).expect("restore the fake agent link");
    (daemon, control)
}

#[test]
fn a_first_prompt_is_dropped_when_a_restarted_agent_does_not_come_back() {
    let (daemon, _control) = prompt_held_after_a_failed_restart();

    // Once the wait for the restarted agent expires, the held first prompt must be dropped too.
    daemon.advance(crate::resume::RESUME_KEPT);
    let dropped = until_some(
        "the first prompt to be dropped when the restarted agent never came back",
        || logged(&daemon, "pane.prompt.dropped").into_iter().next(),
    );
    assert_eq!(dropped["pane"], "p1");
    assert_eq!(dropped["asker"], "first_prompt");

    // A later agent started by hand in the same pane must not receive the dropped first prompt.
    daemon.run_agent("p1");
    daemon.type_into("p1", "sentinel");
    until_heard(&daemon, "sentinel");
    assert_eq!(heard(&daemon, "initial task"), 0);
}

/// The prompt was written for the agent the pane was made with, not for another harness somebody
/// starts there by hand.
#[test]
fn a_first_prompt_is_dropped_when_another_harness_starts_after_a_failed_restart() {
    first_prompt_is_dropped_for_another_harness(false);
}

#[test]
fn a_first_prompt_is_dropped_when_another_harness_reports_its_session_first() {
    first_prompt_is_dropped_for_another_harness(true);
}

fn first_prompt_is_dropped_for_another_harness(reports_session_first: bool) {
    let (daemon, mut control) = prompt_held_after_a_failed_restart();
    let overrides = daemon.root().join("home/.zeno/agent-detection");
    let manifest = zeno_harness::fake_agent_manifest("codex");
    std::fs::write(overrides.join("codex.toml"), manifest).unwrap();
    let load = session(proto::session_request::Request::SendManifests(proto::SendManifests {
        engine: 0,
        manifests: Vec::new(),
    }));
    let loaded = control.ask(load);
    assert!(
        matches!(loaded.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo),
        "{}",
        loaded.answer.reason
    );
    let codex = daemon.agent_path().with_file_name("codex");
    std::os::unix::fs::symlink(zeno_harness::FAKE_AGENT, &codex).unwrap();

    if reports_session_first {
        assert_eq!(snapshot(&mut control).panes[0].harness, None);
        let report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "codex".to_string(),
            session: Some("s-other-harness".to_string()),
            ..Default::default()
        };
        expect(
            &mut control,
            pane(proto::pane_request::Request::Report(report)),
            proto::Outcome::Done,
        );
        let pane = snapshot(&mut control).panes.remove(0);
        assert!(pane.pending.is_empty(), "the early report must drop the prompt");
    }

    daemon.type_into("p1", &codex.display().to_string());
    until_some("codex to be found in the pane", || {
        (snapshot(&mut control).panes[0].harness.as_deref() == Some("codex")).then_some(())
    });
    until_text(&mut control, "p1", "PROBE-STATE:IDLE");
    daemon.advance(Duration::from_secs(3));
    crate::detection::until_detected(&mut control, "p1", Some("codex"), proto::AgentState::Idle);

    let dropped = until_some("the first prompt to be dropped for the other harness", || {
        logged(&daemon, "pane.prompt.dropped").into_iter().next()
    });
    assert_eq!(dropped["asker"], "first_prompt");
    let pane = snapshot(&mut control).panes.remove(0);
    assert!(pane.pending.is_empty(), "{:?}", pane.pending);
    daemon.type_into("p1", "sentinel");
    until_heard(&daemon, "sentinel");
    assert_eq!(heard(&daemon, "initial task"), 0);
}

/// The daemon cannot tell a fresh agent of the same harness from the resumed one behind a wrapper
/// that hides its session, so it gives either the task rather than lose it.
#[test]
fn a_first_prompt_is_kept_when_the_same_harness_starts_after_a_failed_restart() {
    let (daemon, _control) = prompt_held_after_a_failed_restart();
    daemon.type_into("p1", &daemon.agent_path().display().to_string());
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    until_heard(&daemon, "initial task");
    assert!(logged(&daemon, "pane.prompt.dropped").is_empty());
}
