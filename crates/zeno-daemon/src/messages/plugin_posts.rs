//! The messages a plugin has Zeno post, as `@zeno` (`docs/lua-plugins.md`, section 4.5;
//! `docs/contracts.md`, sections 4 and 5.4), carried out on the `plugin-intents` thread.
//!
//! A post is stored and rung here, and the intent is done then. Telling the other machines with
//! members in the group waits on each machine's link, so it is handed to a thread per machine,
//! `plugin-carry-<machine>`, and the intents queued behind it never wait on a slow link. A post
//! for a group kept on another machine is asked of that machine on its thread, and ends when it
//! answers. The next post for that machine is asked only then, because a daemon answers each call
//! on a thread of its own, so two in flight at once could be posted in either order.
//!
//! Guards are checked under the session lock, which is let go before the messaging lock is
//! taken: a post takes the messaging lock, and an agent's report is handled under the session's,
//! so a post made while the session is held would order the two locks both ways.

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, Weak};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_lua::host::Activity as PaneActivity;
use zeno_msg::{
    Activity, Away, Call, Delivery, HUMAN, Member, Operation, Posted, Presence, Raised, Refusal,
    Ringable, Tell, ZenoPost, is_human, split_machine,
};

use super::notices::{Unposted, UnpostedKind, post_at_home};
use super::presence::Panes;
use super::{Messages, peer, ring, storing, storing_checked, words};
use zeno_daemon_proto::version;

use crate::clock;
use crate::session::Shared;
use zeno_verbs::{Episode, Holding as HoldingGuard, Scalar};

/// How a plugin's message came out at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Said {
    Done,
    /// Asked of `machine`, the group's home or the machine that finds whom it is for; `ended` is
    /// called once it answers.
    Asked {
        machine: String,
    },
    Refused(&'static str),
}

/// How the home of a group kept elsewhere answered a plugin's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answered {
    Posted,
    Refused(&'static str),
    /// Its answer to this call never came: it may have posted the message all the same.
    Lost(Box<Away>),
}

impl Answered {
    fn after_replay(self, guard: Option<&'static str>) -> Self {
        match (self, guard) {
            (Self::Refused("operation_not_found"), Some(guard)) => Self::Refused(guard),
            (answered, _) => answered,
        }
    }
}

/// Called once the home of a group kept elsewhere has answered.
pub(crate) type Ended = Box<dyn FnOnce(Answered) + Send>;

/// A plugin's `Post`.
pub(crate) struct Post<'a> {
    pub(crate) plugin: &'a str,
    pub(crate) submission: u64,
    pub(crate) to: &'a [String],
    pub(crate) group: Option<&'a str>,
    /// With no `group`: the participants whose conversation the post goes in.
    pub(crate) between: &'a [String],
    pub(crate) body: &'a str,
    pub(crate) delivery: Option<Delivery>,
    pub(crate) options: &'a [String],
    pub(crate) said: Also<'a>,
    pub(crate) expect_holding: Option<&'a HoldingGuard>,
    pub(crate) delivery_key: Option<&'a str>,
    pub(crate) unless_busy: bool,
    /// What was sent of it before, when no answer came: the home it went to may have the post
    /// already, whatever its guard says now and wherever it would go now.
    pub(crate) first: Option<&'a Away>,
}

/// What a plugin's post says beside its body and options.
#[derive(Clone, Copy, Default)]
pub(crate) struct Also<'a> {
    pub(crate) recommended: Option<&'a str>,
    pub(crate) no_reply: bool,
    /// What a tracked post keeps for the person's answer.
    pub(crate) raised: Option<&'a Raised>,
}

/// Posts a plugin's message: to the one recipient alone when it names no group, or in its
/// group. What the post expects of the pane it is about is checked by whoever carries the verb
/// out, before this is called.
pub(crate) fn post(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    post: &Post<'_>,
    ended: Ended,
) -> Said {
    let keyed_holding = post.expect_holding.as_ref().filter(|_| post.delivery_key.is_some());
    let body = if keyed_holding.is_some() { "" } else { post.body };
    let mut scope = format!("{:?}/{:?}/{:?}", post.group, post.to, post.delivery);
    if let Some(holding) = keyed_holding {
        use std::fmt::Write as _;
        let _ = write!(scope, "/{:?}/{}", holding.member, holding.first);
    }
    let said = ZenoPost {
        body: post.body.to_string(),
        delivery: post.delivery,
        answers: post.options.to_vec(),
        via_plugin: Some(post.plugin.to_string()),
        operation: Some(with_key(
            under(post.plugin, post.submission, body, post.options),
            post.delivery_key,
            &scope,
        )),
        recommended: post.said.recommended.map(str::to_string),
        no_reply: post.said.no_reply,
        raised: post.said.raised.cloned(),
        helpers_of: None,
    };
    if said.check().is_err() {
        return Said::Refused("invalid");
    }
    if let Some(first) = post.first {
        return post_again(shared, carriers, first, post.unless_busy, said, ended);
    }
    if let Some(raised) = post.said.raised
        && post.group.is_none()
        && post.expect_holding.is_none()
        && !post.unless_busy
        && matches!(post.to, [to] if to == HUMAN)
        && let [one, other] = post.between
        && let Some(party) = match (one.as_str(), other.as_str()) {
            (HUMAN, party) | (party, HUMAN) if party != HUMAN => Some(party),
            _ => None,
        }
    {
        return post_to_pair(shared, carriers, post.plugin, party, raised, said, ended);
    }
    let shared_between = match post.group {
        None if !post.between.is_empty() => {
            let panes = Panes::of(shared);
            let found = shared.messages().service.conversation_shared(post.between, &panes);
            let Some(found) = found else {
                return post_between_strangers(shared, carriers, post, &said);
            };
            Some(found)
        }
        _ => None,
    };
    let Some(group) = post.group.or(shared_between.as_deref()) else {
        if post.expect_holding.is_some() || post.unless_busy {
            return Said::Refused("invalid");
        }
        let [pane] = post.to else { return Said::Refused("invalid") };
        if let Some(refused) = unreachable(shared, pane) {
            return refused;
        }
        let panes = Panes::of(shared);
        return posted_here(shared, carriers, post.plugin, &panes, |service, now_ms| {
            service.tell_alone_as_zeno(pane, &said, &panes, now_ms)
        });
    };
    let panes = Panes::of(shared);
    let to = {
        let messages = shared.messages();
        let meant = |name: &String| messages.service.member_meant(group, name, &panes);
        let to: Result<Vec<String>, Refusal> = post.to.iter().map(meant).collect();
        match to {
            Ok(to) => to,
            Err(refusal) => return refused(post.plugin, &refusal),
        }
    };
    if post.expect_holding.is_some() || post.unless_busy {
        let [recipient] = to.as_slice() else { return Said::Refused("invalid") };
        if post.expect_holding.is_some_and(|holding| holding.group != group) {
            return Said::Refused("invalid");
        }
        return GuardedPost {
            group: group.to_string(),
            recipient: recipient.clone(),
            expect_holding: post.expect_holding.cloned(),
            unless_busy: post.unless_busy,
            first: None,
            said,
        }
        .submit(shared, carriers, ended);
    }
    let routed = shared.messages().service.route_zeno(group, &to, &said);
    match routed {
        Ok(Some(away)) => queue_home(shared, carriers, ToHome::new(away, &said), ended),
        Ok(None) => posted_here(shared, carriers, post.plugin, &panes, |service, now_ms| {
            service.post_as_zeno(group, to.clone(), &said, &panes, now_ms)
        }),
        Err(refusal) => refused(post.plugin, &refusal),
    }
}

fn post_to_pair(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    plugin: &str,
    party: &str,
    raised: &Raised,
    mut said: ZenoPost,
    ended: Ended,
) -> Said {
    let orphan = raised.pane.as_deref().and_then(|pane| {
        let mut facts = shared.lock().guard_facts(pane)?;
        let orphan = facts.episodes.remove(&Episode::Orphan)?;
        let matches_parent =
            matches!(orphan.fields.get("parent"), Some(Scalar::Text(parent)) if parent == party);
        matches_parent.then_some(orphan)
    });
    let called = match orphan.as_ref().and_then(|orphan| orphan.fields.get("parent_label")) {
        Some(Scalar::Text(label)) => Some(label.as_str()),
        _ => None,
    };
    if orphan.is_some() && plugin == "helpers" && raised.source == "builtin" {
        said.helpers_of = Some(party.to_string());
    }
    // The pair may already talk on the person's machine. A new pair can start here, and an
    // orphan's record supplies the closed parent's callsign when it never took part in messages.
    let panes = Panes::of(shared);
    let routed = shared.messages().service.route_tell_as_zeno(HUMAN, party, called, &said, &panes);
    match routed {
        Ok(Some(away)) => queue_home(shared, carriers, ToHome::new(away, &said), ended),
        Ok(None) => posted_here(shared, carriers, plugin, &panes, |service, now_ms| {
            service.tell_as_zeno(HUMAN, party, called, &said, &panes, now_ms)
        }),
        Err(refusal) => refused(plugin, &refusal),
    }
}

/// Posts where the participants named share no conversation: theirs is made with the post, once
/// nothing the post asked for can refuse it, so that a refused post leaves no group behind.
fn post_between_strangers(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    post: &Post<'_>,
    said: &ZenoPost,
) -> Said {
    // Nobody holds a post in a conversation that is yet to be made.
    if post.expect_holding.is_some() {
        return Said::Refused("holding_changed");
    }
    let panes = Panes::of(shared);
    if post.unless_busy {
        let [recipient] = post.to else { return Said::Refused("invalid") };
        let mut messages = shared.messages();
        let recipient = messages.service.party_named(recipient, &panes);
        // A machine that has never heard of the conversation cannot say who is in it.
        if split_machine(&recipient).is_some() && !is_human(&recipient) {
            return Said::Refused("out_of_reach");
        }
        let now_ms = clock::now_ms();
        let (service, delivery) = (&messages.service, post.delivery);
        if !recipient_can_hear(service, &panes, &recipient, None, None, delivery, now_ms) {
            return Said::Refused("recipient_busy");
        }
    }
    if !addressed_within(shared, post.to, post.between) {
        return Said::Refused("not_member");
    }
    posted_here(shared, carriers, post.plugin, &panes, |service, now_ms| {
        service.post_between_as_zeno(post.between, post.to, said, &panes, now_ms)
    })
}

/// Whether everyone a post is `to` is among the participants it is `between`.
pub(crate) fn addressed_within(shared: &Arc<Shared>, to: &[String], between: &[String]) -> bool {
    let panes = Panes::of(shared);
    let mut messages = shared.messages();
    let mut party = |name: &String| messages.service.party_named(name, &panes);
    let between: Vec<String> = between.iter().map(&mut party).collect();
    to.iter().all(|name| between.contains(&party(name)))
}

/// Sends a post again to the home it was `first` sent to, and nowhere else: "not posted" from any
/// other home would not be about this post.
fn post_again(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    first: &Away,
    unless_busy: bool,
    said: ZenoPost,
    ended: Ended,
) -> Said {
    if unless_busy
        && let Call::Zeno { to, .. } = &first.call
        && let [recipient] = to.as_slice()
    {
        return GuardedPost {
            group: format!("{}@{}", first.call.group(), first.machine),
            recipient: recipient.clone(),
            expect_holding: None,
            unless_busy,
            first: Some(first.clone()),
            said,
        }
        .submit_to_home(shared, carriers, ended);
    }
    let mut away = first.clone();
    set_replay_only(&mut away, false);
    let post = ToHome { sent_before: true, ..ToHome::new(away, &said) };
    queue_home(shared, carriers, post, ended)
}

struct GuardedPost {
    group: String,
    recipient: String,
    expect_holding: Option<HoldingGuard>,
    unless_busy: bool,
    first: Option<Away>,
    said: ZenoPost,
}

impl GuardedPost {
    fn submit(self, shared: &Arc<Shared>, carriers: &Carriers, ended: Ended) -> Said {
        let kept_elsewhere = shared.messages().service.home_of(&self.group).is_some();
        if kept_elsewhere {
            return self.submit_to_home(shared, carriers, ended);
        }
        let watched = {
            let messages = shared.messages();
            match messages.service.zeno_post_saved(&self.said, clock::now_ms()) {
                Ok(Some(_)) => return Said::Done,
                Err(refusal) => {
                    return refused(self.said.via_plugin.as_deref().unwrap_or(""), &refusal);
                }
                Ok(None) => {}
            }
            if let Some(guard) = &self.expect_holding {
                let Some(held) = messages.holdings.expected(guard) else {
                    return Said::Refused("holding_changed");
                };
                (!held.stale)
                    .then(|| split_machine(&guard.member).map(|(_, machine)| machine.to_string()))
                    .flatten()
            } else {
                None
            }
        };
        let machine = watched.clone().or_else(|| {
            self.unless_busy
                .then(|| split_machine(&self.recipient).map(|(_, machine)| machine.to_string()))
                .flatten()
        });
        let Some(machine) = machine else { return self.store(shared, None, None) };
        let checking = machine.clone();
        let job = Box::new(move |shared: &Arc<Shared>| {
            let saying = self.check_elsewhere(shared, watched.is_some());
            match saying {
                Said::Done => ended(Answered::Posted),
                Said::Refused(reason) => ended(Answered::Refused(reason)),
                Said::Asked { .. } => unreachable!("writing at the group home is synchronous"),
            }
        });
        if carriers.queue(shared, &checking, job) {
            Said::Asked { machine }
        } else {
            Said::Refused("unreachable")
        }
    }

    /// Posts in a group kept on another machine, whose copy of a holding this one cannot check.
    fn submit_to_home(self, shared: &Arc<Shared>, carriers: &Carriers, ended: Ended) -> Said {
        if self.expect_holding.is_some() {
            return Said::Refused("kept_elsewhere");
        }
        // A person is judged by what their home said of its windows, with nobody to ask.
        let asked_of = split_machine(&self.recipient).filter(|_| !is_human(&self.recipient));
        if asked_of.is_none() {
            let rejected = self.recipient_busy(shared, None);
            return match self.routed_home(shared, rejected) {
                Ok(away) => {
                    queue_home(shared, carriers, self.to_home(away), replayed(rejected, ended))
                }
                Err(reason) => Said::Refused(reason),
            };
        }
        let home = match &self.first {
            Some(first) => Some(first.machine.clone()),
            None => shared.messages().service.home_of(&self.group),
        };
        let Some(machine) = home else { return Said::Refused("cannot") };
        // On the home's thread and not the recipient's, which keeps it in order with other posts
        // for that home.
        let asked = machine.clone();
        let job = Box::new(move |shared: &Arc<Shared>| {
            let rejected = match super::busy::member_there(shared, &self.recipient, &self.group) {
                Some(recipient) => self.recipient_busy(shared, Some(&recipient)),
                None => Some("out_of_reach"),
            };
            match self.routed_home(shared, rejected) {
                Ok(away) => ask_home(shared, &self.to_home(away), replayed(rejected, ended)),
                Err(reason) => ended(Answered::Refused(reason)),
            }
        });
        if carriers.queue(shared, &asked, job) {
            Said::Asked { machine }
        } else {
            Said::Refused("unreachable")
        }
    }

    fn to_home(&self, away: Away) -> ToHome {
        let sent_before = self.first.is_some();
        ToHome { sent_before, ..ToHome::new(away, &self.said) }
    }

    /// The post as its group's home is asked for it. One its guard `rejected` goes only as a
    /// retry, to be answered from a post the home already has.
    fn routed_home(
        &self,
        shared: &Shared,
        rejected: Option<&'static str>,
    ) -> Result<Away, &'static str> {
        if let Some(mut away) = self.first.clone() {
            set_replay_only(&mut away, rejected.is_some());
            return Ok(away);
        }
        if let Some(reason) = rejected {
            return Err(reason);
        }
        let to = std::slice::from_ref(&self.recipient);
        let routed = shared.messages().service.route_zeno(&self.group, to, &self.said);
        match routed {
            Ok(Some(away)) => Ok(away),
            Ok(None) => Err("cannot"),
            Err(refusal) => Err(refusal_word(self.said.via_plugin.as_deref(), &refusal)),
        }
    }

    fn recipient_busy(&self, shared: &Shared, recipient: Option<&Member>) -> Option<&'static str> {
        let panes = Panes::of(shared);
        let messages = shared.messages();
        let service = &messages.service;
        let delivery = self.said.delivery.or_else(|| service.group_delivery(&self.group));
        let now_ms = clock::now_ms();
        let group = Some(self.group.as_str());
        (!recipient_can_hear(service, &panes, &self.recipient, recipient, group, delivery, now_ms))
            .then_some("recipient_busy")
    }

    fn check_elsewhere(&self, shared: &Arc<Shared>, watching: bool) -> Said {
        let watched = self
            .expect_holding
            .as_ref()
            .filter(|_| watching)
            .map(|guard| super::busy::member_there(shared, &guard.member, &self.group));
        let recipient = if self.unless_busy && split_machine(&self.recipient).is_some() {
            super::busy::member_there(shared, &self.recipient, &self.group)
        } else {
            None
        };
        if matches!(watched, Some(None)) {
            return Said::Refused("unreachable");
        }
        if self.unless_busy && split_machine(&self.recipient).is_some() && recipient.is_none() {
            return Said::Refused("out_of_reach");
        }
        self.store(shared, watched.flatten().as_ref(), recipient.as_ref())
    }

    fn store(
        &self,
        shared: &Arc<Shared>,
        remote: Option<&Member>,
        recipient: Option<&Member>,
    ) -> Said {
        let panes = Panes::of(shared);
        let reject = |reason: &str| super::refused_as("", reason, reason);
        let stored = storing_checked(shared, &panes, None, |messages| {
            let now_ms = clock::now_ms();
            let service = &messages.service;
            if let Some(posted) = service
                .zeno_post_saved(&self.said, now_ms)
                .map_err(|error| super::refused("", &error))?
            {
                return Ok(posted);
            }
            if let Some(guard) = &self.expect_holding {
                let held =
                    messages.holdings.expected(guard).ok_or_else(|| reject("holding_changed"))?;
                if !held.authors.contains(&self.recipient)
                    || !service.waits_on(&self.group, &guard.member, guard.first)
                    || !self.still_unread(held, guard, service, &panes, remote)
                {
                    return Err(reject("holding_changed"));
                }
            }
            let delivery = self.said.delivery.or_else(|| service.group_delivery(&self.group));
            if self.unless_busy
                && !recipient_can_hear(
                    service,
                    &panes,
                    &self.recipient,
                    recipient,
                    Some(&self.group),
                    delivery,
                    now_ms,
                )
            {
                return Err(reject("recipient_busy"));
            }
            messages
                .service
                .post_as_zeno(&self.group, vec![self.recipient.clone()], &self.said, &panes, now_ms)
                .map_err(|error| super::refused("", &error))
        });
        match stored {
            Ok((posted, _)) => {
                log::info(
                    "msg.plugin.posted",
                    fields! { "plugin" => self.said.via_plugin.as_deref().unwrap_or(""), "group" => posted.group, "seq" => posted.seq },
                );
                shared.plugins.carriers().tell(shared, posted.tell);
                Said::Done
            }
            Err(reply) if reply.reason == "holding_changed" => Said::Refused("holding_changed"),
            Err(reply) if reply.reason == "recipient_busy" => Said::Refused("recipient_busy"),
            Err(_) => Said::Refused("cannot"),
        }
    }

    fn still_unread(
        &self,
        held: &zeno_lua::host::Holding,
        guard: &HoldingGuard,
        service: &zeno_msg::Messaging<super::store::Files>,
        panes: &Panes,
        remote: Option<&Member>,
    ) -> bool {
        if split_machine(&guard.member).is_none() {
            let Some(pane) = held.pane.as_deref() else { return false };
            let facts = &held.delivery;
            let seen = panes.get(pane);
            let activity = seen.and_then(|seen| seen.activity).map(super::stalls::activity_word);
            if panes.exists(pane) == held.closed.is_some()
                || activity != facts.activity.map(PaneActivity::as_str)
                || seen.and_then(|seen| seen.blocked_since_ms.or(seen.state_since_ms))
                    != facts.state_since_ms
            {
                return false;
            }
            return service.holding().iter().any(|entry| {
                entry.group == self.group
                    && entry.name == guard.member
                    && entry.first == guard.first
                    && entry.authors.contains(&self.recipient)
            });
        }
        if held.stale {
            return remote.is_none();
        }
        remote.is_some_and(|member| {
            let facts = &held.delivery;
            member.activity.map(super::stalls::activity_word)
                == facts.activity.map(PaneActivity::as_str)
                && member.state_since_ms == facts.state_since_ms
                && member.unread.iter().any(|unread| {
                    unread.group == self.group
                        && unread.first == guard.first
                        && unread.authors.contains(&self.recipient)
                })
        })
    }
}

/// Whether somebody a post is `to` would not hear it in the conversation it would use.
/// Asks the machine of each recipient on another, so never called with a lock held.
pub(crate) fn out_of_reach(
    shared: &Shared,
    author: &str,
    to: &[String],
    group: Option<&str>,
    between: &[String],
    delivery: Option<Delivery>,
) -> bool {
    let panes = Panes::of(shared);
    let (group, to, delivery) = {
        let mut messages = shared.messages();
        let service = &mut messages.service;
        if group.is_none() && between.is_empty() {
            let caller = zeno_msg::Caller {
                as_name: Some(author.to_string()),
                at_ms: clock::now_ms(),
                ..zeno_msg::Caller::default()
            };
            match service.addressed_conversation(&caller, to, &panes) {
                Ok((group, to, assigned)) => (group, to, delivery.or(Some(assigned))),
                Err(Refusal::NoSuchParticipant { .. }) => {
                    let to = to.iter().map(|name| service.party_named(name, &panes)).collect();
                    (None, to, delivery)
                }
                Err(_) => return false,
            }
        } else {
            let group = group
                .map(|group| service.locate(group).unwrap_or_else(|_| group.to_string()))
                .or_else(|| service.conversation_shared(between, &panes));
            let delivery = delivery
                .or_else(|| group.as_deref().and_then(|group| service.group_delivery(group)));
            let to: Vec<String> = to
                .iter()
                .map(|name| {
                    let member = group
                        .as_deref()
                        .and_then(|group| service.member_meant(group, name, &panes).ok());
                    member.unwrap_or_else(|| service.party_named(name, &panes))
                })
                .collect();
            (group, to, delivery)
        }
    };
    to.iter().any(|name| {
        let elsewhere = split_machine(name).is_some() && !is_human(name);
        let there = match group.as_deref().filter(|_| elsewhere) {
            Some(group) => super::busy::member_there(shared, name, group),
            None => None,
        };
        // A machine nobody can ask about its agent cannot say the agent would hear.
        if elsewhere && there.is_none() {
            return true;
        }
        let messages = shared.messages();
        let now_ms = clock::now_ms();
        let (service, group, there) = (&messages.service, group.as_deref(), there.as_ref());
        !recipient_can_hear(service, &panes, name, there, group, delivery, now_ms)
    })
}

/// Whether `name` would hear a post in `group`, or in one yet to be made.
fn recipient_can_hear(
    service: &zeno_msg::Messaging<super::store::Files>,
    panes: &Panes,
    name: &str,
    remote: Option<&Member>,
    group: Option<&str>,
    delivery: Option<Delivery>,
    now_ms: u64,
) -> bool {
    if is_human(name) {
        return service.human_can_be_shown(panes);
    }
    let (activity, receives_at_work) = if let Some(remote) = remote {
        if remote.liveness != zeno_msg::Liveness::Alive || remote.prompt_unreachable == Some(true) {
            return false;
        }
        (remote.activity, remote.receives_at_work == Some(true))
    } else {
        if prompt_unreachable(service, panes, name, group, now_ms) {
            return false;
        }
        let activity = service.participant(name).and_then(|associated| panes.activity(associated));
        (activity, service.hooked(name, now_ms, panes))
    };
    !matches!(activity, Some(Activity::Working | Activity::Blocked | Activity::Stuck))
        || (delivery == Some(Delivery::Now) && receives_at_work)
}

/// Whether an unreadable prompt leaves this agent with no way to hear a post in `group`.
pub(super) fn prompt_unreachable(
    service: &zeno_msg::Messaging<super::store::Files>,
    panes: &Panes,
    name: &str,
    group: Option<&str>,
    now_ms: u64,
) -> bool {
    let Some(participant) = service.participant(name) else { return false };
    let Some(pane) = participant.pane.as_deref() else { return false };
    participant.wake_socket.is_none()
        && panes.doorbell(pane) == Ringable::NoPrompt
        && !service.hooked(name, now_ms, panes)
        && !service.is_waiting(name, group)
}

/// A post to one of a pair about the other, in the conversation between the two.
pub(crate) struct TellBetween<'a> {
    pub(crate) plugin: &'a str,
    pub(crate) submission: u64,
    /// The pane it is about, on this machine: a helper, when its parent is told.
    pub(crate) about: &'a str,
    /// Who is told: a pane here or on a linked machine, or a participant's name.
    pub(crate) to: &'a str,
    pub(crate) body: &'a str,
    /// What the caller expects of the pane it is about, checked again once a recipient on
    /// another machine has been found.
    pub(crate) expect: &'a zeno_verbs::Expect,
    pub(crate) unless_busy: bool,
    pub(crate) delivery_key: Option<&'a str>,
    /// As [`Post::first`].
    pub(crate) first: Option<&'a Away>,
}

/// Tells one of a pair about the other, in the group the two share or one made for them.
pub(crate) fn tell_between(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    tell: &TellBetween<'_>,
    ended: Ended,
) -> Said {
    let TellBetween { plugin, submission, about: helper, to, body, expect, unless_busy, .. } =
        *tell;
    let delivery_key = tell.delivery_key;
    let panes = Panes::of(shared);
    let parent = to.to_string();
    let said = told(plugin, submission, helper, &parent, body, delivery_key);
    if let Some(first) = tell.first {
        return post_again(shared, carriers, first, unless_busy, said, ended);
    }
    let known_here = is_human(&parent)
        || panes.exists(&parent)
        || shared.messages().service.participant(&parent).is_some();
    if !known_here {
        return tell_parent_elsewhere(
            shared,
            carriers,
            helper,
            parent,
            said,
            (expect.clone(), unless_busy),
            ended,
        );
    }
    let to = shared.messages().service.in_pane(&parent).first().map_or(parent, ToString::to_string);
    if unless_busy {
        let mut messages = shared.messages();
        let service = &mut messages.service;
        let group = service.conversation_shared(&[to.clone(), helper.to_string()], &panes);
        let now_ms = clock::now_ms();
        let delivery = match group.as_deref() {
            Some(group) => service.group_delivery(group),
            None => Some(service.group_defaults().resolve(None).delivery),
        };
        if !recipient_can_hear(service, &panes, &to, None, group.as_deref(), delivery, now_ms) {
            return Said::Refused("recipient_busy");
        }
    }
    let routed = shared.messages().service.route_tell_as_zeno(&to, helper, None, &said, &panes);
    match routed {
        Ok(Some(away)) => queue_home(shared, carriers, ToHome::new(away, &said), ended),
        Ok(None) => posted_here(shared, carriers, plugin, &panes, |service, now_ms| {
            service.tell_as_zeno(&to, helper, None, &said, &panes, now_ms)
        }),
        Err(refusal) => refused(plugin, &refusal),
    }
}

/// [`tell_between`] for a parent on another machine, on that machine's thread: which participant
/// the parent is asks that machine, and the tell then goes to the group the two share, wherever it
/// is kept.
fn tell_parent_elsewhere(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    helper: &str,
    parent: String,
    said: ZenoPost,
    (expect, unless_busy): (zeno_verbs::Expect, bool),
    ended: Ended,
) -> Said {
    let plugin = said.via_plugin.clone().unwrap_or_default();
    let unread = if unless_busy { "out_of_reach" } else { "unreachable" };
    let Some(machine) = shared.api.linked.holding(&parent).map(|reaching| reaching.peer.name)
    else {
        log::info(
            "plugin.tell_parent.elsewhere",
            fields! { "plugin" => plugin, "helper" => helper, "parent" => parent },
        );
        return Said::Refused(unread);
    };
    let helper = helper.to_string();
    let carrier = machine.clone();
    let job = Box::new(move |shared: &Arc<Shared>| {
        let found = super::whom(shared, &format!("{parent}@{machine}")).unwrap_or_default().found;
        let [there] = found.as_slice() else {
            log::info(
                "plugin.tell_parent.unfound",
                fields! { "plugin" => plugin, "parent" => parent, "machine" => machine },
            );
            return ended(Answered::Refused(unread));
        };
        if unless_busy {
            let group = shared.messages().service.group_told_in(there, &helper);
            let busy = if let Some(group) = group {
                super::busy::member_there(shared, there, &group).map(|member| {
                    let panes = Panes::of(shared);
                    let messages = shared.messages();
                    let service = &messages.service;
                    let delivery = service.group_delivery(&group);
                    !recipient_can_hear(
                        service,
                        &panes,
                        there,
                        Some(&member),
                        Some(&group),
                        delivery,
                        clock::now_ms(),
                    )
                })
            } else {
                let delivery = shared.messages().service.group_defaults().resolve(None).delivery;
                super::busy::first_notice_busy(shared, &parent, &machine, delivery == Delivery::Now)
            };
            match busy {
                Some(false) => {}
                Some(true) => return ended(Answered::Refused("parent_busy")),
                None => return ended(Answered::Refused(unread)),
            }
        }
        if let Err(word) = crate::verbs::pane_is(shared, &helper, &expect) {
            return ended(Answered::Refused(word.as_str()));
        }
        let panes = Panes::of(shared);
        let routed =
            shared.messages().service.route_tell_as_zeno(there, &helper, None, &said, &panes);
        let said = match routed {
            Ok(Some(away)) if away.machine == machine => {
                return ask_home(shared, &ToHome::new(away, &said), ended);
            }
            Ok(Some(away)) => {
                queue_home(shared, shared.plugins.carriers(), ToHome::new(away, &said), ended);
                return;
            }
            Ok(None) => posted_here(
                shared,
                shared.plugins.carriers(),
                &plugin,
                &panes,
                |service, now_ms| service.tell_as_zeno(there, &helper, None, &said, &panes, now_ms),
            ),
            Err(refusal) => refused(&plugin, &refusal),
        };
        match said {
            Said::Done => ended(Answered::Posted),
            Said::Refused(reason) => ended(Answered::Refused(reason)),
            Said::Asked { .. } => unreachable!("posting here is synchronous"),
        }
    });
    if carriers.queue(shared, &carrier, job) {
        Said::Asked { machine: carrier }
    } else {
        Said::Refused("unreachable")
    }
}

/// A plugin's `TellPerson`.
pub(crate) struct TellPerson<'a> {
    pub(crate) plugin: &'a str,
    pub(crate) submission: u64,
    pub(crate) body: &'a str,
    pub(crate) about: Option<&'a str>,
    pub(crate) delivery: Option<Delivery>,
    pub(crate) options: &'a [String],
    pub(crate) said: Also<'a>,
    pub(crate) block: Option<u64>,
    pub(crate) delivery_key: Option<&'a str>,
    pub(crate) expect_holding: Option<&'a HoldingGuard>,
    pub(crate) unless_holding: bool,
    pub(crate) unless_out_of_reach: bool,
    /// As [`Post::first`].
    pub(crate) first: Option<&'a Away>,
}

/// Tells the person: about an agent, in the group the two share, or in a group of the person
/// alone. With `block`, only once for that one dialog.
pub(crate) fn tell_person(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    tell: &TellPerson<'_>,
    ended: Ended,
) -> Said {
    let said = ZenoPost {
        delivery: tell.delivery,
        answers: tell.options.to_vec(),
        via_plugin: Some(tell.plugin.to_string()),
        operation: Some(person_operation(tell)),
        recommended: tell.said.recommended.map(str::to_string),
        no_reply: tell.said.no_reply,
        raised: tell.said.raised.cloned(),
        ..ZenoPost::new(tell.body)
    };
    if said.check().is_err() {
        return Said::Refused("invalid");
    }
    let Some(pane) = tell.about else {
        if tell.expect_holding.is_some() || tell.unless_holding {
            return Said::Refused("invalid");
        }
        if !super::human_home_is_here(shared) {
            return Said::Refused("unreachable");
        }
        let panes = Panes::of(shared);
        let out_of_reach = person_out_of_reach(&shared.messages(), tell, &panes);
        if let Some(why) = out_of_reach {
            let saved = shared.messages().service.zeno_post_saved(&said, clock::now_ms());
            return if matches!(saved, Ok(Some(_))) { Said::Done } else { Said::Refused(why) };
        }
        return posted_here(shared, carriers, tell.plugin, &panes, |service, now_ms| {
            service.tell_alone_as_zeno(HUMAN, &said, &panes, now_ms)
        });
    };
    send_person_about(shared, carriers, tell, pane, &said, ended)
}

fn person_operation(tell: &TellPerson<'_>) -> Operation {
    let keyed = tell.delivery_key.is_some();
    if keyed
        && (tell.expect_holding.is_some() || tell.unless_holding)
        && let (Some(pane), Some(block)) = (tell.about, tell.block)
    {
        // Both watches tell the person about the same dialog, even if one lost its reply.
        let key = format!("block/{pane}/{block}");
        return with_key(under(tell.plugin, tell.submission, "", tell.options), Some(&key), pane);
    }
    let (body, scope) = match (keyed, tell.expect_holding) {
        (true, Some(guard)) => {
            ("", format!("{:?}/{:?}/{:?}/{}", tell.about, guard.group, guard.member, guard.first))
        }
        // Keep the fingerprint of a pending notice a predecessor may have posted.
        _ => (tell.body, format!("{:?}/{:?}/None", tell.about, tell.block)),
    };
    with_key(under(tell.plugin, tell.submission, body, tell.options), tell.delivery_key, &scope)
}

fn send_person_about(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    tell: &TellPerson<'_>,
    pane: &str,
    said: &ZenoPost,
    ended: Ended,
) -> Said {
    let panes = Panes::of(shared);
    let guarded = tell.expect_holding.is_some() || tell.unless_holding || tell.unless_out_of_reach;
    let cover = (tell.block.is_none() && tell.expect_holding.is_some())
        .then(|| current_cover(shared, &panes, pane))
        .flatten();
    let mut rejected = {
        let messages = shared.messages();
        person_holding_changed(&messages, tell, pane, cover.as_ref())
            .or_else(|| person_out_of_reach(&messages, tell, &panes))
    };
    if let Some(why) = rejected
        && tell.first.is_none()
    {
        return Said::Refused(why);
    }
    let mut claim = None;
    if rejected.is_none() {
        match shared.lock().claim_person_notice(pane, tell.block) {
            Ok(started) => claim = started,
            Err(refused) if tell.first.is_none() => return Said::Refused(refused.word),
            Err(refused) if guarded => rejected = Some(refused.word),
            Err(_) => {}
        }
    }
    let called = panes.name_of(pane);
    let finish = {
        let (shared, pane) = (Arc::downgrade(shared), pane.to_string());
        move |posted| {
            if let (Some(shared), Some(claim)) = (shared.upgrade(), claim) {
                shared.lock().finish_person_notice(&pane, claim, posted);
            }
        }
    };
    let routed = match tell.first {
        Some(first) => Ok(Some(first.clone())),
        None => shared.messages().service.route_tell_as_zeno(
            HUMAN,
            pane,
            called.as_deref(),
            said,
            &panes,
        ),
    };
    let said = match routed {
        Ok(Some(mut away)) => {
            set_replay_only(&mut away, rejected.is_some());
            let ended: Ended = Box::new(move |answered| {
                finish(answered == Answered::Posted);
                ended(answered.after_replay(rejected));
            });
            let sent_before = tell.first.is_some();
            let post = ToHome { sent_before, ..ToHome::new(away, said) };
            return queue_home(shared, carriers, post, ended);
        }
        Ok(None) if guarded => person_post_here(
            shared,
            carriers,
            &PersonPost {
                tell,
                pane,
                said,
                panes: &panes,
                called: called.as_deref(),
                cover: cover.as_ref(),
                rejected,
            },
        ),
        Ok(None) => posted_here(shared, carriers, tell.plugin, &panes, |service, now_ms| {
            service.tell_as_zeno(HUMAN, pane, called.as_deref(), said, &panes, now_ms)
        }),
        Err(refusal) => refused(tell.plugin, &refusal),
    };
    finish(said == Said::Done);
    said
}

fn current_cover(shared: &Shared, panes: &Panes, pane: &str) -> Option<super::prompt::Judged> {
    let seen = panes.get(pane)?;
    let prompt = super::prompt::look(&seen.io, seen.agent.as_str(), &shared.detecting, false);
    match prompt {
        super::prompt::AtPrompt::Not(super::prompt::Unseen::Covered(_), judged) => Some(judged),
        _ => None,
    }
}

fn person_out_of_reach(
    messages: &Messages,
    tell: &TellPerson<'_>,
    panes: &Panes,
) -> Option<&'static str> {
    (tell.unless_out_of_reach && !messages.service.human_can_be_shown(panes))
        .then_some("out_of_reach")
}

fn person_holding_changed(
    messages: &Messages,
    tell: &TellPerson<'_>,
    pane: &str,
    cover: Option<&super::prompt::Judged>,
) -> Option<&'static str> {
    let entries = messages.service.holding();
    if tell.unless_holding && entries.iter().any(|entry| entry.pane == pane) {
        return Some("holding");
    }
    let guard = tell.expect_holding?;
    let home = messages.service.home_of(&guard.group);
    let current = messages.holdings.local_matches(guard, home.as_deref());
    let matches = current.is_some_and(|held| {
        held.pane.as_deref() == Some(pane)
            && (tell.block.is_some()
                || cover.is_some_and(|seen| {
                    held.delivery
                        .prompt_diagnosis
                        .as_ref()
                        .is_some_and(|diagnosis| diagnosis.rule == seen.rule)
                }))
    });
    (!matches
        || !entries.iter().any(|entry| {
            entry.pane == pane
                && entry.group == guard.group
                && entry.name == guard.member
                && entry.first == guard.first
        }))
    .then_some("holding_changed")
}

struct PersonPost<'a> {
    tell: &'a TellPerson<'a>,
    pane: &'a str,
    said: &'a ZenoPost,
    panes: &'a Panes,
    called: Option<&'a str>,
    cover: Option<&'a super::prompt::Judged>,
    rejected: Option<&'static str>,
}

fn person_post_here(shared: &Arc<Shared>, carriers: &Carriers, post: &PersonPost<'_>) -> Said {
    let stored = storing_checked(shared, post.panes, None, |messages| {
        let now_ms = clock::now_ms();
        if let Some(saved) = messages
            .service
            .zeno_post_saved(post.said, now_ms)
            .map_err(|error| super::refused("", &error))?
        {
            return Ok(saved);
        }
        if let Some(why) = post
            .rejected
            .or_else(|| person_holding_changed(messages, post.tell, post.pane, post.cover))
        {
            return Err(super::refused_as("", why, why));
        }
        messages
            .service
            .tell_as_zeno(HUMAN, post.pane, post.called, post.said, post.panes, now_ms)
            .map_err(|error| super::refused("", &error))
    });
    match stored {
        Ok((posted, _)) => {
            log::info(
                "msg.plugin.posted",
                fields! { "plugin" => post.tell.plugin, "group" => posted.group, "seq" => posted.seq },
            );
            carriers.tell(shared, posted.tell);
            Said::Done
        }
        Err(reply) => Said::Refused(match reply.reason.as_str() {
            "holding" => "holding",
            "holding_changed" => "holding_changed",
            "out_of_reach" => "out_of_reach",
            "already_told" => "already_told",
            "block_changed" => "block_changed",
            _ => "cannot",
        }),
    }
}

/// Wakes `member` for `group` once more, while the first message it has not read there is still
/// `expect_first`.
/// What a ring's guard expects the member to hold.
#[derive(Clone, Copy)]
pub(crate) enum Holds<'a> {
    Nothing,
    /// A holding the caller read, and the linked machine it read it on when not this one.
    This(&'a HoldingGuard, Option<&'a str>),
}

pub(crate) fn wake_again(
    shared: &Arc<Shared>,
    member: &str,
    group: &str,
    expect_first: Option<u64>,
    expect_holding: Option<Holds<'_>>,
) -> Said {
    if split_machine(member).is_some() {
        return Said::Refused("unreachable");
    }
    let panes = Panes::of(shared);
    let holding = {
        let mut messages = shared.messages();
        let held = messages
            .service
            .holding()
            .into_iter()
            .find(|held| held.name == member && held.group == group);
        let first = held.as_ref().map(|held| held.first);
        if expect_first.is_some_and(|expected| first != Some(expected)) {
            return Said::Refused("first_changed");
        }
        if matches!(expect_holding, Some(Holds::Nothing)) && held.is_some() {
            return Said::Refused("holding_changed");
        }
        // A plugin's guard is the whole holding it read, here or in the copy this daemon sent
        // the machine it asked from: the same first post at the same revision, and never a
        // stale copy (`docs/contracts.md`, section 4.3).
        if let Some(Holds::This(guard, read_on)) = expect_holding
            && messages.holdings.local_matches(guard, read_on).is_none()
        {
            return Said::Refused("holding_changed");
        }
        let Some(held) = held else {
            return Said::Refused("nothing_held");
        };
        if held.woken {
            return Said::Refused("woken");
        }
        let Some(wake) = messages.service.wake_again(member, group, &panes) else {
            return Said::Refused("cannot");
        };
        messages.hold(&[wake], &[], &panes)
    };
    log::info("msg.group.woken_again", fields! { "group" => group, "member" => member });
    ring(shared, holding);
    Said::Done
}

/// Refused with `unreachable` when another machine holds `pane`: an intent is not yet carried to
/// the machine that owns its pane.
fn unreachable(shared: &Shared, pane: &str) -> Option<Said> {
    let elsewhere = !shared.lock().runs(pane) && shared.api.linked.holding(pane).is_some();
    elsewhere.then_some(Said::Refused("unreachable"))
}

/// Stores and rings a post here, and hands telling the other machines to their threads.
fn posted_here(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    plugin: &str,
    panes: &Panes,
    act: impl FnOnce(&mut zeno_msg::Messaging<super::store::Files>, u64) -> Result<Posted, Refusal>,
) -> Said {
    match storing(shared, panes, None, |service| act(service, clock::now_ms())) {
        Ok((posted, _)) => {
            log::info(
                "msg.plugin.posted",
                fields! { "plugin" => plugin, "group" => posted.group, "seq" => posted.seq },
            );
            carriers.tell(shared, posted.tell);
            Said::Done
        }
        Err(reply) => {
            log::warn(
                "msg.plugin.unposted",
                fields! {
                    "plugin" => plugin,
                    "reason" => reply.reason,
                    "impact" => "the plugin's message was not posted, and its intent ends \
                                 refused with cannot",
                    "check" => "the reason: a daemon handing its panes over, or a store that \
                                would not write",
                },
            );
            Said::Refused("cannot")
        }
    }
}

/// A plugin's message for the home of a group kept on another machine.
struct ToHome {
    away: Away,
    plugin: String,
    bytes: usize,
    /// Sent there before. A home that cannot be asked now may have it all the same, so that is an
    /// answer lost again.
    sent_before: bool,
}

impl ToHome {
    fn new(away: Away, said: &ZenoPost) -> Self {
        let plugin = said.via_plugin.clone().unwrap_or_default();
        Self { away, plugin, bytes: said.body.len(), sent_before: false }
    }

    fn tracks_reply(&self) -> bool {
        matches!(&self.away.call, Call::Zeno { post, .. } if post.raised.is_some())
    }
}

fn set_replay_only(away: &mut Away, only: bool) {
    if let Call::Zeno { replay_only, .. } = &mut away.call {
        *replay_only = only;
    }
}

/// Asks the home on its machine's thread, once every post queued for it before has been answered.
fn queue_home(shared: &Arc<Shared>, carriers: &Carriers, post: ToHome, ended: Ended) -> Said {
    let machine = post.away.machine.clone();
    // Taken by whichever runs: the job, or this call when no thread could be started for it.
    let waiting = Arc::new(Mutex::new(Some((post, ended))));
    let queued = Arc::clone(&waiting);
    let take = |waiting: &Mutex<Option<(ToHome, Ended)>>| {
        poison::lock(waiting, "daemon.plugins.to_home").take()
    };
    let job = Box::new(move |shared: &Arc<Shared>| {
        if let Some((post, ended)) = take(&queued) {
            ask_home(shared, &post, ended);
        }
    });
    if !carriers.queue(shared, &machine, job)
        && let Some((post, ended)) = take(&waiting)
    {
        let why = "no thread could be started to ask the group's home".to_string();
        home_answered(&post, Err(Unposted::unasked(why)), ended);
    }
    Said::Asked { machine }
}

/// Asks the home and waits for its answer, so only on its machine's thread.
fn ask_home(shared: &Shared, post: &ToHome, ended: Ended) {
    let since = if post.tracks_reply() { version::BANNER_ANSWER_SOURCE } else { version::PLUGINS };
    let answer = post_at_home(shared, &post.away, since, "msg.plugin.posted", post.bytes);
    home_answered(post, answer, ended);
}

fn home_answered(post: &ToHome, answer: Result<(), Unposted>, ended: Ended) {
    match answer {
        Ok(()) => ended(Answered::Posted),
        Err(unposted)
            if unposted.kind == UnpostedKind::Lost
                || (post.sent_before
                    && matches!(
                        unposted.kind,
                        UnpostedKind::Unasked | UnpostedKind::PeerTooOld
                    )) =>
        {
            log::warn(
                "msg.plugin.unanswered",
                fields! {
                    "plugin" => post.plugin,
                    "reason" => unposted.why,
                    "impact" => "the group's home may or may not have posted the plugin's \
                                 message, and its intent ends lost",
                    "check" => "the link to the group's home; the plugin may retry",
                },
            );
            ended(Answered::Lost(Box::new(post.away.clone())));
        }
        Err(unposted) if unposted.kind == UnpostedKind::OperationNotFound => {
            ended(Answered::Refused("operation_not_found"));
        }
        Err(unposted) => {
            let reason = if unposted.kind == UnpostedKind::PeerTooOld && post.tracks_reply() {
                "peer_too_old"
            } else {
                "unreachable"
            };
            log::warn(
                "msg.plugin.unposted",
                fields! {
                    "plugin" => post.plugin,
                    "reason" => unposted.why,
                    "impact" => format!("the plugin's message was not posted where its group is \
                                        kept, and its intent ends refused with {reason}"),
                    "check" => "the link to the group's home, and that machine's Zeno version",
                },
            );
            ended(Answered::Refused(reason));
        }
    }
}

/// A plugin's message to a helper's parent, posted under its submission.
fn told(
    plugin: &str,
    submission: u64,
    helper: &str,
    parent: &str,
    body: &str,
    delivery_key: Option<&str>,
) -> ZenoPost {
    ZenoPost {
        via_plugin: Some(plugin.to_string()),
        operation: Some(with_key(
            under(plugin, submission, body, &[]),
            delivery_key,
            &format!("{helper}/{parent}"),
        )),
        ..ZenoPost::new(body)
    }
}

fn with_key(mut operation: Operation, key: Option<&str>, subject: &str) -> Operation {
    if let Some(key) = key {
        operation.id = format!("{}:{key}", operation.client);
        // A key names one use of a verb, and a later try under it may word the post another
        // way: what is said is not compared, only whom it is for.
        operation.asked = crate::operations::fingerprint(subject.as_bytes());
    }
    operation
}

/// What a plugin's message is posted under: its submission, by which the group's home answers
/// a retry from the post it made. The fingerprint is of what is said, as a program's is of what
/// it asked.
fn under(plugin: &str, submission: u64, body: &str, answers: &[String]) -> Operation {
    let said = std::iter::once(body).chain(answers.iter().map(String::as_str));
    let said: Vec<&str> = said.collect();
    Operation {
        client: plugin.to_string(),
        id: submission.to_string(),
        asked: crate::operations::fingerprint(said.join("\0").as_bytes()),
    }
}

/// `ended`, told the guard that `rejected` a post the home turns out not to have.
fn replayed(rejected: Option<&'static str>, ended: Ended) -> Ended {
    Box::new(move |answered| ended(answered.after_replay(rejected)))
}

fn refused(plugin: &str, refusal: &Refusal) -> Said {
    Said::Refused(refusal_word(Some(plugin), refusal))
}

fn refusal_word(plugin: Option<&str>, refusal: &Refusal) -> &'static str {
    let reason = match refusal {
        Refusal::Unreachable { .. } => "unreachable",
        Refusal::AddresseeNotInGroup { .. } => "not_member",
        Refusal::NoSuchGroup { .. } => "no_group",
        _ => "cannot",
    };
    log::info(
        "msg.plugin.refused",
        fields! {
            "plugin" => plugin.unwrap_or_default(),
            "reason" => reason,
            "why" => words(refusal),
        },
    );
    reason
}

/// Work for one linked machine, run on that machine's thread.
pub(crate) type Job = Box<dyn FnOnce(&Arc<Shared>) + Send>;

/// A thread per linked machine, `plugin-carry-<machine>`, that runs the plugins' traffic for it
/// in the order it was queued: the entries a plugin's posts added, posts for groups kept there,
/// and what each member holds. Whoever queues never waits on the machine's link.
#[derive(Default)]
pub(crate) struct Carriers {
    machines: Mutex<HashMap<String, Sender<Job>>>,
}

impl std::fmt::Debug for Carriers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let machines = poison::lock(&self.machines, "daemon.plugins.carriers");
        formatter.debug_struct("Carriers").field("machines", &machines.keys()).finish()
    }
}

impl Carriers {
    pub(super) fn tell(&self, shared: &Arc<Shared>, tells: Vec<Tell>) {
        for tell in tells {
            let machine = tell.machine.clone();
            self.queue(
                shared,
                &machine,
                Box::new(move |shared| {
                    peer::tell(shared, &[tell]);
                }),
            );
        }
    }

    /// Runs `job` on `machine`'s thread once what was queued there before it has run. Answers
    /// false when no thread could be started for it, and the job is dropped.
    pub(crate) fn queue(&self, shared: &Arc<Shared>, machine: &str, job: Job) -> bool {
        let mut machines = poison::lock(&self.machines, "daemon.plugins.carriers");
        let job = match machines.get(machine) {
            Some(carrier) => match carrier.send(job) {
                Ok(()) => return true,
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        let Some(carrier) = Self::start(machine, Arc::downgrade(shared)) else {
            machines.remove(machine);
            return false;
        };
        let sent = carrier.send(job).is_ok();
        machines.insert(machine.to_string(), carrier);
        sent
    }

    fn start(machine: &str, shared: Weak<Shared>) -> Option<Sender<Job>> {
        let (send, take) = mpsc::channel::<Job>();
        let spawned =
            std::thread::Builder::new().name(format!("plugin-carry-{machine}")).spawn(move || {
                for job in take {
                    let Some(shared) = shared.upgrade() else { return };
                    job(&shared);
                }
            });
        match spawned {
            Ok(_) => Some(send),
            Err(error) => {
                log::warn(
                    "plugin.carry.no_thread",
                    fields! {
                        "machine" => machine,
                        "error" => error,
                        "impact" => "what a plugin sends that machine is not sent now: a \
                                     message catches up when the link next comes back, and \
                                     an intent carried there ends refused",
                        "check" => "whether the daemon is out of threads",
                    },
                );
                None
            }
        }
    }

    /// Lets each thread end once it has told its machine what it holds.
    pub(crate) fn stop(&self) {
        poison::lock(&self.machines, "daemon.plugins.carriers").clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_replay_only_reports_a_local_guard_when_the_home_confirms_absence() {
        let rejected = Some("block_changed");
        assert_eq!(
            Answered::Refused("operation_not_found").after_replay(rejected),
            Answered::Refused("block_changed"),
        );
        assert_eq!(
            Answered::Refused("unreachable").after_replay(rejected),
            Answered::Refused("unreachable"),
        );
        assert_eq!(Answered::Posted.after_replay(rejected), Answered::Posted);
    }

    #[test]
    fn the_two_watches_use_one_delivery_for_the_same_dialog() {
        let holding = HoldingGuard {
            group: "review".into(),
            member: "agent".into(),
            first: 4,
            revision: 5,
            epoch: 6,
            member_instance: 7,
            stale: false,
        };
        let stalled = TellPerson {
            plugin: "stalls",
            submission: 10,
            about: Some("p1"),
            delivery: None,
            block: Some(100),
            body: "the unread message has waited at a dialog",
            delivery_key: Some("review/agent/4/person"),
            options: &[],
            said: Also::default(),
            expect_holding: Some(&holding),
            unless_holding: false,
            unless_out_of_reach: false,
            first: None,
        };
        let long_block = TellPerson {
            submission: 11,
            body: "the pane has been at a dialog with nothing waiting",
            delivery_key: Some("block/p1/100"),
            expect_holding: None,
            unless_holding: true,
            ..stalled
        };
        let later = TellPerson { block: Some(101), ..long_block };
        assert_eq!(person_operation(&stalled), person_operation(&long_block));
        assert_ne!(person_operation(&stalled), person_operation(&later));
    }
}
