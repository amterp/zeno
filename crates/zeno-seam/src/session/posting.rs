//! Posting as the human, from a banner's reply or a conversation's message box: the one request
//! both send, how an unanswered one is settled from the group's log, and how each outcome is
//! answered (mip/0009-group-conversation.md, section 4; Fencil: human-window-send-four-outcomes).
//! What the outcomes mean is the core's
//! (`zeno_core::posting`); this asks the daemon.

use zeno_core::attention::GroupKey;
use zeno_core::conversation::{Answering, Delivery, Log};
use zeno_core::intent::Refusal;
use zeno_core::posting::{self, Reached, Sent};
use zeno_daemon_client::convert::messaging;
use zeno_daemon_proto::msg_answer;
use zeno_daemon_proto::msg_request::{self, Request as Asked};

use super::answer_as_human;
use crate::proto::Response;

/// The question a post answers, and whether Zeno itself asked it.
pub(crate) struct Answers<'a> {
    pub answering: &'a Answering,
    pub to_zeno: bool,
}

/// Posts `body` to `to` in `group` as the human, answering a question when `answers` says
/// which, and says what came of it. `typed` is what the human wrote, which a refused or unknown
/// post keeps for them: with an answer picked, the body is composed from it and is not theirs to
/// edit.
///
/// An unanswered post may have been kept, and a post carries no key the daemon could refuse a
/// second copy by, so it is never sent again. The group's log is asked once instead, for the
/// human's entry after `after` with these recipients and this body.
pub(crate) fn post_as_human(
    group: &GroupKey,
    to: &[String],
    typed: &str,
    body: &str,
    answers: Option<&Answers<'_>>,
    delivery: Option<Delivery>,
    after: u64,
) -> Sent {
    let post = msg_request::Post {
        group: Some(group.group.clone()),
        to: to.to_vec(),
        body: body.to_string(),
        delivery: match delivery {
            Some(Delivery::Now) => zeno_daemon_proto::Delivery::Now,
            Some(Delivery::WhenIdle) => zeno_daemon_proto::Delivery::WhenIdle,
            None => zeno_daemon_proto::Delivery::Unspecified,
        }
        .into(),
        exact_group: true,
        answering: answers.map(|Answers { answering, .. }| msg_request::Answering {
            question: answering.question,
            answer: answering.answer.clone(),
        }),
        ..Default::default()
    };
    match answer_as_human(&group.daemon, Asked::Post(post)) {
        Ok(answer) => match answer.answer {
            Some(msg_answer::Answer::Posted(posted)) => {
                let reached: Vec<Reached> = posted.reached.iter().map(messaging::reached).collect();
                let called = answer.called.into_iter().collect();
                let (said, heard) = match answers.filter(|answers| answers.to_zeno) {
                    Some(Answers { answering, .. }) => {
                        (posting::said_to_zeno(&answering.answer, &reached, &called), true)
                    }
                    None => (posting::said(&reached, &called), posting::heard(&reached)),
                };
                Sent::Posted { seq: posted.seq, said, heard }
            }
            // A daemon that keeps a post answers it as posted; one that says nothing more was
            // still done, and only whom it reached is unknown.
            _ => Sent::Posted {
                seq: 0,
                said: "kept; the daemon did not say whom it woke".to_string(),
                heard: true,
            },
        },
        Err(Refusal::Unanswered { detail, .. }) => match settled(group, to, body, after) {
            Some(seq) => {
                Sent::Posted { seq, said: posting::KEPT_UNANSWERED.to_string(), heard: true }
            }
            None => Sent::Unknown {
                text: typed.to_string(),
                why: format!(
                    "{detail}. It may have been posted; it was not sent again, since a second \
                     send could post it twice. Open the conversation to see whether it landed."
                ),
            },
        },
        Err(refusal) => {
            Sent::Refused { text: typed.to_string(), why: refusal.detail().to_string() }
        }
    }
}

/// The number of the human's entry that shows an unanswered post was kept, read once from the
/// group's log.
fn settled(group: &GroupKey, to: &[String], body: &str, after: u64) -> Option<u64> {
    let log = msg_request::Log {
        group: group.group.clone(),
        since: after,
        exact_group: true,
        ..Default::default()
    };
    let answer = answer_as_human(&group.daemon, Asked::Log(log)).ok()?;
    let mut held = Log::default();
    held.followed(messaging::log_page(&answer, &group.group).entries);
    posting::settles(held.logged(), after, to, body)
}

/// How a request that posted answers the shell: whom it woke, the daemon's refusal, or that it
/// may have been kept.
pub(crate) fn response(sent: &Sent) -> Response {
    match sent {
        Sent::Posted { said, .. } => Response::noted(said.clone()),
        Sent::Refused { why, .. } => Response::failure(why.clone()),
        Sent::Unknown { why, .. } => Response::unanswered(why.clone()),
        Sent::Pending { .. } => Response::ok(),
    }
}

/// The outcome's name, for the run log.
pub(crate) fn outcome(sent: &Sent) -> &'static str {
    match sent {
        Sent::Pending { .. } => "pending",
        Sent::Posted { .. } => "posted",
        Sent::Refused { .. } => "refused",
        Sent::Unknown { .. } => "unknown",
    }
}
