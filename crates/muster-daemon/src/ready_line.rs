//! A line asked to be typed at an agent's idle, empty prompt (`TypeWhenReady`,
//! `docs/contracts.md`, sections 4 and 5.4): one per pane at a time, typed after any rename or
//! compaction the pane has waiting, and ended once whatever way it ends.
//!
//! The queue is in memory, as a compaction's is. What a restart finds is in the record of the
//! verb the line was queued for (`verbs`), which ends it then.

use std::time::Duration;

use muster_verbs::{Ending, Expect, GuardWord, PaneFacts, Reason, UseId};

use crate::clock::Moment;
use crate::compaction::{self, Starting};

/// The line, as the typist types it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) serial: u64,
    pub(crate) text: String,
    /// Typed as a chore of Muster's rather than as a ring for somebody's work.
    pub(crate) chore: bool,
}

/// Who asked for a line, which decides what is said when it is not typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asker {
    /// A plugin's `pane:type`, or a program's `TypeText`, which hears how it ended.
    Verb,
    /// `muster pane send --when-idle`, which was answered once the line was held.
    Send,
    /// The first prompt a pane was made with, held before its agent has started.
    FirstPrompt,
}

impl Asker {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Verb => "verb",
            Self::Send => "send",
            Self::FirstPrompt => "first_prompt",
        }
    }

    /// Whether nobody hears how the line ended but the log: the person or script that asked was
    /// answered once it was held.
    pub(crate) fn answered_when_held(self) -> bool {
        self != Self::Verb
    }

    /// How long a person's line is held for its agent. A send has a person or a schedule behind
    /// it who has gone on to other things, so it waits out a long turn. A first prompt waits for
    /// the agent to start and for anything it asks first, such as a workspace trust dialog,
    /// which a person may take minutes to answer.
    pub(crate) fn holds_for(self) -> Duration {
        match self {
            Self::Send => Duration::from_mins(30),
            Self::Verb | Self::FirstPrompt => Duration::from_mins(10),
        }
    }
}

/// The longest prompt a person's line may hold, which bounds what a pane keeps in memory.
pub(crate) const LONGEST_PROMPT_BYTES: usize = 1024 * 1024;

/// Why `text` cannot be held as a person's prompt, if it cannot.
pub(crate) fn prompt_refusal(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return Some("the prompt is empty, so there is nothing to type".to_string());
    }
    (text.len() > LONGEST_PROMPT_BYTES).then(|| {
        format!(
            "the prompt is {} bytes, and the longest a pane holds is {LONGEST_PROMPT_BYTES}",
            text.len()
        )
    })
}

/// A line asked for, and the use of the verb it was asked by.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    pub(crate) asker: Asker,
    pub(crate) text: String,
    pub(crate) chore: bool,
    pub(crate) use_id: UseId,
    /// What the pane must still be when the line is typed.
    pub(crate) expect: Expect,
    /// When it is given up if it has not been typed by then.
    pub(crate) give_up_at: Moment,
}

#[derive(Debug, Clone)]
struct Waiting {
    asked: Asked,
    serial: u64,
    first_prompt_harness: Option<String>,
    /// The typist has typed it: past taking back, and given up only by the typist itself.
    dispatched: bool,
}

/// How a line ended: the use it was queued for, and its ending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) use_id: UseId,
    pub(crate) asker: Asker,
    pub(crate) ending: Ending,
}

/// A pane's ready line, if it has one, and what ended since it was last asked.
#[derive(Debug, Default)]
pub(crate) struct Ready {
    waiting: Option<Waiting>,
    ended: Vec<Ended>,
}

impl Ready {
    pub(crate) fn holds(&self) -> bool {
        self.waiting.is_some()
    }

    pub(crate) fn holds_first_prompt(&self) -> bool {
        self.waiting
            .as_ref()
            .is_some_and(|waiting| waiting.asked.asker == Asker::FirstPrompt && !waiting.dispatched)
    }

    pub(crate) fn first_prompt_harness(&self) -> Option<&str> {
        self.waiting.as_ref().filter(|waiting| !waiting.dispatched)?.first_prompt_harness.as_deref()
    }

    pub(crate) fn interrupt_first_prompt(&mut self) {
        if self.holds_first_prompt() {
            self.end(Ending { reason: Some(Reason::Interrupted), ..Ending::cancelled() });
        }
    }

    pub(crate) fn drop_first_prompt(&mut self) {
        if self.holds_first_prompt() {
            self.end(Ending::refused(Reason::NoAgent));
        }
    }

    /// Queues `asked`, unless the pane holds a line already.
    pub(crate) fn ask(&mut self, asked: Asked) -> bool {
        if self.waiting.is_some() {
            return false;
        }
        self.waiting = Some(Waiting {
            asked,
            serial: compaction::serial(),
            first_prompt_harness: None,
            dispatched: false,
        });
        true
    }

    pub(crate) fn step(&self) -> Option<Step> {
        self.waiting.as_ref().map(|waiting| Step {
            serial: waiting.serial,
            text: waiting.asked.text.clone(),
            chore: waiting.asked.chore,
        })
    }

    /// The line numbered `serial`, if it still waits and is in time, and so may be typed.
    pub(crate) fn starting(&self, serial: u64, now: Moment) -> Option<Starting> {
        let waiting = self.waiting.as_ref().filter(|waiting| waiting.serial == serial)?;
        (now < waiting.asked.give_up_at).then(|| Starting {
            use_id: Some(waiting.asked.use_id.clone()),
            expect: waiting.asked.expect.clone(),
        })
    }

    /// The line numbered `serial` was typed: past taking back, it ends as the typist sees it.
    pub(crate) fn dispatched(&mut self, serial: u64) {
        if let Some(waiting) = self.waiting.as_mut().filter(|waiting| waiting.serial == serial) {
            waiting.dispatched = true;
        }
    }

    /// Takes back the line the use queued, unless it is typed already; true when there was one.
    pub(crate) fn cancel(&mut self, use_id: &UseId) -> bool {
        let theirs = self
            .waiting
            .as_ref()
            .is_some_and(|waiting| !waiting.dispatched && waiting.asked.use_id == *use_id);
        if theirs {
            self.end(Ending::cancelled());
        }
        theirs
    }

    /// What the line numbered `serial` expects of its pane, typed or not.
    pub(crate) fn expect_of(&self, serial: u64) -> Option<Expect> {
        let waiting = self.waiting.as_ref().filter(|waiting| waiting.serial == serial)?;
        Some(waiting.asked.expect.clone())
    }

    /// The pane stopped being as the line numbered `serial` expected, in a fact its record does
    /// not hold, before the line was typed: it is not typed.
    pub(crate) fn fail(&mut self, serial: u64, word: GuardWord) {
        let waits = self
            .waiting
            .as_ref()
            .is_some_and(|waiting| waiting.serial == serial && !waiting.dispatched);
        if waits {
            self.end(Ending::guard(word));
        }
    }

    /// Ends a line not yet typed if the pane is no longer as it expected.
    pub(crate) fn recheck(&mut self, pane: &PaneFacts) {
        let broken = self
            .waiting
            .as_ref()
            .filter(|waiting| !waiting.dispatched)
            .and_then(|waiting| waiting.asked.expect.of_the_record().check(pane).err());
        if let Some(word) = broken {
            self.end(Ending::guard(word));
        }
    }

    /// Whether Return may be pressed again for the line numbered `serial`, typed and left in the
    /// prompt. One whose pane has since stopped being as it expected is ended instead: its text
    /// is in the prompt and may yet be taken.
    ///
    /// `held` says whether the facts its record does not hold are still as the line expected.
    pub(crate) fn may_press(&mut self, serial: u64, pane: &PaneFacts, held: bool) -> bool {
        let Some(waiting) = self.waiting.as_ref().filter(|waiting| waiting.serial == serial) else {
            return false;
        };
        let holds = held && waiting.asked.expect.of_the_record().check(pane).is_ok();
        if !holds {
            self.end(Ending::unknown(Reason::Interrupted));
        }
        holds
    }

    /// Gives the line up once its time is out, unless `typing` says the typist has it already.
    pub(crate) fn expire(&mut self, now: Moment, typing: bool) -> bool {
        let due = self
            .waiting
            .as_ref()
            .is_some_and(|waiting| !waiting.dispatched && now >= waiting.asked.give_up_at);
        if due && !typing {
            self.end(Ending::gave_up(Reason::NotReady));
            return true;
        }
        false
    }

    /// When the line waiting is given up if it is not typed first.
    pub(crate) fn give_up_at(&self) -> Option<Moment> {
        self.waiting.as_ref().map(|waiting| waiting.asked.give_up_at)
    }

    pub(crate) fn taken(&mut self, serial: u64) {
        self.end_serial(serial, Ending::done());
    }

    pub(crate) fn given_up(&mut self, serial: u64) {
        self.end_serial(serial, Ending::gave_up(Reason::NotReady));
    }

    pub(crate) fn agent_left(&mut self, restarting_for: Option<&str>) {
        if let Some(harness) = restarting_for
            && let Some(waiting) = &mut self.waiting
            && waiting.asked.asker == Asker::FirstPrompt
            && !waiting.dispatched
        {
            waiting.first_prompt_harness = Some(harness.to_string());
            return;
        }
        self.end(Ending::refused(Reason::NoAgent));
    }

    pub(crate) fn pane_closed(&mut self) {
        self.end(Ending::refused(Reason::NoPane));
    }

    pub(crate) fn take_ended(&mut self) -> Vec<Ended> {
        std::mem::take(&mut self.ended)
    }

    fn end_serial(&mut self, serial: u64, ending: Ending) {
        if self.waiting.as_ref().is_some_and(|waiting| waiting.serial == serial) {
            self.end(ending);
        }
    }

    /// Ends the line as `nothing` says when none of it was typed. Once its text is in the
    /// prompt it may yet be taken, so every ending but `done` is `unknown`.
    fn end(&mut self, nothing: Ending) {
        if let Some(waiting) = self.waiting.take() {
            let ending = if waiting.dispatched && nothing != Ending::done() {
                Ending::unknown(Reason::Interrupted)
            } else {
                nothing
            };
            let Asked { use_id, asker, .. } = waiting.asked;
            self.ended.push(Ended { use_id, asker, ending });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use muster_verbs::Want;

    use super::*;
    use crate::clock;

    fn asked(expect: Expect, give_up_at: Moment) -> Asked {
        Asked {
            asker: Asker::Verb,
            text: "run the tests".to_string(),
            chore: false,
            use_id: UseId("u1".into()),
            expect,
            give_up_at,
        }
    }

    /// Types line `serial` as the typist does: only while it waits and is in time.
    fn type_now(ready: &mut Ready, serial: u64, now: Moment) -> bool {
        let wanted = ready.starting(serial, now).is_some();
        if wanted {
            ready.dispatched(serial);
        }
        wanted
    }

    fn later() -> Moment {
        clock::now() + Duration::from_mins(10)
    }

    fn ended(ready: &mut Ready) -> Vec<Ending> {
        ready.take_ended().into_iter().map(|ended| ended.ending).collect()
    }

    fn pane(session: &str, generation: u64) -> PaneFacts {
        PaneFacts {
            session: Some(session.into()),
            context_generation: Some(generation),
            ..PaneFacts::default()
        }
    }

    fn in_session(session: &str, generation: u64) -> Expect {
        Expect {
            session: Some(Want::Is(session.into())),
            context_generation: Some(Want::Is(generation)),
            ..Expect::default()
        }
    }

    #[test]
    fn one_line_at_a_time_ends_done_once_taken_by_its_serial() {
        let mut ready = Ready::default();
        assert!(ready.ask(asked(Expect::default(), later())));
        assert!(!ready.ask(asked(Expect::default(), later())), "a second line waits on none");
        let serial = ready.step().unwrap().serial;
        ready.taken(serial + 1);
        assert!(ready.holds(), "another line's serial");
        ready.taken(serial);
        assert_eq!(ended(&mut ready), [Ending::done()]);
        assert!(!ready.holds());
    }

    #[test]
    fn a_line_whose_pane_moved_on_is_refused_with_the_guard_that_failed() {
        let mut ready = Ready::default();
        ready.ask(asked(in_session("s1", 3), later()));
        ready.recheck(&pane("s1", 3));
        assert!(ready.holds());
        ready.recheck(&pane("s1", 4));
        assert_eq!(ended(&mut ready), [Ending::guard(GuardWord::ContextGeneration)]);
        ready.ask(asked(in_session("s1", 3), later()));
        ready.recheck(&pane("s2", 3));
        assert_eq!(ended(&mut ready), [Ending::guard(GuardWord::Session)]);
    }

    #[test]
    fn a_line_is_given_up_when_its_time_is_out_unless_it_is_being_typed() {
        let mut ready = Ready::default();
        let now = clock::now();
        ready.ask(asked(Expect::default(), now));
        ready.expire(now, true);
        assert!(ready.holds());
        ready.expire(now, false);
        assert_eq!(ended(&mut ready), [Ending::gave_up(Reason::NotReady)]);
    }

    #[test]
    fn a_line_is_typed_only_while_it_waits_and_once_typed_is_left_to_the_typist() {
        let mut ready = Ready::default();
        let now = clock::now();
        ready.ask(asked(Expect::default(), now));
        let serial = ready.step().unwrap().serial;
        assert!(!type_now(&mut ready, serial, now), "its time ran out since the typist looked");

        ready.expire(now, false);
        ready.take_ended();
        ready.ask(asked(in_session("s1", 3), later()));
        let serial = ready.step().unwrap().serial;
        assert!(!type_now(&mut ready, serial + 1, now), "another line's serial");
        assert!(type_now(&mut ready, serial, now));
        ready.recheck(&pane("s1", 4));
        ready.expire(later() + Duration::from_secs(1), false);
        assert!(!ready.cancel(&UseId("u1".into())));
        assert!(ready.holds(), "typed, it ends only as the typist sees it");
        ready.taken(serial);
        assert_eq!(ended(&mut ready), [Ending::done()]);
    }

    #[test]
    fn a_line_typed_and_not_taken_is_unknown() {
        let mut ready = Ready::default();
        ready.ask(asked(in_session("s1", 3), later()));
        let serial = ready.step().unwrap().serial;
        assert!(type_now(&mut ready, serial, clock::now()));
        assert!(ready.may_press(serial, &pane("s1", 3), true));
        assert!(
            !ready.may_press(serial, &pane("s2", 3), true),
            "its pane moved before a second Return"
        );
        assert_eq!(ended(&mut ready), [Ending::unknown(Reason::Interrupted)]);

        ready.ask(asked(Expect::default(), later()));
        let serial = ready.step().unwrap().serial;
        assert!(type_now(&mut ready, serial, clock::now()));
        ready.given_up(serial);
        assert_eq!(ended(&mut ready), [Ending::unknown(Reason::Interrupted)]);
    }

    #[test]
    fn a_line_ending_says_who_asked_for_it() {
        let mut ready = Ready::default();
        let now = clock::now();
        ready.ask(Asked { asker: Asker::FirstPrompt, ..asked(Expect::default(), now) });
        ready.expire(now, false);
        let ended = ready.take_ended();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].asker, Asker::FirstPrompt);
        assert!(ended[0].asker.answered_when_held());
        assert!(!Asker::Verb.answered_when_held(), "a verb's caller hears its ending itself");
    }

    #[test]
    fn a_person_prompt_is_refused_blank_or_too_long() {
        assert!(prompt_refusal("go ahead").is_none());
        assert!(prompt_refusal(" \n\t").is_some_and(|why| why.contains("empty")));
        let long = "a".repeat(LONGEST_PROMPT_BYTES + 1);
        assert!(prompt_refusal(&long).is_some_and(|why| why.contains("longest")));
    }

    #[test]
    fn only_its_own_use_cancels_it() {
        let mut ready = Ready::default();
        ready.ask(asked(Expect::default(), later()));
        assert!(!ready.cancel(&UseId("other".into())));
        assert!(ready.cancel(&UseId("u1".into())));
        assert_eq!(ended(&mut ready), [Ending::cancelled()]);
    }
}
