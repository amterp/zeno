//! The messages a plugin has Muster post, as `@muster` (`docs/lua-plugins.md`, section 4.5;
//! `docs/contracts.md`, sections 4 and 5.4), carried out on the `plugin-intents` thread.
//!
//! A post is stored and rung here, and the intent is done then. Telling the other machines with
//! members in the group waits on each machine's link, so it is handed to a thread per machine,
//! `plugin-carry-<machine>`, and the intents queued behind it never wait on a slow link. A post
//! for a group kept on another machine is asked of that machine, and ends when it answers.
//!
//! Guards are checked under the session lock, which is let go before the messaging lock is
//! taken: a post takes the messaging lock, and an agent's report is handled under the session's,
//! so a post made while the session is held would order the two locks both ways.

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, Weak};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_lua::host::{Activity as PaneActivity, HoldingGuard};
use muster_msg::{
    Activity, Away, Delivery, HUMAN, Member, MusterPost, Operation, Posted, Presence, Refusal,
    Tell, split_machine,
};

use super::notices::post_at_home_then;
use super::presence::Panes;
use super::{Messages, peer, ring, storing, storing_checked, words};
use muster_daemon_proto::version;

use crate::compaction;
use crate::session::Shared;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answered {
    Posted,
    Refused(&'static str),
    /// Its answer never came: it may have posted the message all the same.
    Lost,
}

/// Called once the home of a group kept elsewhere has answered.
pub(crate) type Ended = Box<dyn FnOnce(Answered) + Send>;

/// A plugin's `Post`.
pub(crate) struct Post<'a> {
    pub(crate) plugin: &'a str,
    pub(crate) submission: u64,
    pub(crate) to: &'a [String],
    pub(crate) group: Option<&'a str>,
    pub(crate) body: &'a str,
    pub(crate) delivery: Option<Delivery>,
    pub(crate) alone: bool,
    pub(crate) options: &'a [String],
    pub(crate) expect_holding: Option<&'a HoldingGuard>,
    pub(crate) delivery_key: Option<&'a str>,
    pub(crate) unless_busy: bool,
    pub(crate) guards: &'a compaction::Guards,
    /// A retry of one that ended `lost`: it may be at its home already, which answers from its
    /// memory, so the guards checked when it was first sent are not checked again.
    pub(crate) retry: bool,
}

/// Posts a plugin's message: to the one recipient alone when it names no group, or in its
/// group. Guards apply only to a post with one recipient, an agent in a pane here.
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
    let said = MusterPost {
        body: post.body.to_string(),
        delivery: post.delivery,
        answers: post.options.to_vec(),
        via_plugin: Some(post.plugin.to_string()),
        operation: Some(with_key(
            under(post.plugin, post.submission, body, post.options),
            post.delivery_key,
            &scope,
        )),
    };
    if said.check().is_err() {
        return Said::Refused("invalid");
    }
    let guarded = post.guards.session.is_some() || post.guards.context.is_some();
    let guarded = (guarded || post.guards.unless_pending) && !post.retry;
    if post.alone && post.group.is_some() {
        return Said::Refused("invalid");
    }
    let Some(group) = post.group else {
        if post.expect_holding.is_some() || post.unless_busy {
            return Said::Refused("invalid");
        }
        let [pane] = post.to else { return Said::Refused("invalid") };
        if let Some(refused) = unreachable(shared, pane) {
            return refused;
        }
        if let Err(refused) = shared.lock().post_guards_hold(pane, post.guards) {
            return Said::Refused(refused.word);
        }
        let panes = Panes::of(shared);
        return posted_here(shared, carriers, post.plugin, &panes, |service, now_ms| {
            service.tell_alone_as_muster(pane, &said, &panes, now_ms)
        });
    };
    let (to, pane) = {
        let messages = shared.messages();
        let to: Result<Vec<String>, Refusal> =
            post.to.iter().map(|name| messages.service.member_meant(group, name)).collect();
        let to = match to {
            Ok(to) => to,
            Err(refusal) => return refused(post.plugin, &refusal),
        };
        let pane = match to.as_slice() {
            [one] => messages.service.participant(one).and_then(|held| held.pane.clone()),
            _ => None,
        };
        (to, pane)
    };
    let panes = Panes::of(shared);
    if guarded {
        let Some(pane) = pane else { return Said::Refused("invalid") };
        if let Err(refused) = shared.lock().post_guards_hold(&pane, post.guards) {
            return Said::Refused(refused.word);
        }
    }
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
            said,
        }
        .submit(shared, carriers, ended);
    }
    let routed = shared.messages().service.route_muster(group, &to, &said);
    match routed {
        Ok(Some(away)) => posted_at_home(shared, away, &said, ended),
        Ok(None) => posted_here(shared, carriers, post.plugin, &panes, |service, now_ms| {
            service.post_as_muster(group, to.clone(), &said, &panes, now_ms)
        }),
        Err(refusal) => refused(post.plugin, &refusal),
    }
}

struct GuardedPost {
    group: String,
    recipient: String,
    expect_holding: Option<HoldingGuard>,
    unless_busy: bool,
    said: MusterPost,
}

impl GuardedPost {
    fn submit(self, shared: &Arc<Shared>, carriers: &Carriers, ended: Ended) -> Said {
        let watched = {
            let messages = shared.messages();
            if messages.service.home_of(&self.group).is_some() {
                return Said::Refused("kept_elsewhere");
            }
            match messages.service.muster_post_saved(&self.said, super::now_ms()) {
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
        if matches!(watched, Some(None))
            || (self.unless_busy && split_machine(&self.recipient).is_some() && recipient.is_none())
        {
            return Said::Refused("unreachable");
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
            let now_ms = super::now_ms();
            let service = &messages.service;
            if let Some(posted) = service
                .muster_post_saved(&self.said, now_ms)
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
                    delivery,
                    now_ms,
                )
            {
                return Err(reject("recipient_busy"));
            }
            messages
                .service
                .post_as_muster(
                    &self.group,
                    vec![self.recipient.clone()],
                    &self.said,
                    &panes,
                    now_ms,
                )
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
        held: &muster_lua::host::Holding,
        guard: &HoldingGuard,
        service: &muster_msg::Messaging<super::store::Files>,
        panes: &Panes,
        remote: Option<&Member>,
    ) -> bool {
        if split_machine(&guard.member).is_none() {
            let Some(pane) = held.pane.as_deref() else { return false };
            let Some(facts) = held.pane_facts.as_ref() else { return false };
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
            let Some(facts) = held.pane_facts.as_ref() else { return false };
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

fn recipient_can_hear(
    service: &muster_msg::Messaging<super::store::Files>,
    panes: &Panes,
    name: &str,
    remote: Option<&Member>,
    delivery: Option<Delivery>,
    now_ms: u64,
) -> bool {
    let (activity, receives_at_work) = if let Some(remote) = remote {
        (remote.activity, remote.receives_at_work == Some(true))
    } else {
        let activity = service.participant(name).and_then(|associated| panes.activity(associated));
        (activity, service.hooked(name, now_ms, panes))
    };
    !matches!(activity, Some(Activity::Working | Activity::Blocked | Activity::Stuck))
        || (delivery == Some(Delivery::Now) && receives_at_work)
}

pub(crate) struct TellMaker<'a> {
    pub(crate) plugin: &'a str,
    pub(crate) submission: u64,
    pub(crate) helper: &'a str,
    pub(crate) body: &'a str,
    pub(crate) expect_lifecycle_revision: Option<u64>,
    pub(crate) delivery_key: Option<&'a str>,
}

/// Tells a helper's maker, in the group the two share or one made for them.
pub(crate) fn tell_maker(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    tell: &TellMaker<'_>,
    ended: Ended,
) -> Said {
    let TellMaker { plugin, submission, helper, body, expect_lifecycle_revision, delivery_key } =
        *tell;
    let panes = Panes::of(shared);
    let Some(maker) = panes.maker_of(helper).map(str::to_string) else {
        return Said::Refused("no_pane");
    };
    if !helper_unchanged(shared, &panes, helper, expect_lifecycle_revision) {
        return Said::Refused("pane_changed");
    }
    let said = told(plugin, submission, helper, &maker, body, delivery_key);
    if !panes.exists(&maker) {
        return tell_maker_elsewhere(
            shared,
            carriers,
            helper,
            maker,
            said,
            expect_lifecycle_revision,
            ended,
        );
    }
    let to = shared.messages().service.in_pane(&maker).first().map_or(maker, ToString::to_string);
    let routed = shared.messages().service.route_tell_as_muster(&to, helper, None, &said, &panes);
    match routed {
        Ok(Some(away)) => posted_at_home(shared, away, &said, ended),
        Ok(None) => posted_here(shared, carriers, plugin, &panes, |service, now_ms| {
            service.tell_as_muster(&to, helper, None, &said, &panes, now_ms)
        }),
        Err(refusal) => refused(plugin, &refusal),
    }
}

fn helper_unchanged(shared: &Shared, panes: &Panes, helper: &str, revision: Option<u64>) -> bool {
    revision.is_none_or(|revision| {
        let messages = shared.messages();
        messages.helper_facts.helper_still_matches(helper, revision, panes, &messages.service)
    })
}

/// [`tell_maker`] for a maker on another machine, on that machine's thread: which participant
/// the maker is asks that machine, and the tell then goes to the group the two share, which may
/// be kept on either.
fn tell_maker_elsewhere(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    helper: &str,
    maker: String,
    said: MusterPost,
    revision: Option<u64>,
    ended: Ended,
) -> Said {
    let plugin = said.via_plugin.clone().unwrap_or_default();
    let Some(machine) = shared.api.linked.holding(&maker).map(|reaching| reaching.peer.name) else {
        log::info(
            "plugin.tell_maker.elsewhere",
            fields! { "plugin" => plugin, "helper" => helper, "maker" => maker },
        );
        return Said::Refused("unreachable");
    };
    let helper = helper.to_string();
    let carrier = machine.clone();
    let job = Box::new(move |shared: &Arc<Shared>| {
        // Ended once, whichever way the tell goes: at once here, or when the home answers.
        let ended = Arc::new(Mutex::new(Some(ended)));
        let end = {
            let ended = Arc::clone(&ended);
            move |answered| {
                if let Some(ended) = poison::lock(&ended, "daemon.plugins.tell_maker").take() {
                    ended(answered);
                }
            }
        };
        let found = super::whom(shared, &format!("{maker}@{machine}")).unwrap_or_default().found;
        let [there] = found.as_slice() else {
            log::info(
                "plugin.tell_maker.unfound",
                fields! { "plugin" => plugin, "maker" => maker, "machine" => machine },
            );
            return end(Answered::Refused("unreachable"));
        };
        if revision.is_some() {
            let group = shared.messages().service.group_told_in(there, &helper);
            if let Some(group) = group {
                match super::busy::busy_there(shared, there, &group) {
                    Some(false) => {}
                    Some(true) => return end(Answered::Refused("maker_busy")),
                    None => return end(Answered::Refused("unreachable")),
                }
            }
        }
        let panes = Panes::of(shared);
        if !helper_unchanged(shared, &panes, &helper, revision) {
            return end(Answered::Refused("pane_changed"));
        }
        let routed =
            shared.messages().service.route_tell_as_muster(there, &helper, None, &said, &panes);
        let later: Ended = Box::new(end.clone());
        let said = match routed {
            Ok(Some(away)) => posted_at_home(shared, away, &said, later),
            Ok(None) => posted_here(
                shared,
                shared.plugins.carriers(),
                &plugin,
                &panes,
                |service, now_ms| {
                    service.tell_as_muster(there, &helper, None, &said, &panes, now_ms)
                },
            ),
            Err(refusal) => refused(&plugin, &refusal),
        };
        match said {
            Said::Done => end(Answered::Posted),
            Said::Refused(reason) => end(Answered::Refused(reason)),
            Said::Asked { .. } => {}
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
    pub(crate) options: &'a [String],
    pub(crate) block: Option<u64>,
    pub(crate) orphaned_at_ms: Option<u64>,
    pub(crate) delivery_key: Option<&'a str>,
    pub(crate) expect_holding: Option<&'a HoldingGuard>,
    pub(crate) unless_holding: bool,
    /// A retry of a lost notice can recover a saved answer even if its guard changed.
    pub(crate) retry: bool,
}

/// Tells the person: about an agent, in the group the two share, or in a group of the person
/// alone. With `block`, only once for that one dialog.
pub(crate) fn tell_person(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    tell: &TellPerson<'_>,
    ended: Ended,
) -> Said {
    let said = MusterPost {
        answers: tell.options.to_vec(),
        via_plugin: Some(tell.plugin.to_string()),
        operation: Some(person_operation(tell)),
        ..MusterPost::new(tell.body)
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
        return posted_here(shared, carriers, tell.plugin, &panes, |service, now_ms| {
            service.tell_alone_as_muster(HUMAN, &said, &panes, now_ms)
        });
    };
    send_person_about(shared, carriers, tell, pane, &said, ended)
}

fn person_operation(tell: &TellPerson<'_>) -> Operation {
    let keyed = tell.delivery_key.is_some();
    if keyed
        && (tell.expect_holding.is_some() || tell.unless_holding)
        && let (Some(pane), Some(since_ms)) = (tell.about, tell.block)
    {
        // Both watches tell the person about the same dialog, even if one lost its reply.
        let key = format!("block/{pane}/{since_ms}");
        return with_key(under(tell.plugin, tell.submission, "", tell.options), Some(&key), pane);
    }
    let (body, scope) = match (keyed, tell.expect_holding) {
        (true, Some(guard)) => {
            ("", format!("{:?}/{:?}/{:?}/{}", tell.about, guard.group, guard.member, guard.first))
        }
        _ => (tell.body, format!("{:?}/{:?}/{:?}", tell.about, tell.block, tell.orphaned_at_ms)),
    };
    with_key(under(tell.plugin, tell.submission, body, tell.options), tell.delivery_key, &scope)
}

fn send_person_about(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    tell: &TellPerson<'_>,
    pane: &str,
    said: &MusterPost,
    ended: Ended,
) -> Said {
    let panes = Panes::of(shared);
    let guarded = tell.expect_holding.is_some() || tell.unless_holding;
    let cover = (tell.block.is_none() && tell.expect_holding.is_some())
        .then(|| current_cover(shared, &panes, pane))
        .flatten();
    let mut rejected = guarded
        .then(|| person_holding_changed(&shared.messages(), tell, pane, cover.as_ref()))
        .flatten();
    if let Some(why) = rejected
        && !tell.retry
    {
        return Said::Refused(why);
    }
    let mut marked = false;
    let called = if let Some(since_ms) = tell.orphaned_at_ms {
        let called = shared.messages().helper_facts.orphan_name(pane, since_ms, &panes);
        if called.is_none() {
            return Said::Refused("pane_changed");
        }
        called
    } else {
        if rejected.is_none() {
            match shared.lock().tell_person_about(pane, tell.block) {
                Ok(()) => marked = tell.block.is_some(),
                Err(refused) if !tell.retry => return Said::Refused(refused.word),
                Err(refused) if guarded => rejected = Some(refused.word),
                Err(_) => {}
            }
        }
        panes.name_of(pane)
    };
    let untold = {
        let (shared, pane) = (Arc::downgrade(shared), pane.to_string());
        let block = tell.block.filter(|_| marked);
        move || {
            if let (Some(shared), Some(since_ms)) = (shared.upgrade(), block) {
                shared.lock().person_not_told(&pane, since_ms);
            }
        }
    };
    let routed = shared.messages().service.route_tell_as_muster(
        HUMAN,
        pane,
        called.as_deref(),
        said,
        &panes,
    );
    let said = match routed {
        Ok(Some(mut away)) => {
            if rejected.is_some()
                && let muster_msg::Call::Muster { replay_only, .. } = &mut away.call
            {
                *replay_only = true;
            }
            let ended: Ended = Box::new(move |answered| {
                // Release the claim so a notice can retry. Both guarded watches use the same
                // operation key for this dialog if the home already posted it.
                if answered != Answered::Posted {
                    untold();
                }
                let answered = match (answered, rejected) {
                    (Answered::Refused(_), Some(why)) => Answered::Refused(why),
                    (answered, _) => answered,
                };
                ended(answered);
            });
            return posted_at_home(shared, away, said, ended);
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
            service.tell_as_muster(HUMAN, pane, called.as_deref(), said, &panes, now_ms)
        }),
        Err(refusal) => refused(tell.plugin, &refusal),
    };
    if said != Said::Done {
        untold();
    }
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
                    held.pane_facts
                        .as_ref()
                        .and_then(|facts| facts.prompt_diagnosis.as_ref())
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
    said: &'a MusterPost,
    panes: &'a Panes,
    called: Option<&'a str>,
    cover: Option<&'a super::prompt::Judged>,
    rejected: Option<&'static str>,
}

fn person_post_here(shared: &Arc<Shared>, carriers: &Carriers, post: &PersonPost<'_>) -> Said {
    let stored = storing_checked(shared, post.panes, None, |messages| {
        let now_ms = super::now_ms();
        if let Some(saved) = messages
            .service
            .muster_post_saved(post.said, now_ms)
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
            .tell_as_muster(HUMAN, post.pane, post.called, post.said, post.panes, now_ms)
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
            "already_told" => "already_told",
            "block_changed" => "block_changed",
            _ => "cannot",
        }),
    }
}

/// Wakes `member` for `group` once more, while the first message it has not read there is still
/// `expect_first`.
pub(crate) fn wake_again(
    shared: &Arc<Shared>,
    member: &str,
    group: &str,
    expect_first: u64,
) -> Said {
    if split_machine(member).is_some() {
        return Said::Refused("unreachable");
    }
    let panes = Panes::of(shared);
    let holding = {
        let mut messages = shared.messages();
        let first = messages
            .service
            .holding()
            .into_iter()
            .find(|held| held.name == member && held.group == group)
            .map(|held| held.first);
        if first != Some(expect_first) {
            return Said::Refused("first_changed");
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
    let elsewhere =
        shared.lock().intent_subject(pane).is_none() && shared.api.linked.holding(pane).is_some();
    elsewhere.then_some(Said::Refused("unreachable"))
}

/// Stores and rings a post here, and hands telling the other machines to their threads.
fn posted_here(
    shared: &Arc<Shared>,
    carriers: &Carriers,
    plugin: &str,
    panes: &Panes,
    act: impl FnOnce(&mut muster_msg::Messaging<super::store::Files>, u64) -> Result<Posted, Refusal>,
) -> Said {
    match storing(shared, panes, None, |service| act(service, super::now_ms())) {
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

/// Asks the home of a group kept on another machine to post Muster's message.
fn posted_at_home(shared: &Arc<Shared>, away: Away, said: &MusterPost, ended: Ended) -> Said {
    let plugin = said.via_plugin.clone().unwrap_or_default();
    let machine = away.machine.clone();
    let (since, event, bytes) = (version::PLUGINS, "msg.plugin.posted", said.body.len());
    post_at_home_then(shared, away, since, event, bytes, move |settled| match settled {
        Ok(()) => ended(Answered::Posted),
        Err(unposted) if unposted.lost => {
            log::warn(
                "msg.plugin.unanswered",
                fields! {
                    "plugin" => plugin,
                    "reason" => unposted.why,
                    "impact" => "the group's home may or may not have posted the plugin's \
                                 message, and its intent ends lost",
                    "check" => "the link to the group's home; the plugin may retry",
                },
            );
            ended(Answered::Lost);
        }
        Err(unposted) => {
            log::warn(
                "msg.plugin.unposted",
                fields! {
                    "plugin" => plugin,
                    "reason" => unposted.why,
                    "impact" => "the plugin's message was not posted where its group is kept, \
                                 and its intent ends refused with unreachable",
                    "check" => "the link to the group's home, and that machine's Muster version",
                },
            );
            ended(Answered::Refused("unreachable"));
        }
    });
    Said::Asked { machine }
}

/// A plugin's message to a helper's maker, posted under its submission.
fn told(
    plugin: &str,
    submission: u64,
    helper: &str,
    maker: &str,
    body: &str,
    delivery_key: Option<&str>,
) -> MusterPost {
    MusterPost {
        via_plugin: Some(plugin.to_string()),
        operation: Some(with_key(
            under(plugin, submission, body, &[]),
            delivery_key,
            &format!("{helper}/{maker}"),
        )),
        ..MusterPost::new(body)
    }
}

fn with_key(mut operation: Operation, key: Option<&str>, subject: &str) -> Operation {
    if let Some(key) = key {
        operation.id = format!("{}:{key}", operation.client);
        operation.asked =
            crate::operations::fingerprint(format!("{subject}/{}", operation.asked).as_bytes());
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

fn refused(plugin: &str, refusal: &Refusal) -> Said {
    let reason = match refusal {
        Refusal::Unreachable { .. } => "unreachable",
        Refusal::AddresseeNotInGroup { .. } => "no_pane",
        Refusal::NoSuchGroup { .. } => "no_group",
        _ => "cannot",
    };
    log::info(
        "msg.plugin.refused",
        fields! { "plugin" => plugin, "reason" => reason, "why" => words(refusal) },
    );
    Said::Refused(reason)
}

/// Work for one linked machine, run on that machine's thread.
pub(crate) type Job = Box<dyn FnOnce(&Arc<Shared>) + Send>;

/// A thread per linked machine, `plugin-carry-<machine>`, that runs the plugins' traffic for it
/// in the order it was queued: the entries a plugin's posts added, what each member holds, and
/// intents carried there. Whoever queues never waits on the machine's link.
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
    fn tell(&self, shared: &Arc<Shared>, tells: Vec<Tell>) {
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
    fn the_two_watches_use_one_delivery_for_the_same_dialog() {
        let holding = HoldingGuard {
            group: "review".into(),
            member: "agent".into(),
            first: 4,
            revision: 5,
            epoch: 6,
            stale: false,
        };
        let stalled = TellPerson {
            plugin: "stalls",
            submission: 10,
            about: Some("p1"),
            block: Some(100),
            body: "the unread message has waited at a dialog",
            delivery_key: Some("review/agent/4/person"),
            options: &[],
            orphaned_at_ms: None,
            expect_holding: Some(&holding),
            unless_holding: false,
            retry: false,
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
