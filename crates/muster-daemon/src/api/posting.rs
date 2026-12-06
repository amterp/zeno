//! `msg.post` and `msg.ack`: a program posting and acknowledging as the human (MIP-10, section
//! 5). Each becomes the request `muster msg` sends and is handled as one, so a program's post is
//! held to the policy, the guard and the question it answers as any post is, reaches a group kept
//! on another machine the same way, and is carried to the human's home when that is elsewhere.
//! What is left here is turning the daemon's answer into one of the API's five outcomes.

use std::sync::Arc;

use muster_api as api;
use muster_core::posting;
use muster_daemon_proto as proto;
use muster_msg::HUMAN;
use muster_verbs::{GuardWord, Unless};
use prost::Message;

use super::{Caller, refused};
use crate::api::Cause;
use crate::messages::{self, Handled};
use crate::operations;
use crate::session::{Reply, Shared};
use proto::answer::Detail;
use proto::msg_answer::Answer as Said;
use proto::msg_request::Request as Asked;

pub(super) fn post(
    shared: &Arc<Shared>,
    caller: &Caller,
    correlation: String,
    asked: &api::NewPost,
) {
    let refuse = |why: &str| refused(correlation.clone(), api::Refusal::Invalid, why);
    let operation = proto::msg_request::Operation {
        client: caller.client.clone(),
        id: asked.operation.clone(),
        asked: operations::fingerprint(&identity(asked).encode_to_vec()),
    };
    let answer = if asked.operation.is_empty() {
        refuse("a post needs an operation id, which makes asking again safe; nothing was posted")
    } else if let Err(why) = api::client_name::check(&caller.client) {
        refuse(&format!("{why}; nothing was posted"))
    } else if api::Delivery::try_from(asked.delivery).is_err() {
        refuse("the post asks for an unknown delivery mode")
    } else if !asked.between.is_empty() && !asked.group.is_empty() {
        refuse("`group` and `between` name two conversations; nothing was posted")
    } else if asked.between.len() == 1 {
        refuse("`between` names two participants or more; nothing was posted")
    } else if let Some(answer) = guards_fail(shared, &correlation, asked, &operation) {
        answer
    } else {
        let composed = match &asked.answering {
            Some(answering) => answer_of(shared, asked, answering),
            None => Ok((asked.body.clone(), asked.to.clone())),
        };
        let (body, to) = match composed {
            Ok(composed) => composed,
            Err(why) => {
                shared.api.answer(caller.connection, refuse(why));
                return;
            }
        };
        // The conversation between the participants named, made when they share none.
        let group = if asked.between.is_empty() {
            (!asked.group.is_empty()).then(|| asked.group.clone())
        } else if !messages::addressed_within(shared, &to, &asked.between) {
            let why = "`to` names somebody the post is not `between`; nothing was posted";
            shared.api.answer(caller.connection, refuse(why));
            return;
        } else {
            match messages::conversation_between(shared, &asked.between) {
                Ok(group) => Some(group),
                Err(reason) => {
                    let why = format!(
                        "no conversation between those participants could be found or made \
                         ({reason}); nothing was posted"
                    );
                    shared.api.answer(caller.connection, refuse(&why));
                    return;
                }
            }
        };
        let post = proto::msg_request::Post {
            exact_group: false,
            recommended: (!asked.recommended.is_empty()).then(|| asked.recommended.clone()),
            group,
            to,
            body,
            delivery: match asked.delivery() {
                api::Delivery::Now => proto::Delivery::Now,
                api::Delivery::WhenIdle => proto::Delivery::WhenIdle,
                api::Delivery::Unspecified => proto::Delivery::Unspecified,
            }
            .into(),
            no_reply: asked.no_reply,
            options: asked.options.clone(),
            answering: asked.answering.as_ref().map(|answering| proto::msg_request::Answering {
                question: answering.question,
                answer: answering.answer.clone(),
            }),
            operation: Some(operation),
            via_pane: None,
        };
        let author = if asked.r#as.is_empty() { HUMAN.to_string() } else { asked.r#as.clone() };
        match handled(shared, caller, &correlation, author, Asked::Post(post), false) {
            Ok((reply, reached)) => outcome(correlation, reply, reached, |said| match said {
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
            // Carried there, the post would be posted by a daemon this one keeps no record of
            // sending it to, so a retry after the human's home moved could post it twice.
            Err(machine) => refused(
                correlation,
                api::Refusal::Unsupported,
                format!(
                    "the human is homed on {machine}, whose daemon posts as them; post through \
                     that daemon's API, where the post's operation id is kept. Nothing was posted"
                ),
            ),
        }
    };
    shared.api.answer(caller.connection, answer);
}

/// The answer when the post's guards fail, unless an earlier post under its operation settles
/// it. A repeat of a post that went out is answered with that post whatever its guards say now
/// (`docs/contracts.md`, section 4.4). One sent to another machine's home is answered with the
/// post the home says it holds under the operation; otherwise it is UNKNOWN and not sent again,
/// since sending it could post it with a guard that fails.
fn guards_fail(
    shared: &Shared,
    correlation: &str,
    asked: &api::NewPost,
    operation: &proto::msg_request::Operation,
) -> Option<api::Answer> {
    let (refusal, why) = about_holds(shared, asked).err()?;
    match messages::earlier_post(shared, operation) {
        messages::EarlierPost::None => Some(refused(correlation.to_string(), refusal, why)),
        messages::EarlierPost::Settled => None,
        messages::EarlierPost::Sent(away) => match messages::at_home(shared, &away) {
            // Answered from the lookup rather than sent again: a send that reached the home
            // after its operation expired there would post a second time, past a failed guard.
            messages::AtHome::Posted { group, seq } => Some(api::Answer {
                correlation: correlation.to_string(),
                outcome: api::Outcome::AlreadySo.into(),
                detail: Some(api::answer::Detail::Posted(api::Posted {
                    group,
                    number: seq,
                    recipient_outcomes: Vec::new(),
                })),
                ..api::Answer::default()
            }),
            messages::AtHome::Unknown(unknown) => Some(api::Answer {
                correlation: correlation.to_string(),
                outcome: api::Outcome::Unknown.into(),
                reason: format!(
                    "{why}, and a post under this operation was sent to its group's home on \
                     another machine before; {unknown}, so whether it was posted is not known \
                     here, and it was not sent again. Read the group to know"
                ),
                ..api::Answer::default()
            }),
        },
    }
}

/// The post a repeat under its operation must match: everything but its guards, which are
/// checked afresh on every request and may be read again before a repeat.
fn identity(asked: &api::NewPost) -> api::NewPost {
    api::NewPost { about: String::new(), expect: None, unless: Vec::new(), ..asked.clone() }
}

/// Checks the post's guards against its `about` pane, once, on this daemon. A guard that
/// fails refuses with its word, as a plugin's verb ends `refused` with `guard`.
fn about_holds(shared: &Shared, asked: &api::NewPost) -> Result<(), (api::Refusal, String)> {
    let invalid = |why: String| (api::Refusal::Invalid, why);
    let guarded = asked.expect.is_some() || !asked.unless.is_empty();
    if asked.about.is_empty() {
        return if guarded {
            Err(invalid(
                "`expect` and `unless` are checked against the `about` pane, which the post does \
                 not name; nothing was posted"
                    .to_string(),
            ))
        } else {
            Ok(())
        };
    }
    let about = asked.about.as_str();
    if !shared.lock().runs(about) {
        return Err(if shared.api.linked.holding(about).is_some() {
            invalid(format!(
                "the `about` pane {about} runs on a linked machine, which is refused today: \
                 guards on another machine's pane come with the post verb. Nothing was posted"
            ))
        } else {
            (api::Refusal::NotFound, format!("no pane {about}; nothing was posted"))
        });
    }
    let mut unless = Vec::new();
    for word in &asked.unless {
        match Unless::parse(word) {
            Some(Unless::OutOfReach) => {
                return Err(invalid(
                    "`unless = out_of_reach` is refused today: it comes with the post verb. \
                     Nothing was posted"
                        .to_string(),
                ));
            }
            Some(word) => unless.push(word),
            None => {
                return Err(invalid(format!(
                    "`unless` takes `pending` and `holding`, not {word:?}; nothing was posted"
                )));
            }
        }
    }
    let guards = api::Guards { expect: asked.expect.clone(), ..api::Guards::default() };
    let expect =
        super::intents::guarded_or(Some(&guards), "nothing was posted").map_err(invalid)?.expect;
    let failed = |word: GuardWord| (api::Refusal::Unspecified, format!("guard {}", word.as_str()));
    crate::verbs::pane_is(shared, about, &expect).map_err(failed)?;
    if unless.contains(&Unless::Pending) && shared.lock().has_pending(about) {
        return Err(failed(GuardWord::Pending));
    }
    if unless.contains(&Unless::Holding)
        && messages::plugin_holdings(shared).iter().any(|held| held.pane.as_deref() == Some(about))
    {
        return Err(failed(GuardWord::Holding));
    }
    Ok(())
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

/// The body and addressees of a post answering a question, as `muster msg post --answer` makes
/// them: the answer first and the post's body after it as a note, or with no answer picked the
/// body as the answer, and for whoever asked, unless the post names whom it is for. An answer in
/// words with no words is refused, saying why.
fn answer_of(
    shared: &Shared,
    asked: &api::NewPost,
    answering: &api::Answering,
) -> Result<(String, Vec<String>), &'static str> {
    let body = if answering.answer.is_empty() {
        posting::words_body(&asked.body).ok_or(
            "a post answering a question in its own words, with no answer picked, needs words: \
             its body is empty; nothing was posted",
        )?
    } else {
        posting::answer_body(&answering.answer, &asked.body)
    };
    if !asked.to.is_empty() {
        return Ok((body, asked.to.clone()));
    }
    let questioner = shared.messages().asker(&asked.group, answering.question);
    Ok((body, questioner.into_iter().collect()))
}

pub(super) fn ack(shared: &Arc<Shared>, caller: &Caller, correlation: String, asked: &api::Ack) {
    let ack = Asked::Ack(proto::msg_request::Ack {
        group: asked.group.clone(),
        through: asked.through,
        hook: false,
    });
    let handled = handled(shared, caller, &correlation, HUMAN.to_string(), ack, true);
    let Ok((reply, reached)) = handled else { unreachable!("an acknowledgement may be carried") };
    let answer = outcome(correlation, reply, reached, |said| match said {
        Said::Acked(done) => Some((!done.moved, None)),
        _ => None,
    });
    shared.api.answer(caller.connection, answer);
}

/// The daemon's answer to `asked`, made as `author`, and whether it reached the machine it had
/// to be carried to, when it had to be; or, where it would be carried and `may_carry` says not,
/// that machine, with nothing done.
fn handled(
    shared: &Arc<Shared>,
    caller: &Caller,
    correlation: &str,
    author: String,
    asked: Asked,
    may_carry: bool,
) -> Result<(Reply, bool), String> {
    let request = proto::MsgRequest {
        caller: Some(proto::msg_request::Caller {
            as_name: Some(author),
            ..proto::msg_request::Caller::default()
        }),
        request: Some(asked),
    };
    let cause = Cause { connection: caller.connection, correlation: correlation.to_string() };
    // The program waits for its answer either way, so nothing ends a carried request early but
    // the link's own patience.
    let hung_up = || false;
    match messages::handle_caused(shared, request, Some(&cause), &hung_up) {
        Handled::Reply(reply) => Ok((reply, true)),
        Handled::Carrying(carrying) if may_carry => Ok(carrying.run_reaching(shared, &hung_up)),
        Handled::Carrying(carrying) => Err(carrying.machine().to_string()),
    }
}

/// The API's answer for the daemon's `reply`. `done` reads a done reply's answer: whether
/// nothing needed doing, and the detail to answer with.
fn outcome(
    correlation: String,
    reply: Reply,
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
        return answer(api::Outcome::NotSent, reply.reason);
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
        Ok(refusal) => refused(correlation, refusal, reply.reason),
        Err(outcome) => answer(outcome, reply.reason),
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
        | "past_newest" => api::Refusal::Invalid,
        _ => api::Refusal::Unspecified,
    })
}
