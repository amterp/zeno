//! A pane whose agent ended abnormally reads `crashed`, with how it ended, until an agent starts
//! in it again or somebody types into it. The daemon learns how an agent ended from the status
//! its shell reports: here, from the script that runs a pane's own command.

use std::{fmt::Write as _, process::Command, time::Duration};

use crate::persistence::{record, state_file, until_saved};
use crate::support::*;
use proto::pane_request;

/// Has the daemon look for its agents often, for a test that stops an agent's shell: with nothing
/// to take the terminal back, only looks that miss the agent say that it left.
const LOOKING_OFTEN: (&str, &str) = ("ZENO_DAEMON_AGENT_RECHECK_MS", "100");

/// A pane in a fresh detecting daemon whose own command is the fake agent, as a pane made with
/// `--run` has it.
fn running_its_agent(arguments: &str) -> (Daemon, Control) {
    running_its_agent_on(Daemon::start_detecting(), arguments)
}

pub(crate) fn running_its_agent_on(daemon: Daemon, arguments: &str) -> (Daemon, Control) {
    let mut control = daemon.connect();
    let command = format!("{} {arguments}", daemon.agent_path().display());
    let create = pane_request::Create {
        command: Some(command.trim_end().to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    (daemon, control)
}

/// Prints `taken-over`, which the line itself does not hold. A shell with a line editor draws a line
/// typed while it was stopped again after its prompt, and one without, such as dash, prints the
/// output there, so where the output starts says nothing.
const TAKE_OVER: &str = "echo taken-'over'";

fn until_agent_left(control: &mut Control) -> proto::Pane {
    until_some("the daemon to see p1's agent leave", || {
        Some(record(&snapshot(control), "p1").clone()).filter(|pane| pane.harness.is_none())
    })
}

fn until_not_crashed(control: &mut Control) -> proto::Pane {
    until_some("p1 to stop reading crashed", || {
        Some(record(&snapshot(control), "p1").clone()).filter(|pane| pane.crash.is_none())
    })
}

fn report_session(control: &mut Control, session: &str) {
    let report = pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        session: Some(session.to_string()),
        ..Default::default()
    };
    expect(control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);
}

/// The shell that runs p1's agent, stopped: its agent can end and it says nothing of how, as a
/// shell a busy machine has not run yet. It goes on when dropped.
struct StoppedShell(String);

impl StoppedShell {
    fn of_agent(daemon: &Daemon) -> StoppedShell {
        let agent = written(&daemon.root().join("home/fake-agent-pid"));
        let asked = Command::new("ps").args(["-o", "ppid=", "-p", agent.trim()]).output();
        let shell = String::from_utf8(asked.expect("ps").stdout).expect("a pid").trim().to_string();
        signal("-STOP", &shell);
        StoppedShell(shell)
    }
}

impl Drop for StoppedShell {
    fn drop(&mut self) {
        signal("-CONT", &self.0);
    }
}

fn signal(signal: &str, pid: &str) {
    let sent = Command::new("kill").args([signal, pid]).status().expect("kill");
    assert!(sent.success(), "kill {signal} {pid}");
}

fn restart() -> proto::request::Service {
    pane(pane_request::Request::Restart(pane_request::Restart {
        pane: "p1".to_string(),
        ..Default::default()
    }))
}

#[test]
fn an_agent_a_signal_ended_reads_crashed_with_how_it_ended() {
    let (daemon, mut control) = running_its_agent("");

    daemon.type_into("p1", "crash");

    let pane = until_agent_left(&mut control);
    let crash = pane.crash.clone().unwrap_or_else(|| panic!("no crash on {pane:?}"));
    assert_eq!(pane.shown_state(), proto::PaneState::Crashed);
    assert_eq!((crash.number, crash.exit_status, crash.signal.as_str()), (1, 137, "SIGKILL"));
    assert_eq!(crash.harness, "claude");
    assert!(crash.since_ms > 0);
    assert!(!crash.resumes, "it reported no session: {crash:?}");
    assert!(!crash.report_pending && crash.report_path.is_empty(), "SIGKILL leaves no report");
    let log = written(&daemon.root().join("daemon.log"));
    assert!(log.contains("daemon.agent.crashed"), "{log}");
}

#[test]
fn an_exit_status_of_the_agents_own_is_a_crash_with_no_signal() {
    let (daemon, mut control) = running_its_agent("");

    daemon.type_into("p1", "exit 3");

    let crash = until_agent_left(&mut control).crash.expect("a crash");
    assert_eq!((crash.exit_status, crash.signal.as_str()), (3, ""));
}

#[test]
fn an_agent_that_quit_or_was_interrupted_did_not_crash() {
    for (ending, why) in [("quit", "it exited 0"), ("exit 130", "Ctrl-C ends a shell's command so")]
    {
        let (daemon, mut control) = running_its_agent("");

        daemon.type_into("p1", ending);

        let pane = until_agent_left(&mut control);
        assert_eq!(pane.crash, None, "{why}");
        assert_ne!(pane.shown_state(), proto::PaneState::Crashed);
    }
}

#[test]
fn typing_into_a_crashed_pane_takes_it_over() {
    let (daemon, mut control) = running_its_agent("");
    daemon.type_into("p1", "crash");
    assert!(until_agent_left(&mut control).crash.is_some());
    until_text(&mut control, "p1", "$");

    daemon.type_into("p1", "true");

    let pane = until_not_crashed(&mut control);
    assert_eq!(pane.shown_state(), proto::PaneState::Unknown);
}

#[test]
fn a_closed_window_with_a_crashed_agents_session_is_not_forgotten() {
    let (daemon, mut control) = running_its_agent("--model opus");
    report_session(&mut control, "s-1");
    until_some("the session's resume to be built", || {
        record(&snapshot(&mut control), "p1").resume.clone()
    });
    daemon.type_into("p1", "crash");
    until_agent_left(&mut control);

    let reason = crate::workspace::refused_to_forget(&daemon, &mut control, "t1");

    assert!(reason.contains("can still be brought back"), "{reason}");
    assert!(record(&snapshot(&mut control), "p1").crash.is_some());
}

#[test]
fn restarting_a_crashed_pane_resumes_the_session_its_agent_reported() {
    let (daemon, mut control) = running_its_agent("--model opus");
    report_session(&mut control, "s-1");
    until_some("the session's resume to be built", || {
        record(&snapshot(&mut control), "p1").resume.clone()
    });
    let pid = written(&daemon.root().join("home/fake-agent-pid"));
    daemon.type_into("p1", "crash");
    let pane = until_agent_left(&mut control);
    let crash = pane.crash.clone().expect("a crash");
    assert!(crash.resumes, "{crash:?}");
    assert_eq!(pane.session.as_deref(), Some("s-1"), "what a restart would resume is shown");
    assert!(pane.resume.is_some(), "{pane:?}");

    let asked = expect(&mut control, restart(), proto::Outcome::Done);

    let restarted = crate::restart::restarted(&asked);
    assert!(restarted.typed.ends_with("--model' 'opus' '--resume' 's-1'"), "{restarted:?}");
    assert!(!restarted.killed, "there was nothing to end: {restarted:?}");
    until_some("a new agent to start", || {
        Some(written(&daemon.root().join("home/fake-agent-pid"))).filter(|now| *now != pid)
    });
    daemon.until_agent("p1", proto::AgentState::Idle);
    let pane = record(&snapshot(&mut control), "p1").clone();
    assert_eq!(pane.crash, None);
    assert_eq!(pane.session.as_deref(), Some("s-1"));
}

#[test]
fn restarting_a_crashed_pane_clears_bashs_editable_line() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let shell = proto::Shell { command: Some("/bin/bash".to_string()), ..Default::default() };
    expect(
        &mut control,
        session(proto::session_request::Request::SetShell(proto::SetShell { shell: Some(shell) })),
        proto::Outcome::Done,
    );
    std::fs::write(
        daemon.root().join("home/.bash_profile"),
        r#"
. "$HOME/.profile"
bind '"\e[0n": ";30R"'
PROMPT_COMMAND='unset PROMPT_COMMAND; printf "\033[5n"'
"#,
    )
    .unwrap();
    let (daemon, mut control) = running_its_agent_on(daemon, "--model opus");
    report_session(&mut control, "s-readline");
    until_saved(&daemon, "s-readline");
    daemon.type_into("p1", "crash");
    assert!(until_agent_left(&mut control).crash.is_some());
    until_text(&mut control, "p1", "$ ;30R");

    expect(&mut control, restart(), proto::Outcome::Done);
    until(
        "the resumed agent to replace the stray Bash input",
        || {
            std::fs::read_to_string(daemon.root().join("home/fake-agent-args"))
                .is_ok_and(|args| args.trim() == "--model opus --resume s-readline")
        },
        || screen_text(&mut control, "p1"),
    );
}

#[test]
fn a_crashed_pane_with_no_session_is_not_restarted() {
    let (daemon, mut control) = running_its_agent("");
    daemon.type_into("p1", "crash");
    assert!(until_agent_left(&mut control).crash.is_some());

    let asked = expect(&mut control, restart(), proto::Outcome::Refused);

    assert!(asked.answer.reason.contains("crashed and left no session"), "{:?}", asked.answer);
    assert!(record(&snapshot(&mut control), "p1").crash.is_some(), "still crashed");
}

#[test]
fn a_crash_and_its_resume_survive_a_handoff() {
    let (mut daemon, mut control) = running_its_agent("");
    report_session(&mut control, "s-2");
    until_some("the session's resume to be built", || {
        record(&snapshot(&mut control), "p1").resume.clone()
    });
    daemon.type_into("p1", "crash");
    let before = until_agent_left(&mut control).crash.expect("a crash");

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let mut control = daemon.connect();
    let pane = record(&snapshot(&mut control), "p1").clone();
    assert_eq!(pane.crash, Some(before));
    assert_eq!(pane.shown_state(), proto::PaneState::Crashed);
    let asked = expect(&mut control, restart(), proto::Outcome::Done);
    assert!(crate::restart::restarted(&asked).typed.ends_with("'--resume' 's-2'"));
}

/// A daemon that restarts brings the pane back still crashed, at a shell: nobody asked for the
/// agent to be started again. Its session is still there for whoever does.
#[test]
fn a_daemon_restart_keeps_the_crash_and_does_not_start_the_agent_again() {
    let (mut daemon, mut control) = running_its_agent_on(Daemon::start_held(), "");
    report_session(&mut control, "s-3");
    until_some("the session's resume to be built", || {
        record(&snapshot(&mut control), "p1").resume.clone()
    });
    daemon.type_into("p1", "crash");
    let before = until_agent_left(&mut control).crash.expect("a crash");
    // Past the time a daemon that dies brings back the session of an agent that just left.
    daemon.advance(crate::resume::RESUME_KEPT);
    let state = state_file(&daemon);
    until(
        "the state file to hold the session for a restart alone",
        || {
            let saved = written(&state);
            saved.contains("crash_resume") && !saved.contains("\"resume\"")
        },
        (),
    );

    let mut control = crate::resume::restarted(&mut daemon, &mut control);

    let pane = record(&snapshot(&mut control), "p1").clone();
    assert_eq!(pane.command, None, "p1 came back running something: {pane:?}");
    assert_eq!(pane.crash, Some(before));
    assert_eq!(pane.session.as_deref(), Some("s-3"));
    let asked = expect(&mut control, restart(), proto::Outcome::Done);
    assert!(crate::restart::restarted(&asked).typed.ends_with("'--resume' 's-3'"));
}

/// How long a crash stands before anybody is told of it (`stalls.crash_settle`,
/// `helpers.settle`).
const CRASH_TOLD: Duration = Duration::from_secs(10);

/// Nobody made the pane, so the person is who can restart its agent. They are told once.
#[test]
fn a_crash_in_a_pane_nobody_made_is_told_to_the_person_once() {
    let (daemon, mut control) = running_its_agent_on(Daemon::start_held(), "");
    daemon.type_into("p1", "crash");
    until_agent_left(&mut control).crash.expect("a crash");

    let told = r#""event":"plugin.stalls.crash_told""#;
    let a_moment = Duration::from_millis(1);
    let almost = daemon.advance(CRASH_TOLD.saturating_sub(a_moment));
    assert_eq!(following(&daemon).count_logged(almost, &[told]), 0, "told early");
    let settled = daemon.advance(a_moment);
    assert_eq!(following(&daemon).count_logged(settled, &[told]), 1);
    let later = daemon.advance(Duration::from_hours(1));
    assert_eq!(following(&daemon).count_logged(later, &[told]), 1, "told twice");
}

/// A helper's parent is who hears of its crash, and the person is not told as well.
#[test]
fn a_helpers_crash_is_told_to_its_parent_and_not_to_the_person() {
    let (daemon, mut control) = running_its_agent_on(Daemon::start_held(), "");
    let command = daemon.agent_path().display().to_string();
    let create = pane_request::Create {
        command: Some(command),
        ..helper("p2", "p1", among_helpers("t2", "p1's helpers"))
    };
    make(&mut control, create);
    daemon.until_agent_started("p2", proto::AgentState::Idle);
    daemon.type_into("p2", "crash");
    until_some("the daemon to see p2's agent crash", || {
        record(&snapshot(&mut control), "p2").crash.clone()
    });

    let settled = daemon.advance(CRASH_TOLD);
    let mut log = following(&daemon);
    let told = [r#""event":"plugin.helpers.told""#, r#""need":"crashed""#];
    assert_eq!(log.count_logged(settled, &told), 1);
    assert_eq!(log.count_logged(settled, &[r#""event":"plugin.stalls.crash_told""#]), 0);
}

/// A crash is no finish: the pane must not read `done` once the crash is forgotten, as it would
/// if the agent leaving at work were taken for its work ending unseen.
#[test]
fn an_agent_that_crashes_at_work_has_not_finished() {
    let (daemon, mut control) = running_its_agent("");
    daemon.type_into("p1", "working");
    daemon.until_agent("p1", proto::AgentState::Working);

    daemon.type_into("p1", "crash");

    let pane = until_agent_left(&mut control);
    assert!(pane.crash.is_some(), "{pane:?}");
    assert!(!pane.finished_unseen, "a crash was taken for a finish: {pane:?}");
    until_text(&mut control, "p1", "$");
    daemon.type_into("p1", "true");
    let pane = until_not_crashed(&mut control);
    assert_ne!(pane.shown_state(), proto::PaneState::Done);
}

/// A pane closed while crashed comes back crashed, and still restarts into its session.
#[test]
fn a_crashed_pane_closed_and_reopened_still_restarts() {
    let (daemon, mut control) = running_its_agent_on(Daemon::start_held(), "");
    report_session(&mut control, "s-5");
    until_some("the session's resume to be built", || {
        record(&snapshot(&mut control), "p1").resume.clone()
    });
    daemon.type_into("p1", "crash");
    until_agent_left(&mut control).crash.expect("a crash");
    // Past the time a reopen brings back the session of an agent that just left.
    daemon.advance(crate::resume::RESUME_KEPT);
    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    let closed = snapshot(&mut control).closed;
    assert_eq!(closed[0].harness.as_deref(), Some("claude"), "{closed:?}");

    let reopen = pane(pane_request::Request::Reopen(pane_request::Reopen {
        pane: "p1".to_string(),
        tab: "t2".to_string(),
    }));
    expect(&mut control, reopen, proto::Outcome::Done);

    let pane = record(&snapshot(&mut control), "p1").clone();
    assert_eq!(pane.command, None, "p1 came back running something: {pane:?}");
    let crash = pane.crash.clone().expect("it came back crashed");
    assert!(crash.resumes, "{crash:?}");
    assert_eq!(pane.session.as_deref(), Some("s-5"));
    let asked = expect(&mut control, restart(), proto::Outcome::Done);
    assert!(crate::restart::restarted(&asked).typed.ends_with("'--resume' 's-5'"));
}

/// The daemon can see an agent gone before the agent's shell has run to say how it ended.
#[test]
fn a_status_the_shell_says_late_is_still_a_crash() {
    let (daemon, mut control) =
        running_its_agent_on(Daemon::start_detecting_with(&[LOOKING_OFTEN]), "");
    report_session(&mut control, "s-late");
    until_some("the session's resume to be built", || {
        record(&snapshot(&mut control), "p1").resume.clone()
    });
    let shell = StoppedShell::of_agent(&daemon);
    daemon.type_into("p1", "crash");
    assert_eq!(until_agent_left(&mut control).crash, None, "its shell has said nothing");

    drop(shell);

    let crash =
        until_some("p1 to read crashed", || record(&snapshot(&mut control), "p1").crash.clone());
    assert_eq!((crash.number, crash.exit_status, crash.signal.as_str()), (1, 137, "SIGKILL"));
    assert_eq!(crash.harness, "claude");
    assert!(crash.resumes, "{crash:?}");
    let asked = expect(&mut control, restart(), proto::Outcome::Done);
    assert!(crate::restart::restarted(&asked).typed.ends_with("'--resume' 's-late'"));
}

/// An agent gone from its work reads finished, but not before its shell has said how it ended: a
/// crash would be told as a finish and then again as a crash.
#[test]
fn an_agent_gone_from_its_work_finishes_once_its_shell_says_it_did_not_crash() {
    let (daemon, mut control) =
        running_its_agent_on(Daemon::start_detecting_with(&[LOOKING_OFTEN]), "");
    daemon.type_into("p1", "working");
    daemon.until_agent("p1", proto::AgentState::Working);
    let shell = StoppedShell::of_agent(&daemon);
    daemon.type_into("p1", "quit");
    let pane = until_agent_left(&mut control);
    assert!(!pane.finished_unseen, "finished before its shell spoke: {pane:?}");

    drop(shell);

    let pane = until_some("p1's shell to say how its agent ended", || {
        Some(record(&snapshot(&mut control), "p1").clone())
            .filter(|pane| pane.finished_unseen || pane.crash.is_some())
    });
    assert_eq!(pane.crash, None);
}

/// What a pane's own command runs after its agent is not the agent. A function hides from the
/// command's line that anything follows, so only the process says so.
#[test]
fn a_command_that_fails_after_the_agent_quit_is_no_crash_of_the_agents() {
    let daemon = Daemon::start_held_with(&[LOOKING_OFTEN]);
    let go = daemon.root().join("home/go");
    let next =
        format!("echo next-one; while [ ! -e {} ]; do sleep 0.1; done; exit 3", go.display());
    let line = format!("{}; /bin/sh -c '{next}'", daemon.agent_path().display());
    let profile = daemon.root().join("home/.profile");
    let mut wrapped = std::fs::read_to_string(&profile).unwrap_or_default();
    let _ = writeln!(wrapped, "\nwrapped() {{ {line}; }}");
    std::fs::write(&profile, wrapped).expect("a profile");
    fails_after_its_agent_quit(&daemon, "wrapped", &go);
}

/// No process but the shell's own says that a builtin runs.
#[test]
fn a_builtin_that_fails_after_the_agent_quit_is_no_crash_of_the_agents() {
    let daemon = Daemon::start_held_with(&[LOOKING_OFTEN]);
    let go = daemon.root().join("home/go");
    let line = format!(
        "{}; echo next-one; while [ ! -e {} ]; do :; done; false",
        daemon.agent_path().display(),
        go.display()
    );
    fails_after_its_agent_quit(&daemon, &line, &go);
}

/// Runs `line` in p1, an agent and then something that says `next-one` and fails once `go`
/// exists, with the agent seen to quit before its shell went on.
fn fails_after_its_agent_quit(daemon: &Daemon, line: &str, go: &std::path::Path) {
    let mut control = daemon.connect();
    make(
        &mut control,
        pane_request::Create { command: Some(line.to_string()), ..create("p1", in_new_tab("t1")) },
    );
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    let shell = StoppedShell::of_agent(daemon);
    daemon.type_into("p1", "quit");
    until_agent_left(&mut control);
    drop(shell);
    until_text(&mut control, "p1", "next-one");
    // The daemon looks at what the pane runs.
    daemon.advance(Duration::from_secs(1));

    std::fs::write(go, "").expect("the command is let go");

    until_text(&mut control, "p1", "$");
    daemon.settle();
    assert_eq!(record(&snapshot(&mut control), "p1").crash, None, "{line}");
}

#[test]
fn a_status_said_after_somebody_typed_is_no_crash() {
    let (daemon, mut control) =
        running_its_agent_on(Daemon::start_detecting_with(&[LOOKING_OFTEN]), "");
    let shell = StoppedShell::of_agent(&daemon);
    daemon.type_into("p1", "crash");
    until_agent_left(&mut control);
    daemon.type_into("p1", TAKE_OVER);

    drop(shell);

    until_text(&mut control, "p1", "taken-over");
    assert_eq!(record(&snapshot(&mut control), "p1").crash, None);
}

/// The agent that left can have reported its session just before, and the report be read after.
#[test]
fn a_report_read_after_its_agent_left_does_not_undo_somebody_typing() {
    let (daemon, mut control) =
        running_its_agent_on(Daemon::start_detecting_with(&[LOOKING_OFTEN]), "");
    let shell = StoppedShell::of_agent(&daemon);
    daemon.type_into("p1", "crash");
    until_agent_left(&mut control);
    report_session(&mut control, "s-late");
    daemon.type_into("p1", TAKE_OVER);

    drop(shell);

    until_text(&mut control, "p1", "taken-over");
    assert_eq!(record(&snapshot(&mut control), "p1").crash, None);
}

/// A shell that never says leaves the pane as one whose agent finished, without a crash.
#[test]
fn a_shell_that_never_says_how_its_agent_ended_is_waited_for_only_so_long() {
    let (daemon, mut control) = running_its_agent_on(Daemon::start_held_with(&[LOOKING_OFTEN]), "");
    daemon.type_into("p1", "working");
    daemon.until_agent("p1", proto::AgentState::Working);
    let shell = StoppedShell::of_agent(&daemon);
    daemon.type_into("p1", "crash");
    assert!(!until_agent_left(&mut control).finished_unseen);

    daemon.advance(Duration::from_secs(6));

    let pane = record(&snapshot(&mut control), "p1").clone();
    assert!(pane.finished_unseen && pane.crash.is_none(), "{pane:?}");
    drop(shell);
    until_text(&mut control, "p1", "$");
    daemon.settle();
    assert_eq!(record(&snapshot(&mut control), "p1").crash, None, "too late to be weighed");
}

#[test]
fn a_crash_heard_late_is_told_to_the_person_once() {
    let (daemon, mut control) = running_its_agent_on(Daemon::start_held_with(&[LOOKING_OFTEN]), "");
    daemon.type_into("p1", "working");
    daemon.until_agent("p1", proto::AgentState::Working);
    let shell = StoppedShell::of_agent(&daemon);
    daemon.type_into("p1", "crash");
    until_agent_left(&mut control);
    drop(shell);
    until_some("p1 to read crashed", || record(&snapshot(&mut control), "p1").crash.clone());

    let told = daemon.advance(Duration::from_hours(1));

    let told_once = [r#""event":"plugin.stalls.crash_told""#];
    assert_eq!(following(&daemon).count_logged(told, &told_once), 1);
    assert!(!record(&snapshot(&mut control), "p1").finished_unseen);
}

/// An agent that starts and dies between two looks at its pane is never named by detection. Its
/// hooks named it: here a program no manifest knows, for which an agent's hook reports.
fn never_named(ending: &str) -> (Daemon, Control) {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let go = daemon.root().join("home/go");
    let script = daemon.root().join("home/unknown-agent");
    let text = format!(
        "#!/bin/sh\necho up\nwhile [ ! -e {} ]; do sleep 0.05; done\n{ending}\n",
        go.display()
    );
    zeno_harness::write_local_script(&script, &text);
    let command = Some(script.display().to_string());
    make(&mut control, pane_request::Create { command, ..create("p1", in_new_tab("t1")) });
    until_text(&mut control, "p1", "up");
    (daemon, control)
}

fn let_it_end(daemon: &Daemon, control: &mut Control) {
    std::fs::write(daemon.root().join("home/go"), "").expect("the agent is let go");
    until_text(control, "p1", "$");
    daemon.settle();
}

#[test]
fn an_agent_that_died_before_it_was_named_reads_crashed_once_it_reported_its_session() {
    for (ending, status, signal) in [("exit 3", 3, ""), ("kill -KILL $$", 137, "SIGKILL")] {
        let (daemon, mut control) = never_named(ending);
        report_session(&mut control, "s-early");

        let_it_end(&daemon, &mut control);

        let pane = record(&snapshot(&mut control), "p1").clone();
        let crash = pane.crash.clone().unwrap_or_else(|| panic!("no crash on {pane:?}"));
        assert_eq!((crash.exit_status, crash.signal.as_str()), (status, signal));
        assert_eq!(crash.harness, "claude");
        assert_eq!(pane.shown_state(), proto::PaneState::Crashed);
    }
}

/// The finish an earlier agent left unseen is not shown beside the crash, nor once that is over.
#[test]
fn an_agent_that_died_before_it_was_named_takes_over_an_earlier_finish() {
    let daemon = Daemon::start_held_with(&[LOOKING_OFTEN]);
    let mut control = daemon.connect();
    let go = daemon.root().join("home/go");
    let script = daemon.root().join("home/unknown-agent");
    let text = format!(
        "#!/bin/sh\n{}\necho next-one\nwhile [ ! -e {} ]; do sleep 0.05; done\nexit 3\n",
        daemon.agent_path().display(),
        go.display()
    );
    zeno_harness::write_local_script(&script, &text);
    let command = Some(script.display().to_string());
    make(&mut control, pane_request::Create { command, ..create("p1", in_new_tab("t1")) });
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    let unseen = pane_request::Unseen { pane: "p1".to_string() };
    expect(&mut control, pane(pane_request::Request::Unseen(unseen)), proto::Outcome::Done);
    daemon.type_into("p1", "quit");
    until_agent_left(&mut control);
    until_text(&mut control, "p1", "next-one");
    // Past the wait for how the first agent ended, or the crash would be taken for its own.
    daemon.advance(Duration::from_secs(6));
    report_session(&mut control, "s-early");
    let before = record(&snapshot(&mut control), "p1").clone();
    assert!(before.finished_unseen, "nothing was left unseen: {before:?}");

    let_it_end(&daemon, &mut control);

    let after = record(&snapshot(&mut control), "p1").clone();
    assert!(after.crash.is_some(), "{after:?}");
    assert!(!after.finished_unseen, "finished beside its crash: {after:?}");
}

#[test]
fn a_program_that_reported_no_session_or_quit_did_not_crash() {
    let (daemon, mut control) = never_named("exit 3");
    let_it_end(&daemon, &mut control);
    assert_eq!(record(&snapshot(&mut control), "p1").crash, None, "nothing said it was an agent");

    let (daemon, mut control) = never_named("exit 0");
    report_session(&mut control, "s-quit");
    let_it_end(&daemon, &mut control);
    assert_eq!(record(&snapshot(&mut control), "p1").crash, None, "it exited 0");
}

/// Deleting a harness's directory takes its agent's name from the pane, with its program still
/// running. However that program ends, no agent crashed.
#[test]
fn a_program_whose_harness_was_deleted_under_it_does_not_crash() {
    let (daemon, mut control) =
        running_its_agent_on(Daemon::start_detecting_as("sprocket", &[]), "");
    let agent = std::fs::read_to_string(daemon.root().join("home/fake-agent-pid")).unwrap();
    std::fs::remove_file(daemon.root().join("home/.zeno/agent-detection/sprocket.toml")).unwrap();
    assert_eq!(until_agent_left(&mut control).crash, None);
    // Not by typing, which takes a pane over from an agent that crashed.
    let killed = Command::new("kill").args(["-KILL", agent.trim()]).status().unwrap();
    assert!(killed.success());
    until_text(&mut control, "p1", "$");
    // A crash is written down once the shell has said how its command ended, just after its prompt.
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(record(&snapshot(&mut control), "p1").crash, None);
}
