//! Between zeno-msg's calls across machines and the frames one daemon sends another.

use std::collections::BTreeSet;

use proto::msg_answer;
use proto::peer_call::{self, Call as Called};
use proto::peer_reply::{self, Reply as Replied};
use zeno_daemon_proto as proto;
use zeno_msg::{
    Action, Call, Caught, Change, Entry, Liveness, Member, PostedDelivery, Reach, Refusal, Reply,
    What, ZenoPost,
};

use super::{
    activity_of, answering_from, answering_of, author_kind_from, delivery_from, delivery_of,
    entry_of, member_of, operation_from, operation_of, policy_from, policy_of, reach_of,
};

pub(super) fn call_to(call: &Call) -> Called {
    match call.clone() {
        Call::Find { group } => Called::Find(peer_call::Find { group }),
        Call::Join { name, group, head, was } => {
            Called::Join(peer_call::Join { name, group, head, was })
        }
        Call::Leave { name, group, head } => Called::Leave(peer_call::Leave { name, group, head }),
        Call::Post {
            author,
            group,
            to,
            body,
            delivery,
            no_reply,
            answers,
            recommended,
            answering,
            cursor,
            head,
            require_exact_members,
            operation,
            via_pane,
            about_pane,
        } => Called::Post(peer_call::Post {
            author,
            group,
            to,
            body,
            cursor,
            head,
            require_exact_members,
            delivery: delivery_of(delivery).into(),
            no_reply,
            options: answers,
            recommended,
            answering: answering.as_ref().map(answering_of),
            operation: operation.as_deref().map(operation_of),
            via_pane,
            about_pane,
        }),
        Call::Since { group, after } => Called::Since(peer_call::Since { group, after }),
        Call::Who { group, replica } => Called::Who(peer_call::Who { group, replica }),
        Call::Whom { name } => Called::Whom(peer_call::Whom { name }),
        Call::Zeno { group, to, post, head, replay_only } => Called::Zeno(peer_call::Zeno {
            group,
            to,
            body: post.body,
            head,
            delivery: delivery_of(post.delivery).into(),
            options: post.answers,
            via_plugin: post.via_plugin,
            operation: post.operation.as_ref().map(operation_of),
            replay_only,
            recommended: post.recommended,
            no_reply: post.no_reply,
            helpers_of: post.helpers_of,
            raised: post.raised.map(|raised| peer_call::Raised {
                plugin: raised.plugin,
                source: raised.source,
                operation: raised.operation,
                pane: raised.pane,
                data_json: raised.data_json,
                machine: raised.machine,
            }),
        }),
    }
}

/// The call, or nothing for a replicate or a carried request, which the service does not
/// answer as calls.
pub(super) fn call_from(called: Called) -> Option<Call> {
    Some(match called {
        Called::Find(find) => Call::Find { group: find.group },
        Called::Join(join) => {
            Call::Join { name: join.name, group: join.group, head: join.head, was: join.was }
        }
        Called::Leave(leave) => {
            Call::Leave { name: leave.name, group: leave.group, head: leave.head }
        }
        Called::Post(post) => Call::Post {
            delivery: delivery_from(post.delivery()),
            author: post.author,
            group: post.group,
            to: post.to,
            body: post.body,
            no_reply: post.no_reply,
            answers: post.options,
            recommended: post.recommended,
            answering: post.answering.map(answering_from),
            cursor: post.cursor,
            head: post.head,
            require_exact_members: post.require_exact_members,
            operation: post.operation.map(operation_from).map(Box::new),
            via_pane: post.via_pane,
            about_pane: post.about_pane,
        },
        Called::Since(since) => Call::Since { group: since.group, after: since.after },
        Called::Who(who) => Call::Who { group: who.group, replica: who.replica },
        Called::Whom(whom) => Call::Whom { name: whom.name },
        Called::Zeno(zeno) => Call::Zeno {
            post: ZenoPost {
                delivery: delivery_from(zeno.delivery()),
                body: zeno.body,
                answers: zeno.options,
                via_plugin: zeno.via_plugin,
                operation: zeno.operation.map(operation_from),
                recommended: zeno.recommended,
                no_reply: zeno.no_reply,
                helpers_of: zeno.helpers_of,
                raised: zeno.raised.map(|raised| zeno_msg::Raised {
                    plugin: raised.plugin,
                    source: raised.source,
                    machine: raised.machine,
                    operation: raised.operation,
                    pane: raised.pane,
                    data_json: raised.data_json,
                }),
            },
            group: zeno.group,
            to: zeno.to,
            head: zeno.head,
            replay_only: zeno.replay_only,
        },
        Called::Replicate(_)
        | Called::Carried(_)
        | Called::CanvasPost(_)
        | Called::Forget(_)
        | Called::VerbRecord(_)
        | Called::CheckGuards(_)
        | Called::TabPart(_)
        | Called::ReadCanvas(_)
        | Called::ReadPane(_)
        | Called::History(_)
        | Called::PanePorts(_)
        | Called::ReadType(_)
        | Called::OpenWork(_)
        | Called::EmitCanvas(_)
        | Called::NavigateCanvas(_)
        | Called::BannerAnswers(_) => {
            return None;
        }
    })
}

pub(super) fn caught_to(caught: &Caught) -> proto::Caught {
    proto::Caught {
        group: caught.group.clone(),
        entries: caught.entries.iter().map(entry_of).collect(),
        policy: Some(policy_of(&caught.policy)),
        paused: caught.policy.paused,
        more: caught.more,
        legacy_immediate_posts: caught
            .entries
            .iter()
            .filter_map(|entry| match &entry.what {
                What::Message { delivery, .. }
                    if delivery.delivery.is_none() && delivery.is_immediate() =>
                {
                    Some(entry.seq)
                }
                _ => None,
            })
            .collect(),
    }
}

pub(super) fn caught_from(caught: proto::Caught) -> Caught {
    let legacy: BTreeSet<_> = caught.legacy_immediate_posts.into_iter().collect();
    Caught {
        group: caught.group,
        entries: caught
            .entries
            .into_iter()
            .filter_map(|entry| {
                let immediate = legacy.contains(&entry.number);
                entry_from(entry, immediate)
            })
            .collect(),
        policy: policy_from(caught.policy.unwrap_or_default(), caught.paused),
        more: caught.more,
    }
}

fn entry_from(entry: msg_answer::Entry, legacy_now: bool) -> Option<Entry> {
    use msg_answer::entry::What as Said;
    let what = match entry.what? {
        Said::Post(message) => What::Message {
            author_kind: author_kind_from(message.author_kind()),
            author: message.author,
            to: message.to,
            body: message.body,
            delivery: PostedDelivery::from_replica(
                message
                    .delivery
                    .and_then(|mode| delivery_from(proto::Delivery::try_from(mode).ok()?)),
                message.r#override,
                legacy_now,
            ),
            no_reply: message.no_reply,
            answers: message.options,
            recommended: message.recommended,
            answering: message.answering.map(answering_from),
            via: message.via,
            operation: None,
            via_plugin: message.via_plugin,
            via_pane: message.via_pane.map(Into::into),
            raised: None,
            about_pane: message.about_pane.map(Into::into),
            helpers_of: message.helpers_of.map(Into::into),
        },
        Said::Made(by) => What::Created {
            by,
            initial_policy: entry
                .initial_policy
                .map(|policy| Box::new(policy_from(policy, entry.starts_paused))),
        },
        Said::Joined(who) => What::Joined { who },
        Said::Left(who) => What::Left { who },
        Said::Changed(changed) => {
            let change = match changed.change() {
                msg_answer::entry::Change::SetPolicy => Change::SetPolicy,
                msg_answer::entry::Change::Paused => Change::Paused,
                msg_answer::entry::Change::Resumed => Change::Resumed,
                msg_answer::entry::Change::Unspecified => return None,
            };
            What::Changed {
                by: changed.by,
                change,
                policy: changed.policy.map(|policy| Box::new(policy_from(policy, changed.paused))),
            }
        }
    };
    Some(Entry { seq: entry.number, at_ms: entry.at_ms, what })
}

pub(super) fn reached_to(reached: &[(String, Reach)]) -> Vec<msg_answer::Reached> {
    reached
        .iter()
        .map(|(name, reach)| msg_answer::Reached {
            name: name.clone(),
            reach: reach_of(*reach).into(),
            activity: activity_of(None).into(),
            until: msg_answer::Until::Unspecified.into(),
            held: None,
            outcome_known: false,
        })
        .collect()
}

pub(super) fn reached_from(reached: Vec<msg_answer::Reached>) -> Vec<(String, Reach)> {
    reached
        .into_iter()
        .map(|reached| {
            let reach = reach_from(&reached);
            (reached.name, reach)
        })
        .collect()
}

pub(super) fn reach_from(reached: &msg_answer::Reached) -> Reach {
    match reached.reach() {
        msg_answer::Reach::Woken => Reach::Woken,
        msg_answer::Reach::NextToolCall => Reach::NextToolCall,
        msg_answer::Reach::AlreadyWoken => Reach::AlreadyWoken,
        msg_answer::Reach::Waiting => Reach::Waiting,
        msg_answer::Reach::Deferred => Reach::Deferred,
        msg_answer::Reach::NoAgent => Reach::NoAgent,
        msg_answer::Reach::NoDoorbell => Reach::NoDoorbell,
        msg_answer::Reach::Gone | msg_answer::Reach::Unspecified => Reach::Gone,
        msg_answer::Reach::Unreachable => Reach::Unreachable,
        msg_answer::Reach::Paused => Reach::Paused,
    }
}

fn member_from(member: msg_answer::Member) -> Member {
    let liveness = match member.liveness() {
        msg_answer::Liveness::Alive => Liveness::Alive,
        msg_answer::Liveness::Human => Liveness::Human,
        msg_answer::Liveness::Unreachable => Liveness::Unreachable,
        msg_answer::Liveness::Gone | msg_answer::Liveness::Unspecified => Liveness::Gone,
    };
    let activity = match member.activity() {
        msg_answer::Activity::Unspecified => None,
        msg_answer::Activity::Working => Some(zeno_msg::Activity::Working),
        msg_answer::Activity::Blocked => Some(zeno_msg::Activity::Blocked),
        msg_answer::Activity::Idle => Some(zeno_msg::Activity::Idle),
        msg_answer::Activity::Waiting => Some(zeno_msg::Activity::Waiting),
        msg_answer::Activity::Stuck => Some(zeno_msg::Activity::Stuck),
    };
    Member {
        name: member.name,
        liveness,
        activity,
        groups: member.groups.iter().map(|group| plain(group)).collect(),
        wake_socket: member.wake_socket.as_deref().map(plain),
        pane: member.pane.as_deref().map(plain),
        receives_at_work: member.receives_at_work,
        prompt_unreachable: member.prompt_unreachable,
        state_since_ms: member.state_since_ms,
        unread: member
            .unread
            .into_iter()
            .map(|unread| zeno_msg::Unread {
                group: plain(&unread.group),
                first: unread.first,
                first_at_ms: unread.first_at_ms,
                authors: unread.from.iter().map(|author| plain(author)).collect(),
                why: plain(&unread.why),
            })
            .collect(),
    }
}

/// Text another machine sent that is printed here but names nothing, without anything a
/// terminal would take as a command.
fn plain(text: &str) -> String {
    text.chars().filter(|character| !character.is_control()).collect()
}

pub(super) fn reply_to(reply: Reply) -> Replied {
    match reply {
        Reply::Found(found) => Replied::Found(found),
        Reply::Joined { seq, caught } => {
            Replied::Joined(peer_reply::Joined { seq, caught: Some(caught_to(&caught)) })
        }
        Reply::Left { caught } => Replied::Left(caught_to(&caught)),
        Reply::Posted { seq, reached, caught } => Replied::Posted(peer_reply::Posted {
            seq,
            reached: reached_to(&reached),
            caught: Some(caught_to(&caught)),
        }),
        Reply::Repeated { group, seq } => Replied::Repeated(peer_reply::Repeated { group, seq }),
        Reply::Caught(caught) => Replied::Caught(caught_to(&caught)),
        Reply::Members(members) => Replied::Members(msg_answer::Members {
            members: members.into_iter().map(member_of).collect(),
        }),
        Reply::Named(name) => Replied::Named(peer_reply::Named { name }),
        Reply::Refused { refusal, caught } => {
            let mut refused = refusal_to(&refusal);
            refused.caught = caught.as_ref().map(caught_to);
            Replied::Refused(refused)
        }
    }
}

/// The reply, or nothing for an applied or a carried, which answer a replicate or a carried
/// request rather than a call.
pub(super) fn reply_from(replied: Replied) -> Option<Reply> {
    let caught = |caught: Option<proto::Caught>| caught_from(caught.unwrap_or_default());
    Some(match replied {
        Replied::Found(found) => Reply::Found(found),
        Replied::Joined(joined) => Reply::Joined { seq: joined.seq, caught: caught(joined.caught) },
        Replied::Left(left) => Reply::Left { caught: caught_from(left) },
        Replied::Posted(posted) => Reply::Posted {
            seq: posted.seq,
            reached: reached_from(posted.reached),
            caught: caught(posted.caught),
        },
        Replied::Repeated(repeated) => {
            Reply::Repeated { group: plain(&repeated.group), seq: repeated.seq }
        }
        Replied::Caught(got) => Reply::Caught(caught_from(got)),
        Replied::Members(members) => {
            Reply::Members(members.members.into_iter().map(member_from).collect())
        }
        Replied::Refused(refused) => {
            let caught = refused.caught.clone().map(caught_from);
            Reply::Refused { refusal: refusal_from(refused), caught }
        }
        Replied::Named(named) => Reply::Named(named.name),
        Replied::Applied(_)
        | Replied::Carried(_)
        | Replied::CanvasPosted(_)
        | Replied::VerbRecord(_)
        | Replied::TabPart(_)
        | Replied::CanvasRead(_)
        | Replied::PaneText(_)
        | Replied::HistoryPage(_)
        | Replied::PanePorts(_)
        | Replied::TypeRead(_)
        | Replied::WorkOpened(_)
        | Replied::PaneMatches(_)
        | Replied::CanvasEmitted(_)
        | Replied::CanvasNavigated(_)
        | Replied::BannerAnswers(_) => return None,
    })
}

// One arm per refusal, as `words` is: split up, it would be as long with the table broken apart.
#[allow(clippy::too_many_lines)]
pub(super) fn refusal_to(refusal: &Refusal) -> peer_reply::Refused {
    let mut refused = peer_reply::Refused {
        code: refusal.code().to_string(),
        words: super::words(refusal),
        ..peer_reply::Refused::default()
    };
    match refusal.clone() {
        Refusal::BadName { name }
        | Refusal::NoSuchParticipant { name }
        | Refusal::AddressedCanvas { name } => refused.name = name,
        Refusal::NameInUse { name, wake_socket } => {
            refused.name = name;
            refused.existing = wake_socket.unwrap_or_default();
        }
        Refusal::NameOfPane { name, pane } => {
            refused.name = name;
            refused.existing = pane;
        }
        Refusal::NoSuchGroup { group }
        | Refusal::PairTooLong { group }
        | Refusal::GroupMembersChanged { group }
        | Refusal::GroupExists { group } => refused.group = group,
        Refusal::GroupNameClash { group, existing } => {
            refused.group = group;
            refused.existing = existing;
        }
        Refusal::WhichParticipant { name, candidates }
        | Refusal::Shadowed { name, candidates }
        | Refusal::Renamed { name, panes: candidates }
        | Refusal::Titled { name, panes: candidates } => {
            refused.name = name;
            refused.candidates = candidates;
        }
        Refusal::Unreachable { group, machine }
        | Refusal::Unanswered { group, machine }
        | Refusal::KeptElsewhere { group, machine } => {
            refused.group = group;
            refused.machine = machine;
        }
        Refusal::HumanElsewhere { machine, calls_us } => {
            refused.machine = machine;
            refused.name = calls_us;
        }
        Refusal::NotAllowed { addressee, group, allowed } => {
            refused.name = addressee;
            refused.group = group;
            refused.candidates = allowed;
        }
        Refusal::Policy { group, may_override } => {
            refused.group = group;
            refused.candidates = may_override;
        }
        Refusal::NotPermitted { name, group, action, permitted } => {
            refused.name = name;
            refused.group = group;
            refused.action = action_to(action).to_string();
            refused.candidates = permitted;
        }
        Refusal::NotAParticipant { name } => refused.name = name.unwrap_or_default(),
        Refusal::NotAMember { name, group, permitted, joins: _ } => {
            refused.name = name;
            refused.group = group;
            refused.candidates = permitted.unwrap_or_default();
        }
        Refusal::AddresseeNotInGroup { name, group } => {
            refused.name = name;
            refused.group = group;
        }
        Refusal::WhichGroup { candidates } => refused.candidates = candidates,
        Refusal::Unchecked { group, machines } => {
            refused.group = group;
            refused.candidates = machines;
        }
        Refusal::Unread { group, count } => {
            refused.group = group;
            refused.count = count;
        }
        Refusal::OperationReused { id } => refused.existing = id,
        Refusal::PastNewest { group, through, newest } => {
            refused.group = group;
            refused.count = through;
            refused.existing = newest.to_string();
        }
        Refusal::BodyTooLarge { bytes } => refused.count = bytes as u64,
        Refusal::TooManyAnswers { count } => refused.count = count as u64,
        Refusal::AnswerTooLong { answer } | Refusal::BadAnswer { answer } => {
            refused.existing = answer;
        }
        Refusal::NoSuchQuestion { group, question } => {
            refused.group = group;
            refused.count = question;
        }
        Refusal::NotOffered { group, question, answer, answers } => {
            refused.group = group;
            refused.count = question;
            refused.existing = answer;
            refused.candidates = answers;
        }
        Refusal::RecommendedNotOffered { recommended, answers } => {
            refused.existing = recommended;
            refused.candidates = answers;
        }
        Refusal::NotAskedOf { name, group, question } => {
            refused.name = name;
            refused.group = group;
            refused.count = question;
        }
        Refusal::AlreadyAnswered { group, question, by, answer } => {
            refused.name = by;
            refused.group = group;
            refused.count = question;
            refused.existing = answer;
        }
        Refusal::Store { error } => refused.existing = error,
        Refusal::AddressedSelf
        | Refusal::OperationNotFound
        | Refusal::NoGroup
        | Refusal::EmptyBody
        | Refusal::AnswerOffersAnswers => {}
    }
    refused
}

/// The refusal a code names, with the fields it carries. A code this build does not know - a
/// newer daemon's - keeps the other daemon's own words. Every field is printed here, so none
/// keeps what a terminal would take as a command.
fn refusal_from(refused: peer_reply::Refused) -> Refusal {
    let peer_reply::Refused {
        code,
        words,
        name,
        group,
        machine,
        count,
        existing,
        candidates,
        action,
        ..
    } = refused;
    let (words, name, group, machine) =
        (plain(&words), plain(&name), plain(&group), plain(&machine));
    let (existing, candidates) =
        (plain(&existing), candidates.iter().map(|name| plain(name)).collect());
    let optional = |text: String| (!text.is_empty()).then_some(text);
    match code.as_str() {
        "bad_name" => Refusal::BadName { name },
        "name_in_use" => Refusal::NameInUse { name, wake_socket: optional(existing) },
        "name_of_pane" => Refusal::NameOfPane { name, pane: existing },
        "no_such_group" => Refusal::NoSuchGroup { group },
        "group_name_clash" => Refusal::GroupNameClash { group, existing },
        "pair_too_long" => Refusal::PairTooLong { group },
        "no_such_participant" => Refusal::NoSuchParticipant { name },
        "which_participant" => Refusal::WhichParticipant { name, candidates },
        "shadowed" => Refusal::Shadowed { name, candidates },
        "renamed" => Refusal::Renamed { name, panes: candidates },
        "titled" => Refusal::Titled { name, panes: candidates },
        "unreachable" => Refusal::Unreachable { group, machine },
        "unanswered" => Refusal::Unanswered { group, machine },
        "kept_elsewhere" => Refusal::KeptElsewhere { group, machine },
        "human_elsewhere" => Refusal::HumanElsewhere { machine, calls_us: name },
        "not_allowed" => Refusal::NotAllowed { addressee: name, group, allowed: candidates },
        "policy" => Refusal::Policy { group, may_override: candidates },
        "not_permitted" if let Some(action) = action_from(&action) => {
            Refusal::NotPermitted { name, group, action, permitted: candidates }
        }
        "group_exists" => Refusal::GroupExists { group },
        "not_a_participant" => Refusal::NotAParticipant { name: optional(name) },
        // No candidates is a policy that lets the name join, or a daemon that predates saying.
        "not_a_member" => {
            let permitted = (!candidates.is_empty()).then_some(candidates);
            Refusal::NotAMember { name, group, permitted, joins: false }
        }
        "addressee_not_in_group" => Refusal::AddresseeNotInGroup { name, group },
        "addressed_self" => Refusal::AddressedSelf,
        "addressed_canvas" => Refusal::AddressedCanvas { name },
        "no_group" => Refusal::NoGroup,
        "which_group" => Refusal::WhichGroup { candidates },
        "group_members_changed" => Refusal::GroupMembersChanged { group },
        "unchecked" => Refusal::Unchecked { group, machines: candidates },
        "unread" => Refusal::Unread { group, count },
        "empty_body" => Refusal::EmptyBody,
        "body_too_large" => {
            Refusal::BodyTooLarge { bytes: usize::try_from(count).unwrap_or(usize::MAX) }
        }
        "too_many_answers" => {
            Refusal::TooManyAnswers { count: usize::try_from(count).unwrap_or(usize::MAX) }
        }
        "answer_too_long" => Refusal::AnswerTooLong { answer: existing },
        "bad_answer" => Refusal::BadAnswer { answer: existing },
        "answer_offers_answers" => Refusal::AnswerOffersAnswers,
        "no_such_question" => Refusal::NoSuchQuestion { group, question: count },
        "not_offered" => {
            Refusal::NotOffered { group, question: count, answer: existing, answers: candidates }
        }
        "recommended_not_offered" => {
            Refusal::RecommendedNotOffered { recommended: existing, answers: candidates }
        }
        "not_asked_of" => Refusal::NotAskedOf { name, group, question: count },
        "already_answered" => {
            Refusal::AlreadyAnswered { group, question: count, by: name, answer: existing }
        }
        "operation_reused" => Refusal::OperationReused { id: existing },
        "operation_not_found" => Refusal::OperationNotFound,
        "past_newest" => {
            Refusal::PastNewest { group, through: count, newest: existing.parse().unwrap_or(0) }
        }
        "store" => Refusal::Store { error: existing },
        _ => Refusal::Store { error: format!("the other machine refused this: {words}") },
    }
}

fn action_to(action: Action) -> &'static str {
    match action {
        Action::Join => "join",
        Action::Leave => "leave",
        Action::Add => "add",
        Action::Remove => "remove",
        Action::SetPolicy => "set_policy",
        Action::Pause => "pause",
        Action::Resume => "resume",
        Action::Delete => "delete",
        Action::Make => "make",
        Action::Strand => "strand",
    }
}

fn action_from(action: &str) -> Option<Action> {
    Some(match action {
        "join" => Action::Join,
        "leave" => Action::Leave,
        "add" => Action::Add,
        "remove" => Action::Remove,
        "set_policy" => Action::SetPolicy,
        "pause" => Action::Pause,
        "resume" => Action::Resume,
        "delete" => Action::Delete,
        "make" => Action::Make,
        "strand" => Action::Strand,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refusal crosses the link as fields, and comes back as the same refusal, so the asker
    /// words it with its own names.
    #[test]
    fn every_refusal_crosses_the_link_intact() {
        let refusals = [
            Refusal::BadName { name: "a b".into() },
            Refusal::NameInUse { name: "a".into(), wake_socket: Some("/tmp/a.sock".into()) },
            Refusal::NameOfPane { name: "otter".into(), pane: "p1".into() },
            Refusal::NoSuchGroup { group: "g".into() },
            Refusal::GroupNameClash { group: "G".into(), existing: "g".into() },
            Refusal::PairTooLong { group: "a+b".into() },
            Refusal::NoSuchParticipant { name: "a".into() },
            Refusal::WhichParticipant { name: "a".into(), candidates: vec!["a@x".into()] },
            Refusal::Shadowed { name: "a".into(), candidates: vec!["p1".into()] },
            Refusal::Renamed { name: "kelp".into(), panes: vec!["\"A\" (otter, p1)".into()] },
            Refusal::Titled { name: "BUILD LEAD".into(), panes: vec!["p1".into(), "p2".into()] },
            Refusal::Unreachable { group: "g@x".into(), machine: "x".into() },
            Refusal::Unanswered { group: "g@x".into(), machine: "x".into() },
            Refusal::KeptElsewhere { group: "g@x".into(), machine: "x".into() },
            Refusal::HumanElsewhere { machine: "x".into(), calls_us: "y".into() },
            Refusal::NotAllowed {
                addressee: "b".into(),
                group: "g".into(),
                allowed: vec!["director".into(), "@human".into()],
            },
            Refusal::Policy { group: "g".into(), may_override: vec!["director".into()] },
            Refusal::NotPermitted {
                name: "b".into(),
                group: "g".into(),
                action: Action::SetPolicy,
                permitted: vec!["director".into()],
            },
            Refusal::NotPermitted {
                name: "planner".into(),
                group: "g".into(),
                action: Action::Make,
                permitted: vec!["director".into(), "@human".into()],
            },
            Refusal::NotPermitted {
                name: "planner".into(),
                group: "g".into(),
                action: Action::Strand,
                permitted: vec!["director".into(), "@human".into()],
            },
            Refusal::GroupExists { group: "g".into() },
            Refusal::NotAParticipant { name: Some("a".into()) },
            Refusal::NotAMember {
                name: "a".into(),
                group: "g".into(),
                permitted: None,
                joins: false,
            },
            Refusal::NotAMember {
                name: "a".into(),
                group: "g".into(),
                permitted: Some(vec!["director".into(), "@human".into()]),
                joins: false,
            },
            Refusal::AddresseeNotInGroup { name: "a".into(), group: "g".into() },
            Refusal::AddressedSelf,
            Refusal::AddressedCanvas { name: "sage".into() },
            Refusal::NoGroup,
            Refusal::WhichGroup { candidates: vec!["g".into(), "h".into()] },
            Refusal::GroupMembersChanged { group: "g".into() },
            Refusal::Unread { group: "g".into(), count: 2 },
            Refusal::EmptyBody,
            Refusal::BodyTooLarge { bytes: 9 },
            Refusal::TooManyAnswers { count: 7 },
            Refusal::AnswerTooLong { answer: "a long answer".into() },
            Refusal::BadAnswer { answer: "Yes".into() },
            Refusal::AnswerOffersAnswers,
            Refusal::RecommendedNotOffered {
                recommended: "Maybe".into(),
                answers: vec!["Yes".into(), "No".into()],
            },
            Refusal::NoSuchQuestion { group: "g".into(), question: 4 },
            Refusal::NotOffered {
                group: "g".into(),
                question: 4,
                answer: "Maybe".into(),
                answers: vec!["Yes".into(), "No".into()],
            },
            Refusal::NotAskedOf { name: "b".into(), group: "g".into(), question: 4 },
            Refusal::AlreadyAnswered {
                group: "g".into(),
                question: 4,
                by: "@human".into(),
                answer: "Yes".into(),
            },
            Refusal::OperationNotFound,
            Refusal::Store { error: "full".into() },
        ];
        for refusal in refusals {
            assert_eq!(refusal_from(refusal_to(&refusal)), refusal);
        }
    }

    /// A join that puts a name in a pane's place says which pane, and one that does not says
    /// nothing, which an older daemon's join also says.
    #[test]
    fn a_join_crosses_the_link_with_the_member_it_replaces() {
        for was in [None, Some("p9".to_string())] {
            let call = Call::Join { name: "tracer".into(), group: "g".into(), head: 4, was };
            assert_eq!(call_from(call_to(&call)), Some(call));
        }
    }

    /// A forwarded post keeps the answers it offers and the one it picks, which the group's home
    /// holds the reply to, the answer it recommends, whether it wants no reply, the program
    /// that made it with its operation id, and the pane that posted it as the human.
    #[test]
    fn a_post_crosses_the_link_with_its_answers_and_operation() {
        let call = Call::Post {
            author: "a".into(),
            group: "g".into(),
            to: vec!["@human".into()],
            body: "Answer: Yes".into(),
            delivery: None,
            no_reply: true,
            answers: vec!["Again?".into()],
            recommended: Some("Again?".into()),
            answering: Some(zeno_msg::Answering { question: 4, answer: "Yes".into() }),
            cursor: 6,
            head: 7,
            require_exact_members: true,
            operation: Some(Box::new(zeno_msg::Operation {
                client: "lookout".into(),
                id: "x".into(),
                asked: 9,
            })),
            via_pane: Some("p29te12q4t".into()),
            about_pane: Some("p29te12q4u".into()),
        };
        assert_eq!(call_from(call_to(&call)), Some(call));
        let repeated = Reply::Repeated { group: "g".into(), seq: 4 };
        assert_eq!(reply_from(reply_to(repeated.clone())), Some(repeated));
    }

    /// A plugin's notice keeps the plugin and its submission, by which the home answers a retry.
    #[test]
    fn a_plugins_notice_crosses_the_link_with_its_operation() {
        let call = Call::Zeno {
            group: "g".into(),
            to: vec!["b".into()],
            post: ZenoPost {
                body: "x".into(),
                delivery: Some(zeno_msg::Delivery::Now),
                answers: vec!["Yes".into()],
                via_plugin: Some("nudger".into()),
                operation: Some(zeno_msg::Operation {
                    client: "nudger".into(),
                    id: "17".into(),
                    asked: 9,
                }),
                recommended: Some("Yes".into()),
                no_reply: true,
                helpers_of: Some("closed-parent".into()),
                raised: Some(zeno_msg::Raised {
                    plugin: "nudger".into(),
                    source: "local".into(),
                    machine: None,
                    operation: "nudge:p1".into(),
                    pane: Some("p1".into()),
                    data_json: r#"{"limit":3}"#.into(),
                }),
            },
            head: 3,
            replay_only: true,
        };
        assert_eq!(call_from(call_to(&call)), Some(call));
    }

    #[test]
    fn a_caught_group_crosses_the_link_intact() {
        let caught = Caught {
            group: "review".into(),
            policy: zeno_msg::Policy::default(),
            more: true,
            entries: vec![
                Entry {
                    seq: 4,
                    at_ms: 9,
                    what: What::Message {
                        author: "a".into(),
                        to: vec!["b".into()],
                        body: "x".into(),
                        delivery: PostedDelivery::assigned(
                            zeno_msg::Delivery::Now,
                            zeno_msg::Delivery::WhenIdle,
                        ),
                        no_reply: true,
                        answers: vec!["Yes".into(), "No".into()],
                        recommended: Some("No".into()),
                        answering: None,
                        via: None,
                        operation: None,
                        via_plugin: Some("compaction".into()),
                        via_pane: None,
                        raised: None,
                        about_pane: Some("p29te12q4t".into()),
                        helpers_of: Some("closed-parent".into()),
                        author_kind: Some(zeno_msg::AuthorKind::Canvas),
                    },
                },
                Entry {
                    seq: 7,
                    at_ms: 12,
                    what: What::Message {
                        author: "b".into(),
                        to: vec!["a".into()],
                        body: "Answer: Yes".into(),
                        delivery: PostedDelivery::default(),
                        no_reply: false,
                        answers: Vec::new(),
                        recommended: None,
                        answering: Some(zeno_msg::Answering { question: 4, answer: "Yes".into() }),
                        via: Some("lookout".into()),
                        operation: None,
                        via_plugin: None,
                        via_pane: Some("p29te12q4t".into()),
                        raised: None,
                        about_pane: None,
                        helpers_of: None,
                        author_kind: None,
                    },
                },
                Entry {
                    seq: 5,
                    at_ms: 10,
                    what: What::Changed { by: "a".into(), change: Change::Paused, policy: None },
                },
                // An empty ring set is a policy, and has to arrive as one rather than as none.
                Entry {
                    seq: 6,
                    at_ms: 11,
                    what: What::Changed {
                        by: "a".into(),
                        change: Change::SetPolicy,
                        policy: Some(Box::new(zeno_msg::Policy {
                            ring: std::collections::BTreeMap::new(),
                            ..zeno_msg::Policy::default()
                        })),
                    },
                },
            ],
        };
        assert_eq!(caught_from(caught_to(&caught)), caught);
    }
}
