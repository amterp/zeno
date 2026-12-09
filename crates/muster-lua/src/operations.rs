//! What the runtime remembers of each operation a plugin has called a verb under, and what a
//! repeated call takes: nothing, a wait, or the next try (`docs/contracts.md`, sections 4.4 and
//! 5.4).
//!
//! The daemon that was asked keeps each operation's binding, written ahead of every send. This is
//! the runtime's own memory beside it: enough to answer a repeat without asking the daemon, to
//! pace the tries of an operation that keeps ending without acting, and to hand `data` back. It
//! is saved with the plugin's store. A call the runtime does not remember goes to the daemon,
//! whose binding answers it without sending anything, so the two cannot disagree for long.
//!
//! Nothing here reads a clock or does IO: every function is given the time.

use std::collections::BTreeMap;

use muster_verbs::asked::Work;
use muster_verbs::{Ending, Outcome, Reason};
use serde::{Deserialize, Serialize};

use crate::host::{Bound, Called, Json, JsonMap};

/// How many operations a plugin remembers for one pane, and in all. Past either the oldest goes.
pub const PER_PANE: usize = 64;
pub const PER_PLUGIN: usize = 2048;
pub const HELD_ENDINGS: usize = 256;
/// The most `data` one call may pass, as JSON.
pub const DATA_BYTES: usize = 4 * 1024;
/// How long an ending is remembered whatever became of its pane.
pub const KEPT_AFTER_ENDING_MS: u64 = 24 * 60 * 60 * 1000;

const FIRST_RETRY_MS: u64 = 5_000;
const LONGEST_RETRY_MS: u64 = 5 * 60 * 1000;
/// The window of the limit a `rate_limited` refusal is about.
const RATE_WINDOW_MS: u64 = 60_000;

/// When a call may submit the next try after one that did nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    /// Five seconds, doubling with each ending in a row up to five minutes.
    #[default]
    Backoff,
    AfterMs(u64),
    AtMs(u64),
    Never,
}

/// The run of a watch that called a verb, which is run again when the try ends.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WatchRun {
    pub watch: usize,
    pub pane: Option<String>,
}

/// One operation as the plugin sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    pub work: Work,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// The number of the last try the daemon began under the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<u64>,
    /// How the last call stands: none while a try is in flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<Ending>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    /// Tries in a row that ended without `done` for a reason other than a guard.
    #[serde(default)]
    pub attempt: u32,
    /// Endings in a row without `done`, a refusal at the call among them, which the backoff
    /// doubles with.
    #[serde(default)]
    ended_in_a_row: u32,
    #[serde(default)]
    retry: Retry,
    /// When a repeat will next be submitted. None while in flight, and after an ending that no
    /// repeat follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Json::is_null")]
    pub data: Json,
    /// The call gave no name, so no later call repeats it and nothing is kept once it ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unnamed: bool,
    /// Raised each time the operation is submitted or ends: the lowest is the oldest.
    #[serde(default)]
    order: u64,
    #[serde(skip)]
    pub watch: Option<WatchRun>,
}

impl Operation {
    pub fn in_flight(&self) -> bool {
        self.ending.is_none()
    }

    /// This operation, whose last try went unanswered, with the ending the daemon's record has for
    /// that try.
    pub(crate) fn with_recorded(mut self, ending: Ending) -> Operation {
        if ending.outcome == Outcome::Done {
            self.attempt = 0;
        }
        if ending.is_last() {
            self.retry_at_ms = None;
        }
        self.ending = Some(ending);
        self
    }

    /// An operation known only from the daemon's binding, for a read by name.
    pub fn from_bound(bound: Bound) -> Operation {
        let pane = bound.pane;
        Operation {
            work: bound.work,
            pane,
            submission: Some(bound.submission),
            ending: bound.recorded.or(bound.ending).map(Ending::again),
            ended_at_ms: bound.ended_at_ms,
            attempt: 0,
            ended_in_a_row: 0,
            retry: Retry::Backoff,
            retry_at_ms: None,
            data: Json::Null,
            unnamed: false,
            order: 0,
            watch: None,
        }
    }

    /// Takes an ending: of a try, or of a call that was refused before any try began, which
    /// says nothing about the tries before it and so counts toward no `attempt`.
    fn end(&mut self, ending: Ending, now_ms: u64, of_a_try: bool) {
        if ending.outcome == Outcome::Done {
            self.attempt = 0;
            self.ended_in_a_row = 0;
        } else {
            self.ended_in_a_row = self.ended_in_a_row.saturating_add(1);
            if of_a_try && ending.reason != Some(Reason::Guard) {
                self.attempt = self.attempt.saturating_add(1);
            }
        }
        self.retry_at_ms = self.retry_at_ms_after(&ending, now_ms);
        self.ending = Some(ending);
        self.ended_at_ms = Some(now_ms);
    }

    fn retry_at_ms_after(&self, ending: &Ending, ended_at_ms: u64) -> Option<u64> {
        if ending.is_last() {
            return None;
        }
        // Neither is about the work, so both allow a repeat whatever the call asked for.
        if ending.outcome == Outcome::Cancelled {
            return Some(ended_at_ms);
        }
        if ending.reason == Some(Reason::RateLimited) {
            return Some(ended_at_ms.saturating_add(RATE_WINDOW_MS));
        }
        let at_ms = match self.retry {
            Retry::Never if !ending.is_unanswered() => return None,
            Retry::AfterMs(after_ms) => ended_at_ms.saturating_add(after_ms),
            Retry::AtMs(at_ms) => at_ms.max(ended_at_ms),
            Retry::Backoff | Retry::Never => {
                let doublings = self.ended_in_a_row.saturating_sub(1).min(16);
                let wait_ms =
                    FIRST_RETRY_MS.saturating_mul(1_u64 << doublings).min(LONGEST_RETRY_MS);
                ended_at_ms.saturating_add(wait_ms)
            }
        };
        // A machine that could not be reached says nothing about the work, and a repeat at once
        // would only ask it again, as fast as the link answers.
        if ending.reason == Some(Reason::Unreachable) {
            return Some(at_ms.max(ended_at_ms.saturating_add(FIRST_RETRY_MS)));
        }
        Some(at_ms)
    }
}

/// What a call under a name takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Calling {
    /// The daemon is asked: the name is new, or its last try allows another and its time has come.
    Submit,
    /// Nothing is submitted and the operation comes back as it stands: in flight, ended in a way
    /// no repeat follows, or waiting for its `retry_at_ms`.
    Remembered,
    /// The name is bound to other work.
    Reused,
}

/// What a call was made with, beside its name.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub work: Work,
    pub pane: Option<String>,
    pub retry: Retry,
    pub data: Json,
    pub unnamed: bool,
    pub watch: Option<WatchRun>,
}

/// Every operation one plugin remembers, as its store file holds them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Operations {
    #[serde(default)]
    by_name: BTreeMap<String, Operation>,
    /// How many were dropped to stay within [`PER_PANE`] and [`PER_PLUGIN`].
    #[serde(default)]
    forgotten: u64,
    #[serde(default)]
    next_order: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    held_endings: Vec<HeldEnding>,
}

/// An `intent.ended` kept from a plugin that is turned off for the ending's pane, until it is
/// turned on there. It is in the store file so that a daemon's successor tells it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldEnding {
    pub pane: String,
    pub at_ms: u64,
    /// The event's fields.
    pub body: JsonMap,
}

impl Operations {
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty() && self.forgotten == 0 && self.held_endings.is_empty()
    }

    /// Keeps an ending for later. Past [`HELD_ENDINGS`] the oldest goes: a plugin has at most
    /// that many tries in flight, so more are held only for names it called again since.
    pub fn hold_ending(&mut self, ending: HeldEnding) {
        if self.held_endings.len() >= HELD_ENDINGS {
            self.held_endings.remove(0);
        }
        self.held_endings.push(ending);
    }

    pub fn holds_ending_for(&self, tell: impl Fn(&str) -> bool) -> bool {
        self.held_endings.iter().any(|ending| tell(&ending.pane))
    }

    /// Takes out the held endings about a pane `tell` accepts, oldest first.
    pub fn take_held_endings(&mut self, tell: impl Fn(&str) -> bool) -> Vec<HeldEnding> {
        let (told, held) =
            std::mem::take(&mut self.held_endings).into_iter().partition(|held| tell(&held.pane));
        self.held_endings = held;
        told
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn forgotten(&self) -> u64 {
        self.forgotten
    }

    pub fn get(&self, operation: &str) -> Option<&Operation> {
        self.by_name.get(operation)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Operation)> {
        self.by_name.iter().map(|(name, operation)| (name.as_str(), operation))
    }

    /// What a call under `operation` for `work` takes at `now_ms`.
    pub fn calling(&self, operation: &str, work: &Work, now_ms: u64) -> Calling {
        let Some(known) = self.by_name.get(operation) else { return Calling::Submit };
        if known.work != *work {
            return Calling::Reused;
        }
        match (&known.ending, known.retry_at_ms) {
            (Some(_), Some(retry_at_ms)) if now_ms >= retry_at_ms => Calling::Submit,
            _ => Calling::Remembered,
        }
    }

    /// A repeat that submitted nothing came from this run of a watch, which is the one to run
    /// when the try ends.
    pub fn repeated_by(&mut self, operation: &str, watch: Option<WatchRun>) {
        if let (Some(known), Some(watch)) = (self.by_name.get_mut(operation), watch) {
            known.watch = Some(watch);
        }
    }

    /// Takes the daemon's answer to a call that [`Operations::calling`] said to submit, and
    /// returns the operation as the call leaves it.
    pub fn called(
        &mut self,
        operation: &str,
        call: Call,
        answer: &Called,
        now_ms: u64,
    ) -> Operation {
        if !self.by_name.contains_key(operation) {
            self.make_room(call.pane.as_deref());
        }
        self.next_order += 1;
        let order = self.next_order;
        let known = self.by_name.entry(operation.to_string()).or_insert_with(|| Operation {
            work: call.work.clone(),
            pane: call.pane.clone(),
            submission: None,
            ending: None,
            ended_at_ms: None,
            attempt: 0,
            ended_in_a_row: 0,
            retry: call.retry,
            retry_at_ms: None,
            data: Json::Null,
            unnamed: call.unnamed,
            order,
            watch: None,
        });
        known.order = order;
        known.retry = call.retry;
        known.data = call.data;
        known.watch = call.watch;
        match (answer.submission, &answer.ending) {
            (Some(submission), None) => {
                known.submission = Some(submission);
                known.ending = None;
                known.ended_at_ms = None;
                known.retry_at_ms = None;
            }
            // The binding remembered an ending this memory had lost.
            (Some(submission), Some(ending)) => {
                known.submission = Some(submission);
                known.end(ending.clone(), now_ms, true);
            }
            (None, Some(refusal)) => known.end(refusal.clone(), now_ms, false),
            (None, None) => known.end(Ending::refused(Reason::Invalid), now_ms, false),
        }
        let left = known.clone();
        if left.unnamed && !left.in_flight() {
            self.by_name.remove(operation);
        }
        left
    }

    /// A try ended. Returns the operation as it ended, or none when nothing in flight has that
    /// submission: the name was forgotten, or dropped for room.
    pub fn ended(
        &mut self,
        operation: &str,
        submission: u64,
        ending: Ending,
        now_ms: u64,
    ) -> Option<Operation> {
        self.next_order += 1;
        let order = self.next_order;
        let known = self.by_name.get_mut(operation)?;
        if !known.in_flight() || known.submission != Some(submission) {
            return None;
        }
        known.order = order;
        known.end(ending, now_ms, true);
        let ended = known.clone();
        if ended.unnamed {
            self.by_name.remove(operation);
        }
        Some(ended)
    }

    /// Sets an operation this memory holds in flight against the daemon's binding, as a load
    /// does: the binding may have ended, begun another try, or gone. Returns whether anything
    /// changed.
    pub fn reconcile(&mut self, operation: &str, bound: Option<&Bound>, now_ms: u64) -> bool {
        let Some(known) = self.by_name.get_mut(operation).filter(|known| known.in_flight()) else {
            return false;
        };
        let kept = match bound.filter(|bound| bound.work == known.work) {
            None => false,
            Some(Bound { submission, ending: None, .. }) => {
                let changed = known.submission != Some(*submission);
                known.submission = Some(*submission);
                return changed;
            }
            Some(Bound { submission, ending: Some(ending), ended_at_ms, .. }) => {
                known.submission = Some(*submission);
                known.end(ending.clone(), ended_at_ms.unwrap_or(now_ms), true);
                !known.unnamed
            }
        };
        if !kept {
            self.by_name.remove(operation);
        }
        true
    }

    pub fn forget(&mut self, operation: &str) -> Option<Operation> {
        self.by_name.remove(operation)
    }

    /// The names with a try in flight.
    pub fn in_flight(&self) -> Vec<String> {
        let flying = self.by_name.iter().filter(|(_, operation)| operation.in_flight());
        flying.map(|(name, _)| name.clone()).collect()
    }

    /// Drops each ending that is a day old and about no pane `knows_pane` still holds. Returns
    /// whether any went.
    pub fn sweep(&mut self, now_ms: u64, knows_pane: impl Fn(&str) -> bool) -> bool {
        let before = self.by_name.len();
        self.by_name.retain(|_, operation| {
            let Some(ended_at_ms) = operation.ended_at_ms.filter(|_| !operation.in_flight()) else {
                return true;
            };
            now_ms < ended_at_ms.saturating_add(KEPT_AFTER_ENDING_MS)
                || operation.pane.as_deref().is_some_and(&knows_pane)
        });
        let held_before = self.held_endings.len();
        self.held_endings.retain(|ending| knows_pane(&ending.pane));
        self.by_name.len() != before || self.held_endings.len() != held_before
    }

    fn make_room(&mut self, pane: Option<&str>) {
        if let Some(pane) = pane {
            let about = |operation: &Operation| operation.pane.as_deref() == Some(pane);
            while self.by_name.values().filter(|operation| about(operation)).count() >= PER_PANE {
                self.drop_oldest(about);
            }
        }
        while self.by_name.len() >= PER_PLUGIN {
            self.drop_oldest(|_| true);
        }
    }

    /// Drops the oldest among `among`: one that has ended if any has, since an ending costs a
    /// repeat nothing to lose while the daemon's binding still answers it.
    fn drop_oldest(&mut self, among: impl Fn(&Operation) -> bool) {
        let oldest = self
            .by_name
            .iter()
            .filter(|(_, operation)| among(operation))
            .min_by_key(|(_, operation)| (operation.in_flight(), operation.order))
            .map(|(name, _)| name.clone());
        if let Some(oldest) = oldest {
            self.by_name.remove(&oldest);
            self.forgotten += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use muster_verbs::{GuardWord, Step, Verb};

    use super::*;

    fn work(pane: &str) -> Work {
        Work { verb: Verb::Compact, target: pane.to_string() }
    }

    fn call(pane: &str, retry: Retry) -> Call {
        Call {
            work: work(pane),
            pane: Some(pane.to_string()),
            retry,
            data: Json::Null,
            unnamed: false,
            watch: None,
        }
    }

    fn began(submission: u64) -> Called {
        Called { submission: Some(submission), ending: None }
    }

    /// Calls under `name`, has the daemon begin `submission`, and ends it at `ended_at_ms`.
    fn tried(
        operations: &mut Operations,
        name: &str,
        retry: Retry,
        submission: u64,
        ending: Ending,
        ended_at_ms: u64,
    ) -> Operation {
        assert_eq!(operations.calling(name, &work("p1"), ended_at_ms), Calling::Submit);
        operations.called(name, call("p1", retry), &began(submission), ended_at_ms);
        operations.ended(name, submission, ending, ended_at_ms).expect("the try was in flight")
    }

    #[test]
    fn a_name_in_flight_is_not_submitted_again() {
        let mut operations = Operations::default();
        assert_eq!(operations.calling("a", &work("p1"), 0), Calling::Submit);
        let left = operations.called("a", call("p1", Retry::Backoff), &began(7), 0);
        assert!(left.in_flight());
        assert_eq!(left.submission, Some(7));
        assert_eq!(operations.calling("a", &work("p1"), 1_000_000), Calling::Remembered);
    }

    #[test]
    fn a_name_bound_to_other_work_is_reused() {
        let mut operations = Operations::default();
        operations.called("a", call("p1", Retry::Backoff), &began(1), 0);
        assert_eq!(operations.calling("a", &work("p2"), 0), Calling::Reused);
    }

    #[test]
    fn an_ending_no_repeat_follows_is_remembered_for_good() {
        for ending in [
            Ending::done(),
            Ending::unknown(Reason::Interrupted),
            Ending::gave_up(Reason::Restarted).at(Step::Then),
        ] {
            let mut operations = Operations::default();
            let ended = tried(&mut operations, "a", Retry::AfterMs(10), 1, ending.clone(), 100);
            assert_eq!(ended.retry_at_ms, None, "{ending:?}");
            assert_eq!(
                operations.calling("a", &work("p1"), u64::MAX),
                Calling::Remembered,
                "{ending:?}"
            );
        }
    }

    #[test]
    fn the_backoff_doubles_from_five_seconds_to_five_minutes() {
        let mut operations = Operations::default();
        let mut now_ms = 0;
        let mut waits = Vec::new();
        for submission in 1..=8 {
            let ended = tried(
                &mut operations,
                "a",
                Retry::Backoff,
                submission,
                Ending::refused(Reason::Busy),
                now_ms,
            );
            let retry_at_ms = ended.retry_at_ms.expect("a try that did nothing is tried again");
            waits.push(retry_at_ms - now_ms);
            assert_eq!(operations.calling("a", &work("p1"), retry_at_ms - 1), Calling::Remembered);
            now_ms = retry_at_ms;
        }
        assert_eq!(waits, [5_000, 10_000, 20_000, 40_000, 80_000, 160_000, 300_000, 300_000]);
    }

    #[test]
    fn a_length_the_call_gave_is_used_as_it_is() {
        let mut operations = Operations::default();
        for submission in 1..=3 {
            let now_ms = submission * 60_000;
            let ended = tried(
                &mut operations,
                "a",
                Retry::AfterMs(60_000),
                submission,
                Ending::gave_up(Reason::NotReady),
                now_ms,
            );
            assert_eq!(ended.retry_at_ms, Some(now_ms + 60_000));
        }
    }

    #[test]
    fn a_time_the_call_gave_is_the_earliest_the_next_try_goes() {
        let mut operations = Operations::default();
        let later = tried(&mut operations, "a", Retry::AtMs(900), 1, Ending::superseded(), 100);
        assert_eq!(later.retry_at_ms, Some(900));
        let passed = tried(&mut operations, "b", Retry::AtMs(50), 2, Ending::superseded(), 100);
        assert_eq!(passed.retry_at_ms, Some(100));
    }

    #[test]
    fn never_is_remembered_as_a_done_is() {
        let mut operations = Operations::default();
        let ended =
            tried(&mut operations, "a", Retry::Never, 1, Ending::refused(Reason::Pending), 100);
        assert_eq!(ended.retry_at_ms, None);
        assert_eq!(operations.calling("a", &work("p1"), u64::MAX), Calling::Remembered);
    }

    #[test]
    fn unanswered_tries_use_default_backoff_even_when_retry_is_off() {
        let mut operations = Operations::default();
        let first =
            tried(&mut operations, "a", Retry::Never, 1, Ending::unknown(Reason::NoAnswer), 100);
        assert_eq!(first.retry_at_ms, Some(5_100));
        assert_eq!(operations.calling("a", &work("p1"), 5_099), Calling::Remembered);
        let second =
            tried(&mut operations, "a", Retry::Never, 2, Ending::unknown(Reason::NoAnswer), 5_100);
        assert_eq!(second.retry_at_ms, Some(15_100));
        assert_eq!(operations.calling("a", &work("p1"), 15_099), Calling::Remembered);
        assert_eq!(operations.calling("a", &work("p1"), 15_100), Calling::Submit);
    }

    #[test]
    fn cancelled_and_rate_limited_allow_a_repeat_whatever_the_call_asked() {
        let mut operations = Operations::default();
        let cancelled = tried(&mut operations, "a", Retry::Never, 1, Ending::cancelled(), 100);
        assert_eq!(cancelled.retry_at_ms, Some(100));
        assert_eq!(operations.calling("a", &work("p1"), 100), Calling::Submit);

        let limited = operations.called(
            "b",
            call("p1", Retry::Never),
            &Called::refused(Reason::RateLimited),
            100,
        );
        assert_eq!(limited.retry_at_ms, Some(60_100));
        assert_eq!(operations.calling("b", &work("p1"), 60_099), Calling::Remembered);
        assert_eq!(operations.calling("b", &work("p1"), 60_100), Calling::Submit);
    }

    #[test]
    fn an_unreachable_machine_is_waited_for_five_seconds_however_soon_the_call_asked() {
        let unreachable = || Ending::gave_up(Reason::Unreachable);
        let mut operations = Operations::default();
        let first = tried(&mut operations, "a", Retry::AfterMs(0), 1, unreachable(), 100);
        assert_eq!(first.retry_at_ms, Some(5_100));
        assert_eq!(operations.calling("a", &work("p1"), 5_099), Calling::Remembered);
        let second = tried(&mut operations, "a", Retry::AfterMs(0), 2, unreachable(), 5_100);
        assert_eq!(second.retry_at_ms, Some(10_100), "a wait the call asked for is not doubled");

        let sooner = tried(&mut operations, "b", Retry::AtMs(200), 3, unreachable(), 100);
        assert_eq!(sooner.retry_at_ms, Some(5_100));
        let later = tried(&mut operations, "c", Retry::AtMs(90_000), 4, unreachable(), 100);
        assert_eq!(later.retry_at_ms, Some(90_000));
        let longer = tried(&mut operations, "d", Retry::AfterMs(60_000), 5, unreachable(), 100);
        assert_eq!(longer.retry_at_ms, Some(60_100));
        let never = tried(&mut operations, "e", Retry::Never, 6, unreachable(), 100);
        assert_eq!(never.retry_at_ms, None);
        let mut backing_off = Operations::default();
        tried(&mut backing_off, "g", Retry::Backoff, 7, unreachable(), 0);
        let doubled = tried(&mut backing_off, "g", Retry::Backoff, 8, unreachable(), 5_000);
        assert_eq!(doubled.retry_at_ms, Some(15_000), "the default still doubles");

        let refused_at_the_call = operations.called(
            "f",
            call("p1", Retry::AfterMs(0)),
            &Called { submission: None, ending: Some(unreachable()) },
            100,
        );
        assert_eq!(refused_at_the_call.retry_at_ms, Some(5_100));
    }

    #[test]
    fn other_endings_that_did_nothing_take_a_wait_of_nothing_as_asked() {
        for ending in [Ending::refused(Reason::NoPane), Ending::refused(Reason::Busy)] {
            let mut operations = Operations::default();
            let ended = tried(&mut operations, "a", Retry::AfterMs(0), 1, ending.clone(), 100);
            assert_eq!(ended.retry_at_ms, Some(100), "{ending:?}");
            assert_eq!(operations.calling("a", &work("p1"), 100), Calling::Submit, "{ending:?}");
        }
    }

    #[test]
    fn a_refusal_at_the_call_is_paced_and_counts_toward_no_attempt() {
        let mut operations = Operations::default();
        let refused = operations.called(
            "a",
            call("p1", Retry::Backoff),
            &Called::refused(Reason::QueueFull),
            100,
        );
        assert_eq!(refused.attempt, 0);
        assert_eq!(refused.submission, None);
        assert_eq!(refused.retry_at_ms, Some(5_100));
        assert_eq!(operations.calling("a", &work("p1"), 5_099), Calling::Remembered);
        assert_eq!(operations.calling("a", &work("p1"), 5_100), Calling::Submit);
    }

    #[test]
    fn attempt_counts_failed_tries_in_a_row_and_no_guard() {
        let mut operations = Operations::default();
        let first =
            tried(&mut operations, "a", Retry::AfterMs(0), 1, Ending::refused(Reason::Busy), 0);
        assert_eq!(first.attempt, 1);
        let guarded =
            tried(&mut operations, "a", Retry::AfterMs(0), 2, Ending::guard(GuardWord::Pending), 0);
        assert_eq!(guarded.attempt, 1);
        let second =
            tried(&mut operations, "a", Retry::AfterMs(0), 3, Ending::unknown(Reason::NoAnswer), 0);
        assert_eq!(second.attempt, 2);
        let done = tried(&mut operations, "a", Retry::AfterMs(0), 4, Ending::done(), 0);
        assert_eq!(done.attempt, 0);
    }

    #[test]
    fn an_ending_for_another_submission_is_not_this_tries() {
        let mut operations = Operations::default();
        operations.called("a", call("p1", Retry::Backoff), &began(2), 0);
        assert_eq!(operations.ended("a", 1, Ending::done(), 0), None);
        assert!(operations.get("a").is_some_and(Operation::in_flight));
    }

    #[test]
    fn an_unnamed_call_is_kept_only_while_it_is_in_flight() {
        let mut operations = Operations::default();
        let unnamed = Call { unnamed: true, ..call("p1", Retry::Backoff) };
        operations.called("#1", unnamed.clone(), &began(1), 0);
        assert_eq!(operations.len(), 1);
        assert!(operations.ended("#1", 1, Ending::refused(Reason::Busy), 0).is_some());
        assert_eq!(operations.len(), 0);
        operations.called("#2", unnamed, &Called::refused(Reason::QueueFull), 0);
        assert_eq!(operations.len(), 0);
    }

    #[test]
    fn a_load_takes_the_bindings_word_for_what_was_in_flight() {
        let bound = |submission, ending: Option<Ending>| Bound {
            recorded: None,
            work: work("p1"),
            pane: Some("p1".to_string()),
            submission,
            ended_at_ms: ending.as_ref().map(|_| 50),
            ending,
        };
        let mut operations = Operations::default();
        for name in ["gone", "ended", "flying"] {
            operations.called(name, call("p1", Retry::Backoff), &began(1), 0);
        }
        assert!(operations.reconcile("gone", None, 100));
        assert!(operations.reconcile("ended", Some(&bound(1, Some(Ending::done()))), 100));
        assert!(!operations.reconcile("flying", Some(&bound(1, None)), 100));
        assert_eq!(operations.get("gone"), None);
        let ended = operations.get("ended").expect("an ending is remembered");
        assert_eq!((ended.ending.clone(), ended.ended_at_ms), (Some(Ending::done()), Some(50)));
        assert!(operations.get("flying").is_some_and(Operation::in_flight));
    }

    #[test]
    fn the_oldest_ended_goes_first_past_a_panes_limit() {
        let mut operations = Operations::default();
        operations.called("flying", call("p1", Retry::Backoff), &began(1), 0);
        for index in 0..PER_PANE - 1 {
            let name = format!("ended-{index:02}");
            let submission = 10 + index as u64;
            operations.called(&name, call("p1", Retry::Backoff), &began(submission), 0);
            operations.ended(&name, submission, Ending::done(), 0);
        }
        assert_eq!((operations.len(), operations.forgotten()), (PER_PANE, 0));
        operations.called("one-more", call("p1", Retry::Backoff), &began(999), 0);
        assert_eq!((operations.len(), operations.forgotten()), (PER_PANE, 1));
        assert_eq!(operations.get("ended-00"), None);
        assert!(operations.get("flying").is_some());
        // Another pane's operations are counted apart.
        let elsewhere = Call { work: work("p2"), ..call("p2", Retry::Backoff) };
        operations.called("elsewhere", elsewhere, &began(1_000), 0);
        assert_eq!((operations.len(), operations.forgotten()), (PER_PANE + 1, 1));
    }

    #[test]
    fn the_oldest_goes_past_the_plugins_limit() {
        let mut operations = Operations::default();
        for index in 0..=PER_PLUGIN {
            let pane = format!("p{index}");
            let name = format!("op-{index}");
            let submitted = Call { work: work(&pane), ..call(&pane, Retry::Backoff) };
            operations.called(&name, submitted, &began(index as u64), 0);
        }
        assert_eq!((operations.len(), operations.forgotten()), (PER_PLUGIN, 1));
        assert_eq!(operations.get("op-0"), None);
    }

    #[test]
    fn an_ending_is_kept_a_day_and_for_as_long_as_its_pane_is_known() {
        let mut operations = Operations::default();
        tried(&mut operations, "a", Retry::Backoff, 1, Ending::done(), 0);
        operations.called("flying", call("p1", Retry::Backoff), &began(2), 0);
        assert!(!operations.sweep(KEPT_AFTER_ENDING_MS - 1, |_| false));
        assert!(!operations.sweep(KEPT_AFTER_ENDING_MS, |_| true));
        assert!(operations.sweep(KEPT_AFTER_ENDING_MS, |_| false));
        assert_eq!(operations.get("a"), None);
        assert!(operations.get("flying").is_some());
    }

    #[test]
    fn the_file_keeps_everything_but_the_watch() {
        let mut operations = Operations::default();
        let with_data = Call {
            data: serde_json::json!({ "said": 3 }),
            watch: Some(WatchRun { watch: 0, pane: None }),
            ..call("p1", Retry::AfterMs(7))
        };
        operations.called("a", with_data, &began(1), 0);
        let mut read: Operations =
            serde_json::from_slice(&serde_json::to_vec(&operations).expect("operations encode"))
                .expect("operations decode");
        assert_eq!(read.get("a").and_then(|known| known.watch.clone()), None);
        read.repeated_by("a", Some(WatchRun { watch: 0, pane: None }));
        assert_eq!(read, operations);
    }
}
