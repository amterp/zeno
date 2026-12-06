//! An agent's context compacted (MIP-5, section 10): asked for by `muster pane compact`, or by a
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
//! which is after the compaction has run: a harness compacting reads as working.
//!
//! A clear (`muster pane clear`) is queued here too, as a line its manifest's `[session] clear`
//! gives in place of the compaction's: both are typed at the idle, empty prompt, may carry a
//! prompt to follow, and a later ask of either replaces the one not yet typed.
//!
//! A request may name who asked for it (a [`Ticket`]) and what must still hold when it is typed
//! (its [`Guards`]): a plugin acts on facts a moment old, and a person's script can too. Every
//! request that names who asked ends exactly once per line, as an [`Ended`] the session hands on.
//! A person's ask outranks a plugin's: a plugin cannot replace or cancel it.

use std::sync::atomic::{AtomicU64, Ordering};

/// Numbers every line queued, so that what the typist took is told apart from an identical line
/// asked for while it typed.
static SERIALS: AtomicU64 = AtomicU64::new(1);

/// One pane's compaction or clear, and the prompt to follow it, still to be typed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Compaction {
    wanted: Option<Wanted>,
    /// The prompt a compaction taken was asked to be followed by, still to be typed.
    follow_up: Option<FollowUp>,
    /// How requests that named who asked ended, not yet handed on.
    ended: Vec<Ended>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FollowUp {
    prompt: String,
    serial: u64,
    /// It follows a clear, so the new session the clear began is the one it is for.
    after_clear: bool,
    ticket: Option<Ticket>,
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
    guards: Guards,
    /// The typist has typed it, and is waiting to see it taken. A typed line stays wanted until
    /// then, and the boundary it may itself have caused does not undo it.
    dispatched: bool,
}

/// Who asked for a line: a plugin, or a person when `plugin` is none, and the name it gave the
/// work, which a cancel takes back by. `submission` is the plugin's request, which its outcome is
/// told by.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Ticket {
    pub(crate) plugin: Option<String>,
    pub(crate) operation: Option<String>,
    pub(crate) submission: Option<u64>,
}

impl Ticket {
    fn is_a_persons(&self) -> bool {
        self.plugin.is_none()
    }
}

/// What must still hold when a line is typed, checked again as the pane's context moves.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Guards {
    pub(crate) session: Option<ExpectSession>,
    pub(crate) context: Option<u64>,
    pub(crate) unless_pending: bool,
}

/// The session a pane's agent must still be in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExpectSession {
    NoSession,
    Is(String),
}

impl Guards {
    /// The guard the pane no longer meets, as `intent.done` names it.
    pub(crate) fn broken(&self, session: Option<&str>, context: u64) -> Option<&'static str> {
        if self.session.as_ref().is_some_and(|held| !held.holds(session)) {
            Some("session_changed")
        } else if self.context.is_some_and(|held| held != context) {
            Some("context_changed")
        } else {
            None
        }
    }
}

impl ExpectSession {
    pub(crate) fn holds(&self, session: Option<&str>) -> bool {
        match self {
            ExpectSession::NoSession => session.is_none(),
            ExpectSession::Is(expected) => session == Some(expected.as_str()),
        }
    }
}

/// A compaction or clear somebody asked for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Asked {
    pub(crate) line: String,
    pub(crate) then: Option<String>,
    pub(crate) clears: bool,
    pub(crate) ticket: Option<Ticket>,
    pub(crate) guards: Guards,
}

/// How a request that named who asked for it ended: its line (`then` false), or the prompt it
/// was to be followed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) ticket: Ticket,
    pub(crate) then: bool,
    pub(crate) outcome: Outcome,
}

/// The outcomes a plugin's `intent.done` can carry for typed work (`docs/contracts.md`, sections 4
/// and 5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Done,
    GaveUp,
    Cancelled,
    Superseded,
    Refused(&'static str),
}

impl Outcome {
    /// The outcome and the reason, as `intent.done` and the log say them.
    pub(crate) fn said(self) -> (&'static str, Option<&'static str>) {
        match self {
            Outcome::Done => ("done", None),
            Outcome::GaveUp => ("gave_up", None),
            Outcome::Cancelled => ("cancelled", None),
            Outcome::Superseded => ("superseded", None),
            Outcome::Refused(reason) => ("refused", Some(reason)),
        }
    }
}

/// Why an ask was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotQueued {
    /// Something is queued already, and the ask said not to replace it, or it is a person's.
    Pending,
}

/// A line to type at the agent's prompt: its compaction, or the prompt owed once that has run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) line: String,
    pub(crate) serial: u64,
    pub(crate) follow_up: bool,
}

/// What a pane has queued, as its record says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pending {
    Nothing,
    Compaction,
    FollowUp,
}

/// A number no other line queued by this daemon has, the ready lines' included.
pub(crate) fn serial() -> u64 {
    SERIALS.fetch_add(1, Ordering::Relaxed)
}

impl Compaction {
    /// The next line to type at the agent's empty prompt, if one is still to be typed: a
    /// compaction before any prompt owed, since a compaction wanted now is newer than it.
    pub(crate) fn wanted(&self) -> Option<Step> {
        match (&self.wanted, &self.follow_up) {
            (Some(wanted), _) => {
                Some(Step { line: wanted.line.clone(), serial: wanted.serial, follow_up: false })
            }
            (None, Some(then)) => {
                Some(Step { line: then.prompt.clone(), serial: then.serial, follow_up: true })
            }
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

    /// Somebody asked for the agent to be compacted or cleared, and then to be given `then`. It
    /// replaces a compaction not yet typed and a prompt still owed, since the later ask is the one
    /// its asker means, unless it said not to (`unless_pending`) or what it would replace is a
    /// person's and it is a plugin's.
    pub(crate) fn ask(&mut self, asked: Asked) -> Result<(), NotQueued> {
        let from_plugin = asked.ticket.as_ref().is_some_and(|ticket| !ticket.is_a_persons());
        let a_persons_queued =
            self.wanted.as_ref().is_some_and(|wanted| persons(wanted.ticket.as_ref()))
                || self.follow_up.as_ref().is_some_and(|then| persons(then.ticket.as_ref()));
        if (asked.guards.unless_pending && self.pending() != Pending::Nothing)
            || (from_plugin && a_persons_queued)
        {
            return Err(NotQueued::Pending);
        }
        if let Some(replaced) = self.wanted.take() {
            self.end_wanted(replaced, Outcome::Superseded, Outcome::Superseded);
        }
        if let Some(replaced) = self.follow_up.take() {
            self.end(replaced.ticket, true, Outcome::Superseded);
        }
        self.wanted = Some(Wanted {
            line: asked.line,
            serial: serial(),
            then: asked.then,
            clears: asked.clears,
            ticket: asked.ticket,
            guards: asked.guards,
            dispatched: false,
        });
        Ok(())
    }

    /// Takes back the work `plugin` queued as `operation`, none for a person's, which a plugin
    /// cannot take back. True when there was some.
    pub(crate) fn cancel(&mut self, plugin: Option<&str>, operation: &str) -> bool {
        let ours = |ticket: Option<&Ticket>| {
            ticket.is_some_and(|ticket| {
                ticket.plugin.as_deref() == plugin && ticket.operation.as_deref() == Some(operation)
            })
        };
        let mut cancelled = false;
        if self
            .wanted
            .as_ref()
            .is_some_and(|wanted| ours(wanted.ticket.as_ref()) && !wanted.dispatched)
        {
            let wanted = self.wanted.take().expect("just matched");
            self.end_wanted(wanted, Outcome::Cancelled, Outcome::Cancelled);
            cancelled = true;
        }
        if self
            .follow_up
            .as_ref()
            .is_some_and(|then| ours(then.ticket.as_ref()) && !then.dispatched)
        {
            let then = self.follow_up.take().expect("just matched");
            self.end(then.ticket, true, Outcome::Cancelled);
            cancelled = true;
        }
        cancelled
    }

    /// The pane's agent is in `session`, and its context is generation `context`: a line whose
    /// guards say otherwise is not typed. A prompt owed is checked against nothing, since the
    /// compaction or clear before it began a new context by design.
    pub(crate) fn recheck(&mut self, session: Option<&str>, context: u64) {
        let Some(wanted) = self.wanted.as_ref().filter(|wanted| !wanted.dispatched) else { return };
        let Some(why) = wanted.guards.broken(session, context) else { return };
        let wanted = self.wanted.take().expect("just matched");
        self.end_wanted(wanted, Outcome::Refused(why), Outcome::Refused(why));
    }

    /// Whether the line numbered `serial` is still the one wanted, and so may be typed.
    pub(crate) fn wants(&self, serial: u64) -> bool {
        self.wanted.as_ref().is_some_and(|wanted| wanted.serial == serial)
            || self.follow_up.as_ref().is_some_and(|then| then.serial == serial)
    }

    /// The line numbered `serial` was typed: past taking back, it ends as the typist sees it.
    pub(crate) fn dispatched(&mut self, serial: u64) {
        if let Some(wanted) = self.wanted.as_mut().filter(|wanted| wanted.serial == serial) {
            wanted.dispatched = true;
        }
        if let Some(then) = self.follow_up.as_mut().filter(|then| then.serial == serial) {
            then.dispatched = true;
        }
    }

    /// The line numbered `serial` was typed and the agent took it. A compaction taken leaves the
    /// prompt it was asked to be followed by still to be typed. Another line wanted since, asked
    /// for while this one was being typed, is still to be typed.
    pub(crate) fn taken(&mut self, serial: u64) {
        if self.wanted.as_ref().is_some_and(|wanted| wanted.serial == serial) {
            let wanted = self.wanted.take().expect("just matched");
            self.end(wanted.ticket.clone(), false, Outcome::Done);
            self.follow_up = wanted.then.map(|prompt| FollowUp {
                prompt,
                serial: self::serial(),
                after_clear: wanted.clears,
                ticket: wanted.ticket,
                dispatched: false,
            });
        } else if self.follow_up.as_ref().is_some_and(|then| then.serial == serial) {
            let then = self.follow_up.take().expect("just matched");
            self.end(then.ticket, true, Outcome::Done);
        }
    }

    /// Typing the line numbered `serial` was given up. A compaction given up takes its prompt
    /// with it, which would set the agent going on the context it was to be compacted out of;
    /// the prompt is returned, to say what was dropped.
    pub(crate) fn given_up(&mut self, serial: u64) -> Option<String> {
        if self.wanted.as_ref().is_some_and(|wanted| wanted.serial == serial) {
            let wanted = self.wanted.take().expect("just matched");
            let then = wanted.then.clone();
            self.end_wanted(wanted, Outcome::GaveUp, Outcome::GaveUp);
            return then;
        }
        if self.follow_up.as_ref().is_some_and(|then| then.serial == serial) {
            let then = self.follow_up.take().expect("just matched");
            self.end(then.ticket, true, Outcome::GaveUp);
        }
        None
    }

    /// The agent went: what was wanted of it is not the next one's.
    pub(crate) fn agent_left(&mut self) {
        self.drop_queued(Outcome::Refused("no_agent"));
        let ended = std::mem::take(&mut self.ended);
        *self = Compaction { ended, ..Compaction::default() };
    }

    /// The agent's session started afresh, as its harness reported: what was wanted of the last
    /// one goes, except the prompt a clear was asked to be followed by, since the clear is what
    /// began this session. Its harness can report the new session before the clear's line reads
    /// as taken, and then the clear has run all the same.
    pub(crate) fn session_began(&mut self) {
        let owed = match (self.wanted.take(), self.follow_up.take()) {
            // A clear typed, or a person's, which no guard holds to the session it was asked in.
            (Some(wanted), _)
                if wanted.clears && (wanted.dispatched || wanted.guards == Guards::default()) =>
            {
                self.end(wanted.ticket.clone(), false, Outcome::Done);
                wanted.then.map(|prompt| (prompt, wanted.ticket))
            }
            (Some(wanted), follow_up) => {
                self.end_wanted(
                    wanted,
                    Outcome::Refused("context_changed"),
                    Outcome::Refused("context_changed"),
                );
                if let Some(then) = follow_up {
                    self.end(then.ticket, true, Outcome::Refused("context_changed"));
                }
                None
            }
            (None, Some(then)) if then.after_clear => Some((then.prompt, then.ticket)),
            (None, Some(then)) => {
                self.end(then.ticket, true, Outcome::Refused("context_changed"));
                None
            }
            (None, None) => None,
        };
        let ended = std::mem::take(&mut self.ended);
        *self = Compaction { ended, ..Compaction::default() };
        self.follow_up = owed.map(|(prompt, ticket)| FollowUp {
            prompt,
            serial: serial(),
            after_clear: true,
            ticket,
            dispatched: false,
        });
    }

    /// The pane closed: nothing queued for it will be typed.
    pub(crate) fn pane_closed(&mut self) {
        self.drop_queued(Outcome::Refused("no_pane"));
    }

    /// How requests that named who asked for them ended since this was last asked.
    pub(crate) fn take_ended(&mut self) -> Vec<Ended> {
        std::mem::take(&mut self.ended)
    }

    fn drop_queued(&mut self, outcome: Outcome) {
        if let Some(wanted) = self.wanted.take() {
            self.end_wanted(wanted, outcome, outcome);
        }
        if let Some(then) = self.follow_up.take() {
            self.end(then.ticket, true, outcome);
        }
    }

    /// Ends a line that will not be typed, and the prompt it was to be followed by.
    fn end_wanted(&mut self, wanted: Wanted, line: Outcome, then: Outcome) {
        self.end(wanted.ticket.clone(), false, line);
        if wanted.then.is_some() {
            self.end(wanted.ticket, true, then);
        }
    }

    fn end(&mut self, ticket: Option<Ticket>, then: bool, outcome: Outcome) {
        if let Some(ticket) = ticket.filter(|ticket| ticket.submission.is_some()) {
            self.ended.push(Ended { ticket, then, outcome });
        }
    }
}

fn persons(ticket: Option<&Ticket>) -> bool {
    ticket.is_none_or(Ticket::is_a_persons)
}

#[cfg(test)]
mod tests {
    /// Types line `serial` as the typist does: only while it is wanted, then marked typed.
    fn type_now(compaction: &mut Compaction, serial: u64) -> bool {
        let wanted = compaction.wants(serial);
        if wanted {
            compaction.dispatched(serial);
        }
        wanted
    }

    use super::*;

    /// A clear's harness reports the new session either before or after the clear's line reads
    /// as taken; its prompt is owed to that session either way. A compaction's is not.
    #[test]
    fn a_clears_prompt_survives_the_session_it_begins() {
        let mut before = Compaction::default();
        before.ask(clear("/clear", Some("read brief.md"))).unwrap();
        let clearing = serial_of(&before);
        before.session_began();
        assert_eq!(before.pending(), Pending::FollowUp, "reported before the line read as taken");
        before.taken(clearing);
        assert_eq!(before.wanted().map(|step| step.line).as_deref(), Some("read brief.md"));

        let mut after = Compaction::default();
        after.ask(clear("/clear", Some("read brief.md"))).unwrap();
        take(&mut after);
        after.session_began();
        assert_eq!(after.wanted().map(|step| step.line).as_deref(), Some("read brief.md"));
        take(&mut after);
        after.session_began();
        assert_eq!(after.pending(), Pending::Nothing);

        let mut compacted = Compaction::default();
        compacted.ask(compact("/compact", Some("carry on"))).unwrap();
        take(&mut compacted);
        compacted.session_began();
        assert_eq!(compacted.pending(), Pending::Nothing, "a compaction's prompt is not owed");
    }

    /// A person's ask waiting for its turn is never cancelled by a plugin, and replaces a plugin's
    /// compaction not yet typed; the other line typed meanwhile is told apart from it.
    #[test]
    fn a_persons_ask_outranks_a_plugins_and_stays_through_its_cancel() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("threshold", 1, compact("/compact", None))).unwrap();
        let thresholds = serial_of(&compaction);
        compaction.ask(compact("/compact keep the notes", None)).unwrap();
        assert_eq!(line(&compaction), Some("/compact keep the notes".to_string()));
        assert!(!compaction.cancel(Some("compaction"), "threshold"));
        assert_eq!(line(&compaction), Some("/compact keep the notes".to_string()));

        compaction.taken(thresholds);
        assert_eq!(
            line(&compaction),
            Some("/compact keep the notes".to_string()),
            "another line stays"
        );
        take(&mut compaction);
        assert_eq!(compaction.wanted(), None);
    }

    fn line(compaction: &Compaction) -> Option<String> {
        compaction.wanted().map(|step| step.line)
    }

    fn serial_of(compaction: &Compaction) -> u64 {
        compaction.wanted().expect("a line is wanted").serial
    }

    /// The typist typed the line wanted now, and the agent took it.
    fn take(compaction: &mut Compaction) {
        compaction.taken(serial_of(compaction));
    }

    fn compact(line: &str, then: Option<&str>) -> Asked {
        Asked {
            line: line.to_string(),
            then: then.map(str::to_string),
            clears: false,
            ticket: None,
            guards: Guards::default(),
        }
    }

    fn clear(line: &str, then: Option<&str>) -> Asked {
        Asked { clears: true, ..compact(line, then) }
    }

    fn plugins(operation: &str, submission: u64, asked: Asked) -> Asked {
        let ticket = Ticket {
            plugin: Some("compaction".to_string()),
            operation: Some(operation.to_string()),
            submission: Some(submission),
        };
        Asked { ticket: Some(ticket), ..asked }
    }

    fn outcomes(compaction: &mut Compaction) -> Vec<(u64, bool, Outcome)> {
        compaction
            .take_ended()
            .into_iter()
            .map(|ended| (ended.ticket.submission.unwrap(), ended.then, ended.outcome))
            .collect()
    }

    #[test]
    fn a_plugins_compaction_ends_once_for_its_line_and_once_for_its_prompt() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("threshold", 1, compact("/compact", Some("carry on")))).unwrap();
        take(&mut compaction);
        assert_eq!(outcomes(&mut compaction), [(1, false, Outcome::Done)]);
        let prompt = serial_of(&compaction);
        assert_eq!(compaction.given_up(prompt), None);
        assert_eq!(outcomes(&mut compaction), [(1, true, Outcome::GaveUp)]);
    }

    #[test]
    fn two_identical_lines_are_told_apart() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("threshold", 1, compact("/compact", None))).unwrap();
        let typing = serial_of(&compaction);
        compaction.ask(plugins("threshold", 2, compact("/compact", None))).unwrap();
        compaction.taken(typing);
        assert_eq!(line(&compaction).as_deref(), Some("/compact"), "the later ask is not taken");
        assert_eq!(outcomes(&mut compaction), [(1, false, Outcome::Superseded)]);
        take(&mut compaction);
        assert_eq!(outcomes(&mut compaction), [(2, false, Outcome::Done)]);
    }

    #[test]
    fn a_persons_ask_outranks_a_plugins_and_cannot_be_cancelled_by_one() {
        let mut compaction = Compaction::default();
        compaction.ask(compact("/compact keep the notes", Some("carry on"))).unwrap();
        let refused = compaction.ask(plugins("threshold", 1, compact("/compact", None)));
        assert_eq!(refused, Err(NotQueued::Pending));
        assert!(!compaction.cancel(Some("compaction"), "threshold"));
        take(&mut compaction);
        let refused = compaction.ask(plugins("threshold", 1, compact("/compact", None)));
        assert_eq!(refused, Err(NotQueued::Pending), "nor its prompt still owed");

        let mut plugins_first = Compaction::default();
        plugins_first.ask(plugins("threshold", 1, compact("/compact", None))).unwrap();
        plugins_first.ask(compact("/compact keep the notes", None)).unwrap();
        assert_eq!(outcomes(&mut plugins_first), [(1, false, Outcome::Superseded)]);
    }

    #[test]
    fn unless_pending_leaves_whatever_is_queued() {
        let mut compaction = Compaction::default();
        compaction.ask(compact("/compact", None)).unwrap();
        let mut asked = plugins("threshold", 1, compact("/compact", None));
        asked.guards.unless_pending = true;
        assert_eq!(compaction.ask(asked.clone()), Err(NotQueued::Pending));
        take(&mut compaction);
        assert_eq!(compaction.ask(asked), Ok(()));
    }

    #[test]
    fn a_cancel_takes_back_only_its_own_operation() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("threshold", 1, compact("/compact", Some("carry on")))).unwrap();
        assert!(!compaction.cancel(Some("compaction"), "other"));
        assert!(!compaction.cancel(Some("another_plugin"), "threshold"));
        assert!(compaction.cancel(Some("compaction"), "threshold"));
        assert_eq!(compaction.pending(), Pending::Nothing);
        assert_eq!(
            outcomes(&mut compaction),
            [(1, false, Outcome::Cancelled), (1, true, Outcome::Cancelled)]
        );
    }

    #[test]
    fn a_guarded_line_typed_is_not_undone_by_the_boundary_it_caused() {
        let mut compaction = Compaction::default();
        let mut asked = plugins("threshold", 1, compact("/compact", Some("carry on")));
        asked.guards.context = Some(3);
        compaction.ask(asked).unwrap();
        let typed = serial_of(&compaction);
        assert!(type_now(&mut compaction, typed));
        compaction.recheck(None, 4);
        assert_eq!(
            compaction.pending(),
            Pending::Compaction,
            "its own compaction moved the context"
        );
        assert!(!compaction.cancel(Some("compaction"), "threshold"), "typed is past taking back");
        compaction.taken(typed);
        assert_eq!(outcomes(&mut compaction), [(1, false, Outcome::Done)]);
        assert_eq!(line(&compaction).as_deref(), Some("carry on"));
        assert!(!type_now(&mut compaction, typed), "a line no longer wanted is not typed");

        let then = serial_of(&compaction);
        assert!(type_now(&mut compaction, then));
        assert!(!compaction.cancel(Some("compaction"), "threshold"), "a typed prompt stays");
        compaction.taken(then);
        assert_eq!(outcomes(&mut compaction), [(1, true, Outcome::Done)]);
    }

    #[test]
    fn a_guarded_clear_never_typed_does_not_carry_its_prompt_into_a_new_session() {
        let mut compaction = Compaction::default();
        let mut asked = plugins("fresh", 1, clear("/clear", Some("read brief.md")));
        asked.guards.context = Some(3);
        compaction.ask(asked).unwrap();
        compaction.session_began();
        assert_eq!(compaction.pending(), Pending::Nothing);
        assert_eq!(
            outcomes(&mut compaction),
            [
                (1, false, Outcome::Refused("context_changed")),
                (1, true, Outcome::Refused("context_changed"))
            ]
        );

        let mut typed = Compaction::default();
        let mut asked = plugins("fresh", 1, clear("/clear", Some("read brief.md")));
        asked.guards.context = Some(3);
        typed.ask(asked).unwrap();
        let serial = serial_of(&typed);
        assert!(type_now(&mut typed, serial));
        typed.session_began();
        assert_eq!(line(&typed).as_deref(), Some("read brief.md"), "the clear it typed began it");
    }

    #[test]
    fn a_line_whose_context_moved_is_not_typed() {
        let mut compaction = Compaction::default();
        let mut asked = plugins("threshold", 1, compact("/compact", None));
        asked.guards.context = Some(4);
        asked.guards.session = Some(ExpectSession::Is("s1".to_string()));
        compaction.ask(asked.clone()).unwrap();
        compaction.recheck(Some("s1"), 4);
        assert_eq!(compaction.pending(), Pending::Compaction, "nothing moved");
        compaction.recheck(Some("s1"), 5);
        assert_eq!(outcomes(&mut compaction), [(1, false, Outcome::Refused("context_changed"))]);

        compaction.ask(asked).unwrap();
        compaction.recheck(Some("s2"), 4);
        assert_eq!(outcomes(&mut compaction), [(1, false, Outcome::Refused("session_changed"))]);
    }

    #[test]
    fn work_for_a_context_that_ended_is_refused_or_kept_as_it_was_for_it() {
        let mut compaction = Compaction::default();
        compaction.ask(plugins("threshold", 1, compact("/compact", Some("carry on")))).unwrap();
        compaction.session_began();
        assert_eq!(
            outcomes(&mut compaction),
            [
                (1, false, Outcome::Refused("context_changed")),
                (1, true, Outcome::Refused("context_changed"))
            ]
        );
        compaction.ask(plugins("fresh", 2, clear("/clear", Some("read brief.md")))).unwrap();
        compaction.session_began();
        assert_eq!(outcomes(&mut compaction), [(2, false, Outcome::Done)], "the clear began it");
        assert_eq!(compaction.pending(), Pending::FollowUp);
        compaction.agent_left();
        assert_eq!(outcomes(&mut compaction), [(2, true, Outcome::Refused("no_agent"))]);
    }

    #[test]
    fn a_compaction_taken_leaves_its_prompt_to_type_next() {
        let mut compaction = Compaction::default();
        compaction.ask(compact("/compact", Some("carry on"))).unwrap();
        assert_eq!(compaction.pending(), Pending::Compaction);
        take(&mut compaction);
        let step = compaction.wanted().unwrap();
        assert_eq!((step.line.as_str(), step.follow_up), ("carry on", true));
        assert_eq!(compaction.pending(), Pending::FollowUp);
        take(&mut compaction);
        assert_eq!(compaction.pending(), Pending::Nothing);
    }

    #[test]
    fn a_compaction_given_up_takes_its_prompt_with_it() {
        let mut compaction = Compaction::default();
        compaction.ask(compact("/compact", Some("carry on"))).unwrap();
        let typed = serial_of(&compaction);
        assert_eq!(compaction.given_up(typed), Some("carry on".to_string()));
        assert_eq!(compaction.pending(), Pending::Nothing);
    }

    #[test]
    fn a_later_ask_replaces_a_prompt_still_owed() {
        let mut compaction = Compaction::default();
        compaction.ask(compact("/compact", Some("carry on"))).unwrap();
        take(&mut compaction);
        compaction.ask(compact("/compact again", None)).unwrap();
        take(&mut compaction);
        assert_eq!(compaction.pending(), Pending::Nothing, "the first prompt went with its ask");
    }
}
