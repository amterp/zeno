//! A line a plugin asked to have typed at an agent's idle, empty prompt (`TypeWhenReady`,
//! `docs/contracts.md`, sections 4 and 5.4): one per pane at a time, typed after any rename or
//! compaction the pane has waiting, and ended once whatever way it ends.
//!
//! Kept in memory only, as a compaction's queue is: neither crosses a restart or a handoff.

use std::time::Instant;

use crate::compaction::{self, Guards, Outcome};

/// The line, as the typist types it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) serial: u64,
    pub(crate) text: String,
    /// Typed as a chore of Muster's rather than as a ring for somebody's work.
    pub(crate) chore: bool,
}

/// A line asked for, and who asked.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    pub(crate) text: String,
    pub(crate) chore: bool,
    pub(crate) plugin: String,
    pub(crate) operation: String,
    pub(crate) submission: u64,
    pub(crate) guards: Guards,
    /// When it is given up if it has not been typed by then.
    pub(crate) give_up_at: Instant,
}

#[derive(Debug, Clone)]
struct Waiting {
    asked: Asked,
    serial: u64,
    /// The typist has typed it: past taking back, and given up only by the typist itself.
    dispatched: bool,
}

/// How a line ended: the submission it was, and its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) submission: u64,
    pub(crate) outcome: Outcome,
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

    /// Queues `asked`, unless the pane holds a line already.
    pub(crate) fn ask(&mut self, asked: Asked) -> bool {
        if self.waiting.is_some() {
            return false;
        }
        self.waiting = Some(Waiting { asked, serial: compaction::serial(), dispatched: false });
        true
    }

    pub(crate) fn step(&self) -> Option<Step> {
        self.waiting.as_ref().map(|waiting| Step {
            serial: waiting.serial,
            text: waiting.asked.text.clone(),
            chore: waiting.asked.chore,
        })
    }

    /// Whether the line numbered `serial` still waits and is in time, and so may be typed.
    pub(crate) fn wants(&self, serial: u64, now: Instant) -> bool {
        self.waiting
            .as_ref()
            .is_some_and(|waiting| waiting.serial == serial && now < waiting.asked.give_up_at)
    }

    /// The line numbered `serial` was typed: past taking back, it ends as the typist sees it.
    pub(crate) fn dispatched(&mut self, serial: u64) {
        if let Some(waiting) = self.waiting.as_mut().filter(|waiting| waiting.serial == serial) {
            waiting.dispatched = true;
        }
    }

    /// Takes back the line `plugin` queued under `operation`, unless it is typed already; true
    /// when there was one.
    pub(crate) fn cancel(&mut self, plugin: &str, operation: &str) -> bool {
        let theirs = self.waiting.as_ref().is_some_and(|waiting| {
            !waiting.dispatched
                && waiting.asked.plugin == plugin
                && waiting.asked.operation == operation
        });
        if theirs {
            self.end(Outcome::Cancelled);
        }
        theirs
    }

    /// Ends the line if the pane no longer meets what it expected.
    pub(crate) fn recheck(&mut self, session: Option<&str>, context: u64) {
        let broken = self
            .waiting
            .as_ref()
            .filter(|waiting| !waiting.dispatched)
            .and_then(|waiting| waiting.asked.guards.broken(session, context));
        if let Some(why) = broken {
            self.end(Outcome::Refused(why));
        }
    }

    /// Gives the line up once its time is out, unless `typing` says the typist has it already.
    pub(crate) fn expire(&mut self, now: Instant, typing: bool) {
        let due = self
            .waiting
            .as_ref()
            .is_some_and(|waiting| !waiting.dispatched && now >= waiting.asked.give_up_at);
        if due && !typing {
            self.end(Outcome::GaveUp);
        }
    }

    /// When the line waiting is given up if it is not typed first.
    pub(crate) fn give_up_at(&self) -> Option<Instant> {
        self.waiting.as_ref().map(|waiting| waiting.asked.give_up_at)
    }

    pub(crate) fn taken(&mut self, serial: u64) {
        self.end_serial(serial, Outcome::Done);
    }

    pub(crate) fn given_up(&mut self, serial: u64) {
        self.end_serial(serial, Outcome::GaveUp);
    }

    pub(crate) fn agent_left(&mut self) {
        self.end(Outcome::Refused("no_agent"));
    }

    pub(crate) fn pane_closed(&mut self) {
        self.end(Outcome::Refused("no_pane"));
    }

    pub(crate) fn take_ended(&mut self) -> Vec<Ended> {
        std::mem::take(&mut self.ended)
    }

    fn end_serial(&mut self, serial: u64, outcome: Outcome) {
        if self.waiting.as_ref().is_some_and(|waiting| waiting.serial == serial) {
            self.end(outcome);
        }
    }

    fn end(&mut self, outcome: Outcome) {
        if let Some(waiting) = self.waiting.take() {
            self.ended.push(Ended { submission: waiting.asked.submission, outcome });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::compaction::ExpectSession;

    fn asked(guards: Guards, give_up_at: Instant) -> Asked {
        Asked {
            text: "run the tests".to_string(),
            chore: false,
            plugin: "helpers".to_string(),
            operation: "nudge".to_string(),
            submission: 7,
            guards,
            give_up_at,
        }
    }

    /// Types line `serial` as the typist does: only while it waits and is in time.
    fn type_now(ready: &mut Ready, serial: u64, now: Instant) -> bool {
        let wanted = ready.wants(serial, now);
        if wanted {
            ready.dispatched(serial);
        }
        wanted
    }

    fn later() -> Instant {
        Instant::now() + Duration::from_mins(10)
    }

    fn ended(ready: &mut Ready) -> Vec<Outcome> {
        ready.take_ended().into_iter().map(|ended| ended.outcome).collect()
    }

    #[test]
    fn one_line_at_a_time_ends_done_once_taken_by_its_serial() {
        let mut ready = Ready::default();
        assert!(ready.ask(asked(Guards::default(), later())));
        assert!(!ready.ask(asked(Guards::default(), later())), "a second line waits on none");
        let serial = ready.step().unwrap().serial;
        ready.taken(serial + 1);
        assert!(ready.holds(), "another line's serial");
        ready.taken(serial);
        assert_eq!(ended(&mut ready), [Outcome::Done]);
        assert!(!ready.holds());
    }

    #[test]
    fn a_line_whose_pane_moved_on_is_refused_with_the_guard_it_broke() {
        let guards = Guards {
            session: Some(ExpectSession::Is("s1".to_string())),
            context: Some(3),
            unless_pending: false,
        };
        let mut ready = Ready::default();
        ready.ask(asked(guards.clone(), later()));
        ready.recheck(Some("s1"), 3);
        assert!(ready.holds());
        ready.recheck(Some("s1"), 4);
        assert_eq!(ended(&mut ready), [Outcome::Refused("context_changed")]);
        ready.ask(asked(guards, later()));
        ready.recheck(Some("s2"), 3);
        assert_eq!(ended(&mut ready), [Outcome::Refused("session_changed")]);
    }

    #[test]
    fn a_line_is_given_up_when_its_time_is_out_unless_it_is_being_typed() {
        let mut ready = Ready::default();
        let now = Instant::now();
        ready.ask(asked(Guards::default(), now));
        ready.expire(now, true);
        assert!(ready.holds());
        ready.expire(now, false);
        assert_eq!(ended(&mut ready), [Outcome::GaveUp]);
    }

    #[test]
    fn a_line_is_typed_only_while_it_waits_and_once_typed_is_left_to_the_typist() {
        let mut ready = Ready::default();
        let now = Instant::now();
        ready.ask(asked(Guards::default(), now));
        let serial = ready.step().unwrap().serial;
        assert!(!type_now(&mut ready, serial, now), "its time ran out since the typist looked");

        ready.expire(now, false);
        ready.take_ended();
        let guards = Guards { context: Some(3), ..Guards::default() };
        ready.ask(asked(guards, later()));
        let serial = ready.step().unwrap().serial;
        assert!(!type_now(&mut ready, serial + 1, now), "another line's serial");
        assert!(type_now(&mut ready, serial, now));
        ready.recheck(None, 4);
        ready.expire(later() + Duration::from_secs(1), false);
        assert!(!ready.cancel("helpers", "nudge"));
        assert!(ready.holds(), "typed, it ends only as the typist sees it");
        ready.taken(serial);
        assert_eq!(ended(&mut ready), [Outcome::Done]);
    }

    #[test]
    fn only_its_own_plugin_and_operation_cancel_it() {
        let mut ready = Ready::default();
        ready.ask(asked(Guards::default(), later()));
        assert!(!ready.cancel("other", "nudge"));
        assert!(!ready.cancel("helpers", "other"));
        assert!(ready.cancel("helpers", "nudge"));
        assert_eq!(ended(&mut ready), [Outcome::Cancelled]);
    }
}
