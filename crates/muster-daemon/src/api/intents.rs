//! A plugin's intents asked for as requests (`proto/muster_api.proto`, "Submissions"): how
//! another machine's daemon has one carried out for a pane here, and how a program may ask too.
//!
//! Each request becomes the intent a plugin here would submit, and goes to the same
//! `plugin-intents` thread, which remembers it by who asked and their submission's id. The
//! connection waits for what the thread made of it at once, and answers with that.

use std::time::Duration;

use muster_api as api;
use muster_lua::host::{Expect, Guards, Intent, OpKey, PluginId, TypedAs};

use super::{Caller, refused};
use crate::plugins::{Origin, Progress, Taken};
use crate::session::Shared;

/// How long a connection waits for the thread to carry a submission as far as it goes at once.
/// Past it the request is answered pending, and asking again under the submission learns more.
const ANSWERING: Duration = Duration::from_mins(1);

/// What a plugin's `pane:type_when_ready` waits for its agent when it names no time.
const GIVING_UP: Duration = Duration::from_mins(10);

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
        let guards = asked.guards.as_ref();
        if guards.is_some_and(|guards| guards.cancel) {
            return cancel(&asked.pane, guards);
        }
        Ok(Intent::Compact {
            pane: asked.pane.clone(),
            focus: said(&asked.focus),
            then: said(&asked.then),
            guards: guarded(guards)?,
        })
    });
    let op = operation(asked.guards.as_ref());
    take(shared, caller, correlation, asked.submission.as_ref(), op, intent);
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
        let guards = asked.guards.as_ref();
        if guards.is_some_and(|guards| guards.cancel) {
            return cancel(&asked.pane, guards);
        }
        Ok(Intent::Clear { pane: asked.pane.clone(), then, guards: guarded(guards)? })
    });
    let op = operation(asked.guards.as_ref());
    take(shared, caller, correlation, asked.submission.as_ref(), op, intent);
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
    } else if guards.is_some_and(|guards| guards.cancel) {
        Err("a TypeWhenReady takes nothing back: send pane.compact with `cancel`".to_string())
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
            give_up_after: match asked.give_up_after_ms {
                0 => GIVING_UP,
                ms => Duration::from_millis(ms),
            },
        })
    };
    take(shared, caller, correlation, asked.submission.as_ref(), operation(guards), intent);
}

pub(super) fn close_orphan(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::CloseOrphan,
) {
    let intent = Ok(Intent::CloseOrphan { pane: asked.pane.clone(), expect_rest_since_ms: None });
    take(shared, caller, correlation, asked.submission.as_ref(), String::new(), intent);
}

pub(super) fn wake_again(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::WakeAgain,
) {
    let intent = Ok(Intent::WakeAgain {
        member: asked.member.clone(),
        group: asked.group.clone(),
        expect_first: asked.expect_first,
    });
    take(shared, caller, correlation, asked.submission.as_ref(), String::new(), intent);
}

pub(super) fn tell_person(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::TellPerson,
) {
    let intent = Ok(Intent::TellPerson {
        body: asked.body.clone(),
        about: asked.about.clone(),
        options: asked.options.clone(),
        key: None,
        block: asked.block_since_ms,
        orphaned_at_ms: None,
        delivery_key: asked.delivery_key.clone(),
        expect_holding: asked.expect_holding.as_ref().map(|guard| muster_lua::host::HoldingGuard {
            group: guard.group.clone(),
            member: guard.member.clone(),
            first: guard.first,
            revision: guard.revision,
            epoch: guard.epoch,
            stale: false,
        }),
        unless_holding: asked.unless_holding,
    });
    take(shared, caller, correlation, asked.submission.as_ref(), String::new(), intent);
}

/// Hands `intent` to the thread under `submission`, and answers with what it came to.
fn take(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    submission: Option<&api::Submission>,
    op: String,
    intent: Result<Intent, String>,
) {
    let answer = match (submitter(caller, submission), intent) {
        (Err(reason), _) | (_, Err(reason)) => refused(correlation, api::Refusal::Invalid, reason),
        (Ok((origin, id, plugin)), Ok(intent)) => {
            if let Some(why) = shared.lock().unavailable() {
                let reason = format!("{why}; nothing was done, and asking again shortly is safe");
                refused(correlation, api::Refusal::Unavailable, reason)
            } else {
                let key = OpKey { pane: intent.pane().map(str::to_string), op };
                let taken = shared.plugins.intents().take_carried(origin, id, &plugin, key, intent);
                answered(correlation, progress(taken))
            }
        }
    };
    shared.api.answer(caller.connection, answer);
}

/// What a submission came to once the thread has carried it as far as it goes at once: `None`
/// when the thread dropped it, as a daemon stopping or handing over does.
fn progress(taken: Taken) -> Option<Progress> {
    match taken {
        Taken::Known(progress) => Some(progress),
        Taken::Queued(answer) => match answer.recv_timeout(ANSWERING) {
            Ok(progress) => Some(progress),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                Some(Progress { steps: Vec::new(), pending: true })
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
        },
    }
}

/// Who asked, their id for the submission, and the plugin it is kept as: the one another
/// machine's daemon names, or a program's own name.
fn submitter(
    caller: &Caller,
    submission: Option<&api::Submission>,
) -> Result<(Origin, u64, PluginId), String> {
    let submission = submission.filter(|submission| submission.id != 0).ok_or_else(|| {
        "a submission with an id other than 0 is needed, which makes asking again safe; nothing \
         was done"
            .to_string()
    })?;
    let (origin, plugin) = match &caller.machine {
        Some(machine) => (Origin::Machine(machine.clone()), submission.plugin.as_str()),
        None => (Origin::Program(caller.client.clone()), caller.client.as_str()),
    };
    let plugin = PluginId::new(plugin).map_err(|_| {
        format!(
            "a submission is kept under a plugin's name: lowercase letters, digits and _, \
             starting with a letter, at most 32, which {plugin:?} is not; from a program it is \
             the name its Hello gave. Nothing was done"
        )
    })?;
    Ok((origin, submission.id, plugin))
}

fn operation(guards: Option<&api::Guards>) -> String {
    guards.and_then(|guards| guards.operation.clone()).unwrap_or_default()
}

fn cancel(pane: &str, guards: Option<&api::Guards>) -> Result<Intent, String> {
    let op = operation(guards);
    if op.is_empty() {
        return Err("`cancel` takes back the work queued under `operation`, which is empty; \
                    nothing was taken back"
            .to_string());
    }
    Ok(Intent::Cancel { pane: pane.to_string(), op })
}

/// The request's guards as a plugin's intent carries them.
fn guarded(asked: Option<&api::Guards>) -> Result<Guards, String> {
    let Some(asked) = asked else { return Ok(Guards::default()) };
    let expect_session = match (&asked.expect_session, asked.expect_no_session) {
        (Some(_), true) => {
            return Err("`expect_session` and `expect_no_session` cannot both hold; nothing was \
                        queued"
                .to_string());
        }
        (Some(session), false) => Expect::Is(session.clone()),
        (None, true) => Expect::NoSession,
        (None, false) => Expect::Any,
    };
    Ok(Guards {
        expect_session,
        expect_context: asked.expect_context,
        unless_pending: asked.unless_pending,
    })
}

fn answered(correlation: String, progress: Option<Progress>) -> api::Answer {
    let Some(progress) = progress else {
        return refused(
            correlation,
            api::Refusal::Unavailable,
            "the daemon stopped or handed over before carrying this out, and nothing was done; \
             asking again shortly under the same submission is safe",
        );
    };
    let refusal = progress.steps.first().filter(|step| step.outcome == "refused").map(|step| {
        let kind = if step.reason == "no_pane" {
            api::Refusal::NotFound
        } else {
            api::Refusal::Unspecified
        };
        (kind, step.reason.clone())
    });
    let detail = api::IntentOutcome {
        steps: progress
            .steps
            .into_iter()
            .map(|step| api::IntentStep {
                step: step.step,
                outcome: step.outcome,
                reason: step.reason,
            })
            .collect(),
        pending: progress.pending,
    };
    let (outcome, refusal, reason) = match refusal {
        Some((kind, reason)) => (api::Outcome::Refused, kind, reason),
        None => (api::Outcome::Done, api::Refusal::Unspecified, String::new()),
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
    use super::*;
    use crate::plugins::StepEnded;

    fn step(step: &str, outcome: &str, reason: &str) -> StepEnded {
        StepEnded { step: step.into(), outcome: outcome.into(), reason: reason.into() }
    }

    #[test]
    fn a_refused_first_step_is_refused_with_its_word_and_a_pane_gone_is_not_found() {
        let refused = |reason| {
            Some(Progress { steps: vec![step("line", "refused", reason)], pending: false })
        };
        let answer = answered("c".to_string(), refused("context_changed"));
        assert_eq!(
            (answer.outcome(), answer.refusal(), answer.reason.as_str()),
            (api::Outcome::Refused, api::Refusal::Unspecified, "context_changed")
        );
        assert_eq!(answered("c".to_string(), refused("no_pane")).refusal(), api::Refusal::NotFound);

        let pending = Progress { steps: vec![step("line", "done", "")], pending: true };
        let answer = answered("c".to_string(), Some(pending));
        let Some(api::answer::Detail::IntentOutcome(outcome)) = &answer.detail else {
            panic!("{answer:?}")
        };
        assert_eq!(answer.outcome(), api::Outcome::Done);
        assert!(outcome.pending);
        assert_eq!(outcome.steps[0].outcome, "done");

        assert_eq!(answered("c".to_string(), None).refusal(), api::Refusal::Unavailable);
    }

    #[test]
    fn guards_that_contradict_each_other_are_invalid() {
        let both = api::Guards {
            expect_session: Some("s".to_string()),
            expect_no_session: true,
            ..api::Guards::default()
        };
        assert!(guarded(Some(&both)).is_err());
        let none = api::Guards { expect_no_session: true, ..api::Guards::default() };
        assert_eq!(guarded(Some(&none)).unwrap().expect_session, Expect::NoSession);
        assert!(cancel("p1", None).is_err(), "a cancel names what it takes back");
    }
}
