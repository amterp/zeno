//! A case for each row of the two tables of `docs/contracts.md`, section 4.4: what the daemon
//! that acts does with a try, and with a cancel.

use muster_verbs::acting::{
    Arrival, Cancelled, KEPT_PAST_DEADLINE_MS, LATE_AFTER_MS, Records, Standing, Tried,
};
use muster_verbs::{Ending, GuardWord, Reason, Rules, Step, UseId};

const NOW_MS: u64 = 1_000_000;
const DEADLINE_AT_MS: u64 = NOW_MS + 600_000;

fn use_id() -> UseId {
    UseId("u1".into())
}

fn numbered(try_number: u32) -> Arrival {
    Arrival { use_id: use_id(), try_number, deadline_at_ms: DEADLINE_AT_MS, asker: "a".into() }
}

/// Records with one use, taken up under `try_number` and brought to `standing`.
fn standing_at(try_number: u32, standing: &Standing) -> Records {
    let mut records = Records::new(Rules::DESIGN);
    assert_eq!(records.on_try(&numbered(try_number), NOW_MS), Tried::TakeUp);
    let id = use_id();
    let reached = match standing {
        Standing::Queued => true,
        Standing::Line => records.started(&id),
        Standing::Then => records.started(&id) && records.line_taken(&id),
        Standing::ThenBegun => {
            records.started(&id) && records.line_taken(&id) && records.then_begun(&id)
        }
        Standing::Ended(ending) => {
            let begun = ending.did_nothing() || records.started(&id);
            let followed = ending.step == Step::Line || records.line_taken(&id);
            begun && followed && records.ended(&id, ending.clone()).is_some()
        }
    };
    assert!(reached, "the use reaches {standing:?}");
    assert_eq!(records.get(&id).map(|record| &record.standing), Some(standing));
    records
}

fn ended(ending: Ending) -> Standing {
    Standing::Ended(ending)
}

fn every_standing() -> Vec<Standing> {
    vec![
        Standing::Queued,
        Standing::Line,
        Standing::Then,
        Standing::ThenBegun,
        ended(Ending::done()),
        ended(Ending::guard(GuardWord::Session)),
        ended(Ending::unknown(Reason::Interrupted)),
        ended(Ending::cancelled().at(Step::Then)),
    ]
}

fn nothing_endings() -> Vec<Ending> {
    vec![
        Ending::guard(GuardWord::ContextGeneration),
        Ending::gave_up(Reason::NotReady),
        Ending::cancelled(),
        Ending::superseded(),
    ]
}

fn last_endings() -> Vec<Ending> {
    vec![
        Ending::done(),
        Ending::unknown(Reason::Interrupted),
        Ending::guard(GuardWord::ContextGeneration).at(Step::Then),
        Ending::unknown(Reason::Interrupted).at(Step::Then),
    ]
}

// ---- a try ----------------------------------------------------------------------------------

#[test]
fn a_try_numbered_below_the_record_does_nothing() {
    for standing in every_standing() {
        let mut records = standing_at(2, &standing);
        let before = records.get(&use_id()).cloned();
        assert_eq!(records.on_try(&numbered(1), NOW_MS), Tried::Nothing);
        assert_eq!(records.get(&use_id()).cloned(), before);
    }
}

#[test]
fn a_try_with_the_record_s_number_is_answered_from_the_record() {
    for standing in every_standing() {
        let mut records = standing_at(2, &standing);
        let answer = records.on_try(&numbered(2), NOW_MS);
        match &standing {
            // The same try's own ending, so a `done` is not marked `already`.
            Standing::Ended(ending) => assert_eq!(answer, Tried::Answer(ending.clone())),
            _ => assert_eq!(answer, Tried::Underway),
        }
        assert_eq!(records.get(&use_id()).map(|record| &record.standing), Some(&standing));
    }
}

#[test]
fn a_first_try_is_taken_up_and_stands_queued_under_its_number() {
    let mut records = Records::new(Rules::DESIGN);
    assert_eq!(records.on_try(&numbered(1), NOW_MS), Tried::TakeUp);
    let record = records.get(&use_id()).expect("a record");
    assert_eq!((record.try_number, &record.standing), (1, &Standing::Queued));
    assert_eq!(record.latest_deadline_at_ms, DEADLINE_AT_MS);
}

#[test]
fn a_higher_try_is_taken_up_when_the_last_one_did_nothing() {
    for ending in nothing_endings() {
        let mut records = standing_at(1, &ended(ending));
        assert_eq!(records.on_try(&numbered(2), NOW_MS), Tried::TakeUp);
        let record = records.get(&use_id()).expect("a record");
        assert_eq!((record.try_number, &record.standing), (2, &Standing::Queued));
    }
}

#[test]
fn a_try_that_would_start_work_twelve_hours_after_its_deadline_ends_late() {
    let late = Ending::gave_up(Reason::Late);
    let mut records = Records::new(Rules::DESIGN);
    let in_time = DEADLINE_AT_MS + LATE_AFTER_MS;
    assert_eq!(records.on_try(&numbered(1), in_time), Tried::TakeUp);

    let mut records = Records::new(Rules::DESIGN);
    assert_eq!(records.on_try(&numbered(1), in_time + 1), Tried::Answer(late.clone()));
    // The ending is kept with its number, and does not stand in the way of the next try.
    assert_eq!(records.on_try(&numbered(1), in_time + 1), Tried::Answer(late));
    let next = Arrival { deadline_at_ms: in_time + 600_000, ..numbered(2) };
    assert_eq!(records.on_try(&next, in_time + 1), Tried::TakeUp);
}

#[test]
fn late_never_changes_an_answer_from_the_record() {
    let long_after = DEADLINE_AT_MS + LATE_AFTER_MS + 1;
    let mut records = standing_at(1, &ended(Ending::done()));
    assert_eq!(records.on_try(&numbered(1), long_after), Tried::Answer(Ending::done()));
    assert_eq!(records.on_try(&numbered(2), long_after), Tried::Answer(Ending::done().again()));

    let mut records = standing_at(1, &Standing::Queued);
    assert_eq!(records.on_try(&numbered(2), long_after), Tried::Underway);
}

#[test]
fn a_higher_try_for_work_that_is_queued_or_started_gives_the_record_its_number() {
    for standing in [Standing::Queued, Standing::Line, Standing::Then, Standing::ThenBegun] {
        let mut records = standing_at(1, &standing);
        assert_eq!(records.on_try(&numbered(2), NOW_MS), Tried::Underway);
        let record = records.get(&use_id()).expect("a record");
        assert_eq!((record.try_number, &record.standing), (2, &standing));

        // The work goes on, and its ending is told under the new number.
        let told = records.ended(&use_id(), Ending::gave_up(Reason::NotReady)).expect("an ending");
        assert_eq!(told.try_number, 2);
    }
}

#[test]
fn a_higher_try_after_the_use_acted_is_answered_that_ending_with_done_marked_already() {
    for ending in last_endings() {
        let mut records = standing_at(1, &ended(ending.clone()));
        assert_eq!(records.on_try(&numbered(2), NOW_MS), Tried::Answer(ending.clone().again()));
        let record = records.get(&use_id()).expect("a record");
        assert_eq!((record.try_number, &record.standing), (2, &ended(ending.again())));
    }
    assert!(Ending::done().again().already);
    assert!(!Ending::unknown(Reason::Interrupted).again().already);
}

// ---- a cancel -------------------------------------------------------------------------------

#[test]
fn a_second_copy_of_a_higher_try_is_answered_as_the_first_copy_was() {
    let mut records = standing_at(1, &ended(Ending::done()));
    let first = records.on_try(&numbered(2), NOW_MS);
    assert_eq!(first, Tried::Answer(Ending::done().again()));
    assert_eq!(records.on_try(&numbered(2), NOW_MS), first, "one answer for one try");
}

#[test]
fn a_second_copy_of_a_higher_cancel_is_answered_as_the_first_copy_was() {
    let mut records = standing_at(1, &ended(Ending::done()));
    let first = records.on_cancel(&numbered(2));
    assert_eq!(first, Cancelled::Answer(Ending::done().again()));
    assert_eq!(records.on_cancel(&numbered(2)), first, "one answer for one cancel");
    assert_eq!(records.on_try(&numbered(2), NOW_MS), Tried::Answer(Ending::done().again()));
}

#[test]
fn a_cancel_numbered_below_the_record_does_nothing() {
    for standing in every_standing() {
        let mut records = standing_at(2, &standing);
        let before = records.get(&use_id()).cloned();
        assert_eq!(records.on_cancel(&numbered(1)), Cancelled::Nothing);
        assert_eq!(records.get(&use_id()).cloned(), before);
    }
}

#[test]
fn a_cancel_for_a_try_that_did_nothing_is_answered_that_ending() {
    for ending in nothing_endings() {
        let mut records = standing_at(1, &ended(ending.clone()));
        assert_eq!(records.on_cancel(&numbered(1)), Cancelled::Answer(ending.clone()));
        assert_eq!(records.get(&use_id()).map(|r| &r.standing), Some(&ended(ending)));
    }
}

#[test]
fn a_cancel_drops_queued_work_and_the_record_becomes_cancelled_under_its_number() {
    for number in [1, 2] {
        let mut records = standing_at(1, &Standing::Queued);
        assert_eq!(records.on_cancel(&numbered(number)), Cancelled::Drop(Ending::cancelled()));
        let record = records.get(&use_id()).expect("a record");
        assert_eq!((record.try_number, &record.standing), (number, &ended(Ending::cancelled())));
        assert!(!records.started(&use_id()), "cancelled work starts nothing");
    }
}

#[test]
fn a_cancel_that_overtakes_its_try_leaves_cancelled_and_the_try_is_answered_cancelled() {
    let mut records = Records::new(Rules::DESIGN);
    assert_eq!(records.on_cancel(&numbered(1)), Cancelled::Answer(Ending::cancelled()));
    assert_eq!(records.on_try(&numbered(1), NOW_MS), Tried::Answer(Ending::cancelled()));

    // A higher cancel after an ending that did nothing is the same row.
    let mut records = standing_at(1, &ended(Ending::gave_up(Reason::NotReady)));
    assert_eq!(records.on_cancel(&numbered(2)), Cancelled::Answer(Ending::cancelled()));
    assert_eq!(records.on_try(&numbered(2), NOW_MS), Tried::Answer(Ending::cancelled()));
    // A cancel for an earlier try cannot withdraw a later one.
    assert_eq!(records.on_try(&numbered(3), NOW_MS), Tried::TakeUp);
    assert_eq!(records.on_cancel(&numbered(2)), Cancelled::Nothing);
}

#[test]
fn a_cancel_drops_a_prompt_that_waits_and_the_record_becomes_cancelled_at_step_then() {
    for number in [1, 2] {
        let mut records = standing_at(1, &Standing::Then);
        let ending = Ending::cancelled().at(Step::Then);
        assert_eq!(records.on_cancel(&numbered(number)), Cancelled::Drop(ending.clone()));
        assert!(!records.then_begun(&use_id()), "a cancelled prompt is not typed");
        // The first line took effect, so no later try acts.
        assert_eq!(records.on_try(&numbered(number + 1), NOW_MS), Tried::Answer(ending));
    }
}

#[test]
fn a_cancel_for_a_step_that_has_begun_changes_only_the_number_its_ending_is_told_under() {
    for standing in [Standing::Line, Standing::ThenBegun] {
        let mut records = standing_at(1, &standing);
        assert_eq!(records.on_cancel(&numbered(2)), Cancelled::Underway);
        let record = records.get(&use_id()).expect("a record");
        assert_eq!((record.try_number, &record.standing), (2, &standing));
        let told = records.ended(&use_id(), Ending::done()).expect("the real ending");
        assert_eq!((told.try_number, told.ending), (2, Ending::done()));
    }
}

#[test]
fn a_cancel_after_the_use_acted_is_answered_that_ending() {
    for ending in last_endings() {
        let mut records = standing_at(1, &ended(ending.clone()));
        assert_eq!(records.on_cancel(&numbered(1)), Cancelled::Answer(ending.clone()));
        assert_eq!(records.on_cancel(&numbered(2)), Cancelled::Answer(ending.clone().again()));
        let record = records.get(&use_id()).expect("a record");
        assert_eq!((record.try_number, &record.standing), (2, &ended(ending.again())));
    }
}

// ---- a restart, and how long a record lasts -------------------------------------------------

#[test]
fn a_restart_ends_queued_work_gave_up_and_a_step_that_had_begun_unknown() {
    let cases = [
        (Standing::Queued, Ending::gave_up(Reason::Restarted)),
        (Standing::Line, Ending::unknown(Reason::Interrupted)),
        (Standing::Then, Ending::gave_up(Reason::Restarted).at(Step::Then)),
        (Standing::ThenBegun, Ending::unknown(Reason::Interrupted).at(Step::Then)),
    ];
    for (standing, ending) in cases {
        let mut records = standing_at(3, &standing);
        let told = records.restarted();
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].try_number, &told[0].ending), (3, &ending));
        assert_eq!(told[0].asker, "a");
        assert_eq!(records.get(&use_id()).map(|r| &r.standing), Some(&ended(ending)));
        assert_eq!(records.restarted(), Vec::new(), "an ending is told once");
    }
}

#[test]
fn work_ends_once() {
    let mut records = standing_at(1, &Standing::Line);
    assert!(records.ended(&use_id(), Ending::done()).is_some());
    assert_eq!(records.ended(&use_id(), Ending::unknown(Reason::Interrupted)), None);
    assert_eq!(records.get(&use_id()).map(|r| &r.standing), Some(&ended(Ending::done())));
}

#[test]
fn a_record_is_kept_two_days_past_the_latest_deadline_seen_in_a_try_or_a_cancel() {
    let mut records = standing_at(1, &ended(Ending::done()));
    let later = DEADLINE_AT_MS + 3_600_000;
    let cancel = Arrival { deadline_at_ms: later, ..numbered(2) };
    assert_eq!(records.on_cancel(&cancel), Cancelled::Answer(Ending::done().again()));

    assert_eq!(records.expire(later + KEPT_PAST_DEADLINE_MS - 1), Vec::new());
    assert_eq!(records.expire(later + KEPT_PAST_DEADLINE_MS), vec![use_id()]);
    assert_eq!(records.get(&use_id()), None);
}

#[test]
fn work_that_has_not_ended_is_never_forgotten() {
    let mut records = standing_at(1, &Standing::Queued);
    assert_eq!(records.expire(u64::MAX), Vec::new());
}
