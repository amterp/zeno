//! What a plugin's intents do, asked for as requests (`proto/muster_api.proto`, "Operations on
//! verbs"): a program's `pane.compact`, `pane.clear`, `pane.type_when_ready` and
//! `msg.wake_again`.
//!
//! Each request becomes the intent a plugin here would call, bound under the program's name to
//! the operation it names. The connection waits until the daemon that acts has taken the work up
//! or ended it, and answers with that.

use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use muster_api as api;
use muster_lua::host::{Guards, Intent, TypedAs};
use muster_verbs::{Ending, Expect, Holding, Outcome, Reason, Unless, Want};

use super::{Caller, refused};
use crate::session::Shared;
use crate::verbs::{Calling, Heard};

/// How long a connection waits for the work to be taken up. Past it the request is answered
/// pending, and asking again under the operation learns more.
const ANSWERING: Duration = Duration::from_mins(1);

pub(super) fn compact(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::CompactAgent,
) {
    let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
    let lines = muster_daemon_proto::pane_request::Compact {
        pane: asked.pane.clone(),
        focus: said(&asked.focus),
        then: said(&asked.then),
        guards: None,
    };
    let checked = crate::session::compact_lines(&lines).map(|_| ());
    let intent = checked.map_err(|refusal| refusal.reason).and_then(|()| {
        Ok(Intent::Compact {
            pane: asked.pane.clone(),
            focus: said(&asked.focus),
            then: said(&asked.then),
            guards: guarded(asked.guards.as_ref())?,
        })
    });
    take(shared, caller, correlation, operation(asked.guards.as_ref()), intent);
}

pub(super) fn clear(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::ClearAgent,
) {
    let then = (!asked.then.is_empty()).then(|| asked.then.clone());
    let checked = crate::session::then_line(then.as_deref()).map(|_| ());
    let intent = checked.map_err(|refusal| refusal.reason).and_then(|()| {
        Ok(Intent::Clear {
            pane: asked.pane.clone(),
            then,
            guards: guarded(asked.guards.as_ref())?,
        })
    });
    take(shared, caller, correlation, operation(asked.guards.as_ref()), intent);
}

pub(super) fn type_when_ready(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::TypeWhenReady,
) {
    let guards = asked.guards.as_ref();
    let intent = if asked.text.is_empty() {
        Err("a line to type is needed; nothing was queued".to_string())
    } else {
        guarded(guards).map(|guards| Intent::TypeWhenReady {
            pane: asked.pane.clone(),
            text: asked.text.clone(),
            typed_as: if asked.typed_as() == api::TypedAs::Chore {
                TypedAs::Chore
            } else {
                TypedAs::Ring
            },
            guards,
        })
    };
    take(shared, caller, correlation, operation(guards), intent);
}

pub(super) fn wake_again(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::WakeAgain,
) {
    // Only the first message held is compared, so the rest of the holding is left empty.
    let holding = Holding {
        group: asked.group.clone(),
        member: asked.member.clone(),
        first: asked.expect_first,
        revision: 0,
        epoch: 0,
        stale: false,
    };
    let expect = Expect { holding: Some(Want::Is(holding)), ..Expect::default() };
    let intent = Ok(Intent::WakeAgain {
        member: asked.member.clone(),
        group: asked.group.clone(),
        guards: Guards { expect, ..Guards::default() },
    });
    take(shared, caller, correlation, asked.operation.clone(), intent);
}

/// Binds `intent` to its operation under the program's name, and answers with what became of
/// the try that began.
fn take(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    operation: Option<String>,
    intent: Result<Intent, String>,
) {
    let answer = match intent {
        Err(reason) => refused(correlation, api::Refusal::Invalid, reason),
        Ok(_) if caller.client.is_empty() => refused(
            correlation,
            api::Refusal::Invalid,
            "an operation is bound under the name the program's Hello gave, which is empty; \
             nothing was done",
        ),
        Ok(intent) => {
            if let Some(why) = shared.lock().unavailable() {
                let reason = format!("{why}; nothing was done, and asking again shortly is safe");
                refused(correlation, api::Refusal::Unavailable, reason)
            } else {
                let verbs = shared.plugins.verbs();
                let operation = operation.unwrap_or_else(crate::verbs::fresh_operation);
                let calling = verbs.call_for_program(&caller.client, &operation, intent);
                answered(correlation, heard(calling).as_ref())
            }
        }
    };
    shared.api.answer(caller.connection, answer);
}

/// What became of a call: how its try ended, or `None` while it has not.
fn heard(calling: Calling) -> Option<Ending> {
    if let Some(ending) = calling.called.ending {
        return Some(ending);
    }
    match calling.hearing?.recv_timeout(ANSWERING) {
        Ok(Heard::Ended(ending)) => Some(ending),
        Ok(Heard::TakenUp) | Err(RecvTimeoutError::Timeout) => None,
        // The daemon forgot the try without ending it, which only stopping does.
        Err(RecvTimeoutError::Disconnected) => Some(Ending::gave_up(Reason::Restarted)),
    }
}

fn operation(guards: Option<&api::Guards>) -> Option<String> {
    guards.and_then(|guards| guards.operation.clone()).filter(|operation| !operation.is_empty())
}

/// The fields of a pane `Expect.absent` may name.
const FIELDS: [&str; 5] = ["session", "harness", "maker", "state", "context_generation"];

/// The request's guards as a plugin's intent carries them.
fn guarded(asked: Option<&api::Guards>) -> Result<Guards, String> {
    let Some(asked) = asked else { return Ok(Guards::default()) };
    let unless: Result<Vec<Unless>, String> = asked
        .unless
        .iter()
        .map(|word| {
            Unless::parse(word).ok_or_else(|| {
                format!("`unless` takes `pending` and `holding`, not {word:?}; nothing was queued")
            })
        })
        .collect();
    let said = asked.expect.clone().unwrap_or_default();
    if let Some(unknown) = said.absent.iter().find(|name| !FIELDS.contains(&name.as_str())) {
        return Err(format!(
            "`expect.absent` names a field of the pane, one of {}, which {unknown:?} is not; \
             nothing was queued",
            FIELDS.join(", ")
        ));
    }
    let absent = |name: &str| said.absent.iter().any(|absent| absent == name);
    let plain = |name: &str, value: &Option<String>| match value {
        Some(_) if absent(name) => Err(format!(
            "`expect.{name}` cannot both have a value and be absent; nothing was queued"
        )),
        Some(value) => Ok(Some(Want::Is(value.clone()))),
        None => Ok(absent(name).then_some(Want::Absent)),
    };
    let expect = Expect {
        session: plain("session", &said.session)?,
        harness: plain("harness", &said.harness)?,
        maker: plain("maker", &said.maker)?,
        state: plain("state", &said.state)?,
        compacting_itself: said.compacting_itself,
        context_generation: match said.context_generation {
            Some(_) if absent("context_generation") => {
                return Err("`expect.context_generation` cannot both have a value and be absent; \
                            nothing was queued"
                    .to_string());
            }
            Some(generation) => Some(Want::Is(generation)),
            None => absent("context_generation").then_some(Want::Absent),
        },
        ..Expect::default()
    };
    Ok(Guards {
        expect,
        unless: unless?,
        give_up_after_ms: (asked.give_up_after_ms != 0).then_some(asked.give_up_after_ms),
    })
}

/// An ending in a line: `gave_up not_ready`.
fn said(ending: &Ending) -> String {
    let reason = ending.reason.map(Reason::as_str).unwrap_or_default();
    format!("{} {reason}", ending.outcome.as_str()).trim_end().to_string()
}

fn answered(correlation: String, ending: Option<&Ending>) -> api::Answer {
    let (outcome, refusal, reason) = match ending {
        Some(ending) if ending.outcome == Outcome::Refused => {
            let kind = match ending.reason {
                Some(Reason::NoPane) => api::Refusal::NotFound,
                Some(Reason::Invalid | Reason::OperationReused) => api::Refusal::Invalid,
                _ => api::Refusal::Unspecified,
            };
            let reason = match (ending.reason, ending.guard) {
                (_, Some(guard)) => format!("guard {}", guard.as_str()),
                (Some(reason), None) => reason.as_str().to_string(),
                (None, None) => String::new(),
            };
            (api::Outcome::Refused, kind, reason)
        }
        // Queued, or it happened now.
        None => (api::Outcome::Done, api::Refusal::Unspecified, String::new()),
        Some(ending) if ending.outcome == Outcome::Done => {
            let outcome = if ending.already { api::Outcome::AlreadySo } else { api::Outcome::Done };
            (outcome, api::Refusal::Unspecified, String::new())
        }
        Some(ending) if ending.outcome == Outcome::Unknown => {
            (api::Outcome::Unknown, api::Refusal::Unspecified, said(ending))
        }
        // Not taken up, or a repeat of work remembered with another ending, which the detail
        // carries (`docs/contracts.md`, section 6.1).
        Some(ending) => (api::Outcome::Refused, api::Refusal::Unspecified, said(ending)),
    };
    let detail = api::IntentOutcome {
        steps: ending
            .iter()
            .map(|ending| api::IntentStep {
                step: ending.step.as_str().to_string(),
                outcome: ending.outcome.as_str().to_string(),
                reason: ending.reason.map(Reason::as_str).unwrap_or_default().to_string(),
                guard: ending
                    .guard
                    .map(muster_verbs::GuardWord::as_str)
                    .unwrap_or_default()
                    .to_string(),
                already: ending.already,
            })
            .collect(),
        pending: ending.is_none(),
    };
    api::Answer {
        correlation,
        outcome: outcome.into(),
        refusal: refusal.into(),
        reason,
        detail: Some(api::answer::Detail::IntentOutcome(detail)),
        ..api::Answer::default()
    }
}

#[cfg(test)]
mod tests {
    use muster_verbs::{GuardWord, Step};

    use super::*;

    #[test]
    fn a_refusal_is_refused_with_its_word_and_a_pane_gone_is_not_found() {
        let answer = answered("c".into(), Some(&Ending::guard(GuardWord::ContextGeneration)));
        assert_eq!(
            (answer.outcome(), answer.refusal(), answer.reason.as_str()),
            (api::Outcome::Refused, api::Refusal::Unspecified, "guard context_generation")
        );
        let Some(api::answer::Detail::IntentOutcome(outcome)) = &answer.detail else {
            panic!("{answer:?}")
        };
        assert_eq!(
            (outcome.steps[0].reason.as_str(), outcome.steps[0].guard.as_str()),
            ("guard", "context_generation")
        );
        let gone = answered("c".into(), Some(&Ending::refused(Reason::NoPane)));
        assert_eq!((gone.refusal(), gone.reason.as_str()), (api::Refusal::NotFound, "no_pane"));
        let reused = answered("c".into(), Some(&Ending::refused(Reason::OperationReused)));
        assert_eq!(reused.refusal(), api::Refusal::Invalid);
    }

    #[test]
    fn a_repeat_of_work_that_happened_is_already_so_and_one_given_up_is_refused() {
        let repeat = Ending { already: true, ..Ending::done() };
        assert_eq!(answered("c".into(), Some(&repeat)).outcome(), api::Outcome::AlreadySo);
        assert_eq!(answered("c".into(), Some(&Ending::done())).outcome(), api::Outcome::Done);
        let gave_up = answered("c".into(), Some(&Ending::gave_up(Reason::NotReady)));
        assert_eq!(
            (gave_up.outcome(), gave_up.reason.as_str()),
            (api::Outcome::Refused, "gave_up not_ready")
        );
    }

    #[test]
    fn work_still_to_end_is_done_and_pending_and_an_ending_names_its_step() {
        let answer = answered("c".into(), None);
        let Some(api::answer::Detail::IntentOutcome(outcome)) = &answer.detail else {
            panic!("{answer:?}")
        };
        assert_eq!(answer.outcome(), api::Outcome::Done);
        assert!(outcome.pending && outcome.steps.is_empty());

        let ending = Ending::unknown(Reason::Interrupted).at(Step::Then);
        let answer = answered("c".into(), Some(&ending));
        let Some(api::answer::Detail::IntentOutcome(outcome)) = &answer.detail else {
            panic!("{answer:?}")
        };
        assert_eq!(
            (answer.outcome(), answer.reason.as_str()),
            (api::Outcome::Unknown, "unknown interrupted")
        );
        let step = &outcome.steps[0];
        assert_eq!(
            (step.step.as_str(), step.outcome.as_str(), step.reason.as_str(), outcome.pending),
            ("then", "unknown", "interrupted", false)
        );
    }

    #[test]
    fn guards_name_fields_of_the_pane_as_values_or_as_absent() {
        let asked = api::Guards {
            expect: Some(api::Expect {
                session: Some("s1".into()),
                absent: vec!["context_generation".into()],
                ..api::Expect::default()
            }),
            unless: vec!["pending".into()],
            give_up_after_ms: 5000,
            ..api::Guards::default()
        };
        let guards = guarded(Some(&asked)).unwrap();
        assert_eq!(guards.expect.session, Some(Want::Is("s1".into())));
        assert_eq!(guards.expect.context_generation, Some(Want::Absent));
        assert_eq!((guards.unless, guards.give_up_after_ms), (vec![Unless::Pending], Some(5000)));

        let both = api::Expect {
            session: Some("s".into()),
            absent: vec!["session".into()],
            ..api::Expect::default()
        };
        let both = api::Guards { expect: Some(both), ..api::Guards::default() };
        assert!(guarded(Some(&both)).is_err());
        let unknown = api::Expect { absent: vec!["mood".into()], ..api::Expect::default() };
        let unknown = api::Guards { expect: Some(unknown), ..api::Guards::default() };
        assert!(guarded(Some(&unknown)).is_err());
        let word = api::Guards { unless: vec!["busy".into()], ..api::Guards::default() };
        assert!(guarded(Some(&word)).is_err());
    }
}
