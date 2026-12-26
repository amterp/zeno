//! Restarting a pane's agent where it runs: its input emptied, its program ended, and its
//! session's resume typed at the shell it leaves behind.
//!
//! The order is what makes it safe to do to a program that has stopped reading. Such a program
//! leaves input waiting in its terminal and in the daemon's queue behind it, wheel reports by the
//! kilobyte (a_2is4QBDSZ), and its shell reads whatever is left as typed text the moment it
//! exits, so the input is emptied before the program is ended, and again before the resume is
//! typed. Input typed meanwhile is refused rather than queued, since it would reach the shell
//! ahead of the resume.

use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::telemetry::event::PaneEvent;

use crate::clock;
use crate::kill::{group_in_session, kill_unowned_group};
use crate::pane::PaneIo;
use crate::pty;
use proto::answer::Detail;
use zeno_daemon_proto as proto;

use crate::session::Reply;
use crate::writer::{Input, RestartWrite};

/// How long a program asked to end has before it is killed. Claude Code ends about a second after
/// SIGTERM, and took up to ten when several sessions ended together on slow cores
/// (docs/observations/claude-code-2.1.346.md, section 6).
const GRACE: Duration = Duration::from_secs(15);

/// A debug build's [`GRACE`] in milliseconds, when set, so a test need not wait for it.
const GRACE_SAID: &str = "ZENO_DAEMON_RESTART_GRACE_MS";

/// How long a killed program's processes have to be gone.
const KILLED_WITHIN: Duration = Duration::from_secs(2);

/// How long the shell has, once the program is gone, to take the terminal back and draw its
/// prompt. At the deadline, the shell can take the resume if it has held the terminal for [`QUIET`].
const PROMPT_WITHIN: Duration = Duration::from_secs(5);

/// How long a shell that says nothing of its prompt has to be quiet for to be taken as at it.
const QUIET: Duration = Duration::from_millis(300);

const LOOK_EVERY: Duration = Duration::from_millis(50);

/// How long a restart waits for the pane's terminal to take the resume. A shell at its prompt takes
/// it at once.
const LINE_WRITTEN_WITHIN: Duration = Duration::from_secs(2);

/// What a restart waits for, apart so a test can make it short.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    pub(crate) grace: Duration,
    pub(crate) killed_within: Duration,
    pub(crate) prompt_within: Duration,
    pub(crate) quiet: Duration,
    pub(crate) look_every: Duration,
}

impl Timing {
    pub(crate) fn daemon() -> Timing {
        let grace = if cfg!(debug_assertions)
            && let Ok(said) = std::env::var(GRACE_SAID)
            && let Ok(millis) = said.trim().parse::<u64>()
        {
            Duration::from_millis(millis)
        } else {
            GRACE
        };
        Timing {
            grace,
            killed_within: KILLED_WITHIN,
            prompt_within: PROMPT_WITHIN,
            quiet: QUIET,
            look_every: LOOK_EVERY,
        }
    }

    /// Upper bound a handoff waits for in-flight agent restarts to finish typing their resume
    /// line and updating session state before proceeding anyway.
    pub(crate) fn drain_limit(&self) -> Duration {
        self.grace + self.killed_within + self.prompt_within + Duration::from_secs(2)
    }
}

/// The agent restarts under way: a pane takes one at a time, and a daemon handoff waits for them
/// to finish typing their resume line without freezing unrelated panes.
#[derive(Debug, Default)]
pub(crate) struct Restarts {
    state: Mutex<RestartGate>,
    done: Condvar,
}

#[derive(Debug, Default)]
struct RestartGate {
    panes: BTreeSet<String>,
    aborted: bool,
}

/// Outcome of waiting for in-flight agent restarts before a handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drain {
    /// Every in-flight restart finished.
    Drained,
    /// The daemon started stopping while waiting.
    Aborted,
    /// `remaining` restart(s) were still running past the time limit.
    TimedOut(usize),
}

/// RAII token held by a [`Restarting`] from the moment [`crate::session::Session::restarting`]
/// accepts it until its resume line is written and session state updated (or it is dropped).
#[derive(Debug)]
pub(crate) struct Guard {
    gate: Arc<Restarts>,
    pane: String,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut state = poison::lock(&self.gate.state, "daemon.restarts.gate");
        state.panes.remove(&self.pane);
        if state.panes.is_empty() {
            self.gate.done.notify_all();
        }
    }
}

impl Restarts {
    /// Begins a restart in `pane`. None while another is under way there.
    pub(crate) fn claim(self: &Arc<Self>, pane: &str) -> Option<Guard> {
        poison::lock(&self.state, "daemon.restarts.gate")
            .panes
            .insert(pane.to_string())
            .then(|| Guard { gate: Arc::clone(self), pane: pane.to_string() })
    }

    /// Resets any prior abort flag as a handoff enters draining, under the session lock.
    pub(crate) fn prepare_drain(&self) {
        poison::lock(&self.state, "daemon.restarts.gate").aborted = false;
    }

    /// Wakes a handoff waiting in [`Self::drain`] because the daemon is stopping.
    pub(crate) fn abort_drain(&self) {
        let mut state = poison::lock(&self.state, "daemon.restarts.gate");
        state.aborted = true;
        self.done.notify_all();
    }

    /// Waits up to `limit` for every in-flight restart to finish, or returns early if aborted.
    pub(crate) fn drain(&self, limit: Duration) -> Drain {
        let deadline = clock::machine_now() + limit;
        let mut state = poison::lock(&self.state, "daemon.restarts.gate");
        loop {
            if state.aborted {
                return Drain::Aborted;
            }
            if state.panes.is_empty() {
                return Drain::Drained;
            }
            let remaining = deadline.saturating_duration_since(clock::machine_now());
            if remaining.is_zero() {
                return Drain::TimedOut(state.panes.len());
            }
            let (guard, wait) = self
                .done
                .wait_timeout(state, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = guard;
            if wait.timed_out() && !state.panes.is_empty() && !state.aborted {
                return Drain::TimedOut(state.panes.len());
            }
        }
    }
}

/// Why `name=value` cannot be set for a resumed agent, if it cannot.
pub(crate) fn variable_fault(name: &str, value: &str) -> Option<String> {
    let mut letters = name.chars();
    let named = letters.next().is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && letters.all(|letter| letter == '_' || letter.is_ascii_alphanumeric());
    if !named {
        return Some(format!(
            "`{name}` is not a variable's name: a letter or `_`, then letters, digits and `_`"
        ));
    }
    if crate::spawn::is_reserved(name) {
        return Some(format!(
            "{name} is set by Zeno on every pane, so a restart does not change it"
        ));
    }
    if value.chars().any(char::is_control) {
        return Some(format!(
            "{name}'s value is typed at the pane's shell as part of one line, so it cannot hold \
             a newline or any other control character"
        ));
    }
    None
}

/// What a restart does to a pane, apart so its order is a unit test.
pub(crate) trait Target {
    /// Refuses typed input from now, or takes it again.
    fn refuse_input(&self, refused: bool);
    /// Empties what the program has yet to read, in the daemon and in the terminal.
    fn flush_input(&self) -> io::Result<()>;
    fn terminate(&self);
    fn kill(&self);
    /// Whether anything of the agent's process group is left.
    fn running(&self) -> bool;
    /// Whether the pane's shell holds its terminal.
    fn shell_holds(&self) -> bool;
    /// Whether detection has seen the agent leave, so the pane's record no longer names it.
    fn agent_left(&self) -> bool;
    /// How many times the pane has said which directory it is in, which a shell does at each
    /// prompt.
    fn directories_said(&self) -> u64;
    fn drawn_at(&self) -> Option<Instant>;
    /// Types `line` and a Return past the refusal.
    fn type_line(&self, line: &str) -> Result<(), Failed>;
}

/// Why a pane's agent is not restarted, with nothing done to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unrestartable {
    /// Its agent has reported no session.
    NoSession,
    /// Its harness has no resume Zeno knows.
    NoResume,
    /// Detection has not found which process group is the agent's.
    GroupUnknown,
    /// Its agent crashed without having reported a session, or its shell is gone too.
    CrashedUnresumable,
    /// The agent is the pane's own process.
    PanesOwn,
}

impl Unrestartable {
    pub(crate) fn said(self, pane: &str, agent: &str) -> String {
        match self {
            Unrestartable::NoSession => format!(
                "pane {pane} has nothing to resume: its agent has reported no session, which \
                 takes its harness's adapter (`zeno docs harnesses`)"
            ),
            Unrestartable::NoResume => format!(
                "Zeno does not know how {agent} resumes a session, so pane {pane} is left as \
                 it is; `zeno docs harnesses` says which harnesses can be resumed"
            ),
            Unrestartable::GroupUnknown => format!(
                "Zeno cannot tell which processes in pane {pane} are {agent}'s, so it ends \
                 none of them; ask again once its agent reads as anything but `unknown`"
            ),
            Unrestartable::CrashedUnresumable => format!(
                "pane {pane}'s agent crashed and left no session to resume, which takes its \
                 harness's adapter to have reported one (`zeno docs harnesses`); start the \
                 agent again in the pane yourself"
            ),
            Unrestartable::PanesOwn => format!(
                "{agent} is pane {pane}'s own process, so ending it would end the pane; close \
                 the pane and start the agent again in a new one"
            ),
        }
    }
}

/// Why `pane`'s agent is not started in a session that `holder` has.
pub(crate) fn held_by(pane: &str, holder: &str) -> String {
    format!(
        "pane {pane}'s session is in pane {holder}, and two agents in one session would write over \
         each other; go on in {holder}, or close it first"
    )
}

/// A checked restart, to run with the session unlocked.
pub(crate) struct Restarting {
    pub(crate) pane: String,
    pub(crate) program: String,
    pub(crate) session: String,
    pub(crate) line: String,
    /// The variables the line sets, which the pane's resume keeps once the agent is ended.
    pub(crate) env: crate::persist::Environment,
    pub(crate) refuse_with_draft: bool,
    pub(crate) target: Live,
    /// The agent's resume, when `line` runs that and the pane keeps one that starts a helper.
    pub(crate) mended: Option<crate::persist::Resume>,
    /// The group of the helper being ended in its agent's place, when that is what the pane runs.
    pub(crate) helper: Option<i32>,
    pub(crate) guard: Option<Guard>,
}

/// Without its line, which can hold a variable's value.
impl std::fmt::Debug for Restarting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Restarting")
            .field("pane", &self.pane)
            .field("program", &self.program)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

/// The pane a restart works on, as the daemon holds it.
pub(crate) struct Live {
    pub(crate) pane: String,
    pub(crate) io: Arc<PaneIo>,
    /// The agent's process group. None for an agent that crashed, which left nothing to end.
    pub(crate) group: Option<i32>,
    pub(crate) shell: i32,
}

impl Target for Live {
    fn refuse_input(&self, refused: bool) {
        self.io.discards().set_restarting(refused);
    }

    fn flush_input(&self) -> io::Result<()> {
        self.io.flush_input()
    }

    fn terminate(&self) {
        if let Some(group) = self.group.filter(|group| group_in_session(*group, self.shell)) {
            self.io.discards().set_ended_by_restart(true);
            pty::terminate_group(group);
        }
    }

    fn kill(&self) {
        if let Some(group) = self.group {
            kill_unowned_group(group, self.shell);
        }
    }

    fn running(&self) -> bool {
        self.group.is_some_and(|group| group_in_session(group, self.shell))
    }

    fn shell_holds(&self) -> bool {
        self.io.foreground_group() == Some(self.shell)
    }

    fn agent_left(&self) -> bool {
        match self.group {
            Some(group) => self.io.agent_group() != u32::try_from(group).ok(),
            None => true,
        }
    }

    fn directories_said(&self) -> u64 {
        self.io.directories_said()
    }

    fn drawn_at(&self) -> Option<Instant> {
        self.io.machine_drawn_at()
    }

    fn type_line(&self, line: &str) -> Result<(), Failed> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if !self
            .io
            .queue_restart_line(Input::RestartLine { text: line.to_string(), written: Some(tx) })
        {
            return Err(Failed::NotTyped("the pane's input queue is full or gone".to_string()));
        }
        // Wait for the pane's writer thread to flush the resume line to the PTY master fd so a
        // handoff proceeding right after this restart finishes never drops it in the queue.
        match rx.recv_timeout(LINE_WRITTEN_WITHIN) {
            Ok(RestartWrite::Written) => return Ok(()),
            Ok(RestartWrite::ShellAway) => return Err(Failed::ShellAway),
            Err(_) => {}
        }
        log::warn(
            "daemon.pane.restart_unwritten",
            fields! {
                "pane" => self.pane,
                "waited_at_most_ms" => LINE_WRITTEN_WITHIN.as_millis(),
                "impact" => "the pane's writer has not said whether it typed the resume. It may \
                             still type the line if the shell holds the terminal",
                "check" => "whether the agent came back; if not, what the pane is showing, \
                            since its shell is not reading",
            },
        );
        Ok(())
    }
}

/// How the program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    Asked,
    Killed,
}

/// Why a restart stopped short, and where it left the pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failed {
    /// Nothing was ended.
    NotFlushed(String),
    /// The program is still running after SIGKILL.
    StillRunning,
    /// The program ended and the shell did not hold the terminal for the resume.
    ShellAway,
    /// The program ended and the resume could not be typed.
    NotTyped(String),
}

impl Restarting {
    /// Carries the restart out, and once it has ended the agent, hands its variables to the
    /// pane, whose resume keeps them for a daemon restart or a reopen. Every path that restarts
    /// an agent goes through here, so none of them forgets them.
    pub(crate) fn carried_out_for(self, shared: &crate::session::Shared) -> (Reply, bool) {
        let (pane, env) = (self.pane.clone(), self.env.clone());
        let Restarting {
            program,
            session,
            line,
            refuse_with_draft,
            target,
            mended,
            helper,
            guard,
            ..
        } = self;
        // A helper being ended in its agent's place has no prompt to hold a draft.
        if refuse_with_draft
            && helper.is_none()
            && target.group.is_some()
            && matches!(
                crate::messages::prompt::look(&target.io, &program, &shared.detecting, false),
                crate::messages::prompt::AtPrompt::Holds(_)
            )
        {
            log::info(
                "daemon.pane.restart.held_for_draft",
                fields! { "pane" => pane, "program" => program },
            );
            drop(guard);
            let restarted = proto::Restarted {
                program,
                killed: false,
                typed: String::new(),
                prompt_has_draft: true,
            };
            return (
                Reply {
                    detail: Some(Box::new(Detail::Restarted(restarted))),
                    ..Reply::refused("the prompt holds text that has not been sent")
                },
                false,
            );
        }
        // Taken while the pane still holds the agent, so that it says which harness.
        let restarted = shared.lock().pane_event(&pane, PaneEvent::Restarted);
        let outcome = restart(&target, &line, Timing::daemon());
        match resume_coming(&outcome) {
            Coming::Typed => {
                shared.lock().resume_typed(&pane, env, mended);
                if let Some(restarted) = restarted {
                    shared.telemetry.record(restarted);
                }
            }
            Coming::EndedUntyped => {
                shared.lock().restart_untyped(&target, env);
            }
            // Whenever this agent does leave, no restart ended it.
            Coming::StillRunning => target.io.discards().set_ended_by_restart(false),
            Coming::NothingEnded => {}
        }
        if let Some(group) = helper
            && matches!(outcome, Err(Failed::NotFlushed(_) | Failed::StillRunning))
        {
            shared.lock().helper_not_ended(&pane, group);
        }
        drop(guard);
        (said(&pane, &program, &session, &line, &outcome), changed_the_pane(&outcome))
    }
}

/// What a restart that came to an outcome left of its agent and of the resume.
#[derive(Debug, PartialEq, Eq)]
enum Coming {
    /// The agent ended and its resume was typed at the shell.
    Typed,
    /// The agent ended and nothing was typed, so no agent is coming back in its session.
    EndedUntyped,
    /// The agent was signalled and runs on.
    StillRunning,
    NothingEnded,
}

fn resume_coming(outcome: &Result<Ended, Failed>) -> Coming {
    match outcome {
        Ok(_) => Coming::Typed,
        Err(Failed::ShellAway | Failed::NotTyped(_)) => Coming::EndedUntyped,
        Err(Failed::StillRunning) => Coming::StillRunning,
        Err(Failed::NotFlushed(_)) => Coming::NothingEnded,
    }
}

/// Whether a restart that came to `outcome` signalled or ended its agent.
fn changed_the_pane(outcome: &Result<Ended, Failed>) -> bool {
    !matches!(outcome, Err(Failed::NotFlushed(_)))
}

/// Restarts the agent `target` holds, typing `line` at its shell once it has gone.
pub(crate) fn restart(target: &impl Target, line: &str, timing: Timing) -> Result<Ended, Failed> {
    target.refuse_input(true);
    let outcome = restart_refusing(target, line, timing);
    target.refuse_input(false);
    outcome
}

fn restart_refusing(target: &impl Target, line: &str, timing: Timing) -> Result<Ended, Failed> {
    target.flush_input().map_err(|error| Failed::NotFlushed(error.to_string()))?;
    let prompts = target.directories_said();
    target.terminate();
    let ended = if until(timing.grace, timing.look_every, || !target.running()) {
        Ended::Asked
    } else {
        let deadline = clock::machine_now() + timing.killed_within;
        target.kill();
        let left = deadline.saturating_duration_since(clock::machine_now());
        if !until(left, timing.look_every, || !target.running()) {
            return Err(Failed::StillRunning);
        }
        Ended::Killed
    };
    // Detection seeing the agent go is waited for too, so that once this answers, the pane's
    // record names no agent until the resumed one starts, and a wait for it to be idle is not
    // met by the one that was ended.
    let mut shell_since = None;
    let mut ready = |at_deadline| {
        if !target.shell_holds() {
            shell_since = None;
            return false;
        }
        let since = shell_since.get_or_insert_with(clock::machine_now);
        let agent_left = at_deadline || target.agent_left();
        let prompt_drawn = target.directories_said() > prompts;
        // Silence from the old agent says nothing about a shell that just took the terminal.
        let shell_quiet = since.elapsed() >= timing.quiet
            && (at_deadline
                || target.drawn_at().is_none_or(|drawn| drawn.elapsed() >= timing.quiet));
        agent_left && (prompt_drawn || shell_quiet)
    };
    if !until(timing.prompt_within, timing.look_every, || ready(false)) && !ready(true) {
        return Err(Failed::ShellAway);
    }
    target.flush_input().map_err(|error| Failed::NotTyped(error.to_string()))?;
    target.type_line(line)?;
    Ok(ended)
}

/// Whether `done` came true within `within`, looking every `every`.
fn until(within: Duration, every: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = clock::machine_now() + within;
    loop {
        if done() {
            return true;
        }
        if clock::machine_now() >= deadline {
            return false;
        }
        std::thread::sleep(every);
    }
}

/// The answer to a restart, logged as it is given. The line is in the answer, which goes to
/// whoever asked, and never in the log: an environment change can carry a proxy's password.
fn said(
    pane: &str,
    program: &str,
    session: &str,
    line: &str,
    outcome: &Result<Ended, Failed>,
) -> Reply {
    match outcome {
        Ok(ended) => {
            log::info(
                "daemon.pane.restarted",
                fields! {
                    "pane" => pane,
                    "program" => program,
                    "session" => session,
                    "killed" => *ended == Ended::Killed,
                },
            );
            let restarted = proto::Restarted {
                program: program.to_string(),
                killed: *ended == Ended::Killed,
                typed: line.to_string(),
                prompt_has_draft: false,
            };
            Reply { detail: Some(Box::new(Detail::Restarted(restarted))), ..Reply::done() }
        }
        Err(failed) => {
            let (what, impact, check) = match failed {
                Failed::NotFlushed(error) => (
                    format!(
                        "could not empty the pane's input ({error}), so {program} was left running"
                    ),
                    "nothing was ended, and the agent runs on as it was",
                    "whether the pane's terminal still exists; restarting again tries again",
                ),
                Failed::StillRunning => (
                    format!("{program} was still running after SIGKILL"),
                    "the agent's processes are still in the pane, and its session was not resumed",
                    "whether the program is stuck in the kernel, as on a hung mount; it may end \
                     on its own once that answers",
                ),
                Failed::ShellAway => (
                    format!(
                        "{program} ended, and the pane's shell did not hold the terminal for the resume"
                    ),
                    "the pane is left with whatever holds its terminal, and the session was not \
                     resumed",
                    "what is running in the pane; the session can be resumed by hand",
                ),
                Failed::NotTyped(error) => (
                    format!("{program} ended, and its resume could not be typed ({error})"),
                    "the pane is left at its shell, and the session was not resumed",
                    "whether the pane is closing; the session can be resumed by hand",
                ),
            };
            log::warn(
                "daemon.pane.restart_failed",
                fields! {
                    "pane" => pane,
                    "program" => program,
                    "session" => session,
                    "why" => what,
                    "impact" => impact,
                    "check" => check,
                },
            );
            Reply::refused(format!("{what}; session {session} is resumed by: {line}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::kill::{kill_groups, testing};

    #[test]
    fn a_group_number_reused_in_another_session_does_not_keep_a_restart_waiting() {
        // SAFETY: getpgrp only reads the calling process's group.
        let group = unsafe { libc::getpgrp() };
        let shell = pty::process_session(0).expect("the test process has a session");
        let mut live =
            Live { pane: "p1".to_string(), io: PaneIo::idle(0), group: Some(group), shell };
        assert!(live.running(), "the group is alive in the pane's session");

        live.shell = 0;
        assert!(!live.running(), "the same group is alive outside the pane's session");
    }

    #[test]
    fn a_shell_owned_group_gets_only_one_forced_signal() {
        testing::first_kill_reaches_the_leader_alone();
        let (mut leader, child) = testing::stubborn();
        let group = leader.id().cast_signed();
        let mut live =
            Live { pane: "p1".to_string(), io: PaneIo::idle(0), group: Some(group), shell: 0 };
        live.kill();
        assert!(pty::process_started(group).is_some(), "the group is in another session");

        live.shell = pty::process_session(group).expect("the group belongs to a session");
        live.kill();
        let until = Instant::now() + Duration::from_secs(5);
        while pty::process_started(group).is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let ended = pty::process_started(group).is_none();
        let survived = pty::process_started(child).is_some();
        kill_groups(&[group], KILLED_WITHIN, "the test fixture");
        leader.wait().expect("the leader is reaped");
        assert!(ended, "the signal reached the group in the pane's session");
        assert!(survived, "the group leader could have been reaped between signals");
    }

    /// What the Restart sheet and the CLI print is one line with single spaces: a string that
    /// loses a line continuation keeps the next line's indent mid-sentence.
    #[test]
    fn every_refusal_is_one_line_with_single_spaces() {
        let refusals = [
            Unrestartable::NoSession,
            Unrestartable::NoResume,
            Unrestartable::GroupUnknown,
            Unrestartable::PanesOwn,
        ];
        for refusal in refusals {
            let said = refusal.said("p1w3r0ab2n", "claude");
            assert!(!said.contains("  ") && !said.contains('\n'), "{refusal:?}: {said:?}");
        }
    }

    const FAST: Timing = Timing {
        grace: Duration::from_millis(100),
        killed_within: Duration::from_millis(100),
        prompt_within: Duration::from_millis(200),
        quiet: Duration::from_millis(20),
        look_every: Duration::from_millis(5),
    };

    #[derive(Default, PartialEq, Eq)]
    enum Shell {
        #[default]
        AtPrompt,
        Away,
        StartsNextJob,
        Quiet,
    }

    /// A pane whose program ends after the signals it ignores, and whose shell draws a prompt
    /// once it has the terminal back. Every step is written down in order.
    #[derive(Default)]
    struct Fake {
        steps: RefCell<Vec<String>>,
        /// How many signals it takes to end the program: one is SIGTERM, two is SIGKILL.
        ends_after: usize,
        signals: Cell<usize>,
        unkillable: bool,
        kill_takes: Duration,
        looks_since_kill: Cell<usize>,
        shell: Shell,
        shell_checks_before_foreground: usize,
        shell_checks: Cell<usize>,
        job_holds_terminal: Cell<bool>,
        refused: Cell<bool>,
    }

    impl Fake {
        fn step(&self, step: &str) {
            self.steps.borrow_mut().push(step.to_string());
        }

        fn steps(&self) -> Vec<String> {
            self.steps.borrow().clone()
        }
    }

    impl Target for Fake {
        fn refuse_input(&self, refused: bool) {
            self.refused.set(refused);
            self.step(if refused { "refuse" } else { "accept" });
        }

        fn flush_input(&self) -> io::Result<()> {
            self.step("flush");
            Ok(())
        }

        fn terminate(&self) {
            self.signals.set(self.signals.get() + 1);
            self.step("term");
        }

        fn kill(&self) {
            self.signals.set(self.signals.get() + 1);
            self.step("kill");
            std::thread::sleep(self.kill_takes);
            self.looks_since_kill.set(0);
        }

        fn running(&self) -> bool {
            self.looks_since_kill.set(self.looks_since_kill.get() + 1);
            self.unkillable || self.signals.get() < self.ends_after
        }

        fn shell_holds(&self) -> bool {
            let checks = self.shell_checks.get();
            self.shell_checks.set(checks + 1);
            checks >= self.shell_checks_before_foreground
                && self.shell != Shell::Away
                && !self.job_holds_terminal.get()
                && !self.running()
        }

        fn agent_left(&self) -> bool {
            if self.shell == Shell::StartsNextJob {
                self.job_holds_terminal.set(true);
            }
            !self.running()
        }

        fn directories_said(&self) -> u64 {
            u64::from(!self.running() && self.shell == Shell::AtPrompt)
        }

        fn drawn_at(&self) -> Option<Instant> {
            (self.shell != Shell::Quiet).then(Instant::now)
        }

        fn type_line(&self, line: &str) -> Result<(), Failed> {
            assert!(self.refused.get(), "the line is typed while everybody else's is refused");
            self.step(&format!("type {line}"));
            Ok(())
        }
    }

    #[test]
    fn input_is_emptied_before_the_program_ends_and_again_before_the_resume_is_typed() {
        let fake = Fake { ends_after: 1, ..Fake::default() };
        assert_eq!(restart(&fake, "claude --resume s-1", FAST), Ok(Ended::Asked));
        assert_eq!(
            fake.steps(),
            ["refuse", "flush", "term", "flush", "type claude --resume s-1", "accept"]
        );
    }

    #[test]
    fn a_program_that_ignores_being_asked_is_killed_after_the_grace() {
        let fake = Fake { ends_after: 2, ..Fake::default() };
        assert_eq!(restart(&fake, "codex resume s-2", FAST), Ok(Ended::Killed));
        assert_eq!(
            fake.steps(),
            ["refuse", "flush", "term", "kill", "flush", "type codex resume s-2", "accept"]
        );
    }

    #[test]
    fn nothing_is_typed_while_the_program_runs_on_and_input_is_taken_again() {
        let fake = Fake { unkillable: true, ..Fake::default() };
        assert_eq!(restart(&fake, "claude --resume s-3", FAST), Err(Failed::StillRunning));
        assert_eq!(fake.steps(), ["refuse", "flush", "term", "kill", "accept"]);
    }

    /// A handoff waits only so long for a restart, so the time is not to be spent twice.
    #[test]
    fn a_kill_that_took_all_its_time_is_looked_at_once_more_and_not_waited_for() {
        let fake = Fake { unkillable: true, kill_takes: FAST.killed_within, ..Fake::default() };
        assert_eq!(restart(&fake, "claude --resume s-5", FAST), Err(Failed::StillRunning));
        assert_eq!(fake.looks_since_kill.get(), 1);
    }

    #[test]
    fn nothing_is_typed_into_whatever_holds_the_terminal_instead_of_the_shell() {
        let fake = Fake { ends_after: 1, shell: Shell::Away, ..Fake::default() };
        assert_eq!(restart(&fake, "claude --resume s-4", FAST), Err(Failed::ShellAway));
        assert_eq!(fake.steps(), ["refuse", "flush", "term", "accept"]);
    }

    #[test]
    fn after_the_agent_exits_the_resume_waits_for_the_shell_to_take_the_foreground() {
        let fake = Fake { ends_after: 1, shell_checks_before_foreground: 1, ..Fake::default() };
        let timing = Timing { look_every: Duration::ZERO, ..FAST };
        assert_eq!(restart(&fake, "claude --resume s-4", timing), Ok(Ended::Asked));
        assert_eq!(fake.shell_checks.get(), 2);
    }

    #[test]
    fn nothing_is_typed_when_the_shell_gives_the_terminal_to_its_next_job() {
        let fake = Fake { ends_after: 1, shell: Shell::StartsNextJob, ..Fake::default() };
        let timing = Timing { prompt_within: Duration::ZERO, ..FAST };
        assert_eq!(restart(&fake, "claude --resume s-4", timing), Err(Failed::ShellAway));
        assert_eq!(fake.steps(), ["refuse", "flush", "term", "accept"]);
    }

    #[test]
    fn quiet_from_before_the_shell_took_the_terminal_does_not_count_as_a_prompt() {
        let fake = Fake { ends_after: 1, shell: Shell::Quiet, ..Fake::default() };
        let timing = Timing { prompt_within: Duration::ZERO, quiet: Duration::MAX, ..FAST };
        assert_eq!(restart(&fake, "claude --resume s-4", timing), Err(Failed::ShellAway));
        assert_eq!(fake.steps(), ["refuse", "flush", "term", "accept"]);
    }

    /// A shell drawing on and on says nothing of its prompt either way, and the resume is typed
    /// once its patience is out rather than never.
    #[test]
    fn a_shell_that_never_seems_at_its_prompt_is_typed_at_once_its_patience_is_out() {
        struct Busy(Fake);
        impl Target for Busy {
            fn refuse_input(&self, refused: bool) {
                self.0.refuse_input(refused);
            }
            fn flush_input(&self) -> io::Result<()> {
                self.0.flush_input()
            }
            fn terminate(&self) {
                self.0.terminate();
            }
            fn kill(&self) {
                self.0.kill();
            }
            fn running(&self) -> bool {
                self.0.running()
            }
            fn shell_holds(&self) -> bool {
                self.0.shell_holds()
            }
            fn agent_left(&self) -> bool {
                self.0.agent_left()
            }
            fn directories_said(&self) -> u64 {
                0
            }
            fn drawn_at(&self) -> Option<Instant> {
                Some(Instant::now())
            }
            fn type_line(&self, line: &str) -> Result<(), Failed> {
                self.0.type_line(line)
            }
        }
        let busy = Busy(Fake { ends_after: 1, ..Fake::default() });
        let started = Instant::now();
        assert_eq!(restart(&busy, "claude --resume s-5", FAST), Ok(Ended::Asked));
        assert!(started.elapsed() >= FAST.prompt_within, "it waited for the prompt");
        assert!(busy.0.steps().contains(&"type claude --resume s-5".to_string()));
    }

    #[test]
    fn only_a_restart_that_typed_its_resume_has_an_agent_coming_back() {
        assert_eq!(resume_coming(&Ok(Ended::Asked)), Coming::Typed);
        assert_eq!(resume_coming(&Ok(Ended::Killed)), Coming::Typed);
        assert_eq!(resume_coming(&Err(Failed::ShellAway)), Coming::EndedUntyped);
        assert_eq!(resume_coming(&Err(Failed::NotTyped(String::new()))), Coming::EndedUntyped);
        assert_eq!(resume_coming(&Err(Failed::StillRunning)), Coming::StillRunning);
        assert_eq!(resume_coming(&Err(Failed::NotFlushed(String::new()))), Coming::NothingEnded);
    }

    #[test]
    fn a_restart_changed_its_pane_unless_it_stopped_before_ending_anything() {
        assert!(!changed_the_pane(&Err(Failed::NotFlushed("gone".to_string()))));
        assert!(changed_the_pane(&Err(Failed::StillRunning)));
        assert!(changed_the_pane(&Err(Failed::ShellAway)));
        assert!(changed_the_pane(&Err(Failed::NotTyped("full".to_string()))));
        assert!(changed_the_pane(&Ok(Ended::Asked)));
    }

    #[test]
    fn restarts_gate_drains_aborts_and_times_out() {
        let gate = Arc::new(Restarts::default());
        assert_eq!(gate.drain(Duration::from_millis(20)), Drain::Drained);

        let guard = gate.claim("p1").expect("nothing restarts in p1");
        assert!(gate.claim("p1").is_none(), "one restart at a time in a pane");
        assert!(gate.claim("p2").is_some(), "another pane is free");
        assert_eq!(gate.drain(Duration::from_millis(15)), Drain::TimedOut(1));

        let dropping = Arc::clone(&gate);
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(guard);
        });
        assert_eq!(dropping.drain(Duration::from_secs(2)), Drain::Drained);
        worker.join().unwrap();

        let _stuck = gate.claim("p1").expect("the first restart in p1 is over");
        let aborting = Arc::clone(&gate);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            aborting.abort_drain();
        });
        assert_eq!(gate.drain(Duration::from_secs(2)), Drain::Aborted);
        stopper.join().unwrap();
    }
}
