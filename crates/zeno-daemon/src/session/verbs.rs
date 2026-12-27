use std::collections::{BTreeMap, HashSet};

use proto::event::Event as Payload;
use proto::pane_request;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_verbs::{Expect, GuardWord, PaneFacts, UseId, Want, lines};

use crate::clock::{self, Moment};
use crate::compaction::{self, Asked, Compaction, NotQueued, Pending, Rank, Ticket};
use crate::input::Receipt;
use crate::messages::Dispatched;
use crate::pane::PaneIo;
use crate::ready_line;
use crate::writer::Input;

use super::{Reply, Session, pending_work, sync_episodes};

/// A compaction or a clear, as a request asked for it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Asking<'a> {
    Compact(&'a pane_request::Compact),
    Clear(&'a pane_request::Clear),
}

impl Asking<'_> {
    fn pane(&self) -> &str {
        match self {
            Asking::Compact(compact) => &compact.pane,
            Asking::Clear(clear) => &clear.pane,
        }
    }

    fn then(&self) -> Option<&str> {
        match self {
            Asking::Compact(compact) => compact.then.as_deref(),
            Asking::Clear(clear) => clear.then.as_deref(),
        }
    }

    fn what(&self) -> &'static str {
        match self {
            Asking::Compact(_) => "compact",
            Asking::Clear(_) => "clear",
        }
    }
}

/// How a compaction or a clear is queued: for which use of a verb, and what must hold.
#[derive(Debug, Clone, Default)]
pub(crate) struct Queueing {
    /// None for a person's request that named no operation.
    pub(crate) ticket: Option<Ticket>,
    pub(crate) expect: Expect,
    pub(crate) unless_pending: bool,
    pub(crate) give_up_at: Option<Moment>,
}

/// How a person's request under an operation's name stands once the name is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Bound {
    /// A try began under this use, which the request's work is to be queued for.
    Began(UseId),
    /// The operation's try is still in flight.
    InFlight,
    /// The operation ended this way before, and nothing more is done under its name.
    Ended(zeno_verbs::Ending),
    /// The name is bound to other work.
    Reused,
    /// The daemon keeps no bindings just now.
    Unavailable,
}

/// A request's guards, as the session checks them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Guarded {
    expect: Expect,
    unless_pending: bool,
    operation: Option<String>,
    cancel: bool,
}

impl From<&pane_request::Guards> for Guarded {
    fn from(guards: &pane_request::Guards) -> Guarded {
        let session = if guards.expect_no_session {
            Some(Want::Absent)
        } else {
            guards.expect_session.clone().map(Want::Is)
        };
        Guarded {
            expect: Expect {
                session,
                context_generation: guards.expect_context.map(Want::Is),
                ..Expect::default()
            },
            unless_pending: guards.unless_pending,
            operation: guards.operation.clone().filter(|operation| !operation.is_empty()),
            cancel: guards.cancel,
        }
    }
}

/// A request refused: the reason its verb ends with, and the answer a person's request gets.
#[derive(Debug)]
pub(crate) struct Refused {
    pub(crate) word: &'static str,
    /// The guard that failed, when `word` is `guard`.
    pub(crate) guard: Option<GuardWord>,
    pub(crate) reply: Reply,
}

impl Refused {
    pub(super) fn of(word: &'static str, reply: Reply) -> Refused {
        Refused { word, guard: None, reply }
    }

    pub(super) fn said(word: &'static str, why: impl Into<String>) -> Refused {
        Refused { word, guard: None, reply: Reply::refused(why) }
    }

    /// Refused because the guard `word` failed. The answer begins with the word.
    fn guard(word: GuardWord, why: impl Into<String>) -> Refused {
        let reply = Reply::refused(format!("guard {word}: {}", why.into()));
        Refused { word: "guard", guard: Some(word), reply }
    }

    /// How a verb refused this way ends.
    pub(crate) fn ending(&self) -> zeno_verbs::Ending {
        crate::verbs::ending_for(self.word, self.guard)
    }
}

/// Refuses with the first fact of `record` that is no longer as `expect` says. Only the facts
/// the record itself holds are compared.
fn expect_holds(record: &proto::Pane, expect: &Expect) -> Result<(), Refused> {
    let pane = &record.pane;
    expect.of_the_record().check(&record_facts(record)).map_err(|word| {
        Refused::guard(word, format!("pane {pane}'s {word} is not what the request expected"))
    })
}

fn record_facts(record: &proto::Pane) -> PaneFacts {
    PaneFacts { episodes: BTreeMap::new(), ..close_facts(record) }
}

/// Guard facts and episodes kept on the pane's own record.
pub(super) fn close_facts(record: &proto::Pane) -> PaneFacts {
    let pane = crate::plugins::plugin_pane(record, &zeno_api::Source::default(), "", false);
    zeno_lua::host::pane_facts(&pane)
}

/// Validates a compaction's focus and follow-up prompt.
pub(crate) fn compact_lines(
    compact: &pane_request::Compact,
) -> Result<(Option<&str>, Option<&str>), Reply> {
    lines::compact_lines(compact.focus.as_deref(), compact.then.as_deref()).map_err(Reply::refused)
}

/// Validates the follow-up prompt for a clear.
pub(crate) fn then_prompt(then: Option<&str>) -> Result<Option<&str>, Reply> {
    lines::then_prompt(then).map_err(Reply::refused)
}

/// Forgets what was to be typed for an agent that has left its pane, saying so when anything was.
pub(super) fn forget_compaction(
    compaction: &mut Compaction,
    pane: &str,
    agent: &str,
    restarting: bool,
) {
    let pending = compaction.pending();
    if pending != Pending::Nothing {
        log::warn(
            "daemon.compact.dropped",
            fields! {
                "pane" => pane,
                "agent" => agent,
                "follow_up" => pending == Pending::FollowUp,
                "restarting" => restarting,
                "impact" => "the compaction, or the prompt it was to be followed by, is not typed \
                             into the agent that comes next, even one resuming the same session",
                "check" => "whether the next agent still needs it; `zeno pane compact` asks \
                            again",
            },
        );
    }
    compaction.agent_left();
}

impl Session {
    /// Asks for the agent in a pane to be compacted, at its next idle, empty prompt.
    pub(super) fn compact(&mut self, compact: &pane_request::Compact) -> Reply {
        self.asked_by_request(&Asking::Compact(compact), compact.guards.as_ref())
    }

    /// Asks for the agent in a pane to have its context cleared, at its next idle, empty prompt.
    /// It takes the compaction's place in the queue, since both are a line typed there and a
    /// later ask is the one its asker means.
    pub(super) fn clear(&mut self, clear: &pane_request::Clear) -> Reply {
        self.asked_by_request(&Asking::Clear(clear), clear.guards.as_ref())
    }

    /// Queues a compaction or a clear a request asked for, as a person's. One that names an
    /// operation is a verb: bound to the name, so that asking again under it does not queue it
    /// twice, and taken back by a cancel under the same name.
    fn asked_by_request(
        &mut self,
        asked: &Asking<'_>,
        guards: Option<&pane_request::Guards>,
    ) -> Reply {
        let guarded = guards.map_or_else(Guarded::default, Guarded::from);
        let queueing = |ticket| Queueing {
            ticket,
            expect: guarded.expect.clone(),
            unless_pending: guarded.unless_pending,
            give_up_at: None,
        };
        let Some(operation) = guarded.operation.as_deref() else {
            if guarded.cancel {
                return self.cancel_unnamed(asked);
            }
            return self
                .ask_compaction(asked, queueing(None))
                .map_or_else(|refused| refused.reply, |()| Reply::done());
        };
        if guarded.cancel {
            match self.verbs.cancel_for_person(operation) {
                crate::verbs::PersonCancel::TakenBack => {}
                crate::verbs::PersonCancel::NothingQueued => return Reply::already(),
                crate::verbs::PersonCancel::AlreadyTyped => {
                    return Reply {
                        reason: proto::CANCEL_ALREADY_TYPED.to_string(),
                        ..Reply::already()
                    };
                }
            }
            log::info(
                "daemon.compact.cancelled",
                fields! { "pane" => asked.pane(), "operation" => operation },
            );
            return Reply::done();
        }
        let verb = match asked {
            Asking::Compact(_) => zeno_verbs::Verb::Compact,
            Asking::Clear(_) => zeno_verbs::Verb::Clear,
        };
        match self.verbs.bind_for_person(operation, verb, asked.pane()) {
            Bound::Began(use_id) => {
                let ticket = Ticket { use_id: use_id.clone(), rank: Rank::Person };
                match self.ask_compaction(asked, queueing(Some(ticket))) {
                    Ok(()) => Reply::done(),
                    Err(refused) => {
                        self.verbs.ended(use_id, refused.ending());
                        refused.reply
                    }
                }
            }
            Bound::InFlight => Reply::already(),
            Bound::Ended(ending) if ending.outcome == zeno_verbs::Outcome::Done => Reply::already(),
            Bound::Ended(ending) => Reply::refused(format!(
                "operation {operation} already ended {}, and nothing was queued; a new name asks \
                 again",
                ending.outcome.as_str()
            )),
            Bound::Reused => Reply::refused(format!(
                "operation_reused: {operation} names other work, and nothing was queued"
            )),
            Bound::Unavailable => Reply::refused(
                "this daemon is starting or handing over, and nothing was queued; ask again \
                 shortly",
            ),
        }
    }

    fn cancel_unnamed(&mut self, asked: &Asking<'_>) -> Reply {
        let pane = asked.pane();
        let index = match self.typed_index(pane) {
            Ok(index) => index,
            Err(refused) => return refused.reply,
        };
        let terminal = self.panes[index].body.terminal_mut().expect("request checked terminal");
        if !terminal.compaction.cancel_unnamed(matches!(asked, Asking::Clear(_))) {
            return Reply::already();
        }
        log::info("daemon.compact.cancelled", fields! { "pane" => pane, "verb" => asked.what() });
        self.pending_changed(index);
        Reply::done()
    }

    /// Queues a compaction or a clear as `queueing` says. Every guard about the pane's own
    /// record is checked here, under the session lock, against the pane as it is now.
    pub(crate) fn ask_compaction(
        &mut self,
        asked: &Asking<'_>,
        queueing: Queueing,
    ) -> Result<(), Refused> {
        let pane = asked.pane();
        let index = self.typed_index(pane)?;
        let what = asked.what();
        let Some(agent) = self.panes[index].record.harness.clone() else {
            return Err(Refused::said(
                "no_agent",
                format!(
                    "pane {pane} runs no agent Zeno recognizes, so there is no context to {what}"
                ),
            ));
        };
        let (line, then) = self.compaction_line(asked, &agent)?;
        expect_holds(&self.panes[index].record, &queueing.expect)?;
        let named = queueing.ticket.as_ref().map(|ticket| ticket.use_id.0.clone());
        let queued = Asked {
            line,
            then,
            clears: matches!(asked, Asking::Clear(_)),
            ticket: queueing.ticket,
            expect: queueing.expect,
            unless_pending: queueing.unless_pending,
            give_up_at: queueing.give_up_at,
        };
        let terminal = self.panes[index].body.terminal_mut().expect("request checked terminal");
        if queued.unless_pending && terminal.ready.holds() {
            return Err(Refused::guard(
                GuardWord::Pending,
                format!("pane {pane} already has a line waiting to be typed"),
            ));
        }
        match terminal.compaction.ask(queued) {
            Ok(()) => {}
            Err(NotQueued::UnlessPending) => {
                return Err(Refused::guard(
                    GuardWord::Pending,
                    format!(
                        "pane {pane} already has a compaction, a clear or the prompt after one \
                         queued"
                    ),
                ));
            }
            Err(NotQueued::Pending) => {
                return Err(Refused::said(
                    "pending",
                    format!(
                        "pending: pane {pane} already has a compaction, a clear or the prompt \
                         after one queued, which a plugin's request never replaces"
                    ),
                ));
            }
        }
        log::info(
            if matches!(asked, Asking::Clear(_)) {
                "daemon.clear.asked"
            } else {
                "daemon.compact.asked"
            },
            fields! {
                "pane" => pane,
                "agent" => agent,
                "then" => asked.then().is_some(),
                "use" => named.unwrap_or_default(),
            },
        );
        self.pending_changed(index);
        Ok(())
    }

    /// Takes back what the use has queued for `pane` and not typed. True when there was some.
    pub(crate) fn cancel_use(&mut self, pane: &str, use_id: &UseId) -> bool {
        let Some(index) = self.pane_index(pane) else { return false };
        let Some(terminal) = self.panes[index].body.terminal_mut() else { return false };
        let cancelled = terminal.compaction.cancel(use_id) | terminal.ready.cancel(use_id);
        self.pending_changed(index);
        cancelled
    }

    /// The line the agent's manifest types to compact or clear it, and the prompt to follow.
    fn compaction_line(
        &self,
        asked: &Asking<'_>,
        agent: &str,
    ) -> Result<(String, Option<String>), Refused> {
        let pane = asked.pane();
        let (focus, then) = match asked {
            Asking::Compact(compact) => compact_lines(compact),
            Asking::Clear(clear) => then_prompt(clear.then.as_deref()).map(|then| (None, then)),
        }
        .map_err(|reply| Refused::of("invalid", reply))?;
        let Some(manifests) = self.detecting.manifests() else {
            return Err(Refused::said(
                "cannot",
                format!(
                    "this daemon has not loaded its agents' manifests yet, so it cannot say how \
                     to {} one; ask again in a moment",
                    asked.what()
                ),
            ));
        };
        let agent_named = zeno_detect::Agent::new(agent);
        let line = match asked {
            Asking::Compact(_) => manifests.session_compact(&agent_named, focus),
            Asking::Clear(_) => {
                manifests.session_clear(&agent_named).map(|line| Ok(line.to_string()))
            }
        };
        match line {
            None => Err(Refused::said(
                "cannot",
                format!(
                    "{agent} gives Zeno no way to {} it from its prompt, so pane {pane} is left \
                     as it is; `zeno docs harnesses` says which harnesses can be",
                    asked.what()
                ),
            )),
            Some(Err(why)) => Err(Refused::said("invalid", why)),
            Some(Ok(line)) => Ok((line, then.map(str::to_string))),
        }
    }

    /// Puts what pane `index` has queued on its record - what is to be typed at its agent's prompt,
    /// and whether it closes after the agent's turn - and tells the subscribers when that changed.
    /// What is queued to type is first held to the pane as it is now.
    pub(super) fn pending_changed(&mut self, index: usize) {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        if terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds() {
            let facts = record_facts(&pane.record);
            terminal.compaction.recheck(&facts, pane.record.context_generation);
            terminal.ready.recheck(&facts);
        }
        terminal.io.set_first_prompt_held(terminal.ready.holds_first_prompt());
        if pane.record.pending == pending_work(terminal)
            && pane.record.closes_after_turn == terminal.close_after_turn.is_some()
        {
            let name = pane.record.pane.clone();
            self.hand_on_ended(&name);
        } else {
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Whether any line is still to be typed at an agent's prompt - a pane's name for its
    /// session, or a compaction - which keeps the doorbell's thread looking.
    pub(crate) fn wants_typing(&self) -> bool {
        self.wants_session_names()
            || self.panes.iter().filter_map(|pane| pane.body.terminal()).any(|terminal| {
                terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds()
            })
    }

    /// The compaction line numbered `serial`, if it is still wanted of `pane` as the pane's
    /// record now stands: the first of the three steps a line is typed in. The caller then
    /// records the line as started, with no lock held, and types it with
    /// [`Self::compaction_dispatching`].
    pub(crate) fn compaction_starting(
        &mut self,
        pane: &str,
        serial: u64,
    ) -> Option<compaction::Starting> {
        let index = self.pane_index(pane)?;
        self.pending_changed(index);
        let terminal = self.panes[index].body.terminal()?;
        terminal.compaction.starting(serial, clock::now())
    }

    /// Types the compaction line numbered `serial` with `type_it` while it is still wanted, the
    /// pane's record held to what it expects once more, and marks it typed once the pane has
    /// taken it.
    pub(crate) fn compaction_dispatching(
        &mut self,
        pane: &str,
        serial: u64,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        if self.compaction_starting(pane, serial).is_none() {
            return Dispatched::NotWanted;
        }
        let Some(index) = self.pane_index(pane) else { return Dispatched::NotWanted };
        let expect = self.compaction_expect(pane, serial).unwrap_or_default();
        if let Err(word) = self.episodes_hold(index, &expect) {
            self.compaction_failed(pane, serial, word);
            return Dispatched::NotWanted;
        }
        let generation = self.panes[index].record.context_generation;
        let facts = record_facts(&self.panes[index].record);
        let Some(terminal) = self.panes[index].body.terminal_mut() else {
            return Dispatched::NotWanted;
        };
        let typed = Dispatched::typed_if(type_it());
        if typed == Dispatched::Typed {
            terminal.compaction.dispatched(serial, &facts, generation);
        }
        typed
    }

    /// Whether pane `index` is in each episode `expect` names by number and in none it expects
    /// absent, by the pane's record brought up to date first. The caller holds the lock it types
    /// under, so an episode cannot change between this check and the write.
    fn episodes_hold(&mut self, index: usize, expect: &Expect) -> Result<(), GuardWord> {
        let numbered = expect.of_the_numbered_episodes();
        if numbered.episodes.is_empty() {
            return Ok(());
        }
        let manifests = self.detecting.manifests();
        let pane = &mut self.panes[index];
        let before = (pane.record.episodes(), pane.record.state_since_ms);
        sync_episodes(pane, manifests.as_deref(), clock::now_ms());
        let record = pane.record.clone();
        if (record.episodes(), record.state_since_ms) != before {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record.clone()) }));
        }
        let seen = crate::plugins::plugin_pane(&record, &self.api.source(), "", false);
        numbered.check(&zeno_lua::host::pane_facts(&seen))
    }

    /// The compaction line numbered `serial` is not typed: its pane stopped being as it expected
    /// in `word`, a fact the pane's record does not hold.
    pub(crate) fn compaction_failed(&mut self, pane: &str, serial: u64, word: GuardWord) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.compaction.fail(serial, word);
            self.pending_changed(index);
        }
    }

    /// What the compaction line numbered `serial` expects of `pane`, if it is still queued.
    pub(crate) fn compaction_expect(&self, pane: &str, serial: u64) -> Option<Expect> {
        self.find_terminal(pane)?.compaction.expect_of(serial)
    }

    /// Whether Return may be pressed again for the compaction line numbered `serial`, left in
    /// `pane`'s prompt. `held` says whether the facts the pane's record does not hold are still
    /// as the line expected. A line that may not be pressed is ended here.
    pub(crate) fn compaction_may_press(&mut self, pane: &str, serial: u64, held: bool) -> bool {
        let Some(index) = self.pane_index(pane) else { return false };
        let changed = &mut self.panes[index];
        let facts = record_facts(&changed.record);
        let generation = changed.record.context_generation;
        let Some(terminal) = changed.body.terminal_mut() else { return false };
        let may = terminal.compaction.may_press(serial, &facts, generation, held);
        self.pending_changed(index);
        may
    }

    /// The line numbered `serial` of the compaction in `pane` was typed into its agent and taken.
    pub(crate) fn compaction_taken(&mut self, pane: &str, serial: u64) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            if terminal.compaction.taken(serial) {
                terminal.io.compaction_taken();
            }
            self.pending_changed(index);
        }
    }

    /// Typing the line numbered `serial` of the compaction in `pane` was given up; says the
    /// prompt that went with it, if a compaction given up had one.
    pub(crate) fn compaction_given_up(&mut self, pane: &str, serial: u64) -> Option<String> {
        let index = self.pane_index(pane)?;
        let dropped = self.panes[index].body.terminal_mut()?.compaction.given_up(serial);
        self.pending_changed(index);
        dropped
    }

    /// Gives up each compaction, clear and prompt past its time that the typist does not hold
    /// already, and says when the next of those left runs out.
    pub(crate) fn give_up_compactions(
        &mut self,
        now: Moment,
        typing: &HashSet<String>,
    ) -> Option<Moment> {
        let mut next: Option<Moment> = None;
        let mut ended = Vec::new();
        for (index, pane) in self.panes.iter_mut().enumerate() {
            let typed = typing.contains(&pane.record.pane);
            let Some(terminal) = pane.body.terminal_mut() else { continue };
            if terminal.compaction.pending() == Pending::Nothing {
                continue;
            }
            let due = terminal.compaction.expire(now, typed);
            if terminal.compaction.pending() == Pending::Nothing {
                ended.push(index);
            }
            next = match (next, due) {
                (Some(next), Some(due)) => Some(next.min(due)),
                (next, due) => next.or(due),
            };
        }
        for index in ended {
            self.pending_changed(index);
        }
        next
    }

    /// The prompts lost since this was last asked, each with the pane it was for.
    pub(crate) fn take_lost_prompts(&mut self) -> Vec<(String, compaction::Lost)> {
        self.panes
            .iter_mut()
            .flat_map(|pane| {
                let name = &pane.record.pane;
                let lost = pane.body.terminal_mut().map(|terminal| terminal.compaction.take_lost());
                lost.into_iter().flatten().map(|lost| (name.clone(), lost)).collect::<Vec<_>>()
            })
            .collect()
    }

    /// Hands on what became of the compactions and clears asked of `pane` as verbs: to the
    /// record of each verb, and to the log.
    pub(super) fn verb_events(&self, pane: &str, events: Vec<compaction::Event>) {
        for event in events {
            match event {
                compaction::Event::LineTaken(use_id) => self.verbs.line_taken(use_id),
                compaction::Event::Ended(use_id, ending) => {
                    log::info(
                        "daemon.compact.ended",
                        fields! {
                            "pane" => pane,
                            "use" => use_id.0,
                            "step" => ending.step.as_str(),
                            "outcome" => ending.outcome.as_str(),
                            "reason" => ending.reason.map(zeno_verbs::Reason::as_str).unwrap_or_default(),
                        },
                    );
                    self.verbs.ended(use_id, ending);
                }
            }
        }
    }

    /// Queues a line asked to be typed at `pane`'s agent's prompt once it is ready, checking
    /// every guard about the pane's own record against the pane as it is now.
    pub(crate) fn ask_ready_line(
        &mut self,
        pane: &str,
        asked: ready_line::Asked,
        unless_pending: bool,
    ) -> Result<(), Refused> {
        let index = self.typed_index(pane)?;
        let record = &self.panes[index].record;
        let agent = record.harness.clone();
        // A first prompt is held from before its agent starts.
        if asked.asker != ready_line::Asker::FirstPrompt {
            let Some(agent) = &agent else {
                return Err(Refused::said(
                    "no_agent",
                    format!(
                        "pane {pane} runs no agent Zeno recognizes, so nothing reads a line there"
                    ),
                ));
            };
            let reads = self
                .detecting
                .manifests()
                .is_some_and(|manifests| manifests.reads_prompt(&zeno_detect::Agent::new(agent)));
            if !reads {
                return Err(Refused::said(
                    "cannot",
                    format!(
                        "{agent}'s manifest cannot read its prompt, so Zeno cannot tell when to \
                         type into pane {pane}"
                    ),
                ));
            }
        }
        expect_holds(record, &asked.expect)?;
        let terminal = self.panes[index].body.terminal_mut().expect("request checked terminal");
        if unless_pending
            && (terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds())
        {
            return Err(Refused::guard(
                GuardWord::Pending,
                format!("pane {pane} already has a line, or a compaction, waiting to be typed"),
            ));
        }
        let by = asked.asker;
        if !terminal.ready.ask(asked) {
            return Err(Refused::said(
                "pending",
                format!("pending: pane {pane} already has a line waiting to be typed"),
            ));
        }
        log::info(
            "plugin.line.asked",
            fields! { "pane" => pane, "agent" => agent.unwrap_or_default(), "asker" => by.as_str() },
        );
        self.pending_changed(index);
        Ok(())
    }

    /// Holds `text` for `pane`'s agent, for a person, to be typed into its prompt with Return once
    /// it is idle at an empty prompt: `pane send --when-idle`, or the first prompt a pane was made
    /// with. Bound as a verb of the person's under a name of its own, so a restart ends it.
    pub(crate) fn hold_prompt(
        &mut self,
        pane: &str,
        text: String,
        by: ready_line::Asker,
    ) -> Result<(), Refused> {
        if let Some(why) = ready_line::prompt_refusal(&text) {
            return Err(Refused::said("invalid", format!("{why}; nothing was queued")));
        }
        self.typed_index(pane)?;
        let holds_for = by.holds_for();
        let give_up_after_ms = u64::try_from(holds_for.as_millis()).unwrap_or(u64::MAX);
        let use_id = match self.verbs.bind_line_for_person(pane, give_up_after_ms) {
            Bound::Began(use_id) => use_id,
            Bound::Unavailable => {
                return Err(Refused::said(
                    "unavailable",
                    "this daemon is starting or handing over, and nothing was queued; ask again \
                     shortly",
                ));
            }
            Bound::InFlight | Bound::Ended(_) | Bound::Reused => {
                return Err(Refused::said(
                    "cannot",
                    "the prompt's fresh name was already taken, and nothing was queued; this is \
                     likely a bug in the daemon",
                ));
            }
        };
        let asked = ready_line::Asked {
            asker: by,
            text,
            chore: false,
            use_id: use_id.clone(),
            expect: Expect::default(),
            give_up_at: clock::now() + holds_for,
        };
        self.ask_ready_line(pane, asked, false).inspect_err(|refused| {
            self.verbs.ended(use_id, refused.ending());
        })
    }

    /// Whether `pane` has a compaction, a clear, the prompt after one or a line waiting to be
    /// typed, which `unless = pending` refuses a verb for.
    pub(crate) fn has_pending(&self, pane: &str) -> bool {
        self.find_terminal(pane).is_some_and(|terminal| {
            terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds()
        })
    }

    pub(crate) fn queue_before_first_prompt(
        &mut self,
        pane: &str,
        io: &PaneIo,
        input: Input,
        receipt: Option<Receipt>,
    ) -> bool {
        if io.is_closed() || !io.queue_with_receipt(input, receipt) {
            return false;
        }
        let Some(index) = self.pane_index(pane) else { return true };
        let pane = &mut self.panes[index];
        if pane.serial == io.serial
            && (pane.record.harness.is_some() || io.agent_group().is_some())
            && pane.record.agent_state() != proto::AgentState::Blocked
            && let Some(terminal) = pane.body.terminal_mut()
            && !terminal.answering
        {
            terminal.ready.interrupt_first_prompt();
            self.pending_changed(index);
        }
        true
    }

    /// The ready line numbered `serial`, if it still waits for `pane` as the pane's record now
    /// stands and is in time: the first of the three steps a line is typed in, as
    /// [`Self::compaction_starting`] is.
    pub(crate) fn ready_line_starting(
        &mut self,
        pane: &str,
        serial: u64,
    ) -> Option<compaction::Starting> {
        let index = self.pane_index(pane)?;
        self.pending_changed(index);
        let terminal = self.panes[index].body.terminal()?;
        terminal.ready.starting(serial, clock::now())
    }

    /// Types the ready line numbered `serial` with `type_it` while it is still wanted and in
    /// time, the pane's record held to what it expects once more, and marks it typed once the
    /// pane has taken it.
    pub(crate) fn ready_line_dispatching(
        &mut self,
        pane: &str,
        serial: u64,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        if self.ready_line_starting(pane, serial).is_none() {
            return Dispatched::NotWanted;
        }
        let expect = self.ready_line_expect(pane, serial).unwrap_or_default();
        if let Some(index) = self.pane_index(pane)
            && let Err(word) = self.episodes_hold(index, &expect)
        {
            self.ready_line_failed(pane, serial, word);
            return Dispatched::NotWanted;
        }
        let Some(terminal) = self.terminal_mut(pane) else { return Dispatched::NotWanted };
        let typed = Dispatched::typed_if(type_it());
        if typed == Dispatched::Typed {
            terminal.ready.dispatched(serial);
            terminal.io.set_first_prompt_held(false);
        }
        typed
    }

    /// The ready line numbered `serial` is not typed: its pane stopped being as it expected in
    /// `word`, a fact the pane's record does not hold.
    pub(crate) fn ready_line_failed(&mut self, pane: &str, serial: u64, word: GuardWord) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.ready.fail(serial, word);
            self.pending_changed(index);
        }
    }

    /// What the ready line numbered `serial` expects of `pane`, if it is still queued.
    pub(crate) fn ready_line_expect(&self, pane: &str, serial: u64) -> Option<Expect> {
        self.find_terminal(pane)?.ready.expect_of(serial)
    }

    /// Whether Return may be pressed again for the ready line numbered `serial`, left in
    /// `pane`'s prompt, as [`Self::compaction_may_press`] says for a compaction.
    pub(crate) fn ready_line_may_press(&mut self, pane: &str, serial: u64, held: bool) -> bool {
        let Some(index) = self.pane_index(pane) else { return false };
        let facts = record_facts(&self.panes[index].record);
        let Some(terminal) = self.panes[index].body.terminal_mut() else { return false };
        let may = terminal.ready.may_press(serial, &facts, held);
        self.pending_changed(index);
        may
    }

    /// The ready line numbered `serial` was typed into `pane`'s agent and taken.
    pub(crate) fn ready_line_taken(&mut self, pane: &str, serial: u64) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.ready.taken(serial);
            self.pending_changed(index);
        }
    }

    /// Typing the ready line numbered `serial` into `pane` was given up.
    pub(crate) fn ready_line_given_up(&mut self, pane: &str, serial: u64) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.ready.given_up(serial);
            self.pending_changed(index);
        }
    }

    /// Gives up each ready line past its time that the typist does not hold already, and says
    /// when the next of those left runs out.
    pub(crate) fn give_up_ready_lines(
        &mut self,
        now: Moment,
        typing: &HashSet<String>,
    ) -> Option<Moment> {
        let mut changed = Vec::new();
        let mut next = None;
        for (index, pane) in self.panes.iter_mut().enumerate() {
            let typed = typing.contains(&pane.record.pane);
            if let Some(terminal) = pane.body.terminal_mut() {
                if terminal.ready.expire(now, typed) {
                    changed.push(index);
                }
                if let Some(due) = terminal.ready.give_up_at().filter(|_| !typed) {
                    next = Some(next.map_or(due, |next: Moment| next.min(due)));
                }
            }
        }
        for index in changed {
            self.pending_changed(index);
        }
        next
    }

    pub(super) fn ready_lines_ended(&self, pane: &str, ended: Vec<ready_line::Ended>) {
        for ended in ended {
            if ended.asker.answered_when_held() && ended.ending != zeno_verbs::Ending::done() {
                prompt_dropped(pane, &ended);
            }
            log::info(
                "plugin.line.ended",
                fields! {
                    "pane" => pane,
                    "use" => ended.use_id.0,
                    "outcome" => ended.ending.outcome.as_str(),
                    "reason" => ended.ending.reason.map(zeno_verbs::Reason::as_str).unwrap_or_default(),
                },
            );
            self.verbs.ended(ended.use_id, ended.ending);
        }
    }
}

/// Logs the outcome of a prompt whose caller was answered when it was held.
fn prompt_dropped(pane: &str, ended: &ready_line::Ended) {
    let what = match ended.asker {
        ready_line::Asker::FirstPrompt => "the first prompt the pane was made with",
        ready_line::Asker::Send | ready_line::Asker::Verb => {
            "the prompt `pane send --when-idle` held"
        }
    };
    let (impact, check) = if ended.ending.outcome == zeno_verbs::Outcome::Unknown {
        (
            format!("Zeno queued {what} but could not confirm that the agent took it"),
            "check the pane for the prompt or the agent's response before sending it again",
        )
    } else {
        (
            format!("Zeno did not type {what}"),
            "check the pane and send the prompt again when its agent is ready",
        )
    };
    log::warn(
        "pane.prompt.dropped",
        fields! {
            "pane" => pane,
            "asker" => ended.asker.as_str(),
            "outcome" => ended.ending.outcome.as_str(),
            "reason" => ended.ending.reason.map(zeno_verbs::Reason::as_str).unwrap_or_default(),
            "impact" => impact,
            "check" => check,
        },
    );
}
