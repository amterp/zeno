//! The seven rules of `docs/contracts.md`, section 4.4, for the daemon that was asked, and how
//! long a use lasts there.

use zeno_verbs::asked::{
    Binding, Bindings, Call, Called, Caller, Change, Effect, KEPT_AFTER_ENDING_MS, Next,
    OWED_FOR_MS, Standing, Work,
};
use zeno_verbs::{Ending, GuardWord, Reason, Rules, Step, UseId, Verb};

const NOW_MS: u64 = 1_000_000;
const GIVE_UP_AFTER_MS: u64 = 600_000;
const DEADLINE_AT_MS: u64 = NOW_MS + GIVE_UP_AFTER_MS;

fn plugin() -> Caller {
    Caller::Plugin { name: "compaction".into(), source: "built-in".into() }
}

fn compact(pane: &str) -> Work {
    Work { verb: Verb::Compact, target: pane.into() }
}

fn call_of(caller: Caller, work: Work, fresh: &str) -> Call {
    Call {
        caller,
        operation: "threshold".into(),
        work,
        acting: "far".into(),
        give_up_after_ms: GIVE_UP_AFTER_MS,
        fresh: UseId(fresh.into()),
    }
}

fn a_call(fresh: &str) -> Call {
    call_of(plugin(), compact("p1"), fresh)
}

fn u(id: &str) -> UseId {
    UseId(id.into())
}

fn try_sent(use_id: &str, try_number: u32, deadline_at_ms: u64) -> Effect {
    Effect::SendTry { acting: "far".into(), use_id: u(use_id), try_number, deadline_at_ms }
}

fn cancel_sent(use_id: &str, try_number: u32, deadline_at_ms: u64) -> Effect {
    Effect::SendCancel { acting: "far".into(), use_id: u(use_id), try_number, deadline_at_ms }
}

fn told(use_id: &str, submission: u64, try_number: u32, ending: Ending) -> Effect {
    Effect::Tell {
        caller: plugin(),
        operation: "threshold".into(),
        use_id: u(use_id),
        submission,
        try_number,
        ending,
    }
}

/// Bindings with one use whose first try was sent.
fn sent() -> Bindings {
    let mut bindings = Bindings::new(Rules::DESIGN);
    bindings.call(a_call("u1"), NOW_MS);
    bindings.send(&u("u1"));
    bindings
}

/// Bindings with one use whose first try ended this way.
fn ended(ending: Ending) -> Bindings {
    let mut bindings = sent();
    bindings.heard(&u("u1"), 1, ending, NOW_MS + 1);
    bindings
}

fn standing(bindings: &Bindings, use_id: &str) -> Standing {
    bindings.get(&u(use_id)).expect("the binding").standing.clone()
}

// ---- rule 1 -----------------------------------------------------------------------------------

#[test]
fn every_step_names_the_binding_to_write_before_it() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    let (called, change) = bindings.call(a_call("u1"), NOW_MS);
    let began = Called::Began {
        use_id: u("u1"),
        submission: 1,
        try_number: 1,
        deadline_at_ms: DEADLINE_AT_MS,
    };
    assert_eq!(called, began);
    assert_eq!(change, Change { touched: vec![u("u1")], effects: Vec::new() });

    let change = bindings.send(&u("u1"));
    assert_eq!(change.touched, vec![u("u1")], "\"sent\" is written before the try is sent");
    assert_eq!(change.effects, vec![try_sent("u1", 1, DEADLINE_AT_MS)]);

    let change = bindings.cancel(&plugin(), "threshold", NOW_MS);
    assert_eq!(change.touched, vec![u("u1")], "a cancel is written before it is sent");
    assert_eq!(change.effects, vec![cancel_sent("u1", 1, DEADLINE_AT_MS)]);

    let change = bindings.heard(&u("u1"), 1, Ending::cancelled(), NOW_MS);
    assert_eq!(change.touched, vec![u("u1")], "an ending is written before the caller is told");
    assert_eq!(change.effects, vec![told("u1", 1, 1, Ending::cancelled())]);
}

#[test]
fn bindings_read_back_from_their_bytes_are_the_bindings_that_were_written() {
    let mut bindings = ended(Ending::guard(GuardWord::Session));
    bindings.call(call_of(Caller::Program { name: "dash".into() }, compact("p2"), "u2"), NOW_MS);
    let bytes = serde_json::to_string(&bindings.iter().collect::<Vec<_>>()).expect("serialize");
    let kept: Vec<Binding> = serde_json::from_str(&bytes).expect("parse");
    let restored = Bindings::restored(Rules::DESIGN, kept, 0);

    assert_eq!(restored.iter().collect::<Vec<_>>(), bindings.iter().collect::<Vec<_>>());
    assert_eq!(restored.named(&plugin(), "threshold"), bindings.get(&u("u1")));
    assert_eq!(restored.next_submission(), bindings.next_submission());
}

// ---- rule 2 -----------------------------------------------------------------------------------

#[test]
fn a_name_used_for_another_verb_or_another_target_is_refused_and_begins_no_try() {
    let mut bindings = sent();
    let other_pane = call_of(plugin(), compact("p2"), "u2");
    let other_verb = call_of(plugin(), Work { verb: Verb::Clear, target: "p1".into() }, "u2");
    for call in [other_pane, other_verb] {
        let (called, change) = bindings.call(call, NOW_MS);
        assert_eq!(called.refusal(), Some(Reason::OperationReused));
        assert_eq!(change, Change::default());
    }
    assert_eq!(bindings.get(&u("u2")), None);
}

#[test]
fn a_name_belongs_to_its_caller_so_another_caller_s_use_of_it_is_another_use() {
    let mut bindings = sent();
    let program = Caller::Program { name: "compaction".into() };
    let (called, _) = bindings.call(call_of(program, compact("p2"), "u2"), NOW_MS);
    assert!(matches!(called, Called::Began { try_number: 1, .. }));
    assert_eq!(bindings.named(&plugin(), "threshold").map(|b| &b.use_id), Some(&u("u1")));
}

// ---- rule 3 -----------------------------------------------------------------------------------

#[test]
fn a_returning_link_resends_an_unanswered_try_under_the_same_number_and_deadline() {
    let mut bindings = sent();
    let change = bindings.link_returned("far");
    assert_eq!(
        change,
        Change { touched: Vec::new(), effects: vec![try_sent("u1", 1, DEADLINE_AT_MS)] }
    );
    assert_eq!(bindings.link_returned("elsewhere"), Change::default());
}

#[test]
fn a_returning_link_sends_a_try_that_was_never_sent() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    bindings.call(a_call("u1"), NOW_MS);
    let change = bindings.link_returned("far");
    assert_eq!(change.touched, vec![u("u1")]);
    assert_eq!(change.effects, vec![try_sent("u1", 1, DEADLINE_AT_MS)]);
    assert_eq!(standing(&bindings, "u1"), Standing::Sent);
}

#[test]
fn a_returning_link_sends_tries_in_the_order_they_were_submitted() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    for (operation, use_id) in [("first", "u9"), ("second", "u1"), ("third", "u5")] {
        bindings.call(Call { operation: operation.into(), ..a_call(use_id) }, NOW_MS);
    }
    let mut passed = bindings.clone();
    let change = bindings.link_returned("far");
    let expected = ["u9", "u1", "u5"].map(|use_id| try_sent(use_id, 1, DEADLINE_AT_MS));
    assert_eq!(change.effects, expected);
    assert_eq!(passed.send_in_order(&u("u1")).effects, expected[..2], "what waited goes first");
    assert_eq!(passed.send_in_order(&u("u5")).effects, expected[2..], "and only once");
}

#[test]
fn once_cancelled_only_the_cancel_is_resent() {
    let mut bindings = sent();
    bindings.cancel(&plugin(), "threshold", NOW_MS);
    let change = bindings.link_returned("far");
    assert_eq!(change.effects, vec![cancel_sent("u1", 1, DEADLINE_AT_MS)]);
}

// ---- rule 4 -----------------------------------------------------------------------------------

#[test]
fn an_ending_is_taken_only_under_the_number_of_the_try_waited_on_and_told_once() {
    // A second try, sent, while the first one's ending is still on its way.
    let mut bindings = sent();
    bindings.deadlines(DEADLINE_AT_MS);
    bindings.call(a_call("u9"), DEADLINE_AT_MS + 1);
    bindings.send(&u("u1"));
    assert_eq!(bindings.heard(&u("u1"), 1, Ending::done(), DEADLINE_AT_MS + 2), Change::default());
    assert_eq!(bindings.heard(&u("u7"), 2, Ending::done(), DEADLINE_AT_MS + 2), Change::default());

    let change = bindings.heard(&u("u1"), 2, Ending::done().again(), DEADLINE_AT_MS + 2);
    assert_eq!(change.effects, vec![told("u1", 2, 2, Ending::done().again())]);
    assert_eq!(bindings.heard(&u("u1"), 2, Ending::done(), DEADLINE_AT_MS + 3), Change::default());
}

#[test]
fn an_ending_for_a_try_that_was_never_sent_is_not_taken() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    bindings.call(a_call("u1"), NOW_MS);
    assert_eq!(bindings.heard(&u("u1"), 1, Ending::done(), NOW_MS), Change::default());
    assert_eq!(standing(&bindings, "u1"), Standing::Unsent);
}

// ---- rule 5 -----------------------------------------------------------------------------------

#[test]
fn a_call_while_a_try_is_in_flight_is_answered_from_the_binding_and_sends_nothing() {
    let mut unsent = Bindings::new(Rules::DESIGN);
    unsent.call(a_call("u1"), NOW_MS);
    let mut cancelling = sent();
    cancelling.cancel(&plugin(), "threshold", NOW_MS);
    for mut bindings in [unsent, sent(), cancelling] {
        let (called, change) = bindings.call(a_call("u2"), NOW_MS + 5);
        assert_eq!(called, Called::InFlight { use_id: u("u1"), submission: 1 });
        assert_eq!(change, Change::default());
    }
}

#[test]
fn a_call_after_the_use_acted_or_may_have_is_answered_that_ending_and_begins_no_try() {
    let last = [
        Ending::done(),
        Ending::unknown(Reason::Interrupted),
        Ending::guard(GuardWord::ContextGeneration).at(Step::Then),
        Ending::cancelled().at(Step::Then),
        Ending::unknown(Reason::Interrupted).at(Step::Then),
    ];
    for ending in last {
        let mut bindings = ended(ending.clone());
        let (called, change) = bindings.call(a_call("u2"), NOW_MS + 5);
        let answered =
            Called::Answered { use_id: u("u1"), submission: 1, ending: ending.clone().again() };
        assert_eq!(called, answered);
        assert_eq!(change, Change::default());
        assert_eq!(standing(&bindings, "u1"), Standing::Ended(ending));
    }
    assert!(Ending::done().again().already, "a remembered done is marked already");
}

#[test]
fn a_call_after_any_other_ending_begins_the_next_try_with_a_new_deadline() {
    let again = [
        Ending::guard(GuardWord::Session),
        Ending::gave_up(Reason::NotReady),
        Ending::cancelled(),
        Ending::superseded(),
    ];
    for ending in again {
        let mut bindings = ended(ending);
        let later = NOW_MS + 30_000;
        let (called, change) = bindings.call(a_call("u2"), later);
        let began = Called::Began {
            use_id: u("u1"),
            submission: 2,
            try_number: 2,
            deadline_at_ms: later + GIVE_UP_AFTER_MS,
        };
        assert_eq!(called, began);
        assert_eq!(change.touched, vec![u("u1")]);
        assert_eq!(standing(&bindings, "u1"), Standing::Unsent);
    }
}

// ---- rules 6 and 7 ----------------------------------------------------------------------------

#[test]
fn a_try_that_was_not_sent_ends_cancelled_here_when_its_caller_cancels() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    bindings.call(a_call("u1"), NOW_MS);
    let change = bindings.cancel(&plugin(), "threshold", NOW_MS + 1);
    assert_eq!(change.effects, vec![told("u1", 1, 1, Ending::cancelled())]);
    // A try not sent by the time it was cancelled is never sent.
    assert_eq!(bindings.link_returned("far"), Change::default());
}

#[test]
fn a_try_that_was_not_sent_ends_gave_up_unreachable_at_its_deadline() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    bindings.call(a_call("u1"), NOW_MS);
    assert_eq!(bindings.next_deadline_at_ms(), Some(DEADLINE_AT_MS));
    assert_eq!(bindings.deadlines(DEADLINE_AT_MS - 1), Change::default());
    let change = bindings.deadlines(DEADLINE_AT_MS);
    assert_eq!(change.effects, vec![told("u1", 1, 1, Ending::gave_up(Reason::Unreachable))]);
    assert_eq!(bindings.next_deadline_at_ms(), None);
    assert_eq!(bindings.deadlines(DEADLINE_AT_MS + 1), Change::default(), "a try ends once");
}

#[test]
fn a_try_that_was_sent_ends_unknown_no_answer_at_its_deadline_and_never_cancelled_here() {
    let mut bindings = sent();
    let change = bindings.cancel(&plugin(), "threshold", NOW_MS + 1);
    assert_eq!(change.effects, vec![cancel_sent("u1", 1, DEADLINE_AT_MS)]);
    assert_eq!(standing(&bindings, "u1"), Standing::CancelWanted);

    let change = bindings.deadlines(DEADLINE_AT_MS);
    assert_eq!(change.effects, vec![told("u1", 1, 1, Ending::unknown(Reason::NoAnswer))]);
}

/// A use whose first try ended `no_answer`, and whose second try has begun and is not sent.
fn owed_with_a_second_try_unsent() -> (Bindings, u64) {
    let mut bindings = sent();
    bindings.deadlines(DEADLINE_AT_MS);
    let (called, _) = bindings.call(a_call("u2"), DEADLINE_AT_MS + 1);
    let Called::Began { use_id, try_number: 2, deadline_at_ms, .. } = called else {
        panic!("a second try begins: {called:?}");
    };
    assert_eq!(use_id, u("u1"));
    (bindings, deadline_at_ms)
}

#[test]
fn while_an_answer_is_owed_a_cancel_of_an_unsent_try_is_sent_on() {
    let (mut bindings, deadline_at_ms) = owed_with_a_second_try_unsent();
    let change = bindings.cancel(&plugin(), "threshold", DEADLINE_AT_MS + 2);
    assert_eq!(change.effects, vec![cancel_sent("u1", 2, deadline_at_ms)]);
    assert_eq!(standing(&bindings, "u1"), Standing::CancelWanted);
    // The try itself is never sent.
    assert_eq!(bindings.link_returned("far").effects, vec![cancel_sent("u1", 2, deadline_at_ms)]);
}

#[test]
fn while_an_answer_is_owed_an_unsent_try_ends_unknown_no_answer_at_its_deadline() {
    let (mut bindings, deadline_at_ms) = owed_with_a_second_try_unsent();
    let change = bindings.deadlines(deadline_at_ms);
    assert_eq!(change.effects, vec![told("u1", 2, 2, Ending::unknown(Reason::NoAnswer))]);
}

#[test]
fn an_answer_under_the_use_ends_what_is_owed() {
    let (mut bindings, _) = owed_with_a_second_try_unsent();
    bindings.send(&u("u1"));
    bindings.heard(&u("u1"), 2, Ending::guard(GuardWord::Session), DEADLINE_AT_MS + 2);
    bindings.call(a_call("u2"), DEADLINE_AT_MS + 3);
    let change = bindings.cancel(&plugin(), "threshold", DEADLINE_AT_MS + 4);
    assert_eq!(change.effects, vec![told("u1", 3, 3, Ending::cancelled())]);
}

// ---- cancel and forget ------------------------------------------------------------------------

#[test]
fn a_cancel_that_finds_no_try_in_flight_ends_nothing() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    assert_eq!(bindings.cancel(&plugin(), "threshold", NOW_MS), Change::default());

    let mut bindings = ended(Ending::done());
    assert_eq!(bindings.cancel(&plugin(), "threshold", NOW_MS), Change::default());
    let (called, _) = bindings.call(a_call("u2"), NOW_MS + 5);
    assert!(matches!(called, Called::Answered { .. }), "the name is still answered done");
}

#[test]
fn a_cancel_after_no_answer_sends_a_cancel_under_that_try_s_number_and_changes_nothing() {
    let mut bindings = sent();
    bindings.deadlines(DEADLINE_AT_MS);
    let before = bindings.get(&u("u1")).cloned();
    let change = bindings.cancel(&plugin(), "threshold", DEADLINE_AT_MS + 1);
    assert_eq!(
        change,
        Change { touched: Vec::new(), effects: vec![cancel_sent("u1", 1, DEADLINE_AT_MS)] }
    );
    assert_eq!(bindings.get(&u("u1")).cloned(), before);
}

#[test]
fn forget_frees_the_name_at_once_and_the_old_use_keeps_its_binding_until_its_try_ends() {
    let mut bindings = sent();
    let change = bindings.forget(&plugin(), "threshold", NOW_MS + 1);
    assert_eq!(change.effects, vec![cancel_sent("u1", 1, DEADLINE_AT_MS)]);
    assert_eq!(bindings.named(&plugin(), "threshold"), None);

    let (called, _) = bindings.call(a_call("u2"), NOW_MS + 2);
    assert!(matches!(&called, Called::Began { use_id, try_number: 1, .. } if *use_id == u("u2")));

    // The old use's cancel is still carried, and its ending still told, once.
    assert_eq!(bindings.link_returned("far").effects[0], cancel_sent("u1", 1, DEADLINE_AT_MS));
    let change = bindings.heard(&u("u1"), 1, Ending::cancelled(), NOW_MS + 3);
    assert_eq!(change.effects, vec![told("u1", 1, 1, Ending::cancelled())]);
    assert_eq!(bindings.get(&u("u1")), None, "the binding is dropped once its try has ended");
    assert_eq!(bindings.named(&plugin(), "threshold").map(|b| &b.use_id), Some(&u("u2")));
}

#[test]
fn forget_after_no_answer_sends_a_cancel_for_the_last_try() {
    let mut bindings = sent();
    bindings.deadlines(DEADLINE_AT_MS);
    let change = bindings.forget(&plugin(), "threshold", DEADLINE_AT_MS + 1);
    assert_eq!(change.effects, vec![cancel_sent("u1", 1, DEADLINE_AT_MS)]);
    assert_eq!(change.touched, vec![u("u1")]);
    assert_eq!(bindings.get(&u("u1")), None);
}

#[test]
fn forget_lets_a_caller_act_again_after_done() {
    let mut bindings = ended(Ending::done());
    assert_eq!(bindings.forget(&plugin(), "threshold", NOW_MS + 2).effects, Vec::new());
    let (called, _) = bindings.call(a_call("u2"), NOW_MS + 3);
    assert!(matches!(&called, Called::Began { use_id, .. } if *use_id == u("u2")));
}

// ---- how long a use lasts ---------------------------------------------------------------------

#[test]
fn a_binding_is_kept_a_day_after_its_last_try_ended() {
    let mut bindings = ended(Ending::done());
    let ended_at_ms = NOW_MS + 1;
    assert_eq!(bindings.expire(ended_at_ms + KEPT_AFTER_ENDING_MS - 1), Change::default());
    let (called, _) = bindings.call(a_call("u2"), ended_at_ms + KEPT_AFTER_ENDING_MS - 1);
    assert!(matches!(called, Called::Answered { .. }));

    let change = bindings.expire(ended_at_ms + KEPT_AFTER_ENDING_MS);
    assert_eq!(change.touched, vec![u("u1")]);
    assert_eq!(bindings.named(&plugin(), "threshold"), None);
}

#[test]
fn a_call_a_day_after_its_last_try_ended_begins_a_new_use_even_before_the_binding_is_dropped() {
    let mut bindings = ended(Ending::done());
    let (called, change) = bindings.call(a_call("u2"), NOW_MS + 1 + KEPT_AFTER_ENDING_MS);
    assert!(matches!(&called, Called::Began { use_id, try_number: 1, .. } if *use_id == u("u2")));
    assert_eq!(change.touched, vec![u("u1"), u("u2")]);
    assert_eq!(bindings.get(&u("u1")), None);
}

#[test]
fn while_an_answer_is_owed_no_try_gets_a_deadline_more_than_a_day_past_the_first_owed_try_s() {
    let mut bindings = sent();
    bindings.deadlines(DEADLINE_AT_MS);
    let latest = DEADLINE_AT_MS + OWED_FOR_MS;

    let (called, _) = bindings.call(a_call("u2"), latest - 1000);
    assert!(
        matches!(called, Called::Began { try_number: 2, deadline_at_ms, .. } if deadline_at_ms == latest)
    );
    bindings.deadlines(latest);

    // A call after those 24 hours ends the use and begins a new one.
    let (called, _) = bindings.call(a_call("u2"), latest);
    assert!(matches!(&called, Called::Began { use_id, try_number: 1, .. } if *use_id == u("u2")));
    assert_eq!(bindings.get(&u("u1")), None);
}

/// So that a repeat which sends nothing is not refused for the daemon it would be sent to.
#[test]
fn what_a_call_will_do_is_known_before_it_is_made() {
    let next = |bindings: &Bindings, work: Work, now_ms| {
        bindings.next(&plugin(), "threshold", &work, now_ms)
    };
    let again = Next::Try { use_id: u("u1"), acting: "far".into() };
    assert_eq!(next(&Bindings::new(Rules::DESIGN), compact("p1"), NOW_MS), Next::Use);
    let in_flight = next(&sent(), compact("p1"), NOW_MS + 1);
    assert!(matches!(in_flight, Next::Answer(Called::InFlight { .. })), "{in_flight:?}");

    let done = ended(Ending::done());
    let over = NOW_MS + 1 + KEPT_AFTER_ENDING_MS;
    let answered = next(&done, compact("p1"), over - 1);
    assert!(matches!(answered, Next::Answer(Called::Answered { .. })), "{answered:?}");
    assert_eq!(next(&done, compact("p1"), over), Next::Use);

    let mut owed = sent();
    owed.deadlines(DEADLINE_AT_MS);
    let over = DEADLINE_AT_MS + OWED_FOR_MS;
    assert_eq!(next(&owed, compact("p1"), over - 1), again);
    assert_eq!(next(&owed, compact("p2"), over - 1), Next::Answer(Called::Reused));
    assert_eq!(next(&owed, compact("p1"), over), Next::Use);
}

#[test]
fn shifting_deadlines_for_restore_extends_live_tries_and_respects_the_owed_cap() {
    let mut bindings = Bindings::new(Rules::DESIGN);
    let mut short = a_call("u-live");
    short.operation = "live".into();
    short.give_up_after_ms = 200;
    bindings.call(short, NOW_MS);

    let mut expired = a_call("u-past");
    expired.operation = "past".into();
    expired.give_up_after_ms = 50;
    bindings.call(expired, NOW_MS);

    // Restore starts at NOW_MS + 100 (u-past is already due; u-live has 100 ms left) and lasts
    // 300 ms, finishing at NOW_MS + 400. A fresh try bound during restore is not in `restored`.
    let mut fresh = a_call("u-fresh");
    fresh.operation = "fresh".into();
    fresh.give_up_after_ms = 200;
    bindings.call(fresh, NOW_MS + 350);

    let restore_started = NOW_MS + 100;
    let restored = [u("u-live"), u("u-past")];
    let change = bindings.shift_deadlines(&restored, restore_started, 300);
    assert_eq!(change.touched, vec![u("u-live")]);
    assert_eq!(bindings.get(&u("u-live")).unwrap().deadline_at_ms, NOW_MS + 500);
    assert_eq!(bindings.get(&u("u-past")).unwrap().deadline_at_ms, NOW_MS + 50);
    assert_eq!(bindings.get(&u("u-fresh")).unwrap().deadline_at_ms, NOW_MS + 550);

    // At restore end (NOW_MS + 400), u-past expires while u-live still has 100 ms to run.
    let due = bindings.deadlines(NOW_MS + 400);
    assert_eq!(due.touched, vec![u("u-past")]);
    assert!(bindings.get(&u("u-live")).unwrap().in_flight());

    // An owed try is still capped at OWED_FOR_MS past its first owed deadline.
    let mut owed = sent();
    owed.deadlines(DEADLINE_AT_MS);
    let latest = DEADLINE_AT_MS + OWED_FOR_MS;
    owed.call(a_call("u2"), latest - 100);
    let shifted = owed.shift_deadlines(&[u("u1")], latest - 50, 1_000);
    assert!(shifted.touched.is_empty());
    assert_eq!(owed.get(&u("u1")).unwrap().deadline_at_ms, latest);
}

#[test]
fn cancel_try_ignores_a_binding_that_has_already_moved_on_to_a_later_try() {
    let mut bindings = sent();
    bindings.heard(&u("u1"), 1, Ending::refused(Reason::Pending), NOW_MS + 1);
    let (called, _) = bindings.call(a_call("u2"), NOW_MS + 2);
    assert!(matches!(called, Called::Began { try_number: 2, .. }));
    assert_eq!(bindings.cancel_try(&u("u1"), 1, NOW_MS + 3), Change::default());
    assert!(bindings.get(&u("u1")).unwrap().in_flight());
}

#[test]
fn a_try_that_was_marked_sent_and_then_was_not_is_owed_no_answer() {
    let mut bindings = sent();
    bindings.ended_unsent(&u("u1"), Ending::gave_up(Reason::Cannot), NOW_MS + 1);
    assert!(!bindings.get(&u("u1")).unwrap().owed());

    let (mut bindings, deadline_at_ms) = owed_with_a_second_try_unsent();
    bindings.send(&u("u1"));
    bindings.ended_unsent(&u("u1"), Ending::gave_up(Reason::Cannot), deadline_at_ms - 1);
    assert!(bindings.get(&u("u1")).unwrap().owed(), "the first try's answer still is");
}

#[test]
fn a_try_that_never_left_ends_unreachable_unless_an_earlier_one_is_owed_an_answer() {
    let mut bindings = Bindings::new(Rules::default());
    bindings.call(a_call("a"), NOW_MS);
    bindings.send(&u("a"));
    bindings.never_left(&u("a"), 1);
    bindings.deadlines(DEADLINE_AT_MS);
    let binding = bindings.get(&u("a")).expect("kept after it ended");
    assert_eq!(binding.ending(), Some(&Ending::gave_up(Reason::Unreachable)));
    assert!(!binding.owed());

    // The next try leaves and is not answered, and the one after it never leaves.
    bindings.call(a_call("a"), DEADLINE_AT_MS);
    bindings.send(&u("a"));
    let second_deadline = DEADLINE_AT_MS + GIVE_UP_AFTER_MS;
    bindings.deadlines(second_deadline);
    bindings.call(a_call("a"), second_deadline);
    bindings.send(&u("a"));
    bindings.never_left(&u("a"), 3);
    bindings.deadlines(second_deadline + GIVE_UP_AFTER_MS);
    let binding = bindings.get(&u("a")).expect("kept after it ended");
    assert_eq!(binding.ending(), Some(&Ending::unknown(Reason::NoAnswer)));
}

#[test]
fn a_callers_uses_become_anothers_and_lead_where_both_have_a_name() {
    let by_name = Caller::Plugin { name: "compaction".into(), source: String::new() };
    let mut bindings = sent();
    bindings.heard(&u("u1"), 1, Ending::done(), NOW_MS + 1);
    bindings.call(call_of(by_name.clone(), compact("p2"), "u2"), NOW_MS);
    bindings.send(&u("u2"));

    let change = bindings.adopt(&by_name, &plugin());
    assert_eq!(change, Change { touched: vec![u("u2"), u("u1")], effects: Vec::new() });
    assert_eq!(bindings.named(&by_name, "threshold"), None);
    assert_eq!(bindings.named(&plugin(), "threshold").unwrap().use_id, u("u2"));
    assert_eq!(bindings.get(&u("u1")), None, "it had ended, and its name leads elsewhere now");
    assert_eq!(bindings.adopt(&by_name, &plugin()), Change::default(), "none is left");

    let change = bindings.heard(&u("u2"), 1, Ending::done(), NOW_MS + 2);
    assert_eq!(change.effects, [told("u2", 2, 1, Ending::done())], "told to the one that has it");
}

/// A use forgotten while its try is in flight lasts until it ends, beside the use its name now
/// leads to. Whichever of the two comes first, the name goes with the current one.
#[test]
fn an_adopted_name_leads_to_its_current_use_and_not_one_forgotten_in_flight() {
    let by_name = Caller::Plugin { name: "compaction".into(), source: String::new() };
    for forgotten in ["a", "z"] {
        let mut bindings = Bindings::new(Rules::DESIGN);
        bindings.call(call_of(by_name.clone(), compact("p1"), forgotten), NOW_MS);
        bindings.send(&u(forgotten));
        bindings.forget(&by_name, "threshold", NOW_MS);
        bindings.call(call_of(by_name.clone(), compact("p1"), "m"), NOW_MS);
        bindings.send(&u("m"));

        bindings.adopt(&by_name, &plugin());
        let named = bindings.named(&plugin(), "threshold").map(|binding| &binding.use_id);
        assert_eq!(named, Some(&u("m")), "after a forgotten use `{forgotten}`");
        let kept = bindings.get(&u(forgotten)).expect("in flight, so kept");
        assert_eq!(kept.caller, plugin(), "its ending is told to the heir");
    }
}
