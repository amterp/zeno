//! The six properties at the end of `docs/contracts.md`, section 4.4, held over the real binding
//! and record code in every order of events a seeded walk reaches, and one script for each rule
//! of `docs/models/verbs_rules.qnt` that shows which property fails with the rule off.

mod world;

use std::collections::BTreeSet;

use muster_verbs::asked::Called;
use muster_verbs::{Outcome, Reason, Rules, Step, UseId};
use world::{HOUR_MS, Habits, MINUTE_MS, Msg, World};

/// xorshift64*, so a walk is the same on every machine and a failing seed can be run again.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) % sides
    }

    fn flip(&mut self) -> bool {
        self.roll(2) == 0
    }
}

fn a_use(world: &World, dice: &mut Dice) -> Option<UseId> {
    let mut uses: Vec<UseId> = world.a.iter().map(|binding| binding.use_id.clone()).collect();
    uses.extend(world.b.iter().map(|record| record.use_id.clone()));
    if uses.is_empty() {
        return None;
    }
    let index = usize::try_from(dice.roll(uses.len() as u64)).expect("an index");
    Some(uses.swap_remove(index))
}

fn step(world: &mut World, dice: &mut Dice) {
    match dice.roll(16) {
        0 | 1 => {
            world.call();
        }
        2 => world.cancel(),
        3 if dice.roll(4) == 0 => world.forget(),
        4 | 5 => {
            if let Some(use_id) = a_use(world, dice) {
                world.a_send(&use_id);
            }
        }
        6..=8 if !world.soup.is_empty() => {
            let index = usize::try_from(dice.roll(world.soup.len() as u64)).expect("an index");
            let msg = world.soup[index].clone();
            match msg {
                Msg::Ending { use_id, try_number, ending } => {
                    world.a_hear(&use_id, try_number, ending);
                }
                msg => world.deliver(&msg, dice.roll(5) != 0),
            }
        }
        9 => {
            if let Some(use_id) = a_use(world, dice) {
                world.b_starts(&use_id);
            }
        }
        10 => {
            if let Some(use_id) = a_use(world, dice) {
                if dice.flip() {
                    world.b_line_taken(&use_id);
                } else {
                    world.b_then_starts(&use_id);
                }
            }
        }
        11 => {
            if let Some(use_id) = a_use(world, dice) {
                world.b_ends(&use_id, dice.roll(3) != 0);
            }
        }
        12 => world.guard_holds = !world.guard_holds,
        13 => match dice.roll(5) {
            0 => world.a_restarts(),
            1 => world.b_restarts(),
            _ => {}
        },
        14 | 15 => world.advance(match dice.roll(24) {
            0 => 13 * HOUR_MS,
            1 => 25 * HOUR_MS,
            2 => 49 * HOUR_MS,
            3..=8 => 11 * MINUTE_MS,
            _ => MINUTE_MS,
        }),
        _ => {}
    }
}

#[test]
fn the_six_properties_hold_in_every_order_of_events_a_walk_reaches() {
    let clocks_apart_ms: [i64; 6] = [0, 3, -5, 11, -30, 13].map(|hours| hours * 3_600_000);
    let mut seen = BTreeSet::new();
    for seed in 1..=4000_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut world = World::design();
        world.b_ahead_ms = clocks_apart_ms[usize::try_from(seed % 6).expect("an index")];
        for at in 0..250 {
            step(&mut world, &mut dice);
            let broken = world.broken();
            assert!(broken.is_empty(), "seed {seed}, step {at}: {broken:?} in {world:#?}");
        }
        for (_, _, ending) in &world.heard {
            seen.insert((ending.outcome, ending.reason, ending.step, ending.already));
        }
    }

    // A walk that reached none of these would hold the properties by doing nothing.
    let reached = [
        (Outcome::Done, None, Step::Line, false),
        (Outcome::Done, None, Step::Line, true),
        (Outcome::Refused, Some(Reason::Guard), Step::Line, false),
        (Outcome::Refused, Some(Reason::Guard), Step::Then, false),
        (Outcome::GaveUp, Some(Reason::Unreachable), Step::Line, false),
        (Outcome::GaveUp, Some(Reason::Restarted), Step::Line, false),
        (Outcome::GaveUp, Some(Reason::Restarted), Step::Then, false),
        (Outcome::GaveUp, Some(Reason::Late), Step::Line, false),
        (Outcome::Cancelled, None, Step::Line, false),
        (Outcome::Cancelled, None, Step::Then, false),
        (Outcome::Unknown, Some(Reason::NoAnswer), Step::Line, false),
        (Outcome::Unknown, Some(Reason::Interrupted), Step::Line, false),
        (Outcome::Unknown, Some(Reason::Interrupted), Step::Then, false),
    ];
    for ending in reached {
        assert!(seen.contains(&ending), "no walk heard {ending:?}");
    }
}

// ---- one script for each rule turned off --------------------------------------------------

/// Runs `script` with every rule on, where the properties must hold, and with one rule off,
/// where `fails` must not.
fn needs(rules: Rules, habits: Habits, fails: &str, script: impl Fn(&mut World)) {
    let mut design = World::design();
    script(&mut design);
    assert_eq!(design.broken(), Vec::<&str>::new(), "with every rule on");

    let mut without = World::new(rules, habits);
    script(&mut without);
    assert!(without.broken().contains(&fails), "{fails} holds without the rule: {without:#?}");
}

fn began(called: &Called) -> UseId {
    match called {
        Called::Began { use_id, .. } => use_id.clone(),
        other => panic!("the call began no try: {other:?}"),
    }
}

#[test]
fn without_asked_writing_ahead_a_restart_forgets_a_try_was_sent_and_a_cancel_ends_it_while_it_runs()
{
    let habits = Habits { asked_writes_ahead: false, ..Habits::DESIGN };
    needs(Rules::DESIGN, habits, "nothingIsTrue", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.a_restarts();
        // With "sent" written ahead, this cancel is carried to B and the try stays in flight.
        world.cancel();
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
    });
}

#[test]
fn without_cancel_waiting_a_try_told_cancelled_still_runs() {
    let rules = Rules { cancel_waits: false, ..Rules::DESIGN };
    needs(rules, Habits::DESIGN, "nothingIsTrue", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.cancel();
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
    });
}

#[test]
fn without_the_owed_rule_a_try_cancelled_unsent_leaves_an_earlier_try_s_work_to_run() {
    let rules = Rules { owed_rule: false, ..Rules::DESIGN };
    needs(rules, Habits::DESIGN, "nothingIsTrue", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.advance(11 * MINUTE_MS);
        world.call();
        world.cancel();
        // With the rule, the cancel is carried under number 2 and the first try, arriving after
        // it, is a lower number.
        if world.soup.iter().any(|msg| matches!(msg, Msg::Cancel { .. })) {
            world.deliver_cancel(&use_id, 2);
        }
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
    });
}

fn a_late_copy_of_a_refused_try(world: &mut World) {
    let use_id = began(&world.call());
    world.a_send(&use_id);
    world.guard_holds = false;
    world.deliver_try(&use_id, 1);
    world.a_hears_all();
    world.guard_holds = true;
    world.deliver_try(&use_id, 1);
    world.b_starts(&use_id);
}

#[test]
fn without_try_numbers_a_late_copy_of_a_refused_try_acts() {
    let rules = Rules { try_numbers: false, ..Rules::DESIGN };
    needs(rules, Habits::DESIGN, "nothingIsTrue", a_late_copy_of_a_refused_try);
}

#[test]
fn without_keeping_an_ending_that_did_nothing_a_late_copy_of_a_refused_try_acts() {
    let rules = Rules { keep_nothing: false, ..Rules::DESIGN };
    needs(rules, Habits::DESIGN, "nothingIsTrue", a_late_copy_of_a_refused_try);
}

#[test]
fn without_keeping_done_a_repeat_after_a_lost_answer_acts_twice() {
    let rules = Rules { keep_sticky: false, ..Rules::DESIGN };
    needs(rules, Habits::DESIGN, "actsOnce", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
        world.b_ends(&use_id, true);
        world.advance(11 * MINUTE_MS);
        world.call();
        world.a_send(&use_id);
        world.deliver_try(&use_id, 2);
        world.b_starts(&use_id);
    });
}

#[test]
fn without_acting_writing_ahead_a_restart_says_a_line_it_wrote_did_nothing() {
    let habits = Habits { acting_writes_ahead: false, ..Habits::DESIGN };
    needs(Rules::DESIGN, habits, "nothingIsTrue", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
        world.b_restarts();
        world.a_hears_all();
    });
}

#[test]
fn without_the_check_before_a_write_a_line_is_written_after_its_guard_stopped_holding() {
    let habits = Habits { check_before_write: false, ..Habits::DESIGN };
    needs(Rules::DESIGN, habits, "guardsHeld", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.deliver_try(&use_id, 1);
        world.guard_holds = false;
        world.b_starts(&use_id);
    });
}

#[test]
fn without_retiring_first_a_try_sent_after_its_record_was_forgotten_acts_again() {
    let rules = Rules { retire_first: false, ..Rules::DESIGN };
    needs(rules, Habits::DESIGN, "actsOnce", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
        world.b_ends(&use_id, true);
        // The answer is lost, and nothing is heard for two days: each try ends `no_answer`
        // within a day of the one before, so the binding is never dropped.
        world.advance(23 * HOUR_MS);
        world.call();
        world.advance(23 * HOUR_MS);
        world.call();
        world.advance(10 * HOUR_MS);
        // With the rule this call begins a new use, which is the caller's to act under.
        let again = began(&world.call());
        world.a_send(&again);
        let try_number = world.a.get(&again).expect("the binding").try_number;
        world.deliver_try(&again, try_number);
        world.b_starts(&again);
    });
}

#[test]
fn without_the_late_rule_a_copy_that_arrives_after_its_use_was_forgotten_acts_again() {
    let rules = Rules { late_does_nothing: false, ..Rules::DESIGN };
    needs(rules, Habits::DESIGN, "actsOnce", |world| {
        let use_id = began(&world.call());
        world.a_send(&use_id);
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
        world.b_ends(&use_id, true);
        world.a_hears_all();
        world.advance(49 * HOUR_MS);
        world.deliver_try(&use_id, 1);
        world.b_starts(&use_id);
    });
}
