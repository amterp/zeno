//! A harness starts its own binary again, with an argument its manifest names in `own_arguments`,
//! for work that is not a session. Such a helper is never the pane's agent, and a resume recorded
//! from one's command line, as a daemon from before the key recorded it, brings the agent back.

use crate::crashes::running_its_agent_on;
use crate::persistence::{record, state_file, stop, until_restored, until_saved};
use crate::reopen::{close, reopen_request, reopened};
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
    restart_of("p1")
}

fn restart_of(name: &str) -> proto::request::Service {
    pane(pane_request::Request::Restart(pane_request::Restart {
        pane: name.to_string(),
        ..Default::default()
    }))
}

fn report(control: &mut Control, session: &str) {
    report_in(control, "p1", session);
}

fn report_in(control: &mut Control, name: &str, session: &str) {
    let report = pane_request::Report {
        pane: name.to_string(),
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
    let shown = resume_of(&mut control);
    assert!(shown.ends_with("claude --model opus --resume s-3"), "what a restart runs: {shown}");

    // As the window asks: a helper has no prompt that could hold a draft.
    let asking = pane(pane_request::Request::Restart(pane_request::Restart {
        pane: "p1".to_string(),
        refuse_with_draft: true,
        ..Default::default()
    }));
    let asked = expect(&mut control, asking, proto::Outcome::Done);

    let restarted = restarted(&asked);
    assert_eq!(restarted.program, "claude", "the agent is named, not the helper");
    let typed = restarted.typed;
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

fn callsign(control: &mut Control, name: &str) -> String {
    record(&snapshot(control), name).callsign.clone().expect("every pane has a callsign")
}

/// The agent started in a tab of its own with `arguments`, its session reported.
fn agent_in(daemon: &Daemon, control: &mut Control, name: &str, arguments: &str, session: &str) {
    make(control, create(name, in_new_tab(&format!("tab-{name}"))));
    daemon.run_agent_with_arguments(name, arguments);
    report_in(control, name, session);
    until_saved(daemon, session);
}

/// Restarts the daemon with [`HELPER`] named, once both panes are saved with a resume.
fn upgraded(daemon: &mut Daemon, control: &mut Control) -> Control {
    until(
        "both panes' resumes to be saved",
        || written(&state_file(daemon)).matches("\"resume\"").count() == 2,
        (),
    );
    stop(daemon, control);
    name_the_helper(daemon);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    control
}

/// `gone` came back as a shell that says `holder` has its session, and is refused a restart.
fn gave_way(control: &mut Control, gone: &str, holder: &str) {
    let called = callsign(control, holder);
    until_text(control, gone, &format!("came back in pane {called}"));
    let left = record(&snapshot(control), gone).clone();
    assert!(left.session.is_none() && left.resume.is_none() && left.command.is_none(), "{left:?}");
    let refused = expect(control, restart_of(gone), proto::Outcome::Refused).answer.reason;
    assert!(refused.contains(&format!("session is in pane {called}")), "{refused}");
}

/// Somebody recovered the session by hand in another pane, and left the broken one open.
#[test]
fn a_restarted_daemon_gives_the_session_to_the_pane_that_ran_the_agent() {
    for (helper, agent) in [("p1", "p2"), ("p2", "p1")] {
        let mut daemon = Daemon::start_detecting();
        let mut control = daemon.connect();
        for name in ["p1", "p2"] {
            let arguments = if name == helper { format!("{HELPER} ") } else { String::new() };
            agent_in(&daemon, &mut control, name, &format!("{arguments}--model opus"), "s-8");
        }

        let mut control = upgraded(&mut daemon, &mut control);

        daemon.until_agent(agent, proto::AgentState::Idle);
        let kept = record(&snapshot(&mut control), agent).clone();
        assert_eq!(kept.session.as_deref(), Some("s-8"));
        gave_way(&mut control, helper, agent);
    }
}

#[test]
fn a_restarted_daemon_brings_back_one_of_two_panes_that_ran_a_helper() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    for name in ["p1", "p2"] {
        agent_in(&daemon, &mut control, name, &format!("{HELPER} --model opus"), "s-9");
    }

    let mut control = upgraded(&mut daemon, &mut control);

    daemon.until_agent("p1", proto::AgentState::Idle);
    assert_eq!(record(&snapshot(&mut control), "p1").session.as_deref(), Some("s-9"));
    gave_way(&mut control, "p2", "p1");
    let kept = crate::workspace::refused_to_forget(&daemon, &mut control, "tab-p2");
    assert!(kept.contains("can still be brought back"), "{kept}");
}

/// While another pane runs the agent in the session, neither restarting nor reopening the pane
/// that ran a helper in it starts a second one.
#[test]
fn a_session_recovered_in_another_pane_is_not_started_again_while_that_is_open() {
    let (daemon, mut control) = running_only_a_helper("s-10");
    agent_in(&daemon, &mut control, "p2", "--model sonnet", "s-10");
    let holder = callsign(&mut control, "p2");
    let held = format!("session is in pane {holder}");

    let refused = expect(&mut control, restart(), proto::Outcome::Refused).answer.reason;
    assert!(refused.contains(&held), "{refused}");
    close(&mut control, "p1");
    let reopening = reopen_request("p1", "t1");
    let refused = expect(&mut control, reopening, proto::Outcome::Refused).answer.reason;
    assert!(refused.contains(&held), "{refused}");

    close(&mut control, "p2");
    assert!(reopened(&mut control, "p1", "t1").resumed);
    daemon.until_agent("p1", proto::AgentState::Idle);
    let resume = resume_of(&mut control);
    assert!(resume.ends_with("claude --model opus --resume s-10"), "{resume}");
}

/// Its process group is still in the foreground, and runs nothing of the session's.
#[test]
fn a_helper_that_leaves_its_launcher_behind_takes_the_session_with_it() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let launcher = daemon.root().join("launcher");
    let agent = daemon.agent_path();
    zeno_harness::write_script(
        &launcher,
        &format!(
            "'{}' {HELPER} --model opus --resume s-11\necho HELPER-'GONE'\nread -r line\n",
            agent.display()
        ),
    );
    until_text(&mut control, "p1", "$");
    daemon.type_into("p1", &launcher.display().to_string());
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    report(&mut control, "s-11");
    name_the_helper(&daemon);
    until_some("the helper to stop being p1's agent", || {
        record(&snapshot(&mut control), "p1").harness.is_none().then_some(())
    });
    assert_eq!(record(&snapshot(&mut control), "p1").session.as_deref(), Some("s-11"));
    daemon.type_into("p1", "quit");
    until_text(&mut control, "p1", "HELPER-GONE");

    let refused = expect(&mut control, restart(), proto::Outcome::Refused).answer.reason;

    assert!(refused.contains("nothing to resume"), "{refused}");
    assert!(record(&snapshot(&mut control), "p1").session.is_none());
}

/// The command it gave way on is kept through another daemon restart, for when the pane that has the
/// session is done with.
#[test]
fn a_pane_that_gave_way_gets_its_agent_back_once_the_other_closes() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    agent_in(&daemon, &mut control, "p1", "--model sonnet", "s-12");
    agent_in(&daemon, &mut control, "p2", &format!("{HELPER} --model opus"), "s-12");
    let mut control = upgraded(&mut daemon, &mut control);
    daemon.until_agent("p1", proto::AgentState::Idle);
    gave_way(&mut control, "p2", "p1");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    daemon.until_agent("p1", proto::AgentState::Idle);
    gave_way(&mut control, "p2", "p1");

    close(&mut control, "p1");
    let typed = until_some("p1's agent to have ended and p2's to be asked for", || {
        let asked = control.ask(restart_of("p2"));
        (asked.answer.outcome() == proto::Outcome::Done).then(|| restarted(&asked).typed)
    });

    assert!(typed.ends_with("--model' 'opus' '--resume' 's-12'"), "{typed}");
    daemon.until_agent("p2", proto::AgentState::Idle);
    assert_eq!(record(&snapshot(&mut control), "p2").session.as_deref(), Some("s-12"));
}

/// A session is found only from the directory it ran in, so a pane whose directory has gone comes
/// back as a shell, and does not keep the session from one that can resume it.
#[test]
fn a_pane_that_cannot_resume_a_session_does_not_keep_it_from_one_that_can() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let gone = daemon.root().join("gone");
    std::fs::create_dir(&gone).unwrap();
    let elsewhere = pane_request::Create {
        directory: Some(gone.display().to_string()),
        ..create("p1", in_new_tab("tab-p1"))
    };
    make(&mut control, elsewhere);
    daemon.run_agent_with_arguments("p1", &format!("{HELPER} --model opus"));
    report_in(&mut control, "p1", "s-13");
    agent_in(&daemon, &mut control, "p2", &format!("{HELPER} --model opus"), "s-13");
    std::fs::remove_dir(&gone).unwrap();

    let mut control = upgraded(&mut daemon, &mut control);

    daemon.until_agent("p2", proto::AgentState::Idle);
    assert_eq!(record(&snapshot(&mut control), "p2").session.as_deref(), Some("s-13"));
}

/// The shell takes the command and cannot run it, which only the agent's absence says.
#[test]
fn a_pane_that_gave_way_can_be_restarted_again_after_its_command_failed() {
    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    agent_in(&daemon, &mut control, "p1", "--model sonnet", "s-14");
    agent_in(&daemon, &mut control, "p2", &format!("{HELPER} --model opus"), "s-14");
    let mut control = upgraded(&mut daemon, &mut control);
    gave_way(&mut control, "p2", "p1");
    let (agent, away) = (daemon.agent_path(), daemon.root().join("claude-away"));
    std::fs::rename(&agent, &away).unwrap();
    close(&mut control, "p1");
    let restart_once_p1_ended = |control: &mut Control| {
        until_some("p2's restart to be taken", || {
            (control.ask(restart_of("p2")).answer.outcome() == proto::Outcome::Done).then_some(())
        });
    };
    restart_once_p1_ended(&mut control);
    std::fs::rename(&away, &agent).unwrap();
    daemon.advance(RESUME_KEPT);

    restart_once_p1_ended(&mut control);

    until_some("p2's agent to be found", || {
        record(&snapshot(&mut control), "p2").harness.is_some().then_some(())
    });
    assert_eq!(record(&snapshot(&mut control), "p2").session.as_deref(), Some("s-14"));
}
