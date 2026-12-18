//! The verbs that make and change message groups (`msg.group_new` to `msg.resume`), done by the
//! requests `zeno msg` makes. A plugin's are Zeno's own and are done where the group is kept. A
//! program's are the participant's it names, which only the daemon it asked can speak for, so they
//! begin there and are carried on as that participant's `zeno msg` would be.

use std::sync::Arc;

use proto::msg_answer::Answer;
use proto::msg_request::{self, Request as Asked};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto::{self as proto, verb_try};
use zeno_lua::group_change::GroupChange;
use zeno_msg::{Policy, PolicyFields};
use zeno_verbs::{Detail, Ending, Reason, UseId, Verb};

use super::Verbs;
use super::carry::Carried;
use crate::messages::{self, FromApi, Handled};
use crate::session::{Reply, Shared};

/// Changes the group on a thread of its own, since finding a member asks the linked machines.
pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    group: &str,
    change: &GroupChange,
    program: Option<&str>,
) -> Carried {
    let asked = request(group, change);
    let verb = change.verb();
    let work = {
        let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
        let (group, program) = (group.to_string(), program.map(str::to_string));
        move || {
            let (reply, reached) = match program {
                Some(program) => as_participant(&shared, program, asked),
                None => (messages::change_as_zeno(&shared, asked), true),
            };
            let ending = ending(verb, &reply, reached);
            if let Some(reason) = ending.reason {
                log::info(
                    "verb.refused",
                    fields! {
                        "verb" => verb.as_str(),
                        "group" => group,
                        "reason" => reason.as_str(),
                        "why" => reply.reason,
                    },
                );
            }
            verbs.ended(use_id, ending);
        }
    };
    match std::thread::Builder::new().name("verb group".to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        Err(error) => {
            log::warn(
                "verb.group.no_thread",
                fields! {
                    "verb" => verb.as_str(),
                    "group" => group,
                    "error" => error,
                    "impact" => "the group was not changed; calling again under the operation is \
                                 safe",
                    "check" => "whether the daemon is out of threads",
                },
            );
            Carried::Ended(Ending::refused(Reason::Cannot))
        }
    }
}

/// The answer to `asked` made as `participant`, and whether it reached the machine it had to be
/// carried to, when it had to be.
fn as_participant(shared: &Arc<Shared>, participant: String, asked: Asked) -> (Reply, bool) {
    let request = proto::MsgRequest {
        caller: Some(msg_request::Caller {
            as_name: Some(participant),
            ..msg_request::Caller::default()
        }),
        request: Some(asked),
    };
    match messages::handle_api(shared, request, FromApi::default(), &|| false) {
        Handled::Reply(reply) => (reply, true),
        Handled::Carrying(carrying) => carrying.run_reaching(shared, &|| false),
    }
}

fn ending(verb: Verb, reply: &Reply, reached: bool) -> Ending {
    let said = match reply.detail.as_deref() {
        Some(proto::answer::Detail::Msg(said)) => Some(said),
        _ => None,
    };
    if reply.outcome != proto::Outcome::Refused {
        let nothing_changed = match said.and_then(|said| said.answer.as_ref()) {
            // Making a group gives no entry's number.
            Some(Answer::Changed(changed)) => verb != Verb::GroupNew && changed.seq.is_none(),
            Some(Answer::Resumed(resumed)) => resumed.already,
            _ => false,
        };
        return if nothing_changed { Ending::done().again() } else { Ending::done() };
    }
    let ending = match said.map_or("", |said| said.refusal.as_str()) {
        "group_exists" | "group_name_clash" => Ending::refused(Reason::Exists),
        "no_such_participant" | "not_a_member" => Ending::refused(Reason::NotMember),
        "not_permitted" | "policy" => Ending::refused(Reason::Policy),
        "bad_name" | "addressed_canvas" | "titled" | "which_participant" | "shadowed"
        | "renamed" | "which_group" => Ending::refused(Reason::Invalid),
        "handing_over" => Ending::refused(Reason::NotReady),
        "unanswered" => Ending::unknown(Reason::Interrupted),
        code if code.ends_with("_unsupported") => Ending::refused(Reason::PeerTooOld),
        // Refused here for being kept elsewhere, and that machine was never asked.
        _ if !reached => Ending::gave_up(Reason::Unreachable),
        "unreachable" => Ending::gave_up(Reason::Unreachable),
        "no_such_group" => Ending::refused(Reason::NoGroup),
        _ => Ending::refused(Reason::Cannot),
    };
    ending.with(Detail::Explanation { message: reply.reason.clone() })
}

/// The change as the request `zeno msg` makes for it.
pub(super) fn request(group: &str, change: &GroupChange) -> Asked {
    let group = group.to_string();
    match change {
        GroupChange::New { members, policy } => {
            let (asked, only) = policy_out(policy);
            Asked::GroupNew(msg_request::GroupNew {
                group,
                policy: (!only.is_empty()).then_some(asked),
                paused: policy.paused.unwrap_or_default(),
                members: members.clone(),
                only,
            })
        }
        GroupChange::Set { policy } => {
            let (policy, only) = policy_out(policy);
            Asked::GroupSet(msg_request::GroupSet { group, policy: Some(policy), only })
        }
        GroupChange::Add { members } => Asked::GroupMembers(msg_request::GroupMembers {
            group,
            add: members.clone(),
            remove: Vec::new(),
        }),
        GroupChange::Remove { members } => Asked::GroupMembers(msg_request::GroupMembers {
            group,
            add: Vec::new(),
            remove: members.clone(),
        }),
        GroupChange::Delete => Asked::GroupDelete(msg_request::GroupDelete { group }),
        GroupChange::Pause => Asked::Pause(msg_request::Pause { group }),
        GroupChange::Resume => Asked::Resume(msg_request::Resume { group }),
    }
}

/// `asked`, which [`request`] made, as it is sent to the machine that keeps the group.
pub(super) fn tried(asked: Asked) -> verb_try::Verb {
    match asked {
        Asked::GroupNew(new) => verb_try::Verb::GroupNew(new),
        Asked::GroupSet(set) => verb_try::Verb::GroupSet(set),
        Asked::GroupMembers(members) => verb_try::Verb::GroupMembers(members),
        Asked::GroupDelete(delete) => verb_try::Verb::GroupDelete(delete),
        Asked::Pause(pause) => verb_try::Verb::Pause(pause),
        Asked::Resume(resume) => verb_try::Verb::Resume(resume),
        _ => unreachable!("only a change to a group is sent as one"),
    }
}

/// The group and change a request another machine's daemon sent asks for. None for one that asks
/// for nothing a verb does.
pub(super) fn requested(asked: Asked) -> Option<(String, GroupChange)> {
    Some(match asked {
        Asked::GroupNew(new) => {
            let policy = policy_in(new.policy.unwrap_or_default(), new.paused, &new.only)?;
            (new.group, GroupChange::New { members: new.members, policy })
        }
        Asked::GroupSet(set) => {
            let policy = policy_in(set.policy.unwrap_or_default(), false, &set.only)?;
            (set.group, GroupChange::Set { policy })
        }
        Asked::GroupMembers(members) => {
            let change = match (members.add, members.remove) {
                (add, remove) if remove.is_empty() => GroupChange::Add { members: add },
                (add, remove) if add.is_empty() => GroupChange::Remove { members: remove },
                _ => return None,
            };
            (members.group, change)
        }
        Asked::GroupDelete(delete) => (delete.group, GroupChange::Delete),
        Asked::Pause(pause) => (pause.group, GroupChange::Pause),
        Asked::Resume(resume) => (resume.group, GroupChange::Resume),
        _ => return None,
    })
}

/// The fields given, as a whole policy and the names of those to take from it.
fn policy_out(fields: &PolicyFields) -> (msg_request::Policy, Vec<String>) {
    let PolicyFields { ring, allow, membership, may_override, delivery, paused } = fields.clone();
    let given = [
        ("ring", ring.is_some()),
        ("allow", allow.is_some()),
        ("membership", membership.is_some()),
        ("may_override", may_override.is_some()),
        ("delivery", delivery.is_some()),
        ("paused", paused.is_some()),
    ];
    let only = given.iter().filter(|(_, given)| *given).map(|(name, _)| (*name).to_string());
    let policy = Policy {
        ring: ring.unwrap_or_default(),
        allow: allow.unwrap_or_default(),
        membership: membership.unwrap_or_default(),
        may_override,
        delivery: delivery.unwrap_or_default(),
        paused: false,
    };
    (messages::policy_of(&policy), only.collect())
}

fn policy_in(policy: msg_request::Policy, paused: bool, only: &[String]) -> Option<PolicyFields> {
    let policy = messages::policy_from(policy, paused);
    let mut fields = PolicyFields::default();
    for field in only {
        match field.as_str() {
            "ring" => fields.ring = Some(policy.ring.clone()),
            "allow" => fields.allow = Some(policy.allow.clone()),
            "membership" => fields.membership = Some(policy.membership.clone()),
            // Absent lets any author ask, which as a field to set is everybody by name.
            "may_override" => {
                let anyone = || vec!["*".to_string()];
                fields.may_override = Some(policy.may_override.clone().unwrap_or_else(anyone));
            }
            "delivery" => fields.delivery = Some(policy.delivery),
            "paused" => fields.paused = Some(policy.paused),
            _ => return None,
        }
    }
    Some(fields)
}
