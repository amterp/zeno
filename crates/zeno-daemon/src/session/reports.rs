use std::collections::HashMap;
use std::sync::Arc;

use proto::event::Event as Payload;
use proto::pane_request;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_detect::Manifests;

use crate::clock;
use crate::detect;
use crate::effects::{Report, Reported};
use crate::facts;
use crate::messages::{Block, BlockNotice, Declared, Over};
use crate::pane::{Pane, PaneIo, TerminalPane, Turns, TypedBy};
use crate::pty;
use crate::state_since;

use super::resume::{agent_changing, harness_gone, resumed_by_restart};
use super::settings::{agent_clears, agent_compacts, agent_trusts_osc_7501, harness_has_resume};
use super::{Reply, Session, live_record, replaced, sync_episodes, sync_last_input};

/// The most prompt reports kept for the doorbell's thread between its looks.
const PROMPT_REPORTS_KEPT: usize = 64;

/// What a pane's harness said about one of its prompts, by the harness's id for it. Held only
/// until the doorbell's thread matches it with the wake it typed there, and never written down or
/// logged: a submitted prompt is what was typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PromptReport {
    /// Handed to the harness's prompt hooks, any of which may still block it.
    Submitted { pane: String, id: String, prompt: String },
    /// Acted on: a hook later in the turn it started reported it.
    Accepted { pane: String, id: String },
}

/// What a report says happened to its agent's context, and what its harness calls that.
struct ContextReport {
    kind: proto::ContextChangeKind,
    id: Option<String>,
}

impl ContextReport {
    fn taken_from(report: &mut pane_request::Report) -> ContextReport {
        ContextReport { kind: report.context_change(), id: report.context_change_id.take() }
    }

    fn already_heard(&self, pane: &proto::Pane) -> bool {
        self.id.as_ref().is_some_and(|id| {
            pane.context_change.as_ref().and_then(|held| held.id.as_ref()) == Some(id)
        })
    }
}

fn turn_ended(pane: &str, agent: Option<&str>, waiting: bool) {
    log::debug(
        "daemon.agent.turn_ended",
        fields! { "pane" => pane, "agent" => agent.unwrap_or_default(), "waiting" => waiting },
    );
}

fn set_reported_field(record: &mut proto::Pane, what: Reported) -> Result<bool, Reported> {
    match what {
        Reported::Title(title) => Ok(replaced(&mut record.title, title)),
        Reported::TypeTitle(title) => Ok(replaced(&mut record.type_title, title)),
        Reported::TypeNotice(notice) => Ok(replaced(&mut record.type_notice, notice)),
        Reported::Cwd(directory) => {
            let directory = directory.display().to_string();
            let transcript_cleared = record
                .session_transcript
                .take_if(|said| !facts::transcript_directory_matches(&said.directory, &directory))
                .is_some();
            Ok(replaced(&mut record.directory, directory) || transcript_cleared)
        }
        Reported::ShiftCapture(capture) => Ok(replaced(&mut record.shift_capture, capture)),
        Reported::UnreadInput(unread) => Ok(replaced(&mut record.unread_input, unread)),
        Reported::ImagePaste(ready) => Ok(replaced(&mut record.image_paste, ready)),
        Reported::TakesText(takes) => Ok(replaced(&mut record.takes_text, takes)),
        Reported::ProgramStatus(records) => {
            Ok(crate::program_status::apply_to_pane(record, records))
        }
        what => Err(what),
    }
}

/// Whether a pane's agent has finished something nobody has seen, once its detection goes from
/// `before` to `after`. An agent that was working or waiting on you has finished when it goes
/// idle or leaves the pane, which is how a crash or a one-shot run ends; working or waiting
/// again is new work, which a view shows as that instead. An idle agent leaving changes nothing.
fn finished_unseen(
    before: (Option<&str>, proto::AgentState),
    after: (Option<&str>, proto::AgentState),
    was: bool,
) -> bool {
    if after.0.is_some() && at_work(after.1) {
        return false;
    }
    let stopped = after.1 == proto::AgentState::Idle || after.0 != before.0;
    was || (before.0.is_some() && at_work(before.1) && stopped)
}

/// Whether an agent in `state` is in a turn: working, or waiting on you within one.
fn at_work(state: proto::AgentState) -> bool {
    matches!(state, proto::AgentState::Working | proto::AgentState::Blocked)
}

/// Where a change of agent state leaves the agent's turn: working or waiting on you after not
/// doing either is a turn started, and idle after either is one ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    Started,
    Ended,
    Neither,
}

impl Turn {
    pub(crate) fn between(before: proto::AgentState, after: proto::AgentState) -> Turn {
        match (at_work(before), at_work(after)) {
            (false, true) => Turn::Started,
            (true, false) if after == proto::AgentState::Idle => Turn::Ended,
            _ => Turn::Neither,
        }
    }
}

/// Marks the pane's agent as reporting through its adapter, saying whether that is news. Called
/// only for what an adapter alone says - a state, a session id, a sub-agent, a new session's
/// clear - since Claude Code runs a statusline that reports its context with no adapter
/// installed. Only once detection has named the agent: a report from no agent - a statusline's last run after its agent
/// left - would otherwise pass to whichever agent comes next. One naming another agent than the
/// detected one is not this agent's adapter either.
fn adapter_heard(record: &mut proto::Pane, agent: &str) -> bool {
    let own =
        record.harness.as_deref().is_some_and(|detected| agent.is_empty() || detected == agent);
    let heard = own && record.adapter() != proto::Adapter::Reporting;
    if heard {
        record.set_adapter(proto::Adapter::Reporting);
    }
    heard
}

/// Every adapter reports by the end of a turn, so one that has not by then is not installed, or
/// not running - or its harness has none.
fn adapter_silent_unless_heard(record: &mut proto::Pane, manifests: Option<&Manifests>) {
    if record.adapter() == proto::Adapter::Unsaid {
        record.set_adapter(silence(record.harness.as_deref(), manifests));
    }
}

/// What an agent that ended a turn without reporting is: silent when its harness has an adapter
/// this daemon knows of, which installing would make it report through, and otherwise none.
pub(super) fn silence(agent: Option<&str>, manifests: Option<&Manifests>) -> proto::Adapter {
    match agent.zip(manifests) {
        Some((agent, manifests))
            if manifests.adapter_for(agent).is_some_and(|a| a.adapter.reports) =>
        {
            proto::Adapter::Silent
        }
        _ => proto::Adapter::None,
    }
}

/// Takes facts a report changed into the pane's record, noting a wait declared or withdrawn.
fn take_facts(record: &mut proto::Pane, facts: Option<proto::AgentFacts>, agent: &str) {
    let declared = is_waiting(facts.as_ref()) && !is_waiting(record.facts.as_ref());
    let withdrawn = !is_waiting(facts.as_ref()) && is_waiting(record.facts.as_ref());
    record.facts = facts;
    if withdrawn {
        log::debug(
            "daemon.report.waiting_cleared",
            fields! { "pane" => record.pane, "by" => "report" },
        );
    }
    if declared {
        // An agent waiting on its own work has not finished.
        record.finished_unseen = false;
        log::debug("daemon.report.waiting", fields! { "pane" => record.pane, "agent" => agent });
    }
}

pub(super) fn is_waiting(facts: Option<&proto::AgentFacts>) -> bool {
    facts.is_some_and(|facts| facts.waiting.is_some())
}

/// The state a report says its agent is in, taken out of it, or a refusal.
fn own_state(report: &mut pane_request::Report) -> Result<Option<zeno_detect::State>, Reply> {
    match report.state.take().map(proto::AgentState::try_from) {
        None => Ok(None),
        Some(_) if report.harness.is_empty() => {
            Err(Reply::refused("a state needs the name of the agent reporting it"))
        }
        Some(Ok(
            state @ (proto::AgentState::Working
            | proto::AgentState::Blocked
            | proto::AgentState::Idle),
        )) => Ok(Some(detect::state_of(state))),
        Some(_) => Err(Reply::refused("an agent reports itself working, blocked or idle")),
    }
}

/// Which measures of how full its context is a report carried.
#[derive(Debug, Clone, Copy, Default)]
struct Measured {
    used: bool,
    tokens: bool,
}

/// Raises `record`'s context generation, which a plugin guards an intent with, and forgets each
/// measure of how full the context was that the report beginning it did not give: a plugin
/// judging the new generation must not see the old context's numbers under it and compact an
/// agent that has just been compacted.
fn new_context(record: &mut proto::Pane, measured: Measured) {
    record.compacting_itself = false;
    record.context_generation += 1;
    let Some(facts) = record.facts.as_mut() else { return };
    if !measured.used {
        facts.context_used = None;
    }
    if !measured.tokens {
        facts.context_tokens = None;
    }
}

fn reset_stale_context(
    facts: Option<&mut proto::AgentFacts>,
    new_session: bool,
    change: proto::ContextChangeKind,
) {
    let Some(facts) = facts else { return };
    if new_session {
        (facts.context_used, facts.context_tokens, facts.cost_usd) = (None, None, None);
        facts.context_window_tokens = None;
    } else if change == proto::ContextChangeKind::Compacted {
        facts.context_tokens = None;
    }
}

/// A key that leaves the same dialog open keeps its original date for notification timing.
fn date_state(
    before_shown: proto::PaneState,
    record: &mut proto::Pane,
    blocked_since_ms: &mut Option<u64>,
    again: bool,
) {
    let now_ms = clock::now_ms();
    state_since::date_idle(before_shown, record, now_ms);
    if record.agent_state() != proto::AgentState::Blocked {
        return;
    }
    if !again || blocked_since_ms.is_none() {
        *blocked_since_ms = Some(now_ms);
    }
}

/// A refusal for a report declaring a wait until a process exits that has exited already: the
/// wait would never end.
fn gone_process(report: &pane_request::Report) -> Option<Reply> {
    let pid = report.waiting_until_exits?;
    (!crate::messages::process_exists(pid, None)).then(|| {
        Reply::refused(format!(
            "no process {pid}: it has already exited, or never ran, so a wait on it would never \
             end; no wait is declared"
        ))
    })
}

/// A refusal for a report of a submitted or accepted prompt that does not name the agent whose
/// harness took it, which is the agent a carried message is read by.
fn unattributed_prompt(report: &pane_request::Report) -> Option<Reply> {
    let of_a_prompt = report.submitted_prompt.is_some()
        || report.submitted_prompt_id.is_some()
        || report.accepted_prompt_id.is_some();
    (of_a_prompt && report.harness.is_empty())
        .then(|| Reply::refused("a prompt's report needs the name of the agent reporting it"))
}

/// Whether a report that says no wait leaves standing the one the agent declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    No,
    /// A process or sender condition, which only that condition or the agent ends.
    OnCondition,
    /// The adapter's prompt hook, for a prompt Zeno typed: a wake or a compaction. That is
    /// nobody moving the agent on, and the turn it starts is not the agent's work waking it.
    ThroughPrompt,
}

/// Whether a report leaves standing the wait the agent declared, although it says no wait: one
/// with a state, from the adapter's prompt hook. The agent saying no wait itself ends any.
fn keeps_wait(
    pane: &Pane,
    agent: &str,
    state: Option<zeno_detect::State>,
    report: &pane_request::Report,
) -> Kept {
    let Some(terminal) = pane.body.terminal() else { return Kept::No };
    if state.is_none()
        || report.waiting.as_deref() != Some("")
        || !terminal.holds_declared_wait(&pane.record)
    {
        return Kept::No;
    }
    if pane.record.facts.as_ref().is_some_and(wait_has_condition) {
        if state == Some(zeno_detect::State::Working)
            && pane.record.harness.as_deref() == Some(agent)
            && pane.record.agent_state() != proto::AgentState::Blocked
            && !terminal.answering
            && human_replied(&pane.record, terminal)
        {
            return Kept::No;
        }
        return Kept::OnCondition;
    }
    if pane.record.facts.as_ref().is_some_and(deadline_passed) {
        return Kept::No;
    }
    let typed = terminal.io.prompted_by(clock::now());
    if typed.is_some_and(TypedBy::is_zenos) { Kept::ThroughPrompt } else { Kept::No }
}

fn human_replied(record: &proto::Pane, terminal: &TerminalPane) -> bool {
    record.facts.as_ref().is_some_and(|facts| {
        facts.waiting_until_messages_from.iter().any(|sender| zeno_msg::is_human(sender))
    }) && terminal.io.direct_submission_since(terminal.wait_declared_at)
}

/// What a report said of the agent's wait, for when its turn ends: said, which keeps it as the
/// agent's own; kept through a prompt Zeno typed ([`keeps_wait`]); or spoken of at all, which
/// makes it the agent's word rather than the screen's.
fn heard_of_waiting(pane: &mut Pane, said: bool, spoken: bool, kept: Kept) {
    let Some(terminal) = pane.body.terminal_mut() else { return };
    let turns = &mut terminal.turns;
    if said {
        turns.wait_declared = true;
        turns.wait_carried = false;
        turns.wait_serial += 1;
        turns.wait_started_ms = Some(clock::now_ms());
        terminal.wait_declared_at = Some(clock::now());
        let pid = pane.record.facts.as_ref().and_then(|facts| facts.waiting_until_exits);
        turns.wait_process_started =
            pid.and_then(|pid| i32::try_from(pid).ok()).and_then(pty::process_started);
    }
    if kept == Kept::ThroughPrompt {
        carry_wait(&pane.record.pane, turns, "prompt");
    }
    if spoken {
        turns.wait_on_screen = false;
    }
}

/// A turn starting with the agent holding a wait it declared: kept through it when Zeno typed
/// what started it. For an agent with no hooks, the turn's start is all that says a prompt came.
fn carry_through_zenos_turn(record: &proto::Pane, turns: &mut Turns, io: &PaneIo) {
    let facts = record.facts.as_ref();
    // Carrying would renumber the wait under a delivery or process watch about to end it.
    let on_condition = facts.is_some_and(wait_has_condition);
    if is_waiting(facts)
        && !on_condition
        && !facts.is_some_and(deadline_passed)
        && !turns.wait_on_screen
        && io.turn_typed_by().is_some_and(TypedBy::is_zenos)
    {
        carry_wait(&record.pane, turns, "turn");
    }
}

/// Keeps the wait the agent declared through a turn Zeno typed, past that turn's end.
fn carry_wait(pane: &str, turns: &mut Turns, by: &str) {
    turns.wait_declared = true;
    turns.wait_carried = true;
    turns.wait_serial += 1;
    log::debug("daemon.report.waiting_carried", fields! { "pane" => pane, "by" => by });
}

/// At the end of an agent's turn, forgets what it was waiting on unless it said so again during
/// that turn: its work has woken it and it has finished, or the person moved it on. A wait its
/// screen shows is the screen's to end. Says whether the wait was forgotten.
fn settle_wait(record: &mut proto::Pane, turns: &mut Turns, by: &str) -> bool {
    if std::mem::replace(&mut turns.wait_declared, false) || turns.wait_on_screen {
        return false;
    }
    // A turn says nothing about whether its explicit condition was met.
    if record.facts.as_ref().is_some_and(wait_has_condition) {
        return false;
    }
    forget_wait(record, by)
}

/// Forgets what the agent declared it waits on, saying whether it had declared anything.
fn forget_wait(record: &mut proto::Pane, by: &str) -> bool {
    let Some(facts) = record.facts.as_mut() else { return false };
    facts.waiting_until_exits = None;
    facts.waiting_until_messages_from.clear();
    facts.waiting_deadline_ms = None;
    if facts.waiting.take().is_none() {
        return false;
    }
    if *facts == proto::AgentFacts::default() {
        record.facts = None;
    }
    log::debug("daemon.report.waiting_cleared", fields! { "pane" => record.pane, "by" => by });
    true
}

/// Whether something outside the agent's turns ends its wait: a process or a sender. A deadline
/// is not one. A wait with only a deadline ends as a plain wait does, at the agent's next turn,
/// and its deadline goes with it.
fn wait_has_condition(facts: &proto::AgentFacts) -> bool {
    facts.waiting_until_exits.is_some() || !facts.waiting_until_messages_from.is_empty()
}

/// Whether the wait's deadline has passed. The turn Zeno types to say so is the wait's end,
/// and must not carry the wait as a wake for a message does: carried, it would be renumbered
/// under the watch ending it, and told of a second time.
fn deadline_passed(facts: &proto::AgentFacts) -> bool {
    facts.waiting_deadline_ms.is_some_and(|deadline_ms| clock::now_ms() >= deadline_ms)
}

/// Takes what the agent's screen says it waits on while idle (`on_screen`), from a rule such as
/// Claude Code's done line counting background shells still running: the wait the agent would
/// have said itself, ended when the screen stops saying it. A wait the agent said is its own,
/// and the screen does not replace it. Says whether a wait the screen showed has ended.
fn wait_on_screen(record: &mut proto::Pane, turns: &mut Turns, on_screen: Option<String>) -> bool {
    let said = record.facts.as_ref().and_then(|facts| facts.waiting.as_ref());
    if said.is_some() && !turns.wait_on_screen {
        return false;
    }
    if said == on_screen.as_ref() {
        return false;
    }
    turns.wait_on_screen = on_screen.is_some();
    let facts = record.facts.get_or_insert_with(proto::AgentFacts::default);
    if let Some(on) = on_screen {
        log::debug("daemon.detect.waiting", fields! { "pane" => record.pane, "on" => on });
        facts.waiting = Some(on);
        return false;
    }
    facts.waiting = None;
    if *facts == proto::AgentFacts::default() {
        record.facts = None;
    }
    log::debug(
        "daemon.report.waiting_cleared",
        fields! { "pane" => record.pane, "by" => "screen" },
    );
    true
}

impl Session {
    /// Facts the agent in a pane states about itself, which the plugins hear as one change.
    pub(super) fn report(&mut self, report: pane_request::Report) -> Reply {
        self.plugins.hold();
        let reply = self.take_report(report);
        self.plugins.release();
        reply
    }

    #[expect(clippy::too_many_lines, reason = "one report, applied in the order its parts need")]
    fn take_report(&mut self, mut report: pane_request::Report) -> Reply {
        let index = match self.terminal_index(&report.pane) {
            Ok(index) => index,
            Err(refused) => return refused,
        };
        let own_state = match own_state(&mut report) {
            Ok(state) => state,
            Err(refused) => return refused,
        };
        if let Some(refused) = gone_process(&report).or_else(|| unattributed_prompt(&report)) {
            return refused;
        }
        let agent = std::mem::take(&mut report.harness);
        let mut session_name = report.session_name.take();
        let name_chosen =
            report.facts.remove("session_name_user_chosen").as_deref() == Some("true");
        if session_name.is_some() && agent.is_empty() {
            return Reply::refused("a session's name needs the name of the agent reporting it");
        }
        // Left out rather than refused: a statusline sends the context, model and cost beside it,
        // and a refusal would drop them all, every time it runs.
        if let Some(why) = session_name.as_deref().and_then(|name| facts::session_name(name).err())
        {
            log::debug(
                "daemon.report.session_name_ignored",
                fields! { "pane" => report.pane, "why" => why },
            );
            session_name = None;
        }
        let session_id = report.session.take();
        let transcript = report.session_transcript.take();
        if session_id.is_some() && agent.is_empty() {
            return Reply::refused("a session's id needs the name of the agent reporting it");
        }
        if let Some(why) = session_id.as_deref().and_then(|id| facts::session_id(id).err()) {
            return Reply::refused(why);
        }
        let change = ContextReport::taken_from(&mut report);
        let names_a_change = change.kind != proto::ContextChangeKind::None;
        if (report.compacting || names_a_change) && agent.is_empty() {
            return Reply::refused("a compaction or a change of context needs its agent's name");
        }
        let compacting_fact =
            report.facts.get("compacting").map(|fact| !matches!(fact.as_str(), "" | "false" | "0"));
        let harness_compacts = (report.compacting || compacting_fact == Some(true))
            && self.harness_compacting(index, &agent);
        let finishes_compaction = compacting_fact == Some(false)
            && change.kind == proto::ContextChangeKind::Compacted
            && change.id.is_some();
        let repeated_finish =
            finishes_compaction && change.already_heard(&self.panes[index].record);
        let ended_compaction = !harness_compacts
            && compacting_fact == Some(false)
            && !repeated_finish
            && std::mem::take(&mut self.panes[index].record.compacting_itself);
        let session_before = self.session_held(index);
        let cleared = report.clear;
        let new_session =
            self.context_session(index, &agent, cleared, report.context_session.take());
        let context_used = report.context_used;
        let measured = Measured {
            used: context_used.is_some(),
            tokens: matches!(
                report.context_tokens_update,
                Some(pane_request::report::ContextTokensUpdate::ContextTokens(_))
            ),
        };
        let window_reported = report.context_window_tokens.is_some();
        let prompt_reported = self.prompt_reported(index, &agent, &mut report);
        let own_state = own_state.or_else(|| {
            let pane = &self.panes[index];
            (finishes_compaction
                && ended_compaction
                && pane.record.harness.as_deref() == Some(agent.as_str())
                && pane.body.terminal().is_some_and(|terminal| {
                    terminal.compaction_start_generation == Some(pane.record.context_generation)
                }))
            .then_some(zeno_detect::State::Idle)
        });
        let from_adapter = own_state.is_some()
            || prompt_reported
            || session_id.is_some()
            || cleared
            || names_a_change
            || report.subagent() != proto::SubagentChange::None;
        let kept = keeps_wait(&self.panes[index], &agent, own_state, &report);
        if kept != Kept::No {
            report.waiting = None;
        }
        {
            let pane = &self.panes[index];
            pane.body.terminal().expect("report checked terminal").drop_answered_wait(
                &pane.record.pane,
                &mut report,
                |sender| {
                    self.find_terminal(sender).is_some_and(|terminal| {
                        terminal.helper_launch == crate::pane::HelperLaunch::Failed
                    })
                },
            );
        }
        let says_waiting = report.waiting.as_deref().is_some_and(|waiting| !waiting.is_empty());
        let speaks_of_waiting = report.waiting.is_some();
        let record = &mut self.panes[index].record;
        let before_shown = record.shown_state();
        let mut current = record.facts.clone();
        reset_stale_context(current.as_mut(), new_session, change.kind);
        let facts = match facts::apply(current.as_ref(), report) {
            Ok(facts) => facts,
            Err(why) => return Reply::refused(why),
        };
        let facts_changed = record.facts != facts;
        let heard = from_adapter && adapter_heard(record, &agent);
        if facts_changed {
            take_facts(record, facts, &agent);
            state_since::date_idle(before_shown, record, clock::now_ms());
        }
        let pane = &mut self.panes[index];
        heard_of_waiting(pane, says_waiting, speaks_of_waiting, kept);
        if says_waiting {
            pane.record.wait = None;
        }
        if facts_changed || heard || says_waiting || harness_compacts || ended_compaction {
            let record = live_record(&self.panes[index]);
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        self.adapter_resume_precedence(index, &agent, from_adapter);
        let label_from = if name_chosen {
            super::panes::LabelFrom::Given
        } else {
            super::panes::LabelFrom::Session
        };
        let context_cleared = change.kind == proto::ContextChangeKind::Cleared
            && !change.already_heard(&self.panes[index].record);
        let renamed = self.session_named(
            index,
            cleared,
            context_cleared,
            &agent,
            session_name.as_deref(),
            label_from,
        );
        // Before any recheck of what is queued, which would otherwise see one clear as two changes of context:
        // the new generation, and then the new session.
        if cleared && let Some(terminal) = self.panes[index].body.terminal_mut() {
            terminal.compaction.session_began();
        }
        let (identified, context_changed) =
            self.session_and_context(index, &agent, session_id, transcript, change);
        // Another session may run another model, so its window is not the last session's.
        let session_moved = session_before.is_some()
            && self.session_held(index).as_deref() != session_before.as_deref();
        if session_moved
            && !window_reported
            && let Some(facts) = self.panes[index].record.facts.as_mut()
        {
            facts.context_window_tokens = None;
        }
        if self.started_over(
            index,
            &agent,
            cleared || new_session || context_changed,
            session_before.as_deref(),
        ) {
            self.context_started_over(index, measured);
        }
        self.refresh_compaction(index);
        self.pending_changed(index);
        // Detection decides what the state comes to, and publishes it as any other change.
        if let Some(state) = own_state {
            self.agent_reported_state(index, agent, state);
            return Reply::done();
        }
        let session_changed =
            renamed || identified || harness_compacts || ended_compaction || prompt_reported;
        // Said again, a wait outlasts one more turn, which is a change even in the same words.
        if facts_changed || heard || says_waiting || session_changed {
            Reply::done()
        } else {
            Reply::already()
        }
    }

    /// Takes what `report` says of a prompt of the agent in pane `index`, for the doorbell to
    /// match with a wake it typed there, when `agent` is that pane's agent: a prompt submitted,
    /// with its id, and the id of one accepted. A harness that has reported an accepted prompt is
    /// one a wake may carry a message's text to. False when it took nothing.
    fn prompt_reported(
        &mut self,
        index: usize,
        agent: &str,
        report: &mut pane_request::Report,
    ) -> bool {
        let submitted = report.submitted_prompt.take().zip(report.submitted_prompt_id.take());
        let accepted = report.accepted_prompt_id.take();
        let pane = &mut self.panes[index];
        if pane.record.harness.as_deref() != Some(agent)
            || (submitted.is_none() && accepted.is_none())
        {
            return false;
        }
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        if submitted.is_some() {
            terminal.compaction_start_generation = None;
        }
        if accepted.is_some() {
            terminal.confirms_prompts = true;
        }
        let pane = pane.record.pane.clone();
        let reports = submitted
            .map(|(prompt, id)| PromptReport::Submitted { pane: pane.clone(), id, prompt })
            .into_iter()
            .chain(accepted.map(|id| PromptReport::Accepted { pane, id }));
        for report in reports {
            // Taken on the doorbell's next look; bounded in case that thread never runs.
            if self.prompt_reports.len() >= PROMPT_REPORTS_KEPT {
                self.prompt_reports.remove(0);
            }
            self.prompt_reports.push(report);
        }
        true
    }

    fn adapter_resume_precedence(&self, index: usize, agent: &str, from_adapter: bool) {
        if from_adapter
            && harness_has_resume(self.detecting.manifests().as_deref(), Some(agent))
            && let Some(terminal) = self.panes[index].body.terminal()
        {
            terminal.io.harness_resume(true);
        }
    }
    /// What the agent in pane `index` reported of its own state: its turns end when it says idle,
    /// and what it was given in the turn goes with them.
    fn agent_reported_state(&mut self, index: usize, agent: String, state: zeno_detect::State) {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let io = Arc::clone(&terminal.io);
        if pane.record.harness.as_deref() == Some(agent.as_str()) {
            terminal.compaction_start_generation = None;
            terminal.turns.reports_turns = true;
            if state == zeno_detect::State::Idle {
                terminal.heard_from.clear();
            }
            let before_shown = pane.record.shown_state();
            if state == zeno_detect::State::Idle
                && settle_wait(&mut pane.record, &mut terminal.turns, "reported turn end")
            {
                // The turn that ended the wait has finished. Detection marks a finish when it
                // sees the agent stop, and a pane it already reads idle shows it no stop.
                if pane.record.agent_state() == proto::AgentState::Idle {
                    pane.record.finished_unseen = true;
                }
                state_since::date_idle(before_shown, &mut pane.record, clock::now_ms());
                let record = live_record(pane);
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
        }
        io.report_state(agent, state);
    }

    /// Notes that the agent's harness began compacting its context by itself, when `agent` is the
    /// one detection finds in the pane, and says whether it did.
    fn harness_compacting(&mut self, index: usize, agent: &str) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        let ours = pane.record.harness.as_deref() == Some(agent);
        if ours {
            terminal.io.compacting_by_itself(clock::now());
            terminal.compaction_start_generation = Some(pane.record.context_generation);
            pane.record.compacting_itself = true;
            // Said after the turn began, which cleared the finish before it as new work. Not while
            // a wait is declared, which holds a finish back and keeps it in that copy too.
            if at_work(pane.record.agent_state())
                && !is_waiting(pane.record.facts.as_ref())
                && terminal.io.turn_is_only_a_chore()
            {
                pane.record.finished_unseen |= terminal.turns.finished_before;
            }
        }
        ours
    }

    fn session_held(&self, index: usize) -> Option<String> {
        self.panes[index].body.terminal().and_then(|terminal| terminal.session_id.clone())
    }

    /// Whether a report from `agent` started the context of pane `index`'s agent over: it cleared
    /// it, named another of its sessions or said it changed (`forgot`), or replaced the session
    /// it held. An agent's first session is the context it arrived with, which detection
    /// numbered.
    fn started_over(
        &self,
        index: usize,
        agent: &str,
        forgot: bool,
        session_before: Option<&str>,
    ) -> bool {
        if self.panes[index].record.harness.as_deref() != Some(agent) {
            return false;
        }
        forgot
            || (session_before.is_some() && self.session_held(index).as_deref() != session_before)
    }

    /// Starts pane `index`'s next context generation ([`new_context`]) and publishes it.
    fn context_started_over(&mut self, index: usize, measured: Measured) {
        let pane = &mut self.panes[index];
        new_context(&mut pane.record, measured);
        let record = live_record(pane);
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        // A line queued for the context that ended is not typed into the next.
        self.pending_changed(index);
    }

    /// Keeps the session id a report says and the change it says the context went through, and
    /// says whether either moved, and whether the context changed. The change comes second because a session starting is judged
    /// against the session the pane held before this report.
    fn session_and_context(
        &mut self,
        index: usize,
        agent: &str,
        session_id: Option<String>,
        transcript: Option<proto::SessionTranscript>,
        change: ContextReport,
    ) -> (bool, bool) {
        let before =
            self.panes[index].body.terminal().and_then(|terminal| terminal.session_id.clone());
        let pane = &self.panes[index].record;
        let current_agent = pane.harness.as_deref() == Some(agent);
        let cleared = current_agent
            && change.kind == proto::ContextChangeKind::Cleared
            && !change.already_heard(pane);
        let transcript = transcript.filter(|_| current_agent).and_then(|said| {
            facts::session_transcript(said, session_id.as_deref(), &pane.directory)
        });
        let identified = self.session_identified(index, agent, session_id);
        let held = &mut self.panes[index].record.session_transcript;
        let transcript_changed = if let Some(transcript) = transcript {
            replaced(held, Some(transcript))
        } else if identified == Some(true) || cleared {
            held.take().is_some()
        } else {
            false
        };
        if identified.is_some() || transcript_changed {
            self.session_described(index, transcript_changed);
        }
        let context_changed = self.context_changed(index, agent, change, before.as_deref());
        (context_changed || identified == Some(true) || transcript_changed, context_changed)
    }

    /// Dates the change a report says its agent's context went through and publishes it, when
    /// `agent` is the one detection finds in the pane, saying whether it did. On the record rather
    /// than among the facts, since `report --clear` forgets those and a harness may send that
    /// report and this one at once. `session_before` is the session the pane's agent held before
    /// this report, which a session's start is judged by: an agent leaving the pane forgets its
    /// session, so a held one that was replaced means the same agent went on running.
    fn context_changed(
        &mut self,
        index: usize,
        agent: &str,
        change: ContextReport,
        session_before: Option<&str>,
    ) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        if pane.record.harness.as_deref() != Some(agent) || change.already_heard(&pane.record) {
            return false;
        }
        let kind = match change.kind {
            proto::ContextChangeKind::None => return false,
            proto::ContextChangeKind::SessionStarted => {
                let replaced =
                    session_before.is_some() && session_before != terminal.session_id.as_deref();
                if !replaced {
                    return false;
                }
                proto::ContextChangeKind::Cleared
            }
            said => said,
        };
        let id = change.id;
        let mut change = proto::ContextChange { at_ms: clock::now_ms(), id, kind: 0 };
        change.set_kind(kind);
        pane.record.context_change = Some(change);
        terminal.io.context_changed();
        log::info(
            "session.context.changed",
            fields! { "pane" => pane.record.pane, "agent" => agent, "kind" => kind.as_str_name() },
        );
        let record = pane.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        true
    }

    /// Notes the session a report says its context belongs to, saying whether that is another
    /// session than the last report named: a new one after `/clear`, or another resumed. Its
    /// compaction starts over then, as after a clear. Counts while its agent is the pane's or
    /// before detection has found one, as a session's id does. A clear forgets it first.
    fn context_session(
        &mut self,
        index: usize,
        agent: &str,
        cleared: bool,
        said: Option<String>,
    ) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        if cleared {
            terminal.context_session = None;
        }
        let Some(said) = said.filter(|said| !said.is_empty()) else { return false };
        if pane.record.harness.as_deref().is_some_and(|found| !agent.is_empty() && found != agent) {
            return false;
        }
        let before = terminal.context_session.replace(said);
        let switched =
            before.is_some_and(|before| Some(&before) != terminal.context_session.as_ref());
        if switched {
            log::debug(
                "daemon.report.context_session_changed",
                fields! { "pane" => pane.record.pane },
            );
            terminal.compaction.session_began();
        }
        switched
    }

    /// Every wait an agent here declared and holds, for the watch that ends one whose process
    /// exits or that runs out (`messages/waits.rs`). Not one its screen shows, which detection
    /// limits. A wait runs out when it was carried through a turn Zeno typed, or when nothing
    /// is known to wake its agent: its manifest does not say that the agent's own jobs do. While
    /// the manifests have not loaded, or no agent is found, that is not known either way.
    pub(crate) fn declared_waits(&self) -> Vec<Declared> {
        let manifests = self.detecting.manifests();
        let woken = |agent: Option<&str>| {
            let known = manifests.as_ref().zip(agent);
            known.is_none_or(|(manifests, agent)| {
                manifests.wakes_when_jobs_end(&zeno_detect::Agent::new(agent))
            })
        };
        self.panes
            .iter()
            .filter_map(|pane| {
                let terminal = pane.body.terminal()?;
                if !terminal.holds_declared_wait(&pane.record) {
                    return None;
                }
                let waiting = pane.record.facts.as_ref()?.waiting.clone()?;
                Some((pane, terminal, waiting))
            })
            .map(|(pane, terminal, waiting)| {
                let facts = pane.record.facts.as_ref();
                let deadline_ms = facts.and_then(|facts| facts.waiting_deadline_ms);
                Declared {
                    pane: pane.record.pane.clone(),
                    waiting,
                    serial: terminal.turns.wait_serial,
                    until_exits: facts.and_then(|facts| facts.waiting_until_exits),
                    process_started: terminal.turns.wait_process_started,
                    until_messages_from: facts
                        .map(|facts| facts.waiting_until_messages_from.clone())
                        .unwrap_or_default(),
                    deadline_ms,
                    limited: deadline_ms.is_none()
                        && (terminal.turns.wait_carried || !woken(pane.record.harness.as_deref())),
                }
            })
            .collect()
    }

    /// Whether `pane`'s agent still holds the wait it declared numbered `serial`.
    pub(crate) fn holds_wait(&self, pane: &str, serial: u64) -> bool {
        self.pane_index(pane).is_some_and(|index| {
            let pane = &self.panes[index];
            pane.body.terminal().is_some_and(|terminal| {
                terminal.holds_declared_wait(&pane.record) && terminal.turns.wait_serial == serial
            })
        })
    }

    /// Notes that `pane`'s agent has been given messages from the panes `authors` (`TerminalPane::heard_from`).
    pub(crate) fn heard_from(&mut self, pane: &str, authors: Vec<String>) {
        if let Some(terminal) = self.terminal_mut(pane) {
            terminal.heard_from.extend(authors);
        }
    }

    pub(crate) fn turn_and_posts(&self, pane: &str) -> Option<(u64, u64)> {
        self.pane_index(pane).map(|index| self.panes[index].episodes.turn_and_posts())
    }

    pub(crate) fn woken_for(
        &mut self,
        pane: &str,
        before: (u64, u64),
        posts: Vec<crate::episodes::Post>,
    ) {
        if posts.is_empty() {
            return;
        }
        let Some(index) = self.pane_index(pane) else { return };
        let held = &mut self.panes[index];
        match held.episodes.woken_for(&mut held.record, before, posts) {
            crate::episodes::WakeResult::BeganWork => {
                let record = held.record.clone();
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
            crate::episodes::WakeResult::CountedPosts => self.persister.changed(),
            crate::episodes::WakeResult::Unchanged => {}
        }
    }

    pub(crate) fn reported_work(&mut self, pane: &str) {
        let Some(index) = self.pane_index(pane) else { return };
        let held = &mut self.panes[index];
        let Some(terminal) = held.body.terminal() else { return };
        let turn_serial = terminal.io.turn_serial();
        if held.episodes.reported_work(&mut held.record, turn_serial) {
            let record = held.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// `pane`'s agent was handed a post asking no reply from one of `authors`: from its parent,
    /// that says the parent needs nothing more from the work at hand.
    pub(crate) fn told_no_reply(&mut self, pane: &str, authors: &[String]) {
        let Some(index) = self.pane_index(pane) else { return };
        let held = &mut self.panes[index];
        let Some(parent) = held.record.parent.as_deref() else { return };
        if !authors.iter().any(|author| author == parent) {
            return;
        }
        if crate::episodes::Episodes::excused_work(&mut held.record) {
            let record = held.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Forgets that `pane`'s agent was given messages from the panes `others`, because it has
    /// since posted to them (`TerminalPane::heard_from`).
    pub(crate) fn forget_heard_from(&mut self, pane: &str, others: &[String]) {
        if let Some(terminal) = self.terminal_mut(pane) {
            terminal.heard_from.retain(|heard| !others.contains(heard));
        }
    }

    /// Takes `sender`, a pane that has just closed, out of each wait an agent here declared on
    /// its message: no message is coming from it. A wait left with other senders stands, since
    /// any of them may still answer; one left with none ends. The agent is not woken for it. It
    /// may long since have reported and gone idle, and a wake would start a turn for nothing.
    /// One whose senders died before answering reads idle in the window instead.
    pub(super) fn end_waits_on_unavailable_sender(&mut self, sender: &str, over: Over) {
        self.drop_wait_senders(sender, |from| from == sender, over);
    }

    pub(crate) fn linked_sender_closed(&mut self, pane: &str, participants: &[String]) {
        if !self.stopping && !self.replacing.is_frozen() {
            self.drop_wait_senders(
                pane,
                |from| from == pane || participants.iter().any(|name| name == from),
                Over::SenderClosed,
            );
        }
    }

    fn drop_wait_senders(&mut self, sender: &str, unavailable: impl Fn(&str) -> bool, over: Over) {
        let mut held = Vec::new();
        for wait in self.declared_waits() {
            let lost = wait.until_messages_from.iter().filter(|from| unavailable(from)).count();
            if lost == 0 {
                continue;
            }
            if lost == wait.until_messages_from.len() {
                held.push((wait.pane, wait.serial));
                continue;
            }
            let Some(index) = self.pane_index(&wait.pane) else { continue };
            if let Some(facts) = self.panes[index].record.facts.as_mut() {
                facts.waiting_until_messages_from.retain(|from| !unavailable(from));
            }
            log::info(
                "daemon.wait.sender_unavailable",
                fields! { "pane" => wait.pane, "by" => over.as_str(), "sender" => sender },
            );
            let record = live_record(&self.panes[index]);
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        for (pane, serial) in held {
            if self.wait_over(&pane, serial, over) {
                log::info(
                    "daemon.wait.over",
                    fields! { "pane" => pane, "by" => over.as_str(), "sender" => sender },
                );
            }
        }
    }

    pub(crate) fn run_ended(&mut self, serial: u64) -> Option<(String, String, String)> {
        let index = self.panes.iter().position(|pane| pane.serial == serial)?;
        let drop_first = self.panes[index].body.terminal().is_some_and(|terminal| {
            let restarting = terminal.io.discards().is_restarting()
                || terminal.resume_left.as_ref().is_some_and(|left| left.restarted);
            terminal.ready.holds_first_prompt() && !restarting
        });
        if drop_first {
            if let Some(terminal) = self.panes[index].body.terminal_mut() {
                terminal.ready.drop_first_prompt();
            }
            self.pending_changed(index);
        }
        let pane = &mut self.panes[index];
        let parent = pane.record.parent.clone()?;
        let terminal = pane.body.terminal_mut()?;
        if terminal.helper_launch != crate::pane::HelperLaunch::Starting {
            return None;
        }
        terminal.helper_launch = crate::pane::HelperLaunch::Failed;
        let name = pane.record.pane.clone();
        let callsign = pane.record.callsign.clone().unwrap_or_else(|| name.clone());
        self.end_waits_on_unavailable_sender(&name, Over::LaunchFailed);
        Some((name, callsign, parent))
    }

    /// Ends the wait `pane`'s agent declared, if it still holds the one numbered `serial`, and
    /// says whether it did. A wait that ran out leaves the turn it held back finished, as a wait
    /// the screen showed does.
    pub(crate) fn wait_over(&mut self, pane: &str, serial: u64, over: Over) -> bool {
        if !self.holds_wait(pane, serial) {
            return false;
        }
        let Some(index) = self.pane_index(pane) else { return false };
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        terminal.turns.wait_carried = false;
        if over == Over::RanOut
            && let Some(wait) = &mut pane.record.wait
        {
            wait.ran_out = true;
        }
        let before_shown = pane.record.shown_state();
        forget_wait(&mut pane.record, over.as_str());
        if over == Over::RanOut && pane.record.agent_state() == proto::AgentState::Idle {
            pane.record.finished_unseen = true;
        }
        state_since::date_idle(before_shown, &mut pane.record, clock::now_ms());
        let record = live_record(pane);
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        true
    }

    /// Says on each pane's record why the wake waiting for its agent is held, by pane.
    pub(crate) fn wakes_held(&mut self, held: &HashMap<String, String>) {
        for index in 0..self.panes.len() {
            let pane = &mut self.panes[index];
            if pane.body.terminal().is_none() {
                continue;
            }
            let said = held.get(&pane.record.pane).cloned();
            if pane.record.wake_held != said {
                pane.record.wake_held = said;
                let record = pane.record.clone();
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
        }
    }

    /// Clears the finish nobody had seen on each named pane there is. A pane named that is not
    /// there, as one a window showed can close while it asks, is said in the answer and does not
    /// stop the others being seen; only a request naming no pane there is refused.
    pub(crate) fn seen(&mut self, panes: &[String]) -> Reply {
        let missing: Vec<&str> = panes
            .iter()
            .filter(|pane| self.pane_index(pane).is_none())
            .map(String::as_str)
            .collect();
        if !panes.is_empty() && missing.len() == panes.len() {
            return Reply::not_there(format!("no pane {} on this daemon", missing.join(", ")));
        }
        let mut cleared = Vec::new();
        let now_ms = clock::now_ms();
        for pane in &mut self.panes {
            if !panes.contains(&pane.record.pane) {
                continue;
            }
            let before_shown = pane.record.shown_state();
            let mut changed = std::mem::take(&mut pane.record.finished_unseen);
            if let Some(terminal) = pane.body.terminal_mut() {
                terminal.turns.finished_before = false;
                let seen: Vec<_> = pane
                    .record
                    .program_status
                    .extract_if(.., |status| {
                        crate::program_status::finished_command(status)
                            || (pane.record.harness.is_none()
                                && crate::program_status::finished_program(status))
                    })
                    .collect();
                if !seen.is_empty() {
                    terminal.io.screen().program_status.seen(&seen);
                    terminal.seen_statuses.extend(seen);
                    changed = true;
                }
            }
            if changed {
                state_since::date_idle(before_shown, &mut pane.record, now_ms);
                cleared.push(live_record(pane));
            }
        }
        let mut reply = if cleared.is_empty() { Reply::already() } else { Reply::done() };
        if !missing.is_empty() {
            reply.reason = format!("no pane {} on this daemon", missing.join(", "));
        }
        for record in cleared {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        reply
    }

    /// Whether a pane runs an agent Zeno recognizes.
    pub(crate) fn runs_agent(&self, pane: &str) -> bool {
        self.agent_in(pane).is_some()
    }

    /// The harness of the agent Zeno recognizes in a pane.
    pub(crate) fn agent_in(&self, pane: &str) -> Option<&str> {
        self.panes[self.pane_index(pane)?].record.harness.as_deref()
    }

    /// Whether a pane is open here, being reopened, or closed and still to be reopened by name.
    pub(crate) fn is_open_or_reopenable(&self, pane: &str) -> bool {
        let now_ms = clock::now_ms();
        self.pane_index(pane).is_some()
            || self.closed.iter().any(|closed| {
                closed.pane.name == pane && (closed.reopening || closed.until_ms > now_ms)
            })
    }

    /// Marks a pane unread: its idle agent reads as finished and unseen, as one that finished
    /// out of sight does, until somebody sees it again.
    pub(crate) fn unseen(&mut self, pane: &str) -> Reply {
        let Some(index) = self.pane_index(pane) else {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        };
        let record = &mut self.panes[index].record;
        if record.harness.is_none() {
            return Reply::refused(format!(
                "pane {pane} runs no agent Zeno recognizes, so there is no finish to mark unread"
            ));
        }
        if record.agent_state() != proto::AgentState::Idle {
            return Reply::refused(format!(
                "pane {pane}'s agent is not idle, so there is no finish to mark unread; it asks for \
                 somebody when it next finishes or blocks"
            ));
        }
        if record.finished_unseen {
            return Reply::already();
        }
        let before_shown = record.shown_state();
        record.finished_unseen = true;
        state_since::date_idle(before_shown, record, clock::now_ms());
        let record = live_record(&self.panes[index]);
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    /// Something a pane's program asked for, from the publisher. Nothing to do if the pane has
    /// closed since.
    pub(crate) fn reported(&mut self, report: Report) {
        let serial = report.serial;
        // A pane's agent and its directory decide which compaction thresholds apply to it.
        let placed = |session: &Session| {
            let pane = session.panes.iter().find(|pane| pane.serial == serial)?;
            Some((pane.record.harness.clone(), pane.record.directory.clone()))
        };
        let before = placed(self);
        self.apply_report(report);
        if before.is_some()
            && placed(self) != before
            && let Some(index) = self.panes.iter().position(|pane| pane.serial == serial)
        {
            self.refresh_compaction(index);
        }
    }

    fn emit_field_change(&mut self, index: usize, before_shown: proto::PaneState) {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let now_ms = clock::now_ms();
        state_since::date_idle(before_shown, &mut pane.record, now_ms);
        sync_last_input(&mut pane.record, &terminal.io);
        let record = pane.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
    }

    #[expect(clippy::too_many_lines, reason = "reports share pane lookup, dating, and publication")]
    fn apply_report(&mut self, report: Report) {
        let Some(index) = self.panes.iter().position(|pane| pane.serial == report.serial) else {
            return;
        };
        match report.what {
            Reported::TypeNews => return self.tell_type_news(&self.panes[index]),
            Reported::RestartType { start_over } => {
                let pane = self.panes[index].record.pane.clone();
                // What stops it is said in the pane.
                let _ = self.restart_type(&pane, start_over);
                return;
            }
            Reported::TypeCaughtUp => {
                if let Some(view) = &self.panes[index].view {
                    view.caught_up();
                }
                return;
            }
            _ => {}
        }
        let name = self.panes[index].record.pane.clone();
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else {
            // With no program in it, only its type says anything of it.
            if matches!(set_reported_field(&mut pane.record, report.what), Ok(true)) {
                let record = pane.record.clone();
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
            return;
        };
        let record = &mut pane.record;
        let before_shown = record.shown_state();
        let mut what = report.what;
        if let Reported::ProgramStatus(records) = &mut what {
            terminal.seen_statuses.retain(|seen| {
                if let Some(index) = records.iter().position(|record| record == seen) {
                    records.remove(index);
                    true
                } else {
                    false
                }
            });
        }
        if let Reported::UnreadInput(Some(unread)) = &mut what {
            pane.episodes.unread(record, unread);
        }
        let what = match set_reported_field(record, what) {
            Ok(true) => {
                self.emit_field_change(index, before_shown);
                return;
            }
            Ok(false) => return,
            Err(what) => what,
        };
        match what {
            // Applied above; and a settle is answered by the publisher, never applied here.
            Reported::Title(_)
            | Reported::TypeTitle(_)
            | Reported::TypeNotice(_)
            | Reported::Cwd(_)
            | Reported::ShiftCapture(_)
            | Reported::UnreadInput(_)
            | Reported::ImagePaste(_)
            | Reported::ProgramStatus(_)
            | Reported::RunEnded(_)
            | Reported::TypeNews
            | Reported::TakesText(_)
            | Reported::TypeCaughtUp
            | Reported::RestartType { .. }
            | Reported::Settled(_) => {}
            Reported::AgentEnded(exit) => self.agent_ended(index, exit),
            Reported::CompactionHeard => {
                terminal.compaction.heard();
                self.pending_changed(index);
            }
            Reported::ShellForegroundChanged => {
                self.foreground_moved(index);
                let pane = &mut self.panes[index];
                if pane.record.harness.is_none() {
                    let before = pane.record.rest;
                    sync_episodes(pane, self.detecting.manifests().as_deref(), clock::now_ms());
                    if pane.record.rest != before {
                        let record = pane.record.clone();
                        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
                    }
                }
            }
            Reported::Shown(effect) => {
                self.emit(Payload::PaneEffect(proto::PaneEffect {
                    pane: name,
                    effect: Some(effect),
                }));
            }
            Reported::PasteHeld(text) => {
                self.emit(Payload::PasteHeld(proto::PasteHeld { pane: name, text }));
            }
            Reported::Agent {
                agent,
                state,
                source,
                reported,
                unreadable,
                waiting: on_screen,
                screen_wait_ran_out,
                prompt_covered_by,
                again,
                answering,
            } => {
                if agent.is_some() {
                    terminal.helper_launch = crate::pane::HelperLaunch::Untracked;
                }
                // Accepted input alone publishes no change: it rides on the next one.
                sync_last_input(record, &terminal.io);
                let before = record.clone();
                let answered = std::mem::replace(&mut terminal.answering, answering) && !answering;
                let manifests = self.detecting.manifests();
                terminal.io.detected_harness_resume(harness_has_resume(
                    manifests.as_deref(),
                    agent.as_deref(),
                ));
                let resumed = resumed_by_restart(terminal, manifests.as_deref(), agent.as_deref());
                let changing = agent_changing(
                    record,
                    terminal,
                    manifests.as_deref(),
                    &name,
                    agent.as_deref(),
                    resumed,
                );
                if changing {
                    self.persister.changed();
                }
                let turn = Turn::between(record.agent_state(), state);
                if turn == Turn::Started && record.harness == agent {
                    // A wait holds back the finish of the turn before it.
                    terminal.turns.finished_before =
                        record.finished_unseen || is_waiting(record.facts.as_ref());
                    carry_through_zenos_turn(record, &mut terminal.turns, &terminal.io);
                    if !answering
                        && state == proto::AgentState::Working
                        && human_replied(record, terminal)
                    {
                        forget_wait(record, "direct reply");
                        terminal.turns.wait_declared = false;
                        terminal.turns.wait_carried = false;
                    }
                }
                // An agent that reports its own state ends its own turns: a sub-agent's tool
                // call can read as a turn here after the agent's turn has ended.
                if turn == Turn::Ended && !terminal.turns.reports_turns {
                    settle_wait(record, &mut terminal.turns, "detected turn end");
                    terminal.heard_from.clear();
                }
                // Before a finish is weighed: a turn that ends waiting on its own work has not
                // finished. One that ends with the agent still idle, run out or scrolled away,
                // leaves the turn it held back finished after all.
                let screen_wait_ended = wait_on_screen(record, &mut terminal.turns, on_screen)
                    && state == proto::AgentState::Idle
                    && record.harness == agent;
                if screen_wait_ended
                    && screen_wait_ran_out
                    && let Some(wait) = &mut record.wait
                {
                    wait.ran_out = true;
                }
                let waiting = is_waiting(record.facts.as_ref());
                if turn == Turn::Ended && record.harness == agent {
                    adapter_silent_unless_heard(record, manifests.as_deref());
                    turn_ended(&name, agent.as_deref(), waiting);
                }
                let chore_ended = turn == Turn::Ended
                    && record.harness == agent
                    && terminal.io.turn_is_only_a_chore();
                // A chore at work leaves the finish before it standing, so a window keeps asking
                // about it and a look meanwhile is reported seen rather than lost.
                let chore_at_work =
                    at_work(state) && record.harness == agent && terminal.io.turn_is_only_a_chore();
                let unread = harness_gone(record, manifests.as_deref());
                if !waiting && !unread {
                    // The record's own finish as well as the copy, which a daemon that took the
                    // pane over mid-chore did not receive.
                    record.finished_unseen = if chore_ended {
                        record.finished_unseen || terminal.turns.finished_before
                    } else if chore_at_work {
                        record.finished_unseen
                    } else {
                        screen_wait_ended
                            || finished_unseen(
                                (record.harness.as_deref(), record.agent_state()),
                                (agent.as_deref(), state),
                                record.finished_unseen,
                            )
                    };
                }
                // An agent that crashed at work did not finish.
                if record.crash.is_some() {
                    record.finished_unseen = false;
                }
                if agent.is_none()
                    && let Some(left) = &mut terminal.left_unsaid
                {
                    left.finished |= record.finished_unseen && !before.finished_unseen;
                    record.finished_unseen = before.finished_unseen;
                }
                record.agent_compacts = agent_compacts(manifests.as_deref(), agent.as_deref());
                record.agent_clears = agent_clears(manifests.as_deref(), agent.as_deref());
                if record.harness != agent {
                    new_context(record, Measured::default());
                }
                record.trust_osc_7501 =
                    agent_trusts_osc_7501(manifests.as_deref(), agent.as_deref());
                record.harness = agent;
                record.set_agent_state(state);
                record.set_state_source(source);
                record.state_reported = reported;
                record.screen_unreadable = unreadable;
                record.prompt_covered_by = prompt_covered_by;
                let new_dialog = record.agent_state() == proto::AgentState::Blocked
                    && !again
                    && record.block.is_some()
                    && (before.agent_state() != proto::AgentState::Blocked
                        || before.prompt_covered_by != record.prompt_covered_by);
                date_state(before_shown, record, &mut terminal.blocked_since_ms, again);
                if record.agent_state() == proto::AgentState::Blocked
                    && (terminal.block.is_none()
                        || new_dialog
                        || (!again && before.agent_state() != proto::AgentState::Blocked))
                {
                    let opening_at_ms = pane.episodes.opening_at(record, clock::now_ms());
                    pane.episodes.block(record, true, new_dialog, opening_at_ms);
                    terminal.block = record.block.map(|block| Block {
                        since_ms: block.since_ms,
                        notice: BlockNotice::Unsent,
                    });
                }
                // A finish kept through a chore that somebody's prompt then joined ends with a new
                // finish, which a window would read as the old one still standing. So it is told
                // the old one went first, and asks afresh.
                let finished_again = turn == Turn::Ended
                    && !chore_ended
                    && before.finished_unseen
                    && record.finished_unseen;
                if *record != before || finished_again {
                    let record = record.clone();
                    if finished_again {
                        let superseded = proto::Pane { finished_unseen: false, ..record.clone() };
                        self.emit(Payload::PaneChanged(proto::PaneChanged {
                            pane: Some(superseded),
                        }));
                    }
                    self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
                } else if answered {
                    // Working before and after: the screen showed the key closed the dialog.
                    self.reconsider_asking(&name);
                }
            }
        }
    }

    /// What panes' harnesses said about their prompts since this was last asked.
    pub(crate) fn take_prompt_reports(&mut self) -> Vec<PromptReport> {
        std::mem::take(&mut self.prompt_reports)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::scratch;
    use super::*;

    /// A turn Zeno typed carries a plain declared wait, renumbering it, and leaves a wait on a
    /// process alone: the waits watch about to end that one by its number would miss it.
    #[test]
    fn a_turn_zeno_typed_carries_a_plain_wait_and_not_one_on_a_process() {
        let io = PaneIo::idle(1);
        let now = clock::now();
        io.wrote_input(now, false, Some(TypedBy::Doorbell));
        io.turn_started(now);
        let waiting = |until_exits| proto::Pane {
            pane: "p1".to_string(),
            facts: Some(proto::AgentFacts {
                waiting: Some("the full gate".to_string()),
                waiting_until_exits: until_exits,
                ..Default::default()
            }),
            ..Default::default()
        };

        let mut plain = Turns::default();
        carry_through_zenos_turn(&waiting(None), &mut plain, &io);
        assert!(plain.wait_carried && plain.wait_serial == 1, "{plain:?}");

        let mut on_process = Turns::default();
        carry_through_zenos_turn(&waiting(Some(4242)), &mut on_process, &io);
        assert_eq!(on_process, Turns::default());
    }

    #[test]
    fn a_new_context_keeps_only_the_measures_its_report_gave() {
        let full = |used, tokens| proto::Pane {
            facts: Some(proto::AgentFacts {
                context_used: used,
                context_tokens: tokens,
                ..Default::default()
            }),
            ..Default::default()
        };
        let measures = |record: &proto::Pane| {
            let facts = record.facts.as_ref().unwrap();
            (facts.context_used, facts.context_tokens)
        };

        let mut tokens_only = full(Some(0.9), Some(4_000));
        new_context(&mut tokens_only, Measured { used: false, tokens: true });
        assert_eq!(measures(&tokens_only), (None, Some(4_000)));
        assert_eq!(tokens_only.context_generation, 1);

        let mut used_only = full(Some(0.05), Some(180_000));
        new_context(&mut used_only, Measured { used: true, tokens: false });
        assert_eq!(measures(&used_only), (Some(0.05), None));

        let mut neither = full(Some(0.9), Some(180_000));
        new_context(&mut neither, Measured::default());
        assert_eq!(measures(&neither), (None, None));
    }

    #[test]
    fn the_context_window_outlives_a_compaction_and_not_a_new_session() {
        let facts = || proto::AgentFacts {
            context_used: Some(80.0),
            context_tokens: Some(160_000),
            context_window_tokens: Some(200_000),
            ..Default::default()
        };
        let mut compacted = facts();
        reset_stale_context(Some(&mut compacted), false, proto::ContextChangeKind::Compacted);
        assert_eq!(compacted.context_window_tokens, Some(200_000));
        let mut record = proto::Pane { facts: Some(facts()), ..Default::default() };
        new_context(&mut record, Measured::default());
        assert_eq!(record.facts.unwrap().context_window_tokens, Some(200_000));
        let mut renewed = facts();
        reset_stale_context(Some(&mut renewed), true, proto::ContextChangeKind::None);
        assert_eq!(renewed.context_window_tokens, None);
    }

    #[test]
    fn an_agent_finishes_when_it_stops_working_or_waiting_by_going_idle_or_leaving() {
        use proto::AgentState::{Blocked, Idle, Unknown, Working};
        let claude = Some("claude");
        let finished = |before, after| finished_unseen(before, after, false);
        assert!(finished((claude, Working), (claude, Idle)), "a turn ends");
        assert!(finished((claude, Blocked), (claude, Idle)), "a prompt answered, then idle");
        assert!(finished((claude, Working), (None, Unknown)), "it ended while working");
        assert!(finished((claude, Blocked), (None, Unknown)), "it ended waiting on you");
        assert!(!finished((claude, Idle), (None, Unknown)), "an idle agent quit");
        assert!(!finished((claude, Working), (claude, Blocked)), "waiting on you is not done");
        assert!(!finished((None, Unknown), (claude, Idle)), "an agent appearing");
        assert!(!finished((claude, Idle), (claude, Working)));

        assert!(finished_unseen((claude, Idle), (None, Unknown), true), "kept until seen");
        assert!(!finished_unseen((claude, Idle), (claude, Working), true), "new work clears it");
        assert!(!finished_unseen((claude, Idle), (claude, Blocked), true), "so does a prompt");
        assert!(!finished_unseen((claude, Idle), (Some("codex"), Working), true));
    }

    /// What an idle agent's screen says it waits on is its wait until the screen stops saying
    /// it, whichever way the turn's end is heard; and a wait the agent said is its own.
    #[test]
    fn a_wait_its_screen_shows_lasts_as_long_as_the_screen_says_it() {
        let shells = || Some("its background shells".to_string());
        let waits = |record: &proto::Pane| record.facts.as_ref().and_then(|f| f.waiting.clone());
        let mut record = proto::Pane::default();
        let mut turns = Turns { wait_declared: false, ..Turns::default() };

        wait_on_screen(&mut record, &mut turns, shells());
        assert_eq!(waits(&record), shells());
        assert!(!settle_wait(&mut record, &mut turns, "reported turn end"), "the screen's to end");
        assert_eq!(waits(&record), shells());
        assert!(wait_on_screen(&mut record, &mut turns, None), "the screen's wait ended");
        assert_eq!(record.facts, None, "nothing else was said, so nothing is left");
        assert!(!wait_on_screen(&mut record, &mut turns, None), "and ends once");

        let said = Some("the full gate".to_string());
        record.facts = Some(proto::AgentFacts { waiting: said.clone(), ..Default::default() });
        turns.wait_on_screen = false;
        wait_on_screen(&mut record, &mut turns, shells());
        assert_eq!(waits(&record), said, "the agent's own word stands");
        assert!(!wait_on_screen(&mut record, &mut turns, None));
        assert_eq!(waits(&record), said, "and the screen does not end it");
    }

    #[test]
    fn silence_stays_none_when_adapter_does_not_declare_reports() {
        let dir = scratch("silence-reports");
        let manifest = "id = \"__ID__\"\n[[rules]]\nid = \"idle\"\nstate = \"idle\"\n\
                        priority = 10\nregion = \"whole_recent\"\ncontains = [\"$\"]\n";
        let wake_socket_only = dir.join("wake-socket-only");
        std::fs::create_dir_all(&wake_socket_only).unwrap();
        std::fs::write(
            wake_socket_only.join("manifest.toml"),
            manifest.replace("__ID__", "wake-socket-only"),
        )
        .unwrap();
        std::fs::write(
            wake_socket_only.join("adapter.toml"),
            "contract = 1\nname = \"Wake socket Only\"\n[wake_socket]\ntransport = \"unix-line\"\n\
             environment = \"WAKE_SOCKET_ONLY\"\nwake = '{\"t\":{text:json}}'\n",
        )
        .unwrap();
        let reporting = dir.join("reporting");
        std::fs::create_dir_all(&reporting).unwrap();
        std::fs::write(reporting.join("manifest.toml"), manifest.replace("__ID__", "reporting"))
            .unwrap();
        std::fs::write(
            reporting.join("adapter.toml"),
            "contract = 1\nname = \"Reporting\"\nreports = true\n",
        )
        .unwrap();
        let (manifests, warnings) = Manifests::load(&zeno_detect::Sources {
            harnesses: Some(&dir),
            ..zeno_detect::Sources::default()
        });
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(silence(Some("wake-socket-only"), Some(&manifests)), proto::Adapter::None);
        assert_eq!(silence(Some("reporting"), Some(&manifests)), proto::Adapter::Silent);
        let _ = std::fs::remove_dir_all(dir);
    }
}
