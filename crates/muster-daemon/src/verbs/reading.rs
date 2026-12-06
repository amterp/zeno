//! How a plugin's operation reads.

use muster_lua::host::Bound;
use muster_verbs::Ending;
use muster_verbs::acting::Standing;
use muster_verbs::asked::{Binding, Caller};

use super::{HERE, State};

/// The binding under a plugin's operation. A try that ended `no_answer` may have acted since, and
/// the plugin was told nothing more, so its ending is read from the record, if it has one. Only a
/// record kept here is read: a plugin's read cannot wait on another machine.
pub(super) fn for_plugin(state: &State, caller: &Caller, operation: &str) -> Option<Bound> {
    let binding = state.bindings.named(caller, operation)?;
    let bound = Bound::of(binding);
    Some(Bound { ending: late_ending(state, binding).cloned().or(bound.ending), ..bound })
}

fn late_ending<'a>(state: &'a State, binding: &Binding) -> Option<&'a Ending> {
    if binding.acting != HERE || !binding.ending().is_some_and(Ending::is_unanswered) {
        return None;
    }
    let record = state.records.get(&binding.use_id)?;
    match &record.standing {
        Standing::Ended(ending) if record.try_number == binding.try_number => Some(ending),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use muster_verbs::acting::Arrival;
    use muster_verbs::asked::{Call, Work};
    use muster_verbs::{Reason, UseId, Verb};

    use super::*;

    #[test]
    fn a_try_that_ended_unanswered_reads_as_its_record_ended() {
        let directory =
            std::env::temp_dir().join(format!("muster-verbs-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let (mut state, _, _) = State::open(&directory);
        let caller = Caller::Plugin { name: "wake".into(), source: String::new() };
        let use_id = UseId("u1".into());
        let call = Call {
            caller: caller.clone(),
            operation: "w1".into(),
            work: Work { verb: Verb::Type, target: "p1".into() },
            acting: HERE.into(),
            give_up_after_ms: 100,
            fresh: use_id.clone(),
        };
        let read = |state: &State| for_plugin(state, &caller, "w1").expect("it is bound").ending;

        state.bindings.call(call.clone(), 1000);
        state.bindings.send(&use_id);
        let arrival = Arrival {
            use_id: use_id.clone(),
            try_number: 1,
            deadline_at_ms: 1100,
            asker: HERE.into(),
        };
        state.records.on_try(&arrival, 1000);
        state.bindings.deadlines(1100);
        let unanswered = Some(Ending::unknown(Reason::NoAnswer));
        assert_eq!(read(&state), unanswered, "its work is still queued");

        state.records.ended(&use_id, Ending::done());
        assert_eq!(read(&state), Some(Ending::done()));
        let told = state.bindings.get(&use_id).and_then(|binding| binding.ending().cloned());
        assert_eq!(told, unanswered, "what the plugin was told stands");

        state.bindings.call(call, 1200);
        assert_eq!(read(&state), None, "a later try is in flight");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
