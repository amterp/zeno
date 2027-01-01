//! What a plugin's verbs do, asked for as requests (`proto/zeno_api.proto`, "Operations on
//! verbs"): a program's `pane.compact`, `pane.clear`, `pane.type`, `msg.ring` and `pane.close`
//! `with_parent`, and `api.operation` and `api.cancel`, which read and take back what they queued.
//!
//! Each request becomes the verb a plugin here would call, bound under the program's name to
//! the operation it names. A compaction, a clear or a line is answered once the daemon that acts
//! has queued it or refused it, and its ending is an `IntentEnded` event; a ring and a close
//! are answered when they end.

use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use zeno_api as api;
use zeno_lua::declaration::check_message;
use zeno_lua::host::{Adoptees, Guards, Intent, TurnBy};
use zeno_verbs::acting::Standing as Stands;
use zeno_verbs::{Ending, Episode, EpisodeWant, Expect, GuardWord, Outcome, Reason, Unless, Want};

use super::{Caller, refused};
use crate::clock;
use crate::session::Shared;
use crate::verbs::{Admitted, Calling, Heard, Held};

/// How long a connection waits for the work to be taken up or, for a ring, to end.
const ANSWERING: Duration = Duration::from_mins(1);

pub(super) fn compact(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::CompactAgent,
) {
    let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
    let lines = zeno_daemon_proto::pane_request::Compact {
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
    let checked = crate::session::then_prompt(then.as_deref()).map(|_| ());
    let intent = checked.map_err(|refusal| refusal.reason).and_then(|()| {
        Ok(Intent::Clear {
            pane: asked.pane.clone(),
            then,
            guards: guarded(asked.guards.as_ref())?,
        })
    });
    take(shared, caller, correlation, operation(asked.guards.as_ref()), intent);
}

fn type_turn_by(asked: &api::TypeText) -> TurnBy {
    if asked.turn_by() == api::TurnBy::Chore { TurnBy::Chore } else { TurnBy::Message }
}

pub(super) fn type_text(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::TypeText,
) {
    let guards = asked.guards.as_ref();
    let intent = if asked.text.is_empty() {
        Err("a line to type is needed; nothing was queued".to_string())
    } else {
        guarded(guards).map(|guards| Intent::Type {
            pane: asked.pane.clone(),
            text: asked.text.clone(),
            turn_by: type_turn_by(asked),
            guards,
        })
    };
    take(shared, caller, correlation, operation(guards), intent);
}

/// A ring from a program takes no guard: a program cannot read a holding (`docs/contracts.md`,
/// section 4.3).
pub(super) fn ring(shared: &Shared, caller: &Caller, correlation: String, asked: &api::Ring) {
    let intent = Ok(Intent::Ring {
        member: asked.member.clone(),
        group: asked.group.clone(),
        guards: Guards::default(),
    });
    let operation = asked.operation.clone().filter(|operation| !operation.is_empty());
    let answer = match called(shared, caller, operation, intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => ended(correlation, &calling, ANSWERING),
    };
    shared.api.answer(caller.connection, answer);
}

/// A verb that takes an operation and no guards, answered when it ends.
pub(super) fn under_operation(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    operation: &str,
    intent: Result<Intent, String>,
) {
    let operation = (!operation.is_empty()).then(|| operation.to_string());
    let answer = match called(shared, caller, operation, intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => ended(correlation, &calling, ANSWERING),
    };
    shared.api.answer(caller.connection, answer);
}

/// `pane.close` `with_parent`, with guards or under an operation: the close verb, answered when
/// it ends.
pub(super) fn close(shared: &Shared, caller: &Caller, correlation: String, asked: &api::ClosePane) {
    let guards = asked.guards.as_ref();
    let intent = guarded_or(guards, "nothing was closed").map(|guards| Intent::Close {
        pane: asked.pane.clone(),
        with_parent: asked.with_parent,
        after_turn: asked.after_turn,
        by_own: None,
        guards,
    });
    let answer = match called(shared, caller, operation(guards), intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => ended(correlation, &calling, ANSWERING),
    };
    shared.api.answer(caller.connection, answer);
}

/// A verb that sets one thing about a pane (`pane.rename`, `pane.color`, `pane.set_quiet`,
/// `pane.set_seen`, `pane.set_hidden`, `pane.adopt`), answered when it ends.
pub(super) fn set_on_pane(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    guards: Option<&api::Guards>,
    intent: impl FnOnce(Guards) -> Intent,
) {
    let intent = guarded_or(guards, "nothing was changed").map(intent);
    let answer = match called(shared, caller, operation(guards), intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => ended(correlation, &calling, ANSWERING),
    };
    shared.api.answer(caller.connection, answer);
}

/// `pane.adopt`: helpers given a new parent, answered when the verb ends.
pub(super) fn adopt(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::AdoptHelpers,
) {
    let whom = match asked.whom {
        Some(api::adopt_helpers::Whom::Pane(pane)) => Adoptees::Pane(pane),
        Some(api::adopt_helpers::Whom::HelpersOf(old)) => Adoptees::HelpersOf(old),
        None => {
            let reason = "a helper, or the pane whose helpers to hand over, is needed; nothing was \
                          changed";
            let answer = refused(correlation, api::Refusal::Invalid, reason.to_string());
            shared.api.answer(caller.connection, answer);
            return;
        }
    };
    let parent = asked.parent;
    set_on_pane(shared, caller, correlation, asked.guards.as_ref(), |guards| Intent::Adopt {
        whom,
        parent,
        guards,
    });
}

/// `pane.call`: a method of a pane's type, answered when it ends or when `wait_ms` is over.
pub(super) fn call(shared: &Shared, caller: &Caller, correlation: String, asked: api::CallPane) {
    let args = match asked.args.map(serde_json::Value::from) {
        None => Ok(serde_json::Map::new()),
        Some(given) => {
            check_message("What the method is given", &given).and_then(|()| match given {
                serde_json::Value::Object(args) => Ok(args),
                _ => Err("the arguments are an object; nothing was called".to_string()),
            })
        }
    };
    let guards = asked.guards.as_ref();
    let intent = guarded_or(guards, "nothing was called").and_then(|guards| {
        Ok(Intent::Call {
            pane: asked.pane,
            method: asked.method,
            args: args?,
            caller: Some(asked.caller_pane).filter(|pane| !pane.is_empty()),
            through: Vec::new(),
            guards,
        })
    });
    let wait = match asked.wait_ms {
        0 => ANSWERING,
        wait_ms => Duration::from_millis(wait_ms.into()).min(ANSWERING),
    };
    let answer = match called(shared, caller, operation(guards), intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => {
            let submission = calling.0.called.submission.unwrap_or_default();
            let ending = end_of(&calling, wait);
            let standing = api::VerbStanding {
                standing: ending.as_ref().map_or(api::Standing::Started, standing_of_ending).into(),
                submission,
                ending: ending.as_ref().map(ending_words),
            };
            let answer = answer_ended(correlation, ending);
            let detail = answer.detail.or(Some(api::answer::Detail::Standing(standing)));
            api::Answer { detail, ..answer }
        }
    };
    shared.api.answer(caller.connection, answer);
}

/// `api.operation`: how a program's operation stands, which submits nothing.
pub(super) fn read_operation(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::ReadOperation,
) {
    let answer = if let Err(reason) = named(caller, &asked.operation, "nothing was read") {
        refused(correlation, api::Refusal::Invalid, reason)
    } else {
        let read = shared.plugins.verbs().read_for_program(&caller.client, &asked.operation);
        api::Answer {
            correlation,
            outcome: api::Outcome::Done.into(),
            detail: Some(api::answer::Detail::OperationStanding(standing_of(read))),
            ..api::Answer::default()
        }
    };
    shared.api.answer(caller.connection, answer);
}

/// `api.cancel`: takes back what a program's operation has queued and not typed. A cancel that
/// finds nothing in flight ends nothing and is answered DONE all the same.
pub(super) fn cancel(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::CancelOperation,
) {
    let answer = if let Err(reason) = named(caller, &asked.operation, "nothing was cancelled") {
        refused(correlation, api::Refusal::Invalid, reason)
    } else {
        shared.plugins.verbs().cancel_for_program(&caller.client, &asked.operation);
        api::Answer { correlation, outcome: api::Outcome::Done.into(), ..api::Answer::default() }
    };
    shared.api.answer(caller.connection, answer);
}

/// Refuses a request about an operation that names none, or comes from a client whose name
/// cannot hold one.
fn named(caller: &Caller, operation: &str, undone: &str) -> Result<(), String> {
    if operation.is_empty() {
        return Err(format!("an operation to ask about is needed; {undone}"));
    }
    api::client_name::check(&caller.client).map_err(|why| format!("{why}; {undone}"))
}

/// The event every subscriber to the panes topic hears when a queued verb on a pane ends.
pub(crate) fn intent_ended(
    pane: &str,
    verb: &str,
    operation: &str,
    submission: u64,
    client: &str,
    ending: &Ending,
) -> api::IntentEnded {
    let words = ending_words(ending);
    api::IntentEnded {
        pane: pane.to_string(),
        verb: verb.to_string(),
        operation: operation.to_string(),
        submission,
        client: client.to_string(),
        outcome: words.outcome,
        reason: words.reason,
        guard: words.guard,
        step: words.step,
    }
}

/// Binds `intent` to its operation under the program's name, and answers as soon as the work
/// is queued or refused.
fn take(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    operation: Option<String>,
    intent: Result<Intent, String>,
) {
    let answer = match called(shared, caller, operation, intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => queued(shared, &caller.client, correlation, calling),
    };
    shared.api.answer(caller.connection, answer);
}

type Unanswered = Box<dyn FnOnce(String) -> api::Answer>;

/// Calls `intent` under `operation`, or a name no other call has, unless the request or the
/// daemon cannot take it now.
fn called(
    shared: &Shared,
    caller: &Caller,
    operation: Option<String>,
    intent: Result<Intent, String>,
) -> Result<(Calling, String), Unanswered> {
    let intent = intent.map_err(|reason| -> Unanswered {
        Box::new(move |correlation| refused(correlation, api::Refusal::Invalid, reason))
    })?;
    if let Err(why) = api::client_name::check(&caller.client) {
        return Err(Box::new(move |correlation| {
            refused(correlation, api::Refusal::Invalid, format!("{why}; nothing was done"))
        }));
    }
    if let Some(why) = shared.lock().unavailable() {
        let reason = format!("{why}; nothing was done, and asking again shortly is safe");
        return Err(Box::new(move |correlation| {
            refused(correlation, api::Refusal::Unavailable, reason)
        }));
    }
    let operation = operation.unwrap_or_else(crate::verbs::fresh_operation);
    let calling = shared.plugins.verbs().call_for_program(&caller.client, &operation, intent);
    Ok((calling, operation))
}

/// The answer to a queued verb (`docs/contracts.md`, section 6.1): DONE once taken up, ALREADY_SO
/// for a repeat of work in flight or done, UNKNOWN, or REFUSED.
fn queued(
    shared: &Shared,
    program: &str,
    correlation: String,
    (calling, operation): (Calling, String),
) -> api::Answer {
    let submission = calling.called.submission.unwrap_or_default();
    let standing = |standing: api::Standing, ending: Option<&Ending>| api::VerbStanding {
        standing: standing.into(),
        submission,
        ending: ending.map(ending_words),
    };
    match (calling.hearing, calling.called.ending) {
        // A try began: answered once its work is queued, or it ends first.
        (Some(hearing), _) => match hearing.recv_timeout(ANSWERING) {
            Ok(Heard::Admitted(Admitted::TakenUp)) => {
                answer(correlation, api::Outcome::Done, standing(api::Standing::Queued, None))
            }
            Ok(Heard::Admitted(Admitted::InFlight { started })) => {
                let now = if started { api::Standing::Started } else { api::Standing::Queued };
                answer(correlation, api::Outcome::AlreadySo, standing(now, None))
            }
            Ok(Heard::Ended(ending)) => from_ending(correlation, &ending, submission),
            Ok(Heard::Replied(_)) => unreachable!("only a post is replied to, and none is queued"),
            Err(RecvTimeoutError::Timeout) => {
                let reason = "nothing has said yet whether the work was taken up; api.operation \
                              reads how it stands, and asking again under the operation is safe"
                    .to_string();
                api::Answer {
                    reason,
                    ..answer(
                        correlation,
                        api::Outcome::Unknown,
                        standing(api::Standing::Unknown, None),
                    )
                }
            }
            // The daemon forgot the try without ending it, which only stopping does.
            Err(RecvTimeoutError::Disconnected) => {
                from_ending(correlation, &Ending::gave_up(Reason::Restarted), submission)
            }
        },
        // A repeat while the work is in flight.
        (None, None) => {
            let read = shared.plugins.verbs().read_for_program(program, &operation);
            // The read may wait on another machine, and another try begin meanwhile.
            let submission = read.as_ref().map_or(submission, |read| read.submission);
            if let Some(ending) = read.as_ref().and_then(|read| read.ending.as_ref()) {
                return from_ending(correlation, &ending.clone().again(), submission);
            }
            let started = read
                .and_then(|read| read.record)
                .is_some_and(|record| standing_of_record(&record) == api::Standing::Started);
            let now = if started { api::Standing::Started } else { api::Standing::Queued };
            let standing = api::VerbStanding { submission, ..standing(now, None) };
            answer(correlation, api::Outcome::AlreadySo, standing)
        }
        (None, Some(ending)) => from_ending(correlation, &ending, submission),
    }
}

/// The answer from an ending: its own, or one remembered for the operation.
fn from_ending(correlation: String, ending: &Ending, submission: u64) -> api::Answer {
    let standing = |standing: api::Standing| api::VerbStanding {
        standing: standing.into(),
        submission,
        ending: Some(ending_words(ending)),
    };
    match ending.outcome {
        Outcome::Done if ending.already => {
            answer(correlation, api::Outcome::AlreadySo, standing(api::Standing::Done))
        }
        Outcome::Done => answer(correlation, api::Outcome::Done, standing(api::Standing::Done)),
        Outcome::Unknown => api::Answer {
            reason: said(ending),
            ..answer(correlation, api::Outcome::Unknown, standing(api::Standing::Unknown))
        },
        _ => api::Answer {
            refusal: refusal_for(ending).into(),
            reason: said(ending),
            ..answer(correlation, api::Outcome::Refused, standing(api::Standing::Unspecified))
        },
    }
}

/// The answer to a verb answered when it ends: a ring, or a close `with_parent`.
fn ended(correlation: String, calling: &(Calling, String), wait: Duration) -> api::Answer {
    answer_ended(correlation, end_of(calling, wait))
}

/// How a try ends, or none when it has not after `wait`.
fn end_of((calling, _): &(Calling, String), wait: Duration) -> Option<Ending> {
    let deadline = clock::machine_now() + wait;
    calling.called.ending.clone().or_else(|| {
        let hearing = calling.hearing.as_ref()?;
        loop {
            let left = deadline.saturating_duration_since(clock::machine_now());
            if left.is_zero() {
                return None;
            }
            match hearing.recv_timeout(left) {
                Ok(Heard::Admitted(_) | Heard::Replied(_)) => {}
                Ok(Heard::Ended(ending)) => return Some(ending),
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => {
                    return Some(Ending::gave_up(Reason::Restarted));
                }
            }
        }
    })
}

fn answer_ended(correlation: String, ending: Option<Ending>) -> api::Answer {
    let Some(ending) = ending else {
        let reason = "it has not ended yet; asking again under the operation is safe";
        return api::Answer {
            correlation,
            outcome: api::Outcome::Unknown.into(),
            reason: reason.to_string(),
            ..api::Answer::default()
        };
    };
    let outcome = match ending.outcome {
        Outcome::Done if ending.already => api::Outcome::AlreadySo,
        Outcome::Done => api::Outcome::Done,
        Outcome::Unknown => api::Outcome::Unknown,
        _ => api::Outcome::Refused,
    };
    let refusal = if outcome == api::Outcome::Refused {
        refusal_for(&ending)
    } else {
        api::Refusal::Unspecified
    };
    let detail = match ending.detail.as_ref() {
        Some(zeno_verbs::Detail::Made { pane, callsign }) => {
            Some(api::answer::Detail::Made(api::MadePane {
                pane: pane.clone(),
                callsign: callsign.clone(),
            }))
        }
        Some(zeno_verbs::Detail::Returned { result, revision }) => {
            Some(api::answer::Detail::Returned(api::Returned {
                result: api::Value::try_from(result).ok(),
                revision: revision.clone(),
            }))
        }
        Some(zeno_verbs::Detail::Adopted { helpers }) => {
            Some(api::answer::Detail::Adopted(api::AdoptedHelpers { helpers: helpers.clone() }))
        }
        Some(zeno_verbs::Detail::MadeWindow { window }) => {
            Some(api::answer::Detail::MadeWindow(api::MadeWindow { window: window.clone() }))
        }
        Some(zeno_verbs::Detail::MadeTab { tab, pane, callsign }) => {
            Some(api::answer::Detail::MadeTab(api::MadeTab {
                tab: tab.clone(),
                pane: pane.clone(),
                callsign: callsign.clone(),
            }))
        }
        Some(zeno_verbs::Detail::Forwarded { id, listen, url }) => {
            Some(api::answer::Detail::Forwarded(api::Forwarded {
                id: Some(id.clone()),
                listen: Some(listen.clone()),
                url: url.clone(),
            }))
        }
        Some(zeno_verbs::Detail::Reached { url }) => {
            Some(api::answer::Detail::Forwarded(api::Forwarded {
                url: Some(url.clone()),
                ..api::Forwarded::default()
            }))
        }
        _ => None,
    };
    api::Answer {
        correlation,
        outcome: outcome.into(),
        refusal: refusal.into(),
        reason: if matches!(outcome, api::Outcome::Done | api::Outcome::AlreadySo) {
            String::new()
        } else {
            said(&ending)
        },
        detail,
        ..api::Answer::default()
    }
}

fn answer(correlation: String, outcome: api::Outcome, standing: api::VerbStanding) -> api::Answer {
    api::Answer {
        correlation,
        outcome: outcome.into(),
        detail: Some(api::answer::Detail::Standing(standing)),
        ..api::Answer::default()
    }
}

pub(super) fn refusal_for(ending: &Ending) -> api::Refusal {
    refusal_as(ending.reason)
}

pub(super) fn refusal_as(reason: Option<Reason>) -> api::Refusal {
    match reason {
        Some(Reason::Unsupported | Reason::PeerTooOld) => api::Refusal::Unsupported,
        Some(
            Reason::NoPane
            | Reason::NoTab
            | Reason::NoWindow
            | Reason::NoGroup
            | Reason::NotMember
            | Reason::NoType,
        ) => api::Refusal::NotFound,
        Some(Reason::Policy) => api::Refusal::Policy,
        Some(Reason::Invalid | Reason::NoMethod) => api::Refusal::Invalid,
        Some(Reason::Limit) => api::Refusal::Limit,
        Some(Reason::OperationReused) => api::Refusal::OperationReused,
        _ => api::Refusal::Unspecified,
    }
}

fn standing_of(read: Option<crate::verbs::Read>) -> api::OperationStanding {
    let Some(read) = read else {
        return api::OperationStanding {
            standing: api::Standing::None.into(),
            ..api::OperationStanding::default()
        };
    };
    let record = read.record.as_ref().map(|record| api::OperationRecord {
        try_number: record.try_number,
        standing: standing_of_record(record).into(),
        ending: match &record.standing {
            Stands::Ended(ending) => Some(ending_words(ending)),
            _ => None,
        },
    });
    let standing = match (&read.ending, &record) {
        (Some(ending), _) => standing_of_ending(ending),
        // A try in flight may not have reached the daemon that acts, whose record is then of an
        // earlier one.
        (None, Some(record)) if record.standing() == api::Standing::Started => {
            api::Standing::Started
        }
        (None, _) => api::Standing::Queued,
    };
    api::OperationStanding {
        standing: standing.into(),
        ending: read.ending.as_ref().map(ending_words),
        record,
    }
}

fn standing_of_record(record: &Held) -> api::Standing {
    match &record.standing {
        Stands::Queued => api::Standing::Queued,
        Stands::Line | Stands::Then | Stands::ThenBegun => api::Standing::Started,
        Stands::Ended(ending) => standing_of_ending(ending),
    }
}

fn standing_of_ending(ending: &Ending) -> api::Standing {
    match ending.outcome {
        Outcome::Done => api::Standing::Done,
        Outcome::Unknown => api::Standing::Unknown,
        _ => api::Standing::Unspecified,
    }
}

fn ending_words(ending: &Ending) -> api::VerbEnding {
    api::VerbEnding {
        outcome: ending.outcome.as_str().to_string(),
        reason: ending.reason.map(Reason::as_str).unwrap_or_default().to_string(),
        guard: ending.guard.map(GuardWord::as_str).unwrap_or_default().to_string(),
        step: ending.step.as_str().to_string(),
        already: ending.already,
    }
}

fn operation(guards: Option<&api::Guards>) -> Option<String> {
    guards.and_then(|guards| guards.operation.clone()).filter(|operation| !operation.is_empty())
}

/// The fields of a pane `Expect.absent` may name.
const FIELDS: [&str; 5] = ["session", "harness", "parent", "state", "context_generation"];

/// What API 0.8 called `parent` in `Expect.absent`, which a client written against it still sends.
const MAKER: &str = "maker";

/// The request's guards as a plugin's verb carries them.
fn guarded(asked: Option<&api::Guards>) -> Result<Guards, String> {
    guarded_or(asked, "nothing was queued")
}

/// `guarded`, saying `undone` when the guards are wrong.
pub(super) fn guarded_or(asked: Option<&api::Guards>, undone: &str) -> Result<Guards, String> {
    let Some(asked) = asked else { return Ok(Guards::default()) };
    let unless: Result<Vec<Unless>, String> = asked
        .unless
        .iter()
        .map(|word| {
            Unless::parse(word).ok_or_else(|| {
                format!(
                    "`unless` takes `pending`, `holding` and, for a post, `out_of_reach`, not \
                     {word:?}; {undone}"
                )
            })
        })
        .collect();
    let said = asked.expect.clone().unwrap_or_default();
    let absent_names: Vec<&str> = said
        .absent
        .iter()
        .map(|name| if name == MAKER { "parent" } else { name.as_str() })
        .collect();
    let named_episode = |name: &str| Episode::parse(name).is_some();
    if let Some(unknown) =
        absent_names.iter().find(|name| !FIELDS.contains(name) && !named_episode(name))
    {
        return Err(format!(
            "`expect.absent` names a field of the pane, one of {} or an episode, which {unknown:?} \
             is not; {undone}",
            FIELDS.join(", ")
        ));
    }
    let absent = |name: &str| absent_names.contains(&name);
    let both =
        |name: &str| format!("`expect.{name}` cannot both have a value and be absent; {undone}");
    let plain = |name: &str, value: &Option<String>| match value {
        Some(_) if absent(name) => Err(both(name)),
        Some(value) => Ok(Some(Want::Is(value.clone()))),
        None => Ok(absent(name).then_some(Want::Absent)),
    };
    let mut episodes = std::collections::BTreeMap::new();
    for (episode, number) in [
        (Episode::Turn, said.turn),
        (Episode::Work, said.work),
        (Episode::Rest, said.rest),
        (Episode::Block, said.block),
        (Episode::Wait, said.wait),
        (Episode::UnreadInput, said.unread_input),
        (Episode::Orphan, said.orphan),
    ] {
        let name = episode.word().as_str();
        let want = match number {
            Some(_) if absent(name) => return Err(both(name)),
            Some(number) => EpisodeWant::Number(number),
            None if absent(name) => EpisodeWant::Absent,
            None => continue,
        };
        episodes.insert(episode, want);
    }
    let expect = Expect {
        session: plain("session", &said.session)?,
        harness: plain("harness", &said.harness)?,
        parent: plain("parent", &said.parent)?,
        state: plain("state", &said.state)?,
        compacting_itself: said.compacting_itself,
        context_generation: match said.context_generation {
            Some(_) if absent("context_generation") => return Err(both("context_generation")),
            Some(generation) => Some(Want::Is(generation)),
            None => absent("context_generation").then_some(Want::Absent),
        },
        episodes,
        ..Expect::default()
    };
    Ok(Guards {
        expect,
        unless: unless?,
        give_up_after_ms: (asked.give_up_after_ms != 0).then_some(asked.give_up_after_ms),
    })
}

/// An ending in a line: `gave_up not_ready`, and for a refusal its reason alone, `no_agent` or
/// `guard context_generation`.
pub(super) fn said(ending: &Ending) -> String {
    if let Some(zeno_verbs::Detail::Explanation { message }) = &ending.detail {
        return message.clone();
    }
    let reason = ending.reason.map(Reason::as_str).unwrap_or_default();
    match (ending.outcome, ending.guard) {
        (_, Some(guard)) => format!("guard {}", guard.as_str()),
        (Outcome::Refused, None) => reason.to_string(),
        _ => format!("{} {reason}", ending.outcome.as_str()).trim_end().to_string(),
    }
}

pub(super) fn new_pane(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::NewPane,
) {
    let operation = asked.operation.clone();
    if let Err(reason) = named(caller, &operation, "nothing was made") {
        shared.api.answer(caller.connection, refused(correlation, api::Refusal::Invalid, reason));
        return;
    }
    let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
    let rect = asked.rect.map(|bounds| zeno_lua::workspace::Rect {
        x_fraction: f64::from(bounds.x_fraction),
        y_fraction: f64::from(bounds.y_fraction),
        width_fraction: f64::from(bounds.width_fraction),
        height_fraction: f64::from(bounds.height_fraction),
    });
    let placement = zeno_lua::host::NewPlacement {
        tab: asked.tab.clone(),
        window: asked.window.clone(),
        split: asked.split.clone(),
        floating: asked.floating,
        scope: asked.scope.clone(),
        rect,
        minimized: asked.minimized,
        beside: asked.beside.clone(),
        ratio_percent: asked.ratio.map(ratio_percent),
    };
    let typed = zeno_lua::host::NewPaneType::read(asked.r#type.clone(), &asked.args_json);
    let intent = typed.map(|typed| Intent::New {
        pane: None,
        machine: said(&asked.machine),
        run: said(&asked.run),
        directory: said(&asked.directory),
        env: asked.env.clone().into_iter().collect(),
        name: said(&asked.name),
        helper_of: said(&asked.helper_of),
        hidden: asked.hidden,
        quiet: asked.quiet,
        show_in_sidebar: asked.show_in_sidebar,
        typed,
        placement: Some(placement),
        guards: Guards::default(),
    });
    let answer = match called(shared, caller, Some(operation), intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => ended(correlation, &calling, ANSWERING),
    };
    shared.api.answer(caller.connection, answer);
}

pub(super) fn workspace(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    guards: Option<&api::Guards>,
    change: zeno_lua::workspace::Change,
) {
    let intent = guarded_or(guards, "nothing was changed")
        .map(|guards| Intent::Workspace { change, guards });
    let answer = match called(shared, caller, operation(guards), intent) {
        Err(answer) => answer(correlation),
        Ok(calling) => ended(correlation, &calling, ANSWERING),
    };
    shared.api.answer(caller.connection, answer);
}

/// A share of a split as the whole percentage a placement carries. A share outside 0 to 1
/// becomes 0, which the placement's check refuses.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "held to 1..=99")]
fn ratio_percent(ratio: f32) -> u8 {
    if ratio > 0.0 && ratio < 1.0 { ((ratio * 100.0).round() as u8).clamp(1, 99) } else { 0 }
}

#[cfg(test)]
mod tests {
    use zeno_verbs::Step;

    use super::*;

    fn standing(answer: &api::Answer) -> &api::VerbStanding {
        let Some(api::answer::Detail::Standing(standing)) = &answer.detail else {
            panic!("{answer:?}")
        };
        standing
    }

    #[test]
    fn a_refusal_is_refused_with_its_word_and_a_pane_gone_is_not_found() {
        let answer = from_ending("c".into(), &Ending::guard(GuardWord::ContextGeneration), 1);
        assert_eq!(
            (answer.outcome(), answer.refusal(), answer.reason.as_str()),
            (api::Outcome::Refused, api::Refusal::Unspecified, "guard context_generation")
        );
        let ending = standing(&answer).ending.as_ref().unwrap();
        assert_eq!(
            (ending.reason.as_str(), ending.guard.as_str()),
            ("guard", "context_generation")
        );
        let gone = from_ending("c".into(), &Ending::refused(Reason::NoPane), 1);
        assert_eq!(gone.refusal(), api::Refusal::NotFound);
        let reused = from_ending("c".into(), &Ending::refused(Reason::OperationReused), 1);
        assert_eq!(reused.refusal(), api::Refusal::OperationReused);
    }

    #[test]
    fn a_repeat_of_work_that_happened_is_already_so_done_and_one_given_up_is_refused() {
        let repeat = Ending { already: true, ..Ending::done() };
        let again = from_ending("c".into(), &repeat, 3);
        assert_eq!(again.outcome(), api::Outcome::AlreadySo);
        assert_eq!(
            (standing(&again).standing(), standing(&again).submission),
            (api::Standing::Done, 3)
        );
        let gave_up = from_ending("c".into(), &Ending::gave_up(Reason::NotReady), 1);
        assert_eq!(
            (gave_up.outcome(), gave_up.reason.as_str()),
            (api::Outcome::Refused, "gave_up not_ready")
        );
    }

    #[test]
    fn an_unknown_ending_is_unknown_and_names_its_step() {
        let ending = Ending::unknown(Reason::Interrupted).at(Step::Then);
        let answer = from_ending("c".into(), &ending, 1);
        assert_eq!(
            (answer.outcome(), answer.reason.as_str(), standing(&answer).standing()),
            (api::Outcome::Unknown, "unknown interrupted", api::Standing::Unknown)
        );
        let words = standing(&answer).ending.as_ref().unwrap();
        assert_eq!((words.step.as_str(), words.outcome.as_str()), ("then", "unknown"));
    }

    #[test]
    fn an_operation_no_binding_names_stands_at_none() {
        assert_eq!(standing_of(None).standing(), api::Standing::None);
    }

    #[test]
    fn guards_name_fields_and_episodes_of_the_pane_as_values_or_as_absent() {
        let asked = api::Guards {
            expect: Some(api::Expect {
                session: Some("s1".into()),
                rest: Some(4),
                absent: vec!["context_generation".into(), "orphan".into()],
                ..api::Expect::default()
            }),
            unless: vec!["pending".into()],
            give_up_after_ms: 5000,
            ..api::Guards::default()
        };
        let guards = guarded(Some(&asked)).unwrap();
        assert_eq!(guards.expect.session, Some(Want::Is("s1".into())));
        assert_eq!(guards.expect.context_generation, Some(Want::Absent));
        assert_eq!(guards.expect.episodes.get(&Episode::Rest), Some(&EpisodeWant::Number(4)));
        assert_eq!(guards.expect.episodes.get(&Episode::Orphan), Some(&EpisodeWant::Absent));
        assert_eq!((guards.unless, guards.give_up_after_ms), (vec![Unless::Pending], Some(5000)));

        let both =
            api::Expect { rest: Some(1), absent: vec!["rest".into()], ..api::Expect::default() };
        let both = api::Guards { expect: Some(both), ..api::Guards::default() };
        assert!(guarded(Some(&both)).is_err());
        let unknown = api::Expect { absent: vec!["mood".into()], ..api::Expect::default() };
        let unknown = api::Guards { expect: Some(unknown), ..api::Guards::default() };
        assert!(guarded(Some(&unknown)).is_err());
        let word = api::Guards { unless: vec!["busy".into()], ..api::Guards::default() };
        assert!(guarded(Some(&word)).is_err());
    }

    #[test]
    fn an_absent_maker_from_a_client_of_api_0_8_is_an_absent_parent() {
        let older = api::Expect { absent: vec!["maker".into()], ..api::Expect::default() };
        let older = api::Guards { expect: Some(older), ..api::Guards::default() };
        assert_eq!(guarded(Some(&older)).unwrap().expect.parent, Some(Want::Absent));
        let both = api::Expect {
            parent: Some("p1".into()),
            absent: vec!["maker".into()],
            ..api::Expect::default()
        };
        let both = api::Guards { expect: Some(both), ..api::Guards::default() };
        assert!(guarded(Some(&both)).is_err());
    }

    #[test]
    fn a_repeat_of_an_in_flight_close_or_ring_waits_for_its_ending_or_answers_unknown() {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Heard::Admitted(Admitted::TakenUp)).unwrap();
        tx.send(Heard::Ended(Ending::done())).unwrap();
        let calling = Calling {
            called: zeno_lua::host::Called { submission: Some(1), ending: None },
            hearing: Some(rx),
            joined: true,
        };
        let done = ended("c1".into(), &(calling, "op".into()), Duration::from_secs(1));
        assert_eq!(done.outcome(), api::Outcome::Done);

        let (_tx, rx) = std::sync::mpsc::channel::<Heard>();
        let calling = Calling {
            called: zeno_lua::host::Called { submission: Some(1), ending: None },
            hearing: Some(rx),
            joined: true,
        };
        let timed_out = ended("c2".into(), &(calling, "op".into()), Duration::ZERO);
        assert_eq!(timed_out.outcome(), api::Outcome::Unknown);
    }

    #[test]
    fn type_text_turn_by_maps_message_and_chore() {
        let default = api::TypeText::default();
        assert_eq!(type_turn_by(&default), TurnBy::Message);
        let message =
            api::TypeText { turn_by: api::TurnBy::Message.into(), ..api::TypeText::default() };
        assert_eq!(type_turn_by(&message), TurnBy::Message);
        let chore =
            api::TypeText { turn_by: api::TurnBy::Chore.into(), ..api::TypeText::default() };
        assert_eq!(type_turn_by(&chore), TurnBy::Chore);
    }
}
