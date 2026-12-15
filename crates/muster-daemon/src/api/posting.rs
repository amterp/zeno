//! `msg.post` and `msg.ack`: a program posting and acknowledging as the human (MIP-10, section
//! 5; Fencil: public-api-outcomes-idempotency-and-ack). A post is the post verb, bound under the
//! program's name to its operation
//! (`docs/contracts.md`, section 4), and answered when it ends. Both become the request `muster
//! msg` sends and are handled as one, so a program's post is held to the policy, the guard and the
//! question it answers as any post is, and reaches a group kept on another machine the same way.
//! What is left here is turning the daemon's answer into one of the API's five outcomes.

use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use muster_api as api;
use muster_core::posting;
use muster_daemon_proto as proto;
use muster_lua::host::{Answering, Delivery, Intent, ProgramPost};
use muster_msg::HUMAN;
use muster_verbs::{Ending, Outcome, Reason, Unless};

use super::{Caller, refused};
use crate::api::Cause;
use crate::clock;
use crate::messages::{self, FromApi, Handled};
use crate::session::{Reply, Shared};
use crate::verbs::{Heard, PostReply};
use proto::answer::Detail;
use proto::msg_answer::Answer as Said;
use proto::msg_request::Request as Asked;

/// How long a connection waits for its post to end.
const ANSWERING: Duration = Duration::from_mins(1);

pub(super) fn post(
    shared: &Arc<Shared>,
    caller: &Caller,
    correlation: String,
    asked: &api::NewPost,
) {
    let answer = match intent_of(shared, caller, asked) {
        Ok(intent) => posted(shared, caller, correlation, asked, intent),
        Err(why) => refused(correlation, api::Refusal::Invalid, why),
    };
    shared.api.answer(caller.connection, answer);
}

/// The post as the verb carries it, or why the request is wrong.
fn intent_of(
    shared: &Arc<Shared>,
    caller: &Caller,
    asked: &api::NewPost,
) -> Result<Intent, String> {
    let wrong = |why: &str| Err(why.to_string());
    if asked.operation.is_empty() {
        return wrong(
            "a post needs an operation id, which makes asking again safe; nothing was posted",
        );
    }
    api::client_name::check(&caller.client).map_err(|why| format!("{why}; nothing was posted"))?;
    if api::Delivery::try_from(asked.delivery).is_err() {
        return wrong("the post asks for an unknown delivery mode");
    }
    if !asked.between.is_empty() && !asked.group.is_empty() {
        return wrong("`group` and `between` name two conversations; nothing was posted");
    }
    if asked.between.len() == 1 {
        return wrong("`between` names two participants or more; nothing was posted");
    }
    let guards = api::Guards {
        expect: asked.expect.clone(),
        unless: asked.unless.clone(),
        give_up_after_ms: asked.give_up_after_ms,
        ..api::Guards::default()
    };
    let guards = super::intents::guarded_or(Some(&guards), "nothing was posted")?;
    let on_pane = guards.unless.iter().any(|word| *word != Unless::OutOfReach);
    if asked.about.is_empty() && (!guards.expect.is_empty() || on_pane) {
        return wrong(
            "`expect`, `pending` and `holding` are checked against the `about` pane, which the \
             post does not name; nothing was posted",
        );
    }
    if guards.unless.contains(&Unless::OutOfReach) && asked.to.is_empty() {
        return wrong(
            "`unless = out_of_reach` is checked against whom the post is `to`, which names \
             nobody; nothing was posted",
        );
    }
    let in_words = asked.answering.as_ref().is_some_and(|answering| answering.answer.is_empty());
    if in_words && posting::words_body(&asked.body).is_none() {
        return wrong(
            "a post answering a question in its own words, with no answer picked, needs words: \
             its body is empty; nothing was posted",
        );
    }
    if !asked.between.is_empty() && !messages::addressed_within(shared, &asked.to, &asked.between) {
        return wrong("`to` names somebody the post is not `between`; nothing was posted");
    }
    let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
    Ok(Intent::Post {
        about: said(&asked.about),
        to: asked.to.clone(),
        group: said(&asked.group),
        between: asked.between.clone(),
        body: asked.body.clone(),
        delivery: match asked.delivery() {
            api::Delivery::Now => Some(Delivery::Now),
            api::Delivery::WhenIdle => Some(Delivery::WhenIdle),
            api::Delivery::Unspecified => None,
        },
        options: asked.options.clone(),
        recommended: said(&asked.recommended),
        no_reply: asked.no_reply,
        raised: None,
        program: Some(Box::new(ProgramPost {
            author: said(&asked.r#as).unwrap_or_else(|| HUMAN.to_string()),
            answering: asked.answering.as_ref().map(|answering| Answering {
                question: answering.question,
                answer: answering.answer.clone(),
            }),
        })),
        guards,
    })
}

/// Calls the post under its operation, and answers once it has ended.
fn posted(
    shared: &Arc<Shared>,
    caller: &Caller,
    correlation: String,
    asked: &api::NewPost,
    intent: Intent,
) -> api::Answer {
    let verbs = shared.plugins.verbs();
    let landed = || verbs.landed(&caller.client, &asked.operation);
    let unavailable = shared.lock().unavailable();
    if let Some(why) = unavailable {
        // A post that happened is never told it did not, a handoff included.
        if let Some(landed) = landed() {
            return made(correlation, api::Outcome::AlreadySo, Some(landed));
        }
        let reason = format!("{why}; nothing was posted, and asking again shortly is safe");
        return refused(correlation, api::Refusal::Unavailable, reason);
    }
    let cause = Cause { connection: caller.connection, correlation: correlation.clone() };
    let calling = verbs.post_for_program(&caller.client, &asked.operation, intent, cause);
    let mut reply = None;
    let mut ending = calling.called.ending;
    let deadline = clock::machine_now() + ANSWERING;
    if let (None, Some(hearing)) = (&ending, &calling.hearing) {
        while ending.is_none() {
            let left = deadline.saturating_duration_since(clock::machine_now());
            match hearing.recv_timeout(left) {
                Ok(Heard::Admitted(_)) => {}
                Ok(Heard::Replied(said)) => {
                    let lost = matches!(*said.0, PostReply::Lost(_));
                    reply = Some(said.0);
                    if lost {
                        break;
                    }
                }
                Ok(Heard::Ended(ended)) => ending = Some(ended),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    ending = Some(Ending::gave_up(Reason::Restarted));
                }
            }
        }
    }
    let answer = match (reply, ending) {
        (Some(reply), _) => from_reply(correlation, &reply, &asked.about),
        (None, Some(ending)) => from_ending(correlation, &ending, asked, landed()),
        (None, None) => unknown(
            correlation,
            "it has not ended yet; asking again under the operation is safe".to_string(),
        ),
    };
    if calling.joined { repeated(answer) } else { answer }
}

/// The answer to a repeat that waited for the post an earlier request began.
fn repeated(mut answer: api::Answer) -> api::Answer {
    if answer.outcome() == api::Outcome::Done {
        answer.set_outcome(api::Outcome::AlreadySo);
        if let Some(api::answer::Detail::Posted(posted)) = &mut answer.detail {
            posted.recipient_outcomes.clear();
        }
    }
    answer
}

/// The answer to a post this request carried out.
fn from_reply(correlation: String, reply: &PostReply, about: &str) -> api::Answer {
    match reply {
        PostReply::Said(reply) => outcome(correlation, reply, true, |said| match said {
            Said::Posted(posted) => Some((
                posted.already,
                Some(api::answer::Detail::Posted(api::Posted {
                    group: posted.group.clone(),
                    number: posted.seq,
                    recipient_outcomes: posted.reached.iter().map(recipient_outcome).collect(),
                })),
            )),
            _ => None,
        }),
        PostReply::HumanHomedOn(machine) => refused(
            correlation,
            api::Refusal::Unsupported,
            format!(
                "the human is homed on {machine}, whose daemon posts as them; post through that \
                 daemon's API, where the post's operation id is kept. Nothing was posted"
            ),
        ),
        PostReply::TooOldToGuard(machine) => refused(
            correlation,
            api::Refusal::Invalid,
            format!(
                "the `about` pane {about} runs on {machine}, whose daemon is too old to check \
                 the post's guards; nothing was posted"
            ),
        ),
        PostReply::Lost(why) => unknown(correlation, why.clone()),
    }
}

/// The answer from how the post ended: a guard that failed, or what a repeat is told.
fn from_ending(
    correlation: String,
    ending: &Ending,
    asked: &api::NewPost,
    landed: Option<(String, u64)>,
) -> api::Answer {
    let said = super::intents::said(ending);
    match (ending.outcome, ending.reason) {
        (Outcome::Done, _) if ending.already => made(correlation, api::Outcome::AlreadySo, landed),
        (Outcome::Done, _) => made(correlation, api::Outcome::Done, landed),
        (Outcome::Unknown, _) => unknown(correlation, said),
        (_, Some(Reason::NoPane)) => {
            let why = format!("no pane {}; nothing was posted", asked.about);
            refused(correlation, api::Refusal::NotFound, why)
        }
        (_, Some(Reason::Unreachable)) => api::Answer {
            correlation,
            outcome: api::Outcome::NotSent.into(),
            reason: format!(
                "a machine the post depends on cannot be reached now; nothing was posted ({said})"
            ),
            ..api::Answer::default()
        },
        _ => refused(correlation, super::intents::refusal_for(ending), said),
    }
}

fn made(correlation: String, outcome: api::Outcome, landed: Option<(String, u64)>) -> api::Answer {
    let detail = landed.map(|(group, number)| {
        api::answer::Detail::Posted(api::Posted { group, number, recipient_outcomes: Vec::new() })
    });
    api::Answer { correlation, outcome: outcome.into(), detail, ..api::Answer::default() }
}

fn unknown(correlation: String, reason: String) -> api::Answer {
    let outcome = api::Outcome::Unknown.into();
    api::Answer { correlation, outcome, reason, ..api::Answer::default() }
}

fn recipient_outcome(reached: &proto::msg_answer::Reached) -> api::RecipientOutcome {
    use api::PostDisposition as Disposition;
    use proto::msg_answer::{Reach, Until};

    let disposition = if reached.outcome_known {
        match reached.reach() {
            Reach::Woken | Reach::NextToolCall => Disposition::Woken,
            Reach::AlreadyWoken => Disposition::AlreadyWoken,
            Reach::Waiting => Disposition::Waiting,
            Reach::Gone => Disposition::Gone,
            Reach::Deferred => Disposition::Deferred,
            Reach::NoAgent => Disposition::NoAgent,
            Reach::NoDoorbell => Disposition::NoReadablePrompt,
            Reach::Paused => Disposition::Paused,
            Reach::Unreachable => Disposition::Unreachable,
            Reach::Unspecified => Disposition::Unknown,
        }
    } else {
        Disposition::Unknown
    };
    let reason = (disposition == Disposition::Deferred)
        .then(|| {
            reached.held.clone().or_else(|| {
                let reason = match reached.until() {
                    Until::Idle => "waiting for the agent to go idle",
                    Until::Prompt => "waiting for an empty prompt",
                    Until::Agent => "waiting for an agent to start",
                    Until::Unblocked => "waiting for the dialog to close",
                    Until::Reading => "waiting for the agent to read its input",
                    Until::Unspecified => return None,
                };
                Some(reason.to_string())
            })
        })
        .flatten();
    api::RecipientOutcome {
        recipient: reached.name.clone(),
        disposition: disposition.into(),
        reason,
    }
}

pub(super) fn ack(shared: &Arc<Shared>, caller: &Caller, correlation: String, asked: &api::Ack) {
    let ack = Asked::Ack(proto::msg_request::Ack {
        group: asked.group.clone(),
        through: asked.through,
        hook: false,
    });
    let (reply, reached) = handled(shared, caller, &correlation, HUMAN.to_string(), ack);
    let answer = outcome(correlation, &reply, reached, |said| match said {
        Said::Acked(done) => Some((!done.moved, None)),
        _ => None,
    });
    shared.api.answer(caller.connection, answer);
}

/// The daemon's answer to `asked`, made as `author`, and whether it reached the machine it had
/// to be carried to, when it had to be.
fn handled(
    shared: &Arc<Shared>,
    caller: &Caller,
    correlation: &str,
    author: String,
    asked: Asked,
) -> (Reply, bool) {
    let request = proto::MsgRequest {
        caller: Some(proto::msg_request::Caller {
            as_name: Some(author),
            ..proto::msg_request::Caller::default()
        }),
        request: Some(asked),
    };
    let cause = Cause { connection: caller.connection, correlation: correlation.to_string() };
    let api = FromApi { cause: Some(&cause), about: None };
    // The program waits for its answer either way, so nothing ends a carried request early but
    // the link's own patience.
    let hung_up = || false;
    match messages::handle_api(shared, request, api, &hung_up) {
        Handled::Reply(reply) => (reply, true),
        Handled::Carrying(carrying) => carrying.run_reaching(shared, &hung_up),
    }
}

/// The API's answer for the daemon's `reply`. `done` reads a done reply's answer: whether
/// nothing needed doing, and the detail to answer with.
fn outcome(
    correlation: String,
    reply: &Reply,
    reached: bool,
    done: impl FnOnce(&Said) -> Option<(bool, Option<api::answer::Detail>)>,
) -> api::Answer {
    let said = match reply.detail.as_deref() {
        Some(Detail::Msg(answer)) => Some(answer),
        _ => None,
    };
    let answer = |outcome: api::Outcome, reason: String| api::Answer {
        correlation: correlation.clone(),
        outcome: outcome.into(),
        reason,
        ..api::Answer::default()
    };
    if !reached {
        // Carried nowhere: the refusal made here says nothing of what the other machine holds.
        return answer(api::Outcome::NotSent, reply.reason.clone());
    }
    if reply.outcome != proto::Outcome::Refused {
        let read = said.and_then(|said| said.answer.as_ref()).and_then(done);
        let Some((already, detail)) = read else {
            return answer(
                api::Outcome::Unknown,
                format!("the daemon answered with nothing this request expects: {}", reply.reason),
            );
        };
        let outcome = if already { api::Outcome::AlreadySo } else { api::Outcome::Done };
        return api::Answer { detail, ..answer(outcome, String::new()) };
    }
    let code = said.map_or("", |said| said.refusal.as_str());
    match refusal_of(code) {
        Ok(refusal) => refused(correlation, refusal, reply.reason.clone()),
        Err(outcome) => answer(outcome, reply.reason.clone()),
    }
}

/// The API's refusal for the daemon's refusal `code`, or the outcome it is instead: a request
/// that never left for the machine it had to go to was not sent, and one whose reply was lost
/// may have been done.
fn refusal_of(code: &str) -> Result<api::Refusal, api::Outcome> {
    Ok(match code {
        "unreachable" => return Err(api::Outcome::NotSent),
        "unanswered" => return Err(api::Outcome::Unknown),
        "no_such_group" | "no_such_participant" | "no_such_question" | "not_a_member" => {
            api::Refusal::NotFound
        }
        "already_answered" => api::Refusal::Answered,
        "operation_reused" => api::Refusal::OperationReused,
        // A replica waiting to be fetched again: nothing was sent, and it is soon over.
        "handing_over" | "unchecked" => api::Refusal::Unavailable,
        "policy" => api::Refusal::Policy,
        "delivery_unsupported"
        | "answers_unsupported"
        | "in_words_unsupported"
        | "recommended_unsupported"
        | "operations_unsupported" => api::Refusal::Unsupported,
        "empty_body"
        | "body_too_large"
        | "too_many_answers"
        | "answer_too_long"
        | "bad_answer"
        | "answer_offers_answers"
        | "not_offered"
        | "recommended_not_offered"
        | "bad_name"
        | "addressed_self"
        | "addressed_canvas"
        | "past_newest" => api::Refusal::Invalid,
        _ => api::Refusal::Unspecified,
    })
}

/// Whether the message store's refusal `code` says a post's fields are wrong.
pub(crate) fn is_invalid_post(code: &str) -> bool {
    refusal_of(code) == Ok(api::Refusal::Invalid)
}
