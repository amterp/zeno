//! A program's post (`msg.post`), carried out as the post verb.
//!
//! A program posts as the person or as a participant of the daemon it asked, so that daemon makes
//! the post, whichever machine runs the pane it is about: no other may post in their name. The
//! machine that runs the pane checks the guards on it. Both can wait on a link, so a post runs on
//! a thread of its own.

use std::sync::Arc;

use muster_core::diagnostics::log;
use muster_core::{fields, posting};
use muster_daemon_proto as proto;
use muster_lua::host::{Delivery, Intent};
use muster_msg::{Operation, Repeat};
use muster_verbs::{Ending, GuardWord, Reason, Unless, UseId};
use proto::answer::Detail;
use proto::msg_answer::Answer;

use super::carry::{self, Carried};
use super::{By, Job, Verbs, far};
use crate::api::Cause;
use crate::messages::{self, FromApi, Handled};
use crate::session::{Reply, Shared};
use crate::settle;

/// What became of a program's post, for the connection that asked for it.
#[derive(Debug)]
pub(crate) enum PostReply {
    /// What the message store answered.
    Said(Reply),
    /// The human it posts as is homed on this machine, whose daemon posts as them.
    HumanHomedOn(String),
    /// Its `about` pane's machine runs a daemon too old to check its guards.
    TooOldToGuard(String),
    /// It may have been posted where its group is kept, which did not answer.
    Lost(String),
}

/// What carrying a program's post out came to.
pub(super) struct Posted {
    pub(super) reply: Option<PostReply>,
    /// None when it may have been posted, and its home is to be asked again.
    pub(super) ending: Option<Ending>,
    /// The group and number it was posted as.
    pub(super) landed: Option<(String, u64)>,
}

impl Posted {
    fn ended(ending: Ending) -> Posted {
        Posted { reply: None, ending: Some(ending), landed: None }
    }
}

/// Carries a program's post out, or with `again` asks its home for one whose answer was lost.
pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
    again: bool,
) -> Carried {
    let cause = verbs.cause_of(use_id);
    let (posting_verbs, shared) = (Arc::clone(verbs), Arc::clone(shared));
    let (posting_use, by, intent) = (use_id.clone(), by.clone(), intent.clone());
    let task = settle::task();
    let spawned = std::thread::Builder::new().name("verb-post".to_string()).spawn(move || {
        task.here();
        let failed = if again { None } else { guards_fail(&shared, &intent) };
        let posted = failed
            .unwrap_or_else(|| post(&shared, &posting_use, &by, &intent, cause.as_ref(), again));
        posting_verbs.queue(Job::ProgramPosted { use_id: posting_use, posted: Box::new(posted) });
    });
    if let Err(error) = spawned {
        log::warn(
            "verb.post.no_thread",
            fields! {
                "use" => use_id.0,
                "error" => error,
                "impact" => "a program's post is not made now; asking again under its operation \
                             is safe",
                "check" => "whether the daemon is out of threads",
            },
        );
        let posted = if again {
            Posted { reply: None, ending: None, landed: None }
        } else {
            Posted::ended(Ending::refused(Reason::Cannot))
        };
        verbs.queue(Job::ProgramPosted { use_id: use_id.clone(), posted: Box::new(posted) });
    }
    Carried::AtHome
}

/// How the post ends when one of its guards fails.
fn guards_fail(shared: &Arc<Shared>, intent: &Intent) -> Option<Posted> {
    let Intent::Post {
        about, to, group, between, delivery, program: Some(program), guards, ..
    } = intent
    else {
        return Some(Posted::ended(Ending::refused(Reason::Invalid)));
    };
    let on_pane: Vec<Unless> =
        guards.unless.iter().copied().filter(|word| *word != Unless::OutOfReach).collect();
    let guards_a_pane = !guards.expect.is_empty() || !on_pane.is_empty();
    match about.as_deref() {
        None if guards_a_pane => {
            return Some(Posted::ended(Ending::refused(Reason::Invalid)));
        }
        None => {}
        Some(pane) => {
            let here = shared.lock().runs(pane);
            let linked = || shared.api.linked.holding(pane).map(|reaching| reaching.peer.name);
            if here {
                if let Err(word) = carry::pane_allows(shared, pane, &guards.expect, &on_pane) {
                    return Some(Posted::ended(Ending::guard(word)));
                }
            } else {
                let Some(machine) = linked() else {
                    return Some(Posted::ended(Ending::refused(Reason::NoPane)));
                };
                if guards_a_pane {
                    match far::check_guards(shared, &machine, pane, &guards.expect, &on_pane) {
                        far::Checked::Holds => {}
                        far::Checked::Ended(ending) => return Some(Posted::ended(ending)),
                        far::Checked::TooOld => {
                            return Some(Posted {
                                reply: Some(PostReply::TooOldToGuard(machine)),
                                ..Posted::ended(Ending::refused(Reason::PeerTooOld))
                            });
                        }
                        far::Checked::Unreachable => {
                            return Some(Posted::ended(Ending::gave_up(Reason::Unreachable)));
                        }
                    }
                }
            }
            if to.iter().any(|name| muster_msg::is_human(name))
                && carry::keeps_from_person(shared, pane)
            {
                return Some(Posted::ended(Ending::refused(Reason::Quiet)));
            }
        }
    }
    if guards.unless.contains(&Unless::OutOfReach) {
        let between: Vec<String> = if between.is_empty() {
            std::iter::once(&program.author).chain(to).cloned().collect()
        } else {
            between.clone()
        };
        let delivery = delivery.map(carry::delivery_of);
        if messages::out_of_reach(shared, to, group.as_deref(), &between, delivery) {
            return Some(Posted::ended(Ending::guard(GuardWord::OutOfReach)));
        }
    }
    None
}

fn post(
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
    cause: Option<&Cause>,
    again: bool,
) -> Posted {
    let Some((author, asked)) = request(shared, use_id, by, intent) else {
        return Posted::ended(Ending::refused(Reason::Invalid));
    };
    let request = proto::MsgRequest {
        caller: Some(proto::msg_request::Caller {
            as_name: Some(author),
            ..proto::msg_request::Caller::default()
        }),
        request: Some(proto::msg_request::Request::Post(asked)),
    };
    let about = match intent {
        Intent::Post { about, .. } => about.as_deref(),
        _ => None,
    };
    let api = FromApi { cause, about };
    let reply = match messages::handle_api(shared, request, api, &|| false) {
        Handled::Reply(reply) => reply,
        // Carried there, the post would be made by a daemon this one keeps no record of sending
        // it to, so a retry after the human's home moved could post it twice.
        Handled::Carrying(carrying) => {
            return Posted {
                reply: Some(PostReply::HumanHomedOn(carrying.machine().to_string())),
                ..Posted::ended(Ending::refused(Reason::Cannot))
            };
        }
    };
    let said = match reply.detail.as_deref() {
        Some(Detail::Msg(said)) => Some(said),
        _ => None,
    };
    if reply.outcome == proto::Outcome::Refused {
        let code = said.map_or("", |said| said.refusal.as_str());
        if is_lost(code, again) {
            let reply = Some(PostReply::Lost(reply.reason));
            return Posted { reply, ending: None, landed: None };
        }
        let ending = ending_for_refusal(code);
        // Nothing was posted, so the next try goes out as it is asked then, not as this one was.
        shared.messages().forget_sending(&by.name, &use_id.0);
        return Posted { reply: Some(PostReply::Said(reply)), ..Posted::ended(ending) };
    }
    let landed = match said.and_then(|said| said.answer.as_ref()) {
        Some(Answer::Posted(posted)) => Some((posted.group.clone(), posted.seq)),
        _ => None,
    };
    Posted { reply: Some(PostReply::Said(reply)), ending: Some(Ending::done()), landed }
}

/// The group and number of a post whose answer was lost, when its home has it. Waits on the home,
/// so never called with a lock held or on the verbs thread.
pub(super) fn find(
    shared: &Shared,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
) -> Option<(String, u64)> {
    let proto::msg_request::Operation { client, id, asked } = operation(use_id, by, intent);
    let repeat = shared.messages().repeat(&Operation { client, id, asked });
    match repeat? {
        Repeat::Posted { group, seq } => Some((group, seq)),
        Repeat::Sent(away) => far::post_at_home(shared, &away, use_id),
    }
}

/// Whether a refusal leaves it unknown if the post was made: its home did not answer or, for a
/// post sent there before, was not asked this time.
fn is_lost(code: &str, again: bool) -> bool {
    code == "unanswered"
        || again
            && (matches!(code, "unreachable" | "handing_over") || code.ends_with("_unsupported"))
}

fn ending_for_refusal(code: &str) -> Ending {
    match code {
        "unreachable" => Ending::gave_up(Reason::Unreachable),
        "no_such_group" => Ending::refused(Reason::NoGroup),
        "no_such_participant" | "not_a_member" => Ending::refused(Reason::NotMember),
        "policy" => Ending::refused(Reason::Policy),
        "operation_reused" => Ending::refused(Reason::OperationReused),
        code if crate::api::is_invalid_post(code) => Ending::refused(Reason::Invalid),
        _ => Ending::refused(Reason::Cannot),
    }
}

fn operation(use_id: &UseId, by: &By, intent: &Intent) -> proto::msg_request::Operation {
    proto::msg_request::Operation {
        client: by.name.clone(),
        id: use_id.0.clone(),
        asked: crate::operations::fingerprint(intent.work().target.as_bytes()),
    }
}

/// The post as the message store takes it, and whom it is posted as. It is kept under the use's
/// id, by which its group's home answers a repeat.
fn request(
    shared: &Shared,
    use_id: &UseId,
    by: &By,
    intent: &Intent,
) -> Option<(String, proto::msg_request::Post)> {
    let Intent::Post {
        to,
        group,
        between,
        body,
        delivery,
        options,
        recommended,
        no_reply,
        program: Some(program),
        ..
    } = intent
    else {
        return None;
    };
    let (body, to) = match &program.answering {
        None => (body.clone(), to.clone()),
        Some(answering) => {
            let body = if answering.answer.is_empty() {
                posting::words_body(body)?
            } else {
                posting::answer_body(&answering.answer, body)
            };
            let to = if to.is_empty() {
                let group = group.as_deref().unwrap_or_default();
                shared.messages().asker(group, answering.question).into_iter().collect()
            } else {
                to.clone()
            };
            (body, to)
        }
    };
    let post = proto::msg_request::Post {
        exact_group: false,
        recommended: recommended.clone(),
        group: group.clone(),
        between: between.clone(),
        to,
        body,
        delivery: match delivery {
            Some(Delivery::Now) => proto::Delivery::Now,
            Some(Delivery::WhenIdle) => proto::Delivery::WhenIdle,
            None => proto::Delivery::Unspecified,
        }
        .into(),
        no_reply: *no_reply,
        options: options.clone(),
        answering: program.answering.as_ref().map(|answering| proto::msg_request::Answering {
            question: answering.question,
            answer: answering.answer.clone(),
        }),
        operation: Some(operation(use_id, by, intent)),
        via_pane: None,
    };
    Some((program.author.clone(), post))
}
