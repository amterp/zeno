//! A harness starts its own binary again, with an argument its manifest names in `own_arguments`,
//! for work that is not a session. Such a helper is never the pane's agent, and a resume recorded
//! from one's command line, as a daemon from before the key recorded it, brings the agent back.

use crate::crashes::running_its_agent_on;
use crate::persistence::{record, state_file, stop, until_restored, until_saved};
use crate::reopen::{close, reopened};
use crate::restart::restarted;
use crate::resume::{RESUME_KEPT, reported};
use crate::support::*;
use proto::pane_request;

const HELPER: &str = "--fake-helper";

/// Has the daemon's `claude` name [`HELPER`] as its own from now on, as an upgrade does.
fn name_the_helper(daemon: &Daemon) {
    let manifest = zeno_harness::fake_agent_manifest("claude")
        .replace("min_engine_version = 25", "min_engine_version = 26")
        .replace("[server]", &format!("own_arguments = [\"{HELPER}\"]\n\n[server]"));
    let written = daemon.root().join("home/.zeno/agent-detection/claude.toml");
    std::fs::write(written, manifest).expect("the test saves the manifest");
}

fn resume_of(control: &mut Control) -> String {
    let resume = record(&snapshot(control), "p1").resume.clone();
    resume.map(|resume| resume.command.join(" ")).unwrap_or_default()
}

fn restart() -> proto::request::Service {
    pane(pane_request::Request::Restart(pane_request::Restart {
        pane: "p1".to_string(),
        env: std::collections::HashMap::new(),
    }))
}

fn report(control: &mut Control, session: &str) {
    let report = pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        session: Some(session.to_string()),
        ..Default::default()
    };
    expect(control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);
}

#[test]
fn a_restarted_daemon_resumes_the_agent_where_a_helpers_command_was_saved() {
    let (mut daemon, mut control) = reported(&format!("{HELPER} --model opus"), "s-1");
    assert!(resume_of(&mut control).contains(HELPER), "a manifest without the key records it");
    stop(&mut daemon, &mut control);
    name_the_helper(&daemon);

    daemon.restart();

    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    daemon.until_agent("p1", proto::AgentState::Idle);
    let resume = resume_of(&mut control);
    assert!(resume.ends_with("claude --model opus --resume s-1"), "{resume}");
    let uncarried = record(&snapshot(&mut control), "p1").resume.clone().unwrap().uncarried;
    assert!(uncarried.is_some_and(|why| why.contains(HELPER)), "the record says what was wrong");
    let ran = written(&daemon.root().join("home/fake-agent-args"));
    assert_eq!(ran.trim(), "--model opus --resume s-1");
}

#[test]
fn a_reopened_pane_resumes_the_agent_where_a_helpers_command_was_saved() {
    let (mut daemon, mut control) = reported(&format!("{HELPER} --model opus"), "s-2");
    close(&mut control, "p1");
    until_saved(&daemon, "closed_panes");
    stop(&mut daemon, &mut control);
    assert!(written(&state_file(&daemon)).contains(HELPER), "the closed pane keeps its resume");
    name_the_helper(&daemon);
    daemon.restart();
    let mut control = daemon.connect();

    assert!(reopened(&mut control, "p1", "t1").resumed);

    daemon.until_agent("p1", proto::AgentState::Idle);
    let resume = resume_of(&mut control);
    assert!(resume.ends_with("claude --model opus --resume s-2"), "{resume}");
}

/// `p1` running the helper as a resume of `session` started it, and known to.
fn running_only_a_helper(session: &str) -> (Daemon, Control) {
    let arguments = format!("{HELPER} --model opus --resume {session}");
    let (daemon, mut control) = reported(&arguments, session);
    name_the_helper(&daemon);
    until_some("the helper to stop being p1's agent", || {
        record(&snapshot(&mut control), "p1").harness.is_none().then_some(())
    });
    (daemon, control)
}

/// Nothing says that whatever runs in the pane next is in that session.
#[test]
fn a_helper_that_leaves_takes_the_session_it_was_resumed_in_with_it() {
    let (daemon, mut control) = running_only_a_helper("s-5");
    daemon.type_into("p1", "quit");

    until_some("p1 to show no session", || {
        let p1 = record(&snapshot(&mut control), "p1").clone();
        (p1.session.is_none() && p1.resume.is_none()).then_some(())
    });

    daemon.run_agent_with_arguments("p1", "--model sonnet");
    let refused = expect(&mut control, restart(), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("nothing to resume"), "{}", refused.answer.reason);
}

/// A crash keeps its resume for a restart alone, and one saved wrong is put right as well.
#[test]
fn a_crashed_panes_saved_resume_is_the_agents_after_a_daemon_restart() {
    let (mut daemon, mut control) =
        running_its_agent_on(Daemon::start_held(), &format!("{HELPER} --model opus"));
    report(&mut control, "s-6");
    assert!(resume_of(&mut control).contains(HELPER), "a manifest without the key records it");
    daemon.type_into("p1", "crash");
    until_some("p1 to read crashed", || record(&snapshot(&mut control), "p1").crash.clone());
    // Past the time a restarted daemon runs the session of an agent that just left.
    daemon.advance(RESUME_KEPT);
    until(
        "the state file to hold the resume for a restart alone",
        || {
            let saved = written(&state_file(&daemon));
            saved.contains("crash_resume") && !saved.contains("\"resume\"")
        },
        (),
    );
    stop(&mut daemon, &mut control);
    name_the_helper(&daemon);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);

    let typed = restarted(&expect(&mut control, restart(), proto::Outcome::Done)).typed;

    assert!(typed.ends_with("--model' 'opus' '--resume' 's-6'") && !typed.contains(HELPER));
}

/// The helper was started in place of the agent, so the pane has no agent to end: the helper is
/// ended instead, and the session comes back.
#[test]
fn restarting_a_pane_that_runs_only_the_helper_brings_the_agent_back() {
    let (daemon, mut control) = running_only_a_helper("s-3");
    let p1 = record(&snapshot(&mut control), "p1").clone();
    assert_eq!(p1.session.as_deref(), Some("s-3"), "the session is still to be brought back");

    let asked = expect(&mut control, restart(), proto::Outcome::Done);

    let typed = restarted(&asked).typed;
    assert!(typed.ends_with("--model' 'opus' '--resume' 's-3'") && !typed.contains(HELPER));
    daemon.until_agent("p1", proto::AgentState::Idle);
    let resume = resume_of(&mut control);
    assert!(resume.ends_with("claude --model opus --resume s-3"), "{resume}");
}

/// The agent is still running beside the helper whose command was recorded, so its own flags are
/// read from it rather than lost.
#[test]
fn a_wrong_resume_takes_the_running_agents_own_flags_back() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let helper = daemon.root().join("helper/claude");
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    zeno_harness::write_script(&helper, "while :; do sleep 1; done\n");
    let go = daemon.root().join("start-the-agent");
    let launcher = daemon.root().join("launcher");
    zeno_harness::write_script(
        &launcher,
        &format!(
            "'{helper}' {HELPER} &\necho HELPER-STARTED\n\
             while [ ! -e '{go}' ]; do sleep 0.1; done\n\
             '{agent}' --model opus --effort high\nkill $!\n",
            helper = helper.display(),
            go = go.display(),
            agent = daemon.agent_path().display(),
        ),
    );
    until_text(&mut control, "p1", "$");
    daemon.type_into("p1", &launcher.display().to_string());
    until_text(&mut control, "p1", "HELPER-STARTED");
    until_some("the helper to be taken for p1's agent", || {
        record(&snapshot(&mut control), "p1").harness.is_some().then_some(())
    });
    report(&mut control, "s-4");
    assert!(resume_of(&mut control).contains(HELPER), "a manifest without the key records it");
    std::fs::write(&go, "").unwrap();
    until_text(&mut control, "p1", "PROBE-STATE:IDLE");

    name_the_helper(&daemon);

    let resume = until_some("p1's resume to be the agent's", || {
        Some(resume_of(&mut control)).filter(|resume| !resume.contains(HELPER))
    });
    assert!(resume.ends_with("claude --model opus --effort high --resume s-4"), "{resume}");
    daemon.until_agent("p1", proto::AgentState::Idle);
    let typed = restarted(&expect(&mut control, restart(), proto::Outcome::Done)).typed;
    assert!(typed.ends_with("'opus' '--effort' 'high' '--resume' 's-4'"), "{typed}");
}
