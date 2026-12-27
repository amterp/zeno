//! An agent's context compacted (MIP-5, section 10; Fencil: harness-session-prompt-commands): asked
//! for by `zeno pane compact`, or by a
//! plugin, as the shipped `compaction` plugin does once its agent reports a context past
//! `compact_at` (`plugins/compaction/init.lua`).
//!
//! Either way it is a line to type, the one the agent's manifest gives in `[session] compact`,
//! and the doorbell's thread types it at the agent's idle, empty prompt
//! (`messages/compacts.rs`). The daemon holds it until then rather than typing it at work, so it
//! does not depend on what a harness does with a line typed mid-turn.
//!
//! A compaction somebody asks for may carry a prompt to type once it has run, so an agent
//! compacted mid-task carries on rather than waiting at its prompt for somebody to type. It is
//! typed the same way, at the agent's next idle, empty prompt after the compaction was taken,
//! which is after the compaction has run: a harness compacting reads as working, by its own
//! report or, for one that says nothing of a compaction typed at its prompt, by detection's
//! ([`zeno_detect::Detector::compacting`]).
//!
//! A clear (`zeno pane clear`) is queued here too, as a line its manifest's `[session] clear`
//! gives in place of the compaction's: both are typed at the idle, empty prompt and may carry a
//! prompt to follow.
//!
//! A request made as a verb (`docs/contracts.md`, section 4) names its use (a [`Ticket`]) and
//! what must still hold when it is typed (`expect`). Such a request ends exactly once, as an
//! [`Event`] the session hands on: after its prompt when it has one, or at the step that failed.
//! A person's or a program's request replaces what is queued, and a plugin's never does.

use std::sync::atomic::{AtomicU64, Ordering};

use zeno_verbs::{Ending, Expect, GuardWord, PaneFacts, Reason, Step as VerbStep, UseId};

use crate::clock::Moment;

/// Numbers every line queued, so that what the typist took is told apart from an identical line
/// asked for while it typed.
static SERIALS: AtomicU64 = AtomicU64::new(1);

/// One pane's compaction or clear, and the prompt to follow it, still to be typed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Compaction {
    wanted: Option<Wanted>,
    /// The prompt a compaction taken was asked to be followed by, still to be typed.
    follow_up: Option<FollowUp>,
    /// What became of the requests that named their use, not yet handed on.
    events: Vec<Event>,
    /// Raised each time the agent's harness says a new session began, so a context that started
    /// over is seen even where the generation on the pane's record did not move.
    sessions_begun: u64,
    /// A compaction the agent took that the pane's detection has not yet read as working. Still
    /// counted as queued, so that a wait for the agent to rest does not end on the state it
    /// had before the compaction began.
    taken_unheard: bool,
    /// Prompts a person's or a program's request was to be followed by that will not be typed,
    /// not yet handed on.
    lost: Vec<Lost>,
}

/// A prompt that was to follow a compaction or a clear, given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Lost {
    pub(crate) why: LostWhy,
    /// The prompt itself was typed, so its agent may have taken it all the same.
    pub(crate) typed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LostWhy {
    ContextMoved,
    /// The pane was not as the request expected when its line was to be typed or taken.
    Unexpected,
    LineNotTaken,
    PromptNotTaken,
    OutOfTime,
    AgentLeft,
}

impl LostWhy {
    /// What happened, as a clause.
    pub(crate) fn clause(self) -> &'static str {
        match self {
            LostWhy::ContextMoved => "its agent's context changed again",
            LostWhy::Unexpected => "the pane was no longer as the request expected",
            LostWhy::LineNotTaken => {
                "its agent was not seen to take the compaction or clear before it"
            }
            LostWhy::PromptNotTaken => "its agent was not seen to take it",
            LostWhy::OutOfTime => "its agent was not ready for it in time",
            LostWhy::AgentLeft => "its agent left the pane",
        }
    }
}

/// Which context a pane's agent is in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Context {
    /// The generation on the pane's record.
    generation: u64,
    /// How many sessions its harness has reported beginning.
    sessions_begun: u64,
    /// The session its harness last named.
    session: Option<String>,
}

/// The context a prompt owed is for: the one its line produced.
///
/// A harness can tell of one clear in several reports, each of which moves the context: Claude
/// Code runs a hook to forget the old session's facts, another to say the context was cleared and
/// a third to name the new session, and its statusline names it too, in any order. So where a
/// clear's harness names its sessions, only the name of another one is another context.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Produced {
    /// The line cleared the context rather than compacting it.
    clears: bool,
    /// The context the line was typed in, once one has been seen.
    typed_in: Option<Context>,
    /// The first other context seen since, which is taken to be the line's own doing: no harness
    /// says which line a new context came from.
    own: Option<Context>,
}

impl Produced {
    fn saw(&mut self, now: &Context) {
        match &self.typed_in {
            None => self.typed_in = Some(now.clone()),
            Some(typed_in) if self.own.is_none() && !self.same(typed_in, now) => {
                self.own = Some(now.clone());
            }
            Some(_) => {}
        }
    }

    fn is(&self, now: &Context) -> bool {
        self.own.as_ref().or(self.typed_in.as_ref()).is_none_or(|context| self.same(context, now))
    }

    fn same(&self, context: &Context, now: &Context) -> bool {
        let names_sessions = self.typed_in.as_ref().is_some_and(|typed| typed.session.is_some());
        if self.clears && names_sessions {
            // Between two sessions a pane can hold neither's name.
            now.session.is_none() || now.session == context.session
        } else {
            (context.generation, context.sessions_begun) == (now.generation, now.sessions_begun)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FollowUp {
    prompt: String,
    serial: u64,
    compacted: bool,
    ticket: Option<Ticket>,
    produced: Produced,
    give_up_at: Option<Moment>,
    /// The typist has typed it.
    dispatched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Wanted {
    line: String,
    serial: u64,
    then: Option<String>,
    /// It clears the context rather than compacting it, beginning a new session.
    clears: bool,
    ticket: Option<Ticket>,
    expect: Expect,
    give_up_at: Option<Moment>,
    /// Set once the typist has typed it, and is waiting to see it taken: the context it was
    /// typed in. A typed line stays wanted until then, and the new context it may itself have
    /// produced does not undo it.
    dispatched: Option<Produced>,
}

/// Whose request a line is. A person's or a program's replaces what is queued; a plugin's waits
/// its turn or is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rank {
    Plugin,
    Person,
}

/// The use of a verb a line was queued for, which its ending is told by and a cancel names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ticket {
    pub(crate) use_id: UseId,
    pub(crate) rank: Rank,
}

/// A compaction or clear somebody asked for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Asked {
    pub(crate) line: String,
    pub(crate) then: Option<String>,
    pub(crate) clears: bool,
    /// None for a person's request that named no operation, which nobody is told the ending of.
    pub(crate) ticket: Option<Ticket>,
    /// What the pane must still be when the line is typed.
    pub(crate) expect: Expect,
    /// Refused while anything is queued, whoever asks.
    pub(crate) unless_pending: bool,
    /// When the line, and later its prompt, is given up if it has not been typed by then.
    pub(crate) give_up_at: Option<Moment>,
}

/// What became of a request that named its use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// Its line was taken and its prompt is still to be typed.
    LineTaken(UseId),
    Ended(UseId, Ending),
}

/// Why an ask was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotQueued {
    /// Something is queued already, and a plugin's request never replaces it.
    Pending,
    /// Something is queued already, and the request's own `unless` said to leave it.
    UnlessPending,
}

/// A line to type at the agent's prompt: its compaction, or the prompt owed once that has run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) line: String,
    pub(crate) serial: u64,
    pub(crate) clears: bool,
    pub(crate) follow_up: bool,
    pub(crate) compaction_pair: bool,
}

/// What a pane has queued, as its record says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pending {
    Nothing,
    Compaction,
    FollowUp,
}

/// A line about to be typed, as [`Compaction::starting`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Starting {
    /// The use to record as started before the line is typed, when the request named one.
    pub(crate) use_id: Option<UseId>,
    /// What to check again before typing. Empty for a prompt owed, which follows its own rule.
    pub(crate) expect: Expect,
}

/// A number no other line queued by this daemon has, the ready lines' included.
pub(crate) fn serial() -> u64 {
    SERIALS.fetch_add(1, Ordering::Relaxed)
}

/// The ending of a line or prompt that will not be taken: `nothing` when none of it was typed,
/// and `unknown` once its text is in the prompt, where it may yet be taken.
fn stopped(typed: bool, nothing: Ending) -> Ending {
    if typed { Ending::unknown(Reason::Interrupted) } else { nothing }
}

impl Compaction {
    /// The next line to type at the agent's empty prompt, if one is still to be typed: a
    /// compaction before any prompt owed, since a compaction wanted now is newer than it.
    pub(crate) fn wanted(&self) -> Option<Step> {
        match (&self.wanted, &self.follow_up) {
            (Some(wanted), _) => Some(Step {
                line: wanted.line.clone(),
                serial: wanted.serial,
                clears: wanted.clears,
                follow_up: false,
                compaction_pair: !wanted.clears && wanted.then.is_some(),
            }),
            (None, Some(then)) => Some(Step {
                line: then.prompt.clone(),
                serial: then.serial,
                clears: false,
                follow_up: true,
                compaction_pair: then.compacted,
            }),
            (None, None) => None,
        }
    }

    pub(crate) fn pending(&self) -> Pending {
        match (&self.wanted, &self.follow_up) {
            (Some(_), _) => Pending::Compaction,
            (None, Some(_)) => Pending::FollowUp,
            (None, None) => Pending::Nothing,
        }
    }

    /// Whether a prompt asked to follow a compaction or a clear has yet to be typed.
    pub(crate) fn owes_prompt(&self) -> bool {
        self.follow_up.is_some() || self.wanted.as_ref().is_some_and(|wanted| wanted.then.is_some())
    }

    /// Somebody asked for the agent to be compacted or cleared, and then to be given `then`. A
    /// person's or a program's request replaces a compaction and a prompt still owed, since the
    /// later ask is the one its asker means, unless it said not to (`unless_pending`). A
    /// plugin's replaces nothing.
    pub(crate) fn ask(&mut self, asked: Asked) -> Result<(), NotQueued> {
        if self.pending() != Pending::Nothing {
            if asked.unless_pending {
                return Err(NotQueued::UnlessPending);
            }
            if asked.ticket.as_ref().is_some_and(|ticket| ticket.rank == Rank::Plugin) {
                return Err(NotQueued::Pending);
            }
        }
        if let Some(replaced) = self.wanted.take() {
            let typed = replaced.dispatched.is_some();
            self.end(replaced.ticket, stopped(typed, Ending::superseded()));
        }
        if let Some(replaced) = self.follow_up.take() {
            let ending = stopped(replaced.dispatched, Ending::superseded());
            self.end(replaced.ticket, ending.at(VerbStep::Then));
        }
        self.wanted = Some(Wanted {
            line: asked.line,
            serial: serial(),
            then: asked.then,
            clears: asked.clears,
            ticket: asked.ticket,
            expect: asked.expect,
            give_up_at: asked.give_up_at,
            dispatched: None,
        });
        Ok(())
    }

    /// Takes back what the use has queued and not typed. True when there was some.
    pub(crate) fn cancel(&mut self, use_id: &UseId) -> bool {
        self.cancel_matching(|ticket, _| ticket.is_some_and(|ticket| ticket.use_id == *use_id))
    }

    pub(crate) fn cancel_unnamed(&mut self, clears: bool) -> bool {
        self.cancel_matching(|ticket, is_clear| ticket.is_none() && is_clear == clears)
    }

    fn cancel_matching(&mut self, matches: impl Fn(Option<&Ticket>, bool) -> bool) -> bool {
        if self.wanted.as_ref().is_some_and(|wanted| {
            wanted.dispatched.is_none() && matches(wanted.ticket.as_ref(), wanted.clears)
        }) {
            let wanted = self.wanted.take().expect("just matched");
            self.end(wanted.ticket, Ending::cancelled());
            return true;
        }
        if self.follow_up.as_ref().is_some_and(|then| {
            !then.dispatched && matches(then.ticket.as_ref(), then.produced.clears)
        }) {
            let then = self.follow_up.take().expect("just matched");
            self.end(then.ticket, Ending::cancelled().at(VerbStep::Then));
            return true;
        }
        false
    }

    fn context(&self, pane: &PaneFacts, generation: u64) -> Context {
        Context { generation, sessions_begun: self.sessions_begun, session: pane.session.clone() }
    }

    /// The pane is as `pane` says, in the context generation `generation`. A line not yet typed
    /// whose `expect` says otherwise is not typed. A prompt owed is held to the context its line
    /// produced instead, since the line changed the session and the generation by design.
    pub(crate) fn recheck(&mut self, pane: &PaneFacts, generation: u64) {
        let now = self.context(pane, generation);
        if let Some(wanted) = &mut self.wanted {
            match &mut wanted.dispatched {
                Some(produced) => produced.saw(&now),
                None => {
                    if let Err(word) = wanted.expect.of_the_record().check(pane) {
                        let wanted = self.wanted.take().expect("just matched");
                        self.lose_with(&wanted, LostWhy::Unexpected);
                        self.end(wanted.ticket, Ending::guard(word));
                    }
                }
            }
        }
        if let Some(then) = &mut self.follow_up {
            then.produced.saw(&now);
            if !then.produced.is(&now) {
                let then = self.follow_up.take().expect("just matched");
                self.lose_prompt(&then, LostWhy::ContextMoved);
                let nothing = Ending::guard(GuardWord::ContextGeneration);
                self.end(then.ticket, stopped(then.dispatched, nothing).at(VerbStep::Then));
            }
        }
    }

    /// The line numbered `serial`, if it is still the one wanted and in time, and so may be
    /// typed.
    pub(crate) fn starting(&self, serial: u64, now: Moment) -> Option<Starting> {
        let in_time = |give_up_at: Option<Moment>| give_up_at.is_none_or(|at| now < at);
        if let Some(wanted) = self.wanted.as_ref().filter(|wanted| wanted.serial == serial) {
            return in_time(wanted.give_up_at).then(|| Starting {
                use_id: wanted.ticket.as_ref().map(|ticket| ticket.use_id.clone()),
                expect: wanted.expect.clone(),
            });
        }
        let then = self.follow_up.as_ref().filter(|then| then.serial == serial)?;
        in_time(then.give_up_at).then(|| Starting {
            use_id: then.ticket.as_ref().map(|ticket| ticket.use_id.clone()),
            expect: Expect::default(),
        })
    }

    /// What the line numbered `serial` expects of its pane, typed or not. Empty for a prompt owed.
    pub(crate) fn expect_of(&self, serial: u64) -> Option<Expect> {
        if let Some(wanted) = self.wanted.as_ref().filter(|wanted| wanted.serial == serial) {
            return Some(wanted.expect.clone());
        }
        self.follow_up.as_ref().filter(|then| then.serial == serial).map(|_| Expect::default())
    }

    /// The pane stopped being as the line numbered `serial` expected, in a fact its record does
    /// not hold, before the line was typed: it is not typed.
    pub(crate) fn fail(&mut self, serial: u64, word: GuardWord) {
        if self
            .wanted
            .as_ref()
            .is_some_and(|wanted| wanted.serial == serial && wanted.dispatched.is_none())
        {
            let wanted = self.wanted.take().expect("just matched");
            self.lose_with(&wanted, LostWhy::Unexpected);
            self.end(wanted.ticket, Ending::guard(word));
        }
    }

    /// The line numbered `serial` was typed while the pane was as `pane` says, in the context
    /// generation `generation`: past taking back, it ends as the typist sees it.
    pub(crate) fn dispatched(&mut self, serial: u64, pane: &PaneFacts, generation: u64) {
        let now = self.context(pane, generation);
        if let Some(wanted) = self.wanted.as_mut().filter(|wanted| wanted.serial == serial) {
            wanted.dispatched =
                Some(Produced { clears: wanted.clears, typed_in: Some(now), own: None });
        }
        if let Some(then) = self.follow_up.as_mut().filter(|then| then.serial == serial) {
            then.dispatched = true;
        }
    }

    /// Whether Return may be pressed again for the line numbered `serial`, typed and left in the
    /// prompt. A line whose pane has since stopped being as it expected, or a prompt whose
    /// context moved on, is ended instead: its text is in the prompt and may yet be taken.
    ///
    /// `held` says whether the facts its record does not hold are still as the line expected.
    pub(crate) fn may_press(
        &mut self,
        serial: u64,
        pane: &PaneFacts,
        generation: u64,
        held: bool,
    ) -> bool {
        let now = self.context(pane, generation);
        if let Some(wanted) = self.wanted.as_ref().filter(|wanted| wanted.serial == serial) {
            if held && wanted.expect.of_the_record().check(pane).is_ok() {
                return true;
            }
            let wanted = self.wanted.take().expect("just matched");
            self.lose_with(&wanted, LostWhy::Unexpected);
            self.end(wanted.ticket, Ending::unknown(Reason::Interrupted));
            return false;
        }
        if let Some(then) = self.follow_up.as_ref().filter(|then| then.serial == serial) {
            if then.produced.is(&now) {
                return true;
            }
            let then = self.follow_up.take().expect("just matched");
            self.lose_prompt(&then, LostWhy::ContextMoved);
            self.end(then.ticket, Ending::unknown(Reason::Interrupted).at(VerbStep::Then));
        }
        false
    }

    /// The line numbered `serial` was typed and the agent took it. A compaction taken leaves the
    /// prompt it was asked to be followed by still to be typed. Another line wanted since, asked
    /// for while this one was being typed, is still to be typed. Says whether the line taken
    /// compacts the agent's context, which a clear and a prompt do not.
    pub(crate) fn taken(&mut self, serial: u64) -> bool {
        if self.wanted.as_ref().is_some_and(|wanted| wanted.serial == serial) {
            let wanted = self.wanted.take().expect("just matched");
            let compacts = !wanted.clears;
            self.taken_unheard |= compacts;
            let produced = wanted.dispatched.unwrap_or(Produced {
                clears: wanted.clears,
                typed_in: None,
                own: None,
            });
            match wanted.then {
                None => self.end(wanted.ticket, Ending::done()),
                Some(prompt) => {
                    if let Some(ticket) = &wanted.ticket {
                        self.events.push(Event::LineTaken(ticket.use_id.clone()));
                    }
                    self.follow_up = Some(FollowUp {
                        prompt,
                        serial: self::serial(),
                        compacted: compacts,
                        ticket: wanted.ticket,
                        produced,
                        give_up_at: wanted.give_up_at,
                        dispatched: false,
                    });
                }
            }
            return compacts;
        }
        if self.follow_up.as_ref().is_some_and(|then| then.serial == serial) {
            let then = self.follow_up.take().expect("just matched");
            self.end(then.ticket, Ending::done().at(VerbStep::Then));
        }
        false
    }

    /// Typing the line numbered `serial` was given up. A compaction given up takes its prompt
    /// with it, which would set the agent going on the context it was to be compacted out of;
    /// the prompt is returned, to say what was dropped.
    pub(crate) fn given_up(&mut self, serial: u64) -> Option<String> {
        if self.wanted.as_ref().is_some_and(|wanted| wanted.serial == serial) {
            let wanted = self.wanted.take().expect("just matched");
            let typed = wanted.dispatched.is_some();
            self.lose_with(&wanted, LostWhy::LineNotTaken);
            self.end(wanted.ticket, stopped(typed, Ending::gave_up(Reason::NotReady)));
            return wanted.then;
        }
        if self.follow_up.as_ref().is_some_and(|then| then.serial == serial) {
            let then = self.follow_up.take().expect("just matched");
            self.lose_prompt(&then, LostWhy::PromptNotTaken);
            let ending = stopped(then.dispatched, Ending::gave_up(Reason::NotReady));
            self.end(then.ticket, ending.at(VerbStep::Then));
        }
        None
    }

    /// Gives up a line or a prompt whose time is out, unless `typing` says the typist has it
    /// already, and says when the one left runs out.
    pub(crate) fn expire(&mut self, now: Moment, typing: bool) -> Option<Moment> {
        let due = |give_up_at: Option<Moment>| give_up_at.is_some_and(|at| now >= at);
        if !typing {
            if self
                .wanted
                .as_ref()
                .is_some_and(|wanted| wanted.dispatched.is_none() && due(wanted.give_up_at))
            {
                let wanted = self.wanted.take().expect("just matched");
                self.lose_with(&wanted, LostWhy::OutOfTime);
                self.end(wanted.ticket, Ending::gave_up(Reason::NotReady));
            }
            if self.follow_up.as_ref().is_some_and(|then| !then.dispatched && due(then.give_up_at))
            {
                let then = self.follow_up.take().expect("just matched");
                self.lose_prompt(&then, LostWhy::OutOfTime);
                self.end(then.ticket, Ending::gave_up(Reason::NotReady).at(VerbStep::Then));
            }
        }
        match (&self.wanted, &self.follow_up) {
            (Some(wanted), _) => wanted.give_up_at,
            (None, Some(then)) => then.give_up_at,
            (None, None) => None,
        }
        .filter(|_| !typing)
    }

    /// Whether a compaction taken has yet to be heard by the pane's detection.
    pub(crate) fn taken_unheard(&self) -> bool {
        self.taken_unheard
    }

    /// The pane's detection has read the compaction taken, and published what came of it.
    pub(crate) fn heard(&mut self) {
        self.taken_unheard = false;
    }

    /// The agent went: what was wanted of it is not the next one's.
    pub(crate) fn agent_left(&mut self) {
        if let Some(wanted) = self.wanted.clone() {
            self.lose_with(&wanted, LostWhy::AgentLeft);
        }
        if let Some(then) = self.follow_up.clone() {
            self.lose_prompt(&then, LostWhy::AgentLeft);
        }
        self.drop_queued(Reason::NoAgent);
    }

    /// The agent's session started afresh, as its harness reported. A clear typed has run by
    /// then, even where its line does not yet read as taken.
    pub(crate) fn session_began(&mut self) {
        self.sessions_begun += 1;
        if let Some(wanted) = self.wanted.as_ref().filter(|wanted| wanted.clears)
            && wanted.dispatched.is_some()
        {
            self.taken(wanted.serial);
        }
    }

    /// The pane closed: nothing queued for it will be typed.
    pub(crate) fn pane_closed(&mut self) {
        self.drop_queued(Reason::NoPane);
    }

    /// What became of the requests that named their use since this was last asked.
    pub(crate) fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// The prompts lost since this was last asked.
    pub(crate) fn take_lost(&mut self) -> Vec<Lost> {
        std::mem::take(&mut self.lost)
    }

    /// `wanted` ends, and the prompt that was to follow it is never typed.
    fn lose_with(&mut self, wanted: &Wanted, why: LostWhy) {
        if wanted.then.is_some() {
            self.lose(wanted.ticket.as_ref(), Lost { why, typed: false });
        }
    }

    fn lose_prompt(&mut self, then: &FollowUp, why: LostWhy) {
        self.lose(then.ticket.as_ref(), Lost { why, typed: then.dispatched });
    }

    /// A plugin hears how its request ended, so only another's prompt is noted.
    fn lose(&mut self, ticket: Option<&Ticket>, lost: Lost) {
        if ticket.is_none_or(|ticket| ticket.rank != Rank::Plugin) {
            self.lost.push(lost);
        }
    }

    fn drop_queued(&mut self, reason: Reason) {
        self.taken_unheard = false;
        if let Some(wanted) = self.wanted.take() {
            let typed = wanted.dispatched.is_some();
            self.end(wanted.ticket, stopped(typed, Ending::refused(reason)));
        }
        if let Some(then) = self.follow_up.take() {
            let ending = stopped(then.dispatched, Ending::refused(reason));
            self.end(then.ticket, ending.at(VerbStep::Then));
        }
    }

    fn end(&mut self, ticket: Option<Ticket>, ending: Ending) {
        if let Some(ticket) = ticket {
            self.events.push(Event::Ended(ticket.use_id, ending));
        }
    }
}

#[cfg(test)]
mod tests {
    use zeno_verbs::{Outcome, Want};

    use super::*;
    use crate::clock;

    /// Types line `serial` as the typist does: only while it is wanted, then marked typed.
    fn type_now(compaction: &mut Compaction, serial: u64, generation: u64) -> bool {
        let wanted = compaction.starting(serial, clock::now()).is_some();
        if wanted {
            compaction.dispatched(serial, &pane("s1", generation), generation);
        }
        wanted
    }

    fn line(compaction: &Compaction) -> Option<String> {
        compaction.wanted().map(|step| step.line)
    }

    fn serial_of(compaction: &Compaction) -> u64 {
        compaction.wanted().expect("a line is wanted").serial
    }

    /// The typist typed the line wanted now in generation 1, and the agent took it.
    fn take(compaction: &mut Compaction) {
        let serial = serial_of(compaction);
        assert!(type_now(compaction, serial, 1));
        compaction.taken(serial);
    }

    fn compact(line: &str, then: Option<&str>) -> Asked {
        Asked {
            line: line.to_string(),
            then: then.map(str::to_string),
            clears: false,
            ticket: None,
            expect: Expect::default(),
            unless_pending: false,
            give_up_at: None,
        }
    }

    fn clear(line: &str, then: Option<&str>) -> Asked {
        Asked { clears: true, ..compact(line, then) }
    }

    fn used(use_id: &str, rank: Rank, asked: Asked) -> Asked {
        Asked { ticket: Some(Ticket { use_id: UseId(use_id.into()), rank }), ..asked }
    }

    fn plugins(use_id: &str, asked: Asked) -> Asked {
        used(use_id, Rank::Plugin, asked)
    }

    fn id(use_id: &str) -> UseId {
        UseId(use_id.into())
    }

    fn in_generation(generation: u64) -> Expect {
        Expect { context_generation: Some(Want::Is(generation)), ..Expect::default() }
    }

    fn pane(session: &str, generation: u64) -> PaneFacts {
        PaneFacts {
            session: Some(session.into()),
            context_generation: Some(generation),
            ..PaneFacts::default()
        }
    }

    fn ended(compaction: &mut Compaction) -> Vec<(String, Ending)> {
        compaction
            .take_events()
            .into_iter()
            .filter_map(|event| match event {
                Event::Ended(use_id, ending) => Some((use_id.0, ending)),
                Event::LineTaken(_) => None,
            })
            .collect()
    }

    fn then(ending: Ending) -> Ending {
        ending.at(VerbStep::Then)
    }

    #[test]
    fn a_compaction_with_a_prompt_ends_once_after_the_prompt() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        take(&mut compaction);
        assert_eq!(compaction.take_events(), [Event::LineTaken(id("u1"))]);
        take(&mut compaction);
        assert_eq!(ended(&mut compaction), [("u1".to_string(), then(Ending::done()))]);
    }

    #[test]
    fn a_prompt_never_typed_is_given_up_at_step_then_and_one_left_in_the_prompt_is_unknown() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        take(&mut compaction);
        let prompt = serial_of(&compaction);
        assert_eq!(compaction.given_up(prompt), None);
        assert_eq!(
            ended(&mut compaction),
            [("u1".to_string(), then(Ending::gave_up(Reason::NotReady)))]
        );

        compaction.ask(plugins("u2", compact("/compact", Some("carry on")))).unwrap();
        take(&mut compaction);
        let prompt = serial_of(&compaction);
        assert!(type_now(&mut compaction, prompt, 1));
        compaction.given_up(prompt);
        assert_eq!(
            ended(&mut compaction),
            [("u2".to_string(), then(Ending::unknown(Reason::Interrupted)))]
        );
    }

    #[test]
    fn a_line_typed_and_given_up_is_unknown_and_takes_its_prompt_with_it() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        let typed = serial_of(&compaction);
        assert!(type_now(&mut compaction, typed, 1));
        assert_eq!(compaction.given_up(typed), Some("carry on".to_string()));
        assert_eq!(compaction.pending(), Pending::Nothing);
        assert_eq!(
            ended(&mut compaction),
            [("u1".to_string(), Ending::unknown(Reason::Interrupted))]
        );
    }

    #[test]
    fn a_persons_request_replaces_what_is_queued_and_a_plugins_never_does() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        let refused = compaction.ask(plugins("u2", compact("/compact", None)));
        assert_eq!(refused, Err(NotQueued::Pending));

        compaction.ask(compact("/compact keep the notes", None)).unwrap();
        assert_eq!(ended(&mut compaction), [("u1".to_string(), Ending::superseded())]);
        assert_eq!(line(&compaction), Some("/compact keep the notes".to_string()));

        compaction.ask(used("u3", Rank::Person, clear("/clear", None))).unwrap();
        assert_eq!(line(&compaction), Some("/clear".to_string()), "a person's own is replaced");
        take(&mut compaction);
        assert_eq!(ended(&mut compaction), [("u3".to_string(), Ending::done())]);
    }

    #[test]
    fn a_prompt_still_owed_is_superseded_at_step_then() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        take(&mut compaction);
        compaction.take_events();
        compaction.ask(compact("/compact again", None)).unwrap();
        assert_eq!(ended(&mut compaction), [("u1".to_string(), then(Ending::superseded()))]);
        take(&mut compaction);
        assert_eq!(compaction.pending(), Pending::Nothing, "the first prompt went with its ask");
    }

    #[test]
    fn two_identical_lines_are_told_apart() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", None))).unwrap();
        let typing = serial_of(&compaction);
        assert!(type_now(&mut compaction, typing, 1));
        compaction.ask(compact("/compact", None)).unwrap();
        compaction.taken(typing);
        assert_eq!(line(&compaction).as_deref(), Some("/compact"), "the later ask is not taken");
        assert_eq!(
            ended(&mut compaction),
            [("u1".to_string(), Ending::unknown(Reason::Interrupted))],
            "replaced with its text in the prompt"
        );
    }

    #[test]
    fn unless_pending_leaves_whatever_is_queued() {
        let mut compaction = Compaction::default();
        compaction.ask(compact("/compact", None)).unwrap();
        let asked = Asked { unless_pending: true, ..compact("/compact", None) };
        assert_eq!(compaction.ask(asked.clone()), Err(NotQueued::UnlessPending));
        take(&mut compaction);
        assert_eq!(compaction.ask(asked), Ok(()));
    }

    #[test]
    fn a_cancel_takes_back_only_its_own_use_and_only_what_is_not_typed() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        assert!(!compaction.cancel(&id("other")));
        assert!(compaction.cancel(&id("u1")));
        assert_eq!(compaction.pending(), Pending::Nothing);
        assert_eq!(ended(&mut compaction), [("u1".to_string(), Ending::cancelled())]);

        compaction.ask(plugins("u2", compact("/compact", Some("carry on")))).unwrap();
        let typed = serial_of(&compaction);
        assert!(type_now(&mut compaction, typed, 1));
        assert!(!compaction.cancel(&id("u2")), "typed is past taking back");
        compaction.taken(typed);
        assert!(compaction.cancel(&id("u2")), "its prompt is not typed yet");
        assert_eq!(ended(&mut compaction), [("u2".to_string(), then(Ending::cancelled()))]);
    }

    #[test]
    fn a_line_whose_pane_moved_is_not_typed() {
        let mut compaction = Compaction::default();
        let expect = Expect { session: Some(Want::Is("s1".to_string())), ..in_generation(4) };
        let asked = Asked { expect, ..plugins("u1", compact("/compact", None)) };
        compaction.ask(asked.clone()).unwrap();
        compaction.recheck(&pane("s1", 4), 4);
        assert_eq!(compaction.pending(), Pending::Compaction, "nothing moved");
        compaction.recheck(&pane("s1", 5), 5);
        assert_eq!(
            ended(&mut compaction),
            [("u1".to_string(), Ending::guard(GuardWord::ContextGeneration))]
        );

        compaction.ask(asked).unwrap();
        compaction.recheck(&pane("s2", 4), 4);
        assert_eq!(ended(&mut compaction), [("u1".to_string(), Ending::guard(GuardWord::Session))]);
    }

    #[test]
    fn a_guarded_line_typed_is_not_undone_by_the_context_it_produced() {
        let mut compaction = Compaction::default();
        let asked = plugins("u1", compact("/compact", Some("carry on")));
        compaction.ask(Asked { expect: in_generation(3), ..asked }).unwrap();
        let typed = serial_of(&compaction);
        assert!(type_now(&mut compaction, typed, 3));
        compaction.recheck(&pane("s1", 4), 4);
        assert_eq!(compaction.pending(), Pending::Compaction, "its own compaction moved it");
        compaction.taken(typed);
        assert_eq!(line(&compaction).as_deref(), Some("carry on"));
        assert!(!type_now(&mut compaction, typed, 4), "a line no longer wanted is not typed");

        compaction.recheck(&pane("s1", 4), 4);
        assert_eq!(compaction.pending(), Pending::FollowUp, "still the context it produced");
        compaction.recheck(&pane("s1", 5), 5);
        assert_eq!(
            ended(&mut compaction),
            [("u1".to_string(), then(Ending::guard(GuardWord::ContextGeneration)))],
            "a second new context is not the line's own"
        );
    }

    #[test]
    fn a_prompt_typed_before_its_context_moved_on_is_unknown() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        take(&mut compaction);
        compaction.recheck(&pane("s1", 2), 2);
        let prompt = serial_of(&compaction);
        assert!(type_now(&mut compaction, prompt, 2));
        assert!(compaction.may_press(prompt, &pane("s1", 2), 2, true));
        assert!(!compaction.may_press(prompt, &pane("s1", 3), 3, true));
        assert_eq!(
            ended(&mut compaction),
            [("u1".to_string(), then(Ending::unknown(Reason::Interrupted)))]
        );
    }

    #[test]
    fn return_is_not_pressed_again_for_a_line_whose_pane_moved() {
        let mut compaction = Compaction::default();
        let asked = plugins("u1", compact("/compact", None));
        let expect = Expect { session: Some(Want::Is("s1".to_string())), ..Expect::default() };
        compaction.ask(Asked { expect, ..asked }).unwrap();
        let typed = serial_of(&compaction);
        assert!(type_now(&mut compaction, typed, 1));
        assert!(compaction.may_press(typed, &pane("s1", 1), 1, true));
        assert!(!compaction.may_press(typed, &pane("s2", 1), 1, true));
        let ending = ended(&mut compaction).remove(0).1;
        assert_eq!((ending.outcome, ending.reason), (Outcome::Unknown, Some(Reason::Interrupted)));
    }

    /// A clear's harness reports the new session either before or after the clear's line reads
    /// as taken; its prompt is owed to that session either way, and to no later one.
    #[test]
    fn a_clears_prompt_is_for_the_session_it_begins() {
        let mut before = Compaction::default();
        before.ask(clear("/clear", Some("read brief.md"))).unwrap();
        let clearing = serial_of(&before);
        assert!(type_now(&mut before, clearing, 1));
        before.session_began();
        before.recheck(&pane("s2", 2), 2);
        assert_eq!(before.pending(), Pending::FollowUp, "reported before the line read as taken");
        before.taken(clearing);
        assert_eq!(line(&before).as_deref(), Some("read brief.md"));

        let mut after = Compaction::default();
        after.ask(clear("/clear", Some("read brief.md"))).unwrap();
        take(&mut after);
        after.session_began();
        after.recheck(&pane("s2", 2), 2);
        assert_eq!(line(&after).as_deref(), Some("read brief.md"));
        after.session_began();
        after.recheck(&pane("s3", 3), 3);
        assert_eq!(after.pending(), Pending::Nothing);
    }

    /// Claude Code's hooks for one clear run side by side.
    #[test]
    fn several_reports_of_one_new_session_are_one_context() {
        let mut compaction = Compaction::default();
        compaction.ask(clear("/clear", Some("read brief.md"))).unwrap();
        take(&mut compaction);
        compaction.session_began();
        compaction.recheck(&pane("s1", 1), 1);
        compaction.recheck(&pane("s1", 2), 2);
        compaction.recheck(&pane("s2", 3), 3);
        compaction.session_began();
        compaction.recheck(&pane("s2", 3), 3);
        assert_eq!(line(&compaction).as_deref(), Some("read brief.md"));
        assert_eq!(compaction.take_lost(), []);

        compaction.recheck(&pane("s3", 4), 4);
        assert_eq!(compaction.pending(), Pending::Nothing, "somebody cleared it again");
        assert_eq!(compaction.take_lost(), [untyped(LostWhy::ContextMoved)]);
    }

    fn untyped(why: LostWhy) -> Lost {
        Lost { why, typed: false }
    }

    #[test]
    fn a_prompt_goes_with_a_line_its_guard_stopped() {
        let guarded = || {
            let mut compaction = Compaction::default();
            let asked = clear("/clear", Some("read brief.md"));
            compaction.ask(Asked { expect: in_generation(1), ..asked }).unwrap();
            compaction
        };
        let mut moved = guarded();
        moved.recheck(&pane("s2", 2), 2);
        assert_eq!(moved.take_lost(), [untyped(LostWhy::Unexpected)]);

        let mut failed = guarded();
        failed.fail(serial_of(&failed), GuardWord::ContextGeneration);
        assert_eq!(failed.take_lost(), [untyped(LostWhy::Unexpected)]);
    }

    #[test]
    fn a_prompt_typed_and_not_seen_taken_may_have_been_taken() {
        let mut compaction = Compaction::default();
        compaction.ask(clear("/clear", Some("read brief.md"))).unwrap();
        take(&mut compaction);
        let prompt = serial_of(&compaction);
        assert!(type_now(&mut compaction, prompt, 1));
        compaction.given_up(prompt);
        let lost = Lost { why: LostWhy::PromptNotTaken, typed: true };
        assert_eq!(compaction.take_lost(), [lost]);
    }

    #[test]
    fn a_plugins_lost_prompt_is_told_by_its_ending_alone() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", clear("/clear", Some("read brief.md")))).unwrap();
        compaction.agent_left();
        assert_eq!(compaction.take_lost(), []);
        compaction.ask(clear("/clear", Some("read brief.md"))).unwrap();
        compaction.agent_left();
        assert_eq!(compaction.take_lost(), [untyped(LostWhy::AgentLeft)]);
        compaction.ask(clear("/clear", None)).unwrap();
        compaction.agent_left();
        assert_eq!(compaction.take_lost(), [], "nothing was to follow it");
    }

    #[test]
    fn an_unguarded_line_still_queued_stays_through_a_new_session_and_a_guarded_one_does_not() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        compaction.session_began();
        compaction.recheck(&pane("s2", 2), 2);
        assert_eq!(compaction.pending(), Pending::Compaction);

        let mut guarded = Compaction::default();
        let asked = plugins("u2", clear("/clear", Some("read brief.md")));
        guarded.ask(Asked { expect: in_generation(1), ..asked }).unwrap();
        guarded.session_began();
        guarded.recheck(&pane("s2", 2), 2);
        assert_eq!(
            ended(&mut guarded),
            [("u2".to_string(), Ending::guard(GuardWord::ContextGeneration))]
        );
    }

    #[test]
    fn what_is_queued_goes_with_its_agent() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("u1", compact("/compact", Some("carry on")))).unwrap();
        take(&mut compaction);
        compaction.take_events();
        compaction.agent_left();
        assert_eq!(
            ended(&mut compaction),
            [("u1".to_string(), then(Ending::refused(Reason::NoAgent)))]
        );
    }

    #[test]
    fn a_line_past_its_time_is_given_up_unless_the_typist_has_it() {
        let mut compaction = Compaction::default();
        let now = clock::now();
        let asked = plugins("u1", compact("/compact", None));
        compaction.ask(Asked { give_up_at: Some(now), ..asked }).unwrap();
        assert_eq!(compaction.expire(now, true), None);
        assert_eq!(compaction.pending(), Pending::Compaction);
        assert!(compaction.starting(serial_of(&compaction), now).is_none(), "out of time");
        compaction.expire(now, false);
        assert_eq!(ended(&mut compaction), [("u1".to_string(), Ending::gave_up(Reason::NotReady))]);
    }
}
