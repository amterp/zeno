use std::path::Path;
use std::sync::Arc;

use proto::event::Event as Payload;
use proto::pane_request;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_detect::Manifests;

use crate::clock::{self, Moment};
use crate::command_status::{Ending, Exit};
use crate::crash;
use crate::pane::TerminalPane;
use crate::persist;
use crate::pty;
use crate::restart::{self, Restarting, Unrestartable};
use crate::state_since;

use super::panes::{LabelFrom, given_name, relabel};
use super::restore::flag_names;
use super::verbs::forget_compaction;
use super::{Reply, Session, Shared, live_record};

/// Whether `agent`, which detection has just found in the pane, is the one a restart resumed in
/// the session the pane kept for it ([`crate::pane::ResumeLeft::restarted`]): the same harness,
/// started with that session among its arguments, as the resume the restart typed starts it.
///
/// The harness's name alone is not enough. The resume can fail and somebody start the harness
/// afresh inside the wait, and a pane that claimed the old session for it would have a restart
/// end the fresh session to resume the old one. So an agent whose arguments cannot be read, or
/// that a wrapper started without passing the session on, is not taken for the resumed one, and
/// its pane shows no session until it reports.
pub(super) fn resumed_by_restart(
    terminal: &TerminalPane,
    manifests: Option<&Manifests>,
    agent: Option<&str>,
) -> bool {
    use zeno_detect::Processes as _;
    let (Some(left), Some(manifests), Some(agent)) =
        (terminal.resume_left.as_ref().filter(|left| left.restarted), manifests, agent)
    else {
        return false;
    };
    let io = &terminal.io;
    let Some(group) = io.foreground_group().and_then(|group| u32::try_from(group).ok()) else {
        return false;
    };
    let shell = io.shell().and_then(|shell| u32::try_from(shell).ok()).unwrap_or(group);
    zeno_detect::System
        .job(shell, group)
        .and_then(|job| zeno_detect::agent_arguments(&job, manifests))
        .is_some_and(|(found, arguments)| {
            agent == left.resume.agent
                && manifests.speaks_for(&zeno_detect::Agent::new(agent), found.id())
                && arguments.contains(&left.resume.session)
        })
}

/// Detection found `agent` in `pane`, whose record still names the one found before. When they
/// differ, says so in the log and forgets what the old one said about itself; true when that
/// changed what a restart brings back. `resumed` is [`resumed_by_restart`]'s answer for it.
pub(super) fn agent_changing(
    record: &mut proto::Pane,
    terminal: &mut TerminalPane,
    manifests: Option<&Manifests>,
    pane: &str,
    agent: Option<&str>,
    resumed: bool,
) -> bool {
    if record.harness.as_deref() == agent {
        return false;
    }
    log::info(
        "daemon.agent.changed",
        fields! {
            "pane" => pane,
            "from" => record.harness.as_deref().unwrap_or_default(),
            "to" => agent.unwrap_or_default(),
        },
    );
    // What an agent said about itself leaves with it. Not when a pane with no agent is first
    // recognised: its statusline can report before the first probe lands, and that report is
    // the new agent's.
    let replaced = record.harness.is_some();
    // A helper resumed in the agent's place was never the agent, so the session is still the
    // pane's to bring back.
    let helper_group = if replaced && agent.is_none() {
        group_of_resumed_helper(terminal, manifests)
    } else {
        None
    };
    let awaited =
        helper_group.is_some().then(|| (terminal.session_id.clone(), terminal.resume.take()));
    let unread = harness_gone(record, manifests);
    let mut unsaved = replaced && agent_left(record, terminal, pane, agent, unread);
    if let Some((session_id, resume)) = awaited {
        terminal.session_id = session_id;
        terminal.resume = resume;
        terminal.helper_group = helper_group;
        terminal.describe_session(record);
    }
    if agent.is_some() {
        unsaved |= helper_left(record, terminal, RESUME_AGENT_STARTED);
        terminal.unnamed_agent = None;
        unsaved |= terminal.gave_way.take().is_some();
        // Another agent is here before it was known how the last one ended: not a crash.
        settle_left(record, terminal, None);
        // However the last command in the pane ended, it was not this agent's ending.
        terminal.io.screen().program_status.command(|command| {
            command.take_exit();
            command.forget_owed_status();
        });
        unsaved |= forget_crash(record, terminal);
    }
    if let Some(agent) = agent
        && drop_first_prompt_for_other_harness(terminal, manifests, agent)
    {
        record.pending = super::pending_work(terminal);
    }
    if let Some(left) = terminal.resume_left.take_if(|_| agent.is_some()) {
        if resumed {
            // The agent a restart resumed. A harness that reports its session only at its first
            // prompt, as Codex does, runs this session unreported until then.
            terminal.session_id = Some(left.resume.session.clone());
            terminal.session_group = terminal.io.foreground_group();
            terminal.resume = Some(left.resume);
        } else {
            resume_dropped(pane, &left.resume, RESUME_AGENT_STARTED);
            terminal.describe_session(record);
        }
        unsaved = true;
    }
    terminal.session_name.agent_changed(pane, replaced, record.name.as_deref());
    unsaved
}

/// Whether no manifest has rules for the harness of `record`'s agent, as after a handoff from a
/// daemon that shipped one this does not. Its program can still be at work: only what reads it has
/// gone.
pub(super) fn harness_gone(record: &proto::Pane, manifests: Option<&Manifests>) -> bool {
    manifests.zip(record.harness.as_deref()).is_some_and(|(manifests, harness)| {
        manifests.source(&zeno_detect::Agent::new(harness)).is_none()
    })
}

/// The pane's foreground group, when what it runs is one of its harness's helpers, started by a
/// resume in place of the agent ([`zeno_detect::helper_resumed`]).
fn group_of_resumed_helper(terminal: &TerminalPane, manifests: Option<&Manifests>) -> Option<i32> {
    use zeno_detect::Processes as _;
    let resume = terminal.resume.as_ref()?;
    let foreground = terminal.io.foreground_group()?;
    let group = u32::try_from(foreground).ok()?;
    let shell = terminal.io.shell().and_then(|shell| u32::try_from(shell).ok()).unwrap_or(group);
    let job = zeno_detect::System.job(shell, group)?;
    let agent = zeno_detect::Agent::new(&resume.agent);
    zeno_detect::helper_resumed(&job, &agent, &resume.session, manifests?).then_some(foreground)
}

/// Whether the helper `terminal` keeps its session for no longer runs in its foreground. Its group
/// alone does not say so: what launched the helper can outlive it there.
fn helper_gone(terminal: &TerminalPane, manifests: Option<&Manifests>) -> bool {
    let known = terminal.resume.as_ref().is_some_and(|resume| {
        manifests.is_some_and(|manifests| manifests.agent_named(&resume.agent).is_some())
    });
    terminal.helper_group.is_some()
        && (terminal.helper_group != terminal.io.foreground_group()
            || (known && group_of_resumed_helper(terminal, manifests).is_none()))
}

/// Lets go of the session kept while a helper ran in its agent's place, the helper having gone or
/// an agent having started: whatever runs now is not known to be in that session.
fn helper_left(record: &mut proto::Pane, terminal: &mut TerminalPane, reason: &str) -> bool {
    if terminal.helper_group.take().is_none() {
        return false;
    }
    terminal.session_id = None;
    if let Some(resume) = terminal.resume.take() {
        resume_dropped(&record.pane, &resume, reason);
    }
    terminal.describe_session(record)
}

/// Whether `found`, the agent detected in a pane, is of the harness `left`, the one that left it:
/// the same, or either a variant of the other, since a variant's hooks can report its base's name.
fn same_harness(manifests: Option<&Manifests>, left: &str, found: Option<&str>) -> bool {
    let Some(found) = found else { return false };
    let speaks_for = |agent: &str, named: &str| {
        manifests.is_some_and(|known| known.speaks_for(&zeno_detect::Agent::new(agent), named))
    };
    found == left || speaks_for(found, left) || speaks_for(left, found)
}

/// Whether agents of `one` and `other` keep their sessions in one place, as a harness and all its
/// variants do.
pub(crate) fn shares_sessions(manifests: Option<&Manifests>, one: &str, other: &str) -> bool {
    let harness = |agent: &str| {
        let agent = zeno_detect::Agent::new(agent);
        let base = manifests.and_then(|known| known.bases(&agent).last().cloned());
        base.unwrap_or(agent)
    };
    harness(one) == harness(other) || same_harness(manifests, one, Some(other))
}

fn drop_first_prompt_for_other_harness(
    terminal: &mut TerminalPane,
    manifests: Option<&Manifests>,
    agent: &str,
) -> bool {
    // A wrapper can hide the session of a resumed agent. Keep its task for the same harness.
    if terminal
        .ready
        .first_prompt_harness()
        .is_some_and(|wanted| !same_harness(manifests, wanted, Some(agent)))
    {
        terminal.ready.drop_first_prompt();
        return true;
    }
    false
}

/// How long the state file holds a pane's resume after detection sees its agent leave the pane.
///
/// A machine shutting down ends every agent and can then kill the daemon with no signal for it to
/// act on, so for a few seconds the daemon sees each agent leave exactly as one that quit. The
/// daemon cannot tell the two apart as they happen: the agent is its shell's child, and its exit
/// status never reaches the daemon. So the saved resume outlives the agent this long. A daemon
/// that dies inside the window brings the pane back in its session, and one that lives through
/// it drops the resume, as it did at once before. Thirty seconds because the wait costs only
/// that a daemon restarted this soon after a `/exit` resumes the session that was quit, while
/// too short a wait loses the session of every agent on the machine.
pub(crate) const RESUME_KEPT_AFTER_AGENT_LEFT: std::time::Duration =
    std::time::Duration::from_secs(30);

const RESUME_AGENT_LEFT: &str = "its agent left the pane";
const RESUME_AGENT_REPLACED: &str = "another agent replaced its agent";
const RESUME_SESSION_CHANGED: &str = "its agent reported another session";
const RESUME_AGENT_STARTED: &str = "an agent started in the pane after its agent left";
const RESUME_FORGOTTEN: &str = "its agent asked for the session to be forgotten";
const RESUME_HELPER_LEFT: &str = "the helper running in its agent's place left the pane";
const RESUME_NOT_BACK: &str = "its agent was restarted and did not come back";

/// Says that `pane` no longer comes back in `resume`'s session after a restart, and why. A pane
/// that comes back as a shell has otherwise nothing in the log to say when its resume went.
fn resume_dropped(pane: &str, resume: &persist::Resume, reason: &str) {
    log::info(
        "session.resume.dropped",
        fields! {
            "pane" => pane,
            "agent" => resume.agent,
            "session" => resume.session,
            "reason" => reason,
            "impact" => "a restart stops bringing this pane back in the session once the state \
                         file is next saved, within seconds; a daemon.state.not_written after \
                         this record means the file still holds it",
        },
    );
}

/// The pane's agent is no longer a crashed one: an agent is in it again, or somebody has taken
/// the pane over. True when there was a crash to forget.
pub(super) fn forget_crash(record: &mut proto::Pane, terminal: &mut TerminalPane) -> bool {
    terminal.crash_report = None;
    let resumed = terminal.crash_resume.take().is_some();
    let crashed = record.crash.take().is_some();
    if resumed {
        terminal.describe_session(record);
    }
    crashed || resumed
}

/// Writes down that the agent that has left `pane` crashed with `status`, keeping `resume` for
/// whoever restarts it. Nothing here starts it again: a crash loop is worse than a dead pane.
fn agent_crashed(
    record: &mut proto::Pane,
    terminal: &mut TerminalPane,
    name: &str,
    harness: String,
    status: i32,
    resume: Option<&persist::Resume>,
) {
    let now_ms = clock::now_ms();
    let signal = crash::signal_name(status).unwrap_or_default();
    terminal.crash_report = terminal
        .io
        .agent_pid_last()
        .filter(|_| crash::leaves_report(&signal))
        .and_then(|pid| crash::ReportSearch::start(pid, now_ms));
    terminal.crash_resume = resume.cloned();
    log::warn(
        "daemon.agent.crashed",
        fields! {
            "pane" => name,
            "agent" => harness,
            "exit_status" => status,
            "signal" => signal,
            "resumes" => resume.is_some(),
            "impact" => "the pane has no agent and shows crashed until one starts in it or \
                         somebody types into it; nothing restarts it unasked",
            "check" => "the pane's scrollback for what the agent last printed, and the crash \
                        report the pane's record names once the system has written one; \
                        restarting the pane's agent resumes its session when it reported one",
        },
    );
    record.crash = Some(proto::PaneCrash {
        // Numbered when the pane's episodes are next brought up to date.
        number: 0,
        since_ms: now_ms,
        exit_status: status,
        signal,
        report_path: String::new(),
        report_pending: terminal.crash_report.is_some(),
        harness,
        resumes: resume.is_some(),
    });
    // An earlier finish nobody has seen would show beside the crash, and outlast it.
    record.finished_unseen = false;
}

/// Forgets what the agent that has left `pane` said about itself, saying whether it had a resume,
/// which the state file now loses: at once when `replaced_by`, the agent detected in its place,
/// is one, and otherwise once [`RESUME_KEPT_AFTER_AGENT_LEFT`] has passed. An agent a restart
/// ended is coming back in its session, so until then the pane's record goes on showing it.
///
/// An agent whose shell says it ended abnormally is written down as crashed
/// ([`crash::crashed`]), with its resume kept past that time for a restart. Not one that is only
/// `unread` ([`harness_gone`]), which has not ended.
fn agent_left(
    record: &mut proto::Pane,
    terminal: &mut TerminalPane,
    name: &str,
    replaced_by: Option<&str>,
    unread: bool,
) -> bool {
    record.facts = None;
    record.session_transcript = None;
    record.set_adapter(proto::Adapter::Unsaid);
    terminal.turns.reports_turns = false;
    terminal.session_id = None;
    terminal.session_group = None;
    terminal.confirms_prompts = false;
    terminal.context_session = None;
    terminal.close_after_turn = None;
    let ended_by_restart = terminal.io.discards().take_ended_by_restart();
    let restarting = ended_by_restart || terminal.io.discards().is_restarting();
    let now_ms = clock::now_ms();
    let run_is_one_command =
        record.command.as_deref().is_none_or(crate::command_status::runs_one_command);
    let mut ending = Ending::Unsaid;
    terminal.io.screen().program_status.command(|command| {
        ending = command.agent_left(now_ms, run_is_one_command);
        if restarting || replaced_by.is_some() || unread {
            command.forget_owed_status();
            ending = Ending::Unsaid;
        }
    });
    let exit = if let Ending::Said(exit) = ending { Some(exit) } else { None };
    let crashed = crash::crashed(exit, now_ms, false);
    let resume = terminal.resume.take();
    let resumed = resume.is_some() || crashed.is_some();
    if let Some(status) = crashed {
        let harness = record.harness.clone().unwrap_or_default();
        agent_crashed(record, terminal, name, harness, status, resume.as_ref());
    }
    terminal.left_unsaid = (ending == Ending::Owed).then(|| crate::pane::LeftUnsaid {
        harness: record.harness.clone().unwrap_or_default(),
        at_ms: now_ms,
        finished: false,
    });
    match resume {
        Some(resume) if replaced_by.is_some() => {
            resume_dropped(name, &resume, RESUME_AGENT_REPLACED);
        }
        Some(resume) => {
            let kept = RESUME_KEPT_AFTER_AGENT_LEFT;
            let why = if restarting {
                "a restart ended its agent to resume this session, which the pane still shows \
                 until the resumed agent starts or the time is up"
            } else {
                "its agent left the pane, which a machine shutting down also causes; a daemon \
                 that dies before the time is up brings the pane back in this session"
            };
            log::info(
                "session.resume.kept",
                fields! {
                    "pane" => name,
                    "agent" => resume.agent,
                    "session" => resume.session,
                    "for_ms" => kept.as_millis(),
                    "why" => why,
                },
            );
            terminal.resume_left = Some(crate::pane::ResumeLeft {
                resume,
                until: clock::now() + kept,
                restarted: restarting,
            });
        }
        None => {}
    }
    terminal.describe_session(record);
    let left = record.harness.as_deref().unwrap_or_default();
    if !restarting {
        terminal.restart_env = persist::Environment::default();
    }
    forget_compaction(&mut terminal.compaction, name, left, restarting);
    terminal.ready.agent_left(restarting.then_some(left));
    record.pending = super::pending_work(terminal);
    record.closes_after_turn = false;
    resumed
}

/// Settles how the agent [`agent_left`] was left waiting on ended, now that its shell has said
/// `exit` or will not say. One that crashed is written down as one that left with its status
/// already said is; any other that left its work has finished. True when that changed `record`.
fn settle_left(record: &mut proto::Pane, terminal: &mut TerminalPane, exit: Option<Exit>) -> bool {
    let Some(left) = terminal.left_unsaid.take() else { return false };
    // Somebody typing has taken the pane over, as in a pane that already reads crashed.
    let taken_over = terminal.io.last_input_at_ms().is_some_and(|typed_ms| typed_ms > left.at_ms);
    let restarting = terminal.io.discards().is_restarting();
    let Some(status) = crash::crashed(exit, clock::now_ms(), restarting || taken_over) else {
        let finished = left.finished && !record.finished_unseen;
        record.finished_unseen |= left.finished;
        return finished;
    };
    let resume = terminal.resume_left.take_if(|kept| !kept.restarted).map(|kept| kept.resume);
    let name = record.pane.clone();
    agent_crashed(record, terminal, &name, left.harness, status, resume.as_ref());
    terminal.describe_session(record);
    true
}

/// An agent that reported its session and that detection never found has ended with `exit`. It is
/// written down as crashed if it did; true when that changed `record`. One that quit leaves the
/// pane as it was.
fn unnamed_agent_ended(
    record: &mut proto::Pane,
    terminal: &mut TerminalPane,
    exit: Option<Exit>,
) -> bool {
    let Some(harness) = terminal.unnamed_agent.take() else { return false };
    let restarting = terminal.io.discards().is_restarting();
    let Some(status) = crash::crashed(exit, clock::now_ms(), restarting) else { return false };
    let resume = terminal.resume.take();
    terminal.session_id = None;
    terminal.session_group = None;
    terminal.context_session = None;
    let name = record.pane.clone();
    agent_crashed(record, terminal, &name, harness, status, resume.as_ref());
    terminal.describe_session(record);
    true
}

impl Shared {
    /// Waits briefly for a starting daemon's manifests, before the session's lock is taken for
    /// something that can run a saved resume: they say how to put one recorded from a helper right.
    pub(crate) fn await_manifests_to_resume(&self) {
        self.detecting.manifests_within(crate::control::MANIFESTS_PATIENCE);
    }
}

impl Session {
    /// The pane at `index` runs something else in its foreground now.
    pub(super) fn foreground_moved(&mut self, index: usize) {
        let manifests = self.detecting.manifests();
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        if helper_gone(terminal, manifests.as_deref())
            && helper_left(&mut pane.record, terminal, RESUME_HELPER_LEFT)
        {
            self.persister.changed();
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Lets go of each session kept for a helper that left its pane while no daemon was reading what
    /// the pane runs, as during a handoff.
    pub(crate) fn drop_helpers_gone(&mut self) {
        for index in 0..self.panes.len() {
            self.foreground_moved(index);
        }
    }

    /// The shell of the pane at `index` has said how the agent that left it ended, or will not say.
    pub(super) fn agent_ended(&mut self, index: usize, exit: Option<Exit>) {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let before_shown = pane.record.shown_state();
        let changed = settle_left(&mut pane.record, terminal, exit)
            || unnamed_agent_ended(&mut pane.record, terminal, exit);
        if !changed {
            return;
        }
        state_since::date_idle(before_shown, &mut pane.record, clock::now_ms());
        self.persister.changed();
        let record = live_record(&self.panes[index]);
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
    }

    /// Publishes the pane's record when its session or how it resumes has moved on it.
    pub(super) fn session_described(&mut self, index: usize, transcript_changed: bool) {
        let pane = &mut self.panes[index];
        if pane.body.terminal().is_some_and(|terminal| terminal.describe_session(&mut pane.record))
            || transcript_changed
        {
            let record = self.panes[index].record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Keeps the session id a report says, while its agent is the pane's or before detection has
    /// found one, as a session's name counts; true when it changed. Not forgotten by `--clear`,
    /// which a harness sends as a session starts, perhaps after the new session's id.
    pub(super) fn session_identified(
        &mut self,
        index: usize,
        agent: &str,
        said: Option<String>,
    ) -> Option<bool> {
        let manifests = self.detecting.manifests();
        let pane = &mut self.panes[index];
        let terminal = pane.body.terminal_mut()?;
        let said = said?;
        if pane.record.harness.as_deref().is_some_and(|found| found != agent) {
            return None;
        }
        let id = Some(said).filter(|id| !id.is_empty());
        // A report can also arrive late, from the agent whose ending the pane already waits on.
        let nobody_known = pane.record.harness.is_none()
            && pane.record.crash.is_none()
            && terminal.left_unsaid.is_none();
        if id.is_some() && nobody_known {
            terminal.unnamed_agent = Some(agent.to_string());
            let one_command =
                pane.record.command.as_deref().is_none_or(crate::command_status::runs_one_command);
            terminal.io.screen().program_status.command(|command| {
                command.unnamed_agent_reported(clock::now_ms(), one_command);
            });
        }
        let dropped_prompt = id.is_some()
            && drop_first_prompt_for_other_harness(terminal, manifests.as_deref(), agent);
        // An empty id asks for the session to be forgotten, and the one a pane shows for a
        // restarted agent is held apart from `session_id`.
        let shown_for_restart = |left: &mut crate::pane::ResumeLeft| {
            id.is_none() && left.restarted && left.resume.agent == agent
        };
        let forgotten = terminal.resume_left.take_if(shown_for_restart);
        if let Some(left) = &forgotten {
            resume_dropped(&pane.record.pane, &left.resume, RESUME_FORGOTTEN);
        }
        if id.is_some() {
            terminal.helper_group = None;
            terminal.gave_way = None;
        }
        let changed = terminal.session_id != id || forgotten.is_some();
        let group = id.as_ref().and_then(|_| terminal.io.foreground_group());
        let group_changed = group.is_some() && terminal.session_group != group;
        terminal.session_group = group.or(terminal.session_group.filter(|_| id.is_some()));
        // The same session again is worth another try at its resume when the last one could not
        // be built, or when a different process is now running it.
        let already_held = !changed
            && !group_changed
            && (id.is_none() || (terminal.resume.is_some() && terminal.resume_missed != id));
        if changed {
            log::debug(
                "session.id.reported",
                fields! { "pane" => pane.record.pane, "agent" => agent, "known" => id.is_some() },
            );
            terminal.session_id.clone_from(&id);
            // Whether or not a resume can be built for the session reported: the one kept is
            // another session's.
            if let Some(left) =
                terminal.resume_left.take_if(|left| Some(&left.resume.session) != id.as_ref())
            {
                resume_dropped(&pane.record.pane, &left.resume, RESUME_SESSION_CHANGED);
                self.persister.changed();
            }
        }
        if dropped_prompt {
            self.pending_changed(index);
        }
        if already_held {
            return None;
        }
        let resume =
            id.as_deref().and_then(|session| self.resume_of(index, agent, session, group?));
        if let Some(session) = id.as_deref().filter(|_| resume.is_none()) {
            self.resume_missed(index, agent, session);
        }
        if resume.is_some() || changed {
            self.resume_changed(index, resume);
        }
        Some(changed)
    }

    /// Builds each pane's resume that was recorded from one of its harness's helpers again, from
    /// the agent where that is running, which knows its own flags. Elsewhere it stays as recorded
    /// until it runs ([`persist::Resume::starts_a_helper`]).
    pub(crate) fn mend_resumes(&mut self) {
        for index in 0..self.panes.len() {
            self.mend_resume(index);
        }
    }

    pub(super) fn mend_resume(&mut self, index: usize) {
        let Some(manifests) = self.detecting.manifests() else { return };
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        if pane.record.harness.is_none() && terminal.helper_group.is_none() {
            terminal.helper_group = group_of_resumed_helper(terminal, Some(&manifests));
        }
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let left = terminal.resume_left.as_mut().map(|left| &mut left.resume);
        let kept = [terminal.resume.as_mut(), left, terminal.crash_resume.as_mut()];
        for resume in kept.into_iter().flatten() {
            resume.runs_as = resume.without_own_argument(&manifests).map(|runs| runs.record());
        }
        let recorded = terminal.resume.clone().filter(|resume| resume.runs_as.is_some());
        self.session_described(index, false);
        let Some(recorded) = recorded else { return };
        let rebuilt = self.panes[index]
            .body
            .terminal()
            .and_then(|terminal| terminal.io.foreground_group())
            .and_then(|group| self.resume_of(index, &recorded.agent, &recorded.session, group));
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        // Its agent's next report builds it again, from the process that runs the session.
        terminal.resume_missed = Some(recorded.session);
        let Some(rebuilt) = rebuilt else { return };
        log::info(
            "session.resume.mended",
            fields! {
                "pane" => pane.record.pane,
                "agent" => rebuilt.agent,
                "why" => "its resume held an argument that starts one of its harness's helpers \
                          rather than the agent",
            },
        );
        terminal.resume = Some(rebuilt);
        if terminal.describe_session(&mut pane.record) {
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        self.persister.changed();
    }

    /// The pane other than `pane` whose agent has the session `resume` starts, or is being started
    /// in it, by what a person calls it. Not one that only keeps the session to be brought back
    /// there, having run a helper in its agent's place.
    fn holder_of(
        &self,
        resume: &persist::Resume,
        pane: &str,
        manifests: Option<&Manifests>,
    ) -> Option<String> {
        let ran_the_agent = |other: &persist::Resume| {
            resume.same_session(other, manifests) && !other.starts_a_helper(manifests)
        };
        let holds = |record: &proto::Pane, terminal: &TerminalPane| {
            let running = terminal.helper_group.is_none()
                && terminal.session_id.as_ref() == Some(&resume.session)
                && record
                    .harness
                    .as_deref()
                    .is_none_or(|agent| shares_sessions(manifests, &resume.agent, agent));
            // One that left can still be running, stopped, and is one the shell can bring back.
            let left = terminal.resume_left.as_ref().map(|left| &left.resume);
            running
                || left.is_some_and(|left| resume.same_session(left, manifests))
                || terminal.resume.as_ref().is_some_and(ran_the_agent)
                || terminal.crash_resume.as_ref().is_some_and(ran_the_agent)
        };
        let open = self.panes.iter().find(|other| {
            other.record.pane != pane
                && other.body.terminal().is_some_and(|terminal| holds(&other.record, terminal))
        });
        if let Some(open) = open {
            return Some(open.record.callsign.as_ref().unwrap_or(&open.record.pane).clone());
        }
        let starting = self
            .closed_in(resume, manifests)
            .find(|closed| closed.reopening && closed.pane.name != pane)?;
        Some(starting.pane.callsign.as_ref().unwrap_or(&starting.pane.name).clone())
    }

    fn closed_in<'a>(
        &'a self,
        resume: &'a persist::Resume,
        manifests: Option<&'a Manifests>,
    ) -> impl Iterator<Item = &'a persist::ClosedPane> {
        self.closed.iter().filter(move |closed| {
            closed.pane.resume.as_ref().is_some_and(|other| resume.same_session(other, manifests))
        })
    }

    /// The process groups that ran in the session `resume` starts, in panes that have closed.
    pub(super) fn groups_closing_in(
        &self,
        resume: &persist::Resume,
        manifests: Option<&Manifests>,
    ) -> Vec<i32> {
        self.closed_in(resume, manifests).flat_map(|closed| closed.groups.iter().copied()).collect()
    }

    /// The pane that has the session `resume` starts, when `pane` must leave it there: `pane` last
    /// ran one of the harness's helpers in it, and the other ran the agent.
    pub(super) fn gives_way(
        &self,
        resume: &persist::Resume,
        pane: &str,
        manifests: Option<&Manifests>,
    ) -> Option<String> {
        resume.starts_a_helper(manifests).then(|| self.holder_of(resume, pane, manifests)).flatten()
    }

    /// Says once per session that its resume could not be built, which otherwise leaves a pane
    /// that will come back after a restart as a shell with nothing to say why.
    fn resume_missed(&mut self, index: usize, agent: &str, session: &str) {
        // A harness whose manifest says no way to resume has nothing to have missed.
        let resumable = self.detecting.manifests().is_some_and(|manifests| {
            manifests.session_resume(&zeno_detect::Agent::new(agent), session, &[], None).is_some()
        });
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        if !resumable || terminal.resume_missed.as_deref() == Some(session) {
            return;
        }
        terminal.resume_missed = Some(session.to_string());
        log::warn(
            "session.resume.unbuilt",
            fields! {
                "pane" => pane.record.pane,
                "agent" => agent,
                "impact" => "after a daemon restart this pane comes back as a shell, not running \
                             its agent's session; tried again at the agent's next report",
                "check" => "whether the agent's manifest says how to resume, and whether its \
                            process was in the pane's foreground with readable arguments when \
                            it reported",
            },
        );
    }

    /// The command that starts the session `session` of the pane's agent again after a restart:
    /// its manifest's resume, or the one a wrapper named in the agent's `ZENO_RESUME`, with
    /// the arguments the agent process is running with now, read off the pane's foreground job.
    /// Read now because a session is reported from inside the agent, so it is running; after a
    /// restart there is nothing left to read. None when the manifest does not say how, or the
    /// agent's process will not say what it was started with.
    fn resume_of(
        &self,
        index: usize,
        agent: &str,
        session: &str,
        group: i32,
    ) -> Option<persist::Resume> {
        use zeno_detect::Processes as _;
        let manifests = self.detecting.manifests()?;
        let terminal = self.panes[index].body.terminal()?;
        let io = &terminal.io;
        let group = u32::try_from(group).ok()?;
        let shell = io.shell().and_then(|shell| u32::try_from(shell).ok()).unwrap_or(group);
        // A wrapper that names a variant in ZENO_AGENT runs its base's binary, which is what the
        // job shows; the variant's manifest, with the base's [session] laid under it, resumes it.
        let agent_in_pane = zeno_detect::Agent::new(agent);
        let job = zeno_detect::System.job(shell, group)?;
        let job = zeno_detect::without_helpers(job, &agent_in_pane, &manifests);
        let (found, arguments) = zeno_detect::agent_arguments(&job, &manifests)?;
        if !manifests.speaks_for(&agent_in_pane, found.id()) {
            return None;
        }
        let named = zeno_detect::agent_process(&job, &manifests)
            .and_then(|(_, process)| zeno_detect::System.resume_hint(process.pid));
        let mut resume =
            manifests.session_resume(&agent_in_pane, session, &arguments, named.as_deref())?;
        if let Some(why) = &resume.ignored {
            log::warn(
                "session.resume.named_unusable",
                fields! {
                    "pane" => self.panes[index].record.pane,
                    "agent" => agent,
                    "why" => why,
                    "impact" => "after a daemon restart this pane resumes its session through \
                                 the agent's manifest rather than the command its wrapper \
                                 named, so whatever the wrapper sets up is not set up again",
                    "check" => "the ZENO_RESUME the wrapper exports: one program and its \
                                arguments, separated by spaces, with {session} as a word of \
                                its own",
                },
            );
        }
        // The agent's own executable where it was started from a path, so an agent an alias runs
        // from outside `PATH` is the one resumed, rather than whichever the name finds there.
        if let Some(program) = zeno_detect::agent_program(&job, &manifests)
            && let Some(first) = resume.command.first_mut()
            && Path::new(&program).file_name() == Some(std::ffi::OsStr::new(first.as_str()))
        {
            *first = program;
        }
        Some(persist::Resume {
            agent: agent.to_string(),
            session: session.to_string(),
            command: resume.command,
            uncarried: resume.uncarried,
            env: terminal.restart_env.clone(),
            files: resume.files,
            runs_as: None,
        })
    }

    /// Stop showing the session of the process a failed restart ended. Keep its resume on disk
    /// for the same time as any agent that left. A replacement may already run that same session.
    pub(crate) fn restart_untyped(&mut self, target: &restart::Live, env: persist::Environment) {
        target.io.discards().set_ended_by_restart(false);
        let pane = &target.pane;
        let Some(index) = self.pane_index(pane) else { return };
        let Some(terminal) = self.panes[index].body.terminal() else { return };
        if !Arc::ptr_eq(&terminal.io, &target.io)
            || terminal.session_group.is_some_and(|group| Some(group) != target.group)
        {
            return;
        }
        self.restarted_with(pane, env);
        let manifests = self.detecting.manifests();
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        if let Some(resume) = terminal.resume.take() {
            let kept = RESUME_KEPT_AFTER_AGENT_LEFT;
            log::info(
                "session.resume.kept",
                fields! {
                    "pane" => pane.record.pane,
                    "agent" => resume.agent,
                    "session" => resume.session,
                    "for_ms" => kept.as_millis(),
                    "why" => "a restart ended its agent and could not type its resume; a daemon \
                              that dies before the time is up brings the pane back in this session",
                },
            );
            let until = clock::now() + kept;
            terminal.resume_left =
                Some(crate::pane::ResumeLeft { resume, until, restarted: false });
        } else if terminal
            .resume_left
            .as_ref()
            .is_some_and(|left| left.resume.starts_a_helper(manifests.as_deref()))
        {
            // Nothing ran, so the pane goes on keeping the session it gave way on.
            terminal.gave_way = terminal.resume_left.take().map(|left| left.resume);
        } else if let Some(left) = &mut terminal.resume_left {
            left.restarted = false;
        }
        terminal.session_id = None;
        terminal.session_group = None;
        let dropped_first = terminal.ready.holds_first_prompt();
        if dropped_first {
            terminal.ready.drop_first_prompt();
        }
        if terminal.describe_session(&mut pane.record) {
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        if dropped_first {
            self.pending_changed(index);
        }
        // The persister learns when the wait ends as it copies the session.
        self.persister.changed();
    }

    /// A restart is about to type the resume of the agent that crashed in `pane`, or of the one it
    /// came back without. The pane stops
    /// reading crashed now, before the typing can be taken for somebody's, and the resume is
    /// kept as one a restart is bringing back ([`crate::pane::ResumeLeft::restarted`]): the
    /// agent that starts takes it as its own, and one that never does loses it.
    fn crash_restarting(&mut self, pane: &str) {
        let Some(index) = self.pane_index(pane) else { return };
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let Some(resume) = terminal.crash_resume.take().or_else(|| terminal.gave_way.clone())
        else {
            return;
        };
        terminal.crash_report = None;
        pane.record.crash = None;
        let until = clock::now() + RESUME_KEPT_AFTER_AGENT_LEFT;
        terminal.resume_left = Some(crate::pane::ResumeLeft { resume, until, restarted: true });
        terminal.describe_session(&mut pane.record);
        let record = pane.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        self.persister.changed();
    }

    /// A restart is about to end the helper `pane` runs in its agent's place. The session is the
    /// restart's to bring back from here, as a crashed agent's is ([`Session::crash_restarting`]).
    /// The helper's process group, or None when the pane runs no helper.
    fn helper_restarting(&mut self, pane: &str) -> Option<i32> {
        let terminal = self.terminal_mut(pane)?;
        let group = terminal.helper_group.take()?;
        terminal.session_id = None;
        if let Some(resume) = terminal.resume.take() {
            let until = clock::now() + RESUME_KEPT_AFTER_AGENT_LEFT;
            terminal.resume_left = Some(crate::pane::ResumeLeft { resume, until, restarted: true });
        }
        self.persister.changed();
        Some(group)
    }

    /// A restart ended nothing, so the pane goes back to how [`Session::helper_restarting`] found
    /// it, to be restarted again; unless the helper in `group` has since left by itself.
    pub(crate) fn helper_not_ended(&mut self, pane: &str, group: i32) {
        let Some(index) = self.pane_index(pane) else { return };
        let Some(terminal) = self.panes[index].body.terminal_mut() else { return };
        let Some(left) = terminal.resume_left.take_if(|left| left.restarted) else { return };
        terminal.session_id = Some(left.resume.session.clone());
        terminal.resume = Some(left.resume);
        terminal.helper_group = Some(group);
        self.persister.changed();
        self.foreground_moved(index);
    }

    /// A restart typed `pane`'s resume, with `env`. `mended` is the agent's resume, when it typed
    /// that and the pane keeps one that starts a helper.
    pub(crate) fn resume_typed(
        &mut self,
        pane: &str,
        env: persist::Environment,
        mended: Option<persist::Resume>,
    ) {
        if let Some(mended) = mended
            && let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            let kept = terminal.resume_left.as_mut().filter(|left| left.restarted);
            if let Some(resume) = terminal.resume.as_mut().or(kept.map(|left| &mut left.resume))
                && resume.session == mended.session
            {
                *resume = mended;
                self.session_described(index, false);
            }
        }
        self.restarted_with(pane, env);
    }

    /// The agent in `pane` was restarted with `env`: it runs with those variables now, so each
    /// resume built for it sets them again.
    pub(crate) fn restarted_with(&mut self, pane: &str, env: persist::Environment) {
        let Some(index) = self.pane_index(pane) else { return };
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        // The resume is the agent's again once it has started, and until then is the one kept
        // for it.
        let kept = terminal.resume_left.as_mut().filter(|left| left.restarted);
        if let Some(resume) = terminal.resume.as_mut().or(kept.map(|left| &mut left.resume)) {
            resume.env.clone_from(&env);
            self.persister.changed();
        }
        terminal.restart_env = env;
    }

    /// Keeps what starts the pane's agent session again, saving it when it changed.
    fn resume_changed(&mut self, index: usize, resume: Option<persist::Resume>) {
        let pane = &mut self.panes[index];
        if let Some(terminal) = pane.body.terminal_mut() {
            if resume.is_some() {
                terminal.resume_missed = None;
            }
            if terminal.resume == resume {
                return;
            }
            let session = resume.as_ref().map(|resume| resume.session.as_str());
            if let Some(old) = terminal.resume.as_ref().filter(|old| Some(&*old.session) != session)
            {
                resume_dropped(&pane.record.pane, old, RESUME_SESSION_CHANGED);
            }
            // The session kept for a restarted agent, reported before detection found it.
            if resume.is_some() {
                terminal.resume_left = None;
            }
            terminal.resume = resume;
            self.persister.changed();
        }
    }

    /// What a report says of the session's name, kept in step with the pane's
    /// ([`crate::session_name`]); true when the pane took the session's name, or a name is now to
    /// be typed into the session that was not before - both are what the doorbell is told of. A name counts while
    /// its agent is the pane's, or before detection has found one: a statusline can report before
    /// the first probe lands.
    pub(super) fn session_named(
        &mut self,
        index: usize,
        facts_cleared: bool,
        context_cleared: bool,
        agent: &str,
        said: Option<&str>,
        from: LabelFrom,
    ) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        let ours = pane.record.harness.as_deref().is_none_or(|found| found == agent);
        let dropped_label = context_cleared && ours && pane.record.name_from_session;
        if dropped_label {
            relabel(&mut pane.record, None, LabelFrom::Session);
        }
        let label = pane.record.name.clone();
        let wanted = terminal.session_name.wanted().map(str::to_string);
        if facts_cleared || (context_cleared && ours) {
            let given = label.as_deref().filter(|_| !pane.record.name_from_session);
            terminal.session_name.cleared(&pane.record.pane, given);
        }
        let taken = said.filter(|_| ours).and_then(|said| {
            terminal.session_name.heard(&pane.record.pane, said, label.as_deref())
        });
        let taken = taken.or_else(|| {
            let confirmed = ours
                && from == LabelFrom::Given
                && pane.record.name_from_session
                && said == label.as_deref();
            confirmed.then_some(label).flatten()
        });
        let changed = terminal.session_name.wanted() != wanted.as_deref();
        if changed && wanted.is_some() && said == wanted.as_deref() {
            terminal.io.chore_taken();
        }
        let taken = taken.filter(|taken| {
            let name = &self.panes[index].record.pane;
            let Some(holder) =
                given_name(Some(taken)).and_then(|taken| self.callsign_holder(taken, name))
            else {
                return true;
            };
            log::info(
                "session.name.held",
                fields! {
                    "pane" => name,
                    "agent" => agent,
                    "holder" => holder,
                    "impact" => "the pane keeps its name, since its agent's session is called \
                                 what another pane here has as its callsign",
                },
            );
            false
        });
        if !dropped_label && taken.is_none() {
            return changed;
        }
        let pane = &mut self.panes[index];
        if let Some(taken) = taken {
            log::info(
                "session.name.taken",
                fields! { "pane" => pane.record.pane, "agent" => agent },
            );
            relabel(&mut pane.record, Some(taken), from);
        }
        let record = pane.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        true
    }

    /// Checks a restart of a pane's agent and readies its pane, and hands back what runs it with
    /// the session unlocked.
    pub(crate) fn restarting(
        &mut self,
        restart: &pane_request::Restart,
    ) -> Result<Restarting, Reply> {
        if self.replacing == super::Replacing::Draining || self.replacing.is_frozen() {
            return Err(Reply::refused(super::HANDING_OVER));
        }
        let already =
            || Err(Reply::refused(format!("pane {}'s agent is already restarting", restart.pane)));
        let Some(guard) = self.restarts.claim(&restart.pane) else { return already() };
        if self.awaits_a_restarted_agent(&restart.pane) {
            return already();
        }
        if let Some(index) = self.pane_index(&restart.pane) {
            self.foreground_moved(index);
            self.mend_resume(index);
        }
        let mut restarting = self.restart(restart)?;
        restarting.helper = self.helper_restarting(&restarting.pane);
        if let Some(group) = restarting.target.group {
            if let Some(terminal) = self
                .pane_index(&restarting.pane)
                .and_then(|index| self.panes[index].body.terminal_mut())
            {
                terminal.session_group.get_or_insert(group);
            }
        } else {
            self.crash_restarting(&restarting.pane);
        }
        restarting.guard = Some(guard);
        Ok(restarting)
    }

    /// Whether a restart has typed a resume in `pane` whose agent is still to be found there.
    pub(super) fn awaits_a_restarted_agent(&self, pane: &str) -> bool {
        self.pane_index(pane).map(|index| &self.panes[index]).is_some_and(|pane| {
            pane.record.harness.is_none()
                && pane.body.terminal().is_some_and(|terminal| {
                    terminal.resume_left.as_ref().is_some_and(|left| left.restarted)
                })
        })
    }

    /// Checks a restart of a pane's agent, and hands back what runs it.
    fn restart(&self, restart: &pane_request::Restart) -> Result<Restarting, Reply> {
        let pane = self.find_pane(&restart.pane)?;
        let terminal = Self::need_terminal(pane)?;
        let name = &restart.pane;
        // A crashed agent has left nothing to end: its resume is typed at the shell it left.
        let crashed = pane.record.crash.as_ref().filter(|_| pane.record.harness.is_none());
        let (session, agent, resume, group, shell) = if let Some(crash) = crashed {
            let (Some(resume), Some(shell)) = (&terminal.crash_resume, terminal.io.shell()) else {
                return Err(Reply::refused(Unrestartable::CrashedUnresumable.said(name, "")));
            };
            (resume.session.clone(), crash.harness.clone(), resume, None, shell)
        } else if let (Some(resume), Some(shell)) = (&terminal.gave_way, terminal.io.shell()) {
            (resume.session.clone(), resume.agent.clone(), resume, None, shell)
        } else {
            let Some(session) = terminal
                .session_id
                .clone()
                .or_else(|| terminal.resume.as_ref().map(|resume| resume.session.clone()))
            else {
                return Err(Reply::refused(Unrestartable::NoSession.said(name, "its agent")));
            };
            let Some(resume) = &terminal.resume else {
                let agent = pane.record.harness.as_deref().unwrap_or("its agent");
                return Err(Reply::refused(Unrestartable::NoResume.said(name, agent)));
            };
            let agent = pane.record.harness.as_ref().unwrap_or(&resume.agent).clone();
            let helper = || {
                terminal
                    .helper_group
                    .filter(|&group| terminal.io.foreground_group() == Some(group))
                    .map(i32::cast_unsigned)
            };
            let (Some(group), Some(shell)) =
                (terminal.io.agent_group().or_else(helper), terminal.io.shell())
            else {
                return Err(Reply::refused(Unrestartable::GroupUnknown.said(name, &agent)));
            };
            let group = group.cast_signed();
            if group == shell {
                return Err(Reply::refused(Unrestartable::PanesOwn.said(name, &agent)));
            }
            (session, agent, resume, Some(group), shell)
        };
        let manifests = self.detecting.manifests();
        let manifests = manifests.as_deref();
        if let Some(holder) = self.gives_way(resume, name, manifests) {
            return Err(Reply::refused(restart::held_by(name, &holder)));
        }
        if resume.starts_a_helper(manifests)
            && self.groups_closing_in(resume, manifests).into_iter().any(pty::group_exists)
        {
            return Err(Reply::refused(format!(
                "pane {name}'s session is still ending in a pane that has closed; ask again in a \
                 few seconds"
            )));
        }
        let mut variables: Vec<(&str, &str)> =
            restart.env.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        variables.sort_unstable();
        if let Some(fault) =
            variables.iter().find_map(|&(name, value)| restart::variable_fault(name, value))
        {
            return Err(Reply::refused(fault));
        }
        let shell_path = self.settings.shell.as_ref().and_then(|shell| shell.command.as_deref());
        let shell_path = pty::shell(shell_path, &self.inherited);
        let env = persist::Environment(restart.env.clone().into_iter().collect());
        let mended = manifests.and_then(|manifests| resume.without_own_argument(manifests));
        let directory = Path::new(&pane.record.directory);
        let runnable = mended.as_ref().unwrap_or(resume).runnable(name, directory);
        let flags = flag_names(runnable.command.get(1..).unwrap_or_default());
        let line = persist::Resume { env: env.clone(), ..runnable }.line(&shell_path);
        log::info(
            "daemon.pane.restarting",
            fields! {
                "pane" => name,
                "agent" => agent,
                "session" => session,
                "flags" => flags,
                "env" => variables.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(","),
            },
        );
        Ok(Restarting {
            pane: name.clone(),
            program: agent,
            session,
            line,
            env,
            refuse_with_draft: restart.refuse_with_draft,
            target: restart::Live {
                pane: name.clone(),
                io: Arc::clone(&terminal.io),
                group,
                shell,
            },
            mended,
            helper: None,
            guard: None,
        })
    }

    /// Drops each resume kept for an agent that left its pane, once its time is up at `now`, and
    /// says when the next one's is. Not while the daemon stops, which has already handed over
    /// what it leaves written down.
    pub(crate) fn drop_resumes_left(&mut self, now: Moment) -> Option<Moment> {
        if self.stopping {
            return None;
        }
        let mut next = None;
        let mut shown = Vec::new();
        let mut dropped_prompts = Vec::new();
        for (index, pane) in self.panes.iter_mut().enumerate() {
            let Some(terminal) = pane.body.terminal_mut() else { continue };
            if let Some(left) = terminal.resume_left.take_if(|left| left.until <= now) {
                let reason = if left.restarted { RESUME_NOT_BACK } else { RESUME_AGENT_LEFT };
                resume_dropped(&pane.record.pane, &left.resume, reason);
                let dropped_prompt = left.restarted && terminal.ready.holds_first_prompt();
                if dropped_prompt {
                    terminal.ready.drop_first_prompt();
                }
                let described = terminal.describe_session(&mut pane.record);
                if dropped_prompt {
                    dropped_prompts.push((index, described));
                } else if described {
                    shown.push(pane.record.clone());
                }
            } else {
                let until = terminal.resume_left.as_ref().map(|left| left.until);
                next = next.into_iter().chain(until).min();
            }
        }
        for (index, described) in dropped_prompts {
            let before = self.panes[index].record.pending.clone();
            self.pending_changed(index);
            if described && self.panes[index].record.pending == before {
                let record = self.panes[index].record.clone();
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
        }
        for record in shown {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        next
    }

    /// Whether any pane's name is still to be typed into its agent's session: one wanted, for an
    /// agent whose manifest says how. A named pane whose agent's harness cannot be renamed keeps
    /// its name wanted, and must not keep the doorbell's thread looking.
    pub(crate) fn wants_session_names(&self) -> bool {
        if !self.names_sessions() {
            return false;
        }
        let Some(manifests) = self.detecting.manifests() else { return false };
        self.panes.iter().any(|pane| {
            let Some(terminal) = pane.body.terminal() else { return false };
            let (Some(name), Some(agent)) =
                (terminal.session_name.wanted(), pane.record.harness.as_deref())
            else {
                return false;
            };
            manifests.session_rename(&zeno_detect::Agent::new(agent), name).is_some()
        })
    }

    /// `name` was typed into the session of the agent in `pane`, or typing it was given up.
    pub(crate) fn session_name_typed(&mut self, pane: &str, name: &str) {
        if let Some(terminal) = self.terminal_mut(pane) {
            terminal.session_name.typed(name);
        }
    }

    /// The agent in `pane` was seen to take its name.
    pub(crate) fn session_name_taken(&mut self, pane: &str) {
        if let Some(terminal) = self.terminal_mut(pane) {
            terminal.io.chore_taken();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{mixed_tab, scratch};
    use super::*;

    #[test]
    fn variants_of_one_harness_share_its_sessions_and_other_harnesses_do_not() {
        let dir = scratch("shared-sessions");
        for (id, base) in [("work", "claude"), ("review", "claude"), ("other", "codex")] {
            std::fs::create_dir_all(dir.join(id)).unwrap();
            let manifest =
                format!("id = \"{id}\"\nextends = \"{base}\"\nmin_engine_version = 26\n");
            std::fs::write(dir.join(id).join("manifest.toml"), manifest).unwrap();
        }
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
        let (known, warnings) = Manifests::load(&zeno_detect::Sources {
            shipped: Some(&shipped),
            harnesses: Some(&dir),
            ..zeno_detect::Sources::default()
        });
        assert!(warnings.is_empty(), "{warnings:?}");
        let shares = |one, other| shares_sessions(Some(&known), one, other);
        assert!(shares("work", "review") && shares("work", "claude") && shares("claude", "work"));
        assert!(!shares("work", "other") && !shares("claude", "codex"));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn helper_holding(session: &mut Session, group: i32) {
        let terminal = session.terminal_mut("terminal").unwrap();
        terminal.session_id = Some("s-1".to_string());
        terminal.resume = Some(persist::Resume {
            agent: "claude".to_string(),
            session: "s-1".to_string(),
            command: ["claude", "--resume", "s-1"].map(str::to_string).to_vec(),
            uncarried: None,
            env: persist::Environment::default(),
            files: Vec::new(),
            runs_as: None,
        });
        terminal.helper_group = Some(group);
    }

    fn sessions(session: &mut Session) -> (Option<String>, bool, bool) {
        let terminal = session.terminal_mut("terminal").unwrap();
        (terminal.session_id.clone(), terminal.resume.is_some(), terminal.resume_left.is_some())
    }

    #[test]
    fn a_restart_that_ends_nothing_leaves_the_helpers_session_to_be_asked_for_again() {
        let dir = scratch("helper-not-ended");
        let (shared, _events, pid) = mixed_tab(&dir);
        let mut session = shared.lock();
        helper_holding(&mut session, pid);

        assert_eq!(session.helper_restarting("terminal"), Some(pid));
        assert_eq!(sessions(&mut session), (None, false, true));
        session.helper_not_ended("terminal", pid);
        assert_eq!(sessions(&mut session), (Some("s-1".to_string()), true, false));

        assert_eq!(session.helper_restarting("terminal"), Some(pid), "it can be asked again");
        session.helper_not_ended("terminal", pid + 1);
        assert_eq!(
            sessions(&mut session),
            (None, false, false),
            "the helper has left the terminal"
        );
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_handoff_says_which_helper_holds_a_session_and_the_next_daemon_checks_it_still_does() {
        let dir = scratch("helper-handed");
        let (shared, _events, pid) = mixed_tab(&dir);
        let mut session = shared.lock();
        helper_holding(&mut session, pid);
        let mut handing = session.handing();
        session.recapture(&mut handing).unwrap();
        assert_eq!(handing.helper_groups.get("terminal"), Some(&pid));

        session.drop_helpers_gone();
        assert_eq!(sessions(&mut session), (Some("s-1".to_string()), true, false));
        session.terminal_mut("terminal").unwrap().helper_group = Some(pid + 1);
        session.drop_helpers_gone();
        assert_eq!(sessions(&mut session), (None, false, false));
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }
}
