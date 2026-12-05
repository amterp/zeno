use std::collections::BTreeMap;

use muster_lua::host::{Activity, Busy, Kind, Observation, Orphan, Subject, Turn, Wait, World};
use muster_msg::Messaging;
use serde_json::Value as Json;

use super::makers::{Makers, Need};
use super::presence::{Panes, Seen};
use super::store::Files;
use crate::pane::TypedBy;
use crate::plugins::Feed;
use crate::session::Orphaned;

#[derive(Debug, Default)]
pub(crate) struct Facts {
    panes: BTreeMap<String, Observed>,
    orphans: BTreeMap<String, Orphan>,
    remote_busy: BTreeMap<String, Busy>,
    person_in_reach: bool,
    revision: u64,
}

#[derive(Debug)]
struct Observed {
    revision: u64,
    pane: Lifecycle,
}

#[derive(Debug, PartialEq)]
struct Lifecycle {
    maker: Option<String>,
    can_hear: Busy,
    activity: Activity,
    turn: Turn,
    wait: Option<Wait>,
    wait_noticed: bool,
    wait_ran_out: Option<String>,
    work_since_ms: Option<u64>,
    block_since_ms: Option<u64>,
    last_post_ms: Option<u64>,
    asked_since_post: bool,
    orphan: Option<Orphan>,
    rest: Option<Rest>,
    old_notice: Option<Need>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rest {
    since_ms: u64,
    witness: RestWitness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RestWitness {
    pub(crate) idle_since_ms: Option<u64>,
    pub(crate) turn: Option<u64>,
}

impl Facts {
    pub(super) fn orphaned(&mut self, new: &[Orphaned], now_ms: u64) {
        self.orphans.extend(new.iter().map(|closed| {
            let maker = closed.maker.clone();
            let orphan = Orphan {
                maker: maker.clone(),
                since_ms: now_ms,
                called: Some(closed.called.clone()),
            };
            (maker, orphan)
        }));
    }

    pub(super) fn observe(
        &mut self,
        panes: &Panes,
        messages: &Messaging<Files>,
        makers: &Makers,
        feed: &Feed,
        now_ms: u64,
    ) {
        let closing: BTreeMap<_, _> = panes.closing().collect();
        self.orphans.retain(|maker, _| {
            closing.keys().any(|pane| panes.orphaned_maker(pane) == Some(maker))
        });
        let busy = std::mem::take(&mut self.remote_busy);
        if !feed.wants(Kind::PaneLifecycle)
            && !feed.wants(Kind::PersonReach)
            && !feed.wants(Kind::BusyChanged)
        {
            self.panes.clear();
            return;
        }
        let person_in_reach = messages.human_in_reach(panes);
        let mut previous = std::mem::take(&mut self.panes);
        for (pane, maker) in panes.makers() {
            let was = previous.remove(pane);
            let seen = panes.get(pane);
            let can_hear = makers.can_hear(messages, panes, pane, maker, now_ms);
            if let Some(remote) = makers.participant_elsewhere(maker) {
                self.remote_busy.insert(remote.to_string(), can_hear);
            }
            let facts = lifecycle(seen, messages, pane, Some(maker.clone()), can_hear);
            self.changed(pane, was, facts, feed, now_ms);
        }
        for (pane, at_rest) in closing {
            let was = previous.remove(pane);
            let Some(maker) = panes.orphaned_maker(pane) else { continue };
            let seen = panes.get(pane);
            let rest = at_rest.then(|| {
                let witness = RestWitness {
                    idle_since_ms: seen.and_then(|seen| seen.idle_since_ms),
                    turn: seen.map(|seen| seen.io.turn_serial()),
                };
                was.as_ref()
                    .and_then(|was| was.pane.rest)
                    .filter(|rest| rest.witness == witness)
                    .unwrap_or(Rest { since_ms: now_ms, witness })
            });
            let orphan = self.orphans.get(maker).cloned().unwrap_or_else(|| Orphan {
                maker: maker.to_string(),
                since_ms: 0,
                called: None,
            });
            let facts = Lifecycle {
                orphan: Some(orphan),
                rest,
                ..lifecycle(seen, messages, pane, None, Busy::Unknown)
            };
            self.changed(pane, was, facts, feed, now_ms);
        }
        for pane in previous.into_keys() {
            feed.push(Observation::new(Kind::PaneLifecycle, Subject::Pane(pane), now_ms));
        }
        for participant in self
            .remote_busy
            .keys()
            .chain(busy.keys().filter(|name| !self.remote_busy.contains_key(*name)))
        {
            let heard = self.busy_elsewhere(participant);
            let before = busy.get(participant).copied().unwrap_or(Busy::Unknown);
            if heard != before {
                feed.push(
                    Observation::new(Kind::BusyChanged, Subject::None, now_ms)
                        .with("participant", participant.as_str())
                        .with("busy", heard.as_str()),
                );
            }
        }
        if self.person_in_reach != person_in_reach {
            self.person_in_reach = person_in_reach;
            feed.push(
                Observation::new(Kind::PersonReach, Subject::None, now_ms)
                    .with("in_reach", person_in_reach),
            );
        }
    }

    fn changed(
        &mut self,
        pane: &str,
        was: Option<Observed>,
        facts: Lifecycle,
        feed: &Feed,
        now_ms: u64,
    ) {
        let observed = match was {
            Some(was) if was.pane == facts => was,
            _ => {
                self.revision += 1;
                feed.push(
                    Observation::new(Kind::PaneLifecycle, Subject::Pane(pane.to_string()), now_ms)
                        .with("revision", self.revision),
                );
                Observed { revision: self.revision, pane: facts }
            }
        };
        self.panes.insert(pane.to_string(), observed);
    }

    pub(crate) fn apply(&self, world: &mut World) {
        world.person.in_reach = self.person_in_reach;
        for pane in world.panes.iter_mut().filter(|pane| pane.owned) {
            let Some(observed) = self.panes.get(&pane.id) else { continue };
            let facts = &observed.pane;
            let maker =
                facts.maker.as_ref().or_else(|| facts.orphan.as_ref().map(|orphan| &orphan.maker));
            if maker != pane.maker.as_ref() || facts.orphan.is_some() != pane.orphan.is_some() {
                continue;
            }
            pane.activity = facts.activity;
            pane.turn = facts.turn.clone();
            pane.wait.clone_from(&facts.wait);
            pane.orphan.clone_from(&facts.orphan);
            pane.maker_busy = facts.can_hear;
            pane.work_since_ms = facts.work_since_ms;
            pane.block_since_ms = facts.block_since_ms;
            pane.rest_since_ms = facts.rest.map(|rest| rest.since_ms);
            pane.last_post_ms = facts.last_post_ms;
            pane.asked_since_post = facts.asked_since_post;
            pane.facts.insert("lifecycle_revision".into(), Json::from(observed.revision));
            pane.facts.insert("wait_noticed".into(), Json::from(facts.wait_noticed));
            if let Some(ran_out) = &facts.wait_ran_out {
                pane.facts.insert("wait_ran_out".into(), Json::from(ran_out.clone()));
                let limit_ms = u64::try_from(super::waits::limit().as_millis()).unwrap_or(u64::MAX);
                pane.facts.insert("wait_limit_ms".into(), Json::from(limit_ms));
            }
            if let Some(old_notice) = facts.old_notice {
                pane.facts.insert("maker_told".into(), Json::from(old_notice.as_str()));
            }
        }
    }

    pub(crate) fn rest_witness(&self, pane: &str, since_ms: u64) -> Option<RestWitness> {
        let rest = self.panes.get(pane)?.pane.rest?;
        (rest.since_ms == since_ms).then_some(rest.witness)
    }

    pub(super) fn busy_elsewhere(&self, participant: &str) -> Busy {
        self.remote_busy.get(participant).copied().unwrap_or(Busy::Unknown)
    }

    pub(super) fn helper_still_matches(
        &self,
        pane: &str,
        revision: u64,
        panes: &Panes,
        messages: &Messaging<Files>,
    ) -> bool {
        let Some(observed) = self.panes.get(pane).filter(|seen| seen.revision == revision) else {
            return false;
        };
        let facts = &observed.pane;
        let maker = panes.maker_of(pane);
        let hearing = maker.filter(|maker| panes.exists(maker)).map_or(facts.can_hear, |maker| {
            super::makers::local_hearing(messages, panes, maker, super::now_ms())
        });
        let live = lifecycle(panes.get(pane), messages, pane, maker.map(str::to_string), hearing);
        &live == facts
    }

    pub(super) fn orphan_name(&self, maker: &str, since_ms: u64, panes: &Panes) -> Option<String> {
        let close = self.orphans.get(maker).filter(|orphan| orphan.since_ms == since_ms)?;
        panes
            .closing()
            .any(|(pane, _)| panes.orphaned_maker(pane) == Some(maker))
            .then(|| close.called.clone())
            .flatten()
    }
}

fn lifecycle(
    seen: Option<&Seen>,
    messages: &Messaging<Files>,
    pane: &str,
    maker: Option<String>,
    can_hear: Busy,
) -> Lifecycle {
    let activity = match seen.and_then(|seen| seen.activity) {
        Some(muster_msg::Activity::Working) => Activity::Working,
        Some(muster_msg::Activity::Blocked) => Activity::Blocked,
        Some(muster_msg::Activity::Waiting) => Activity::Waiting,
        Some(muster_msg::Activity::Stuck) => Activity::Stuck,
        Some(muster_msg::Activity::Idle) => Activity::Idle,
        None => Activity::Unknown,
    };
    let turn = seen.map_or_else(Turn::default, |seen| Turn {
        serial: seen.io.turn_serial(),
        typed_by: seen.io.turn_typed_by().map(|typed| {
            match typed {
                TypedBy::Someone => "someone",
                TypedBy::Doorbell => "doorbell",
                TypedBy::Chore => "chore",
            }
            .to_string()
        }),
    });
    let wait = seen.and_then(|seen| seen.waiting.as_ref());
    let asking = matches!(activity, Activity::Working | Activity::Waiting)
        && !seen.is_some_and(|seen| seen.io.turn_typed_by() == Some(TypedBy::Someone));
    let last_post_ms =
        (asking || activity == Activity::Idle).then(|| messages.last_post_by(pane)).flatten();
    let asked_since_post = asking && messages.asked_since(pane, last_post_ms.unwrap_or(0));
    Lifecycle {
        maker,
        can_hear,
        activity,
        turn,
        wait: wait.map(|wait| Wait {
            reason: wait.reason.clone(),
            since_ms: wait.since_ms,
            ran_out: false,
        }),
        wait_noticed: wait.is_some_and(|wait| wait.noticed),
        wait_ran_out: seen.and_then(|seen| seen.ran_out.clone()),
        work_since_ms: seen
            .filter(|_| activity == Activity::Working)
            .and_then(|seen| seen.state_since_ms),
        block_since_ms: seen.and_then(|seen| seen.blocked_since_ms),
        last_post_ms,
        asked_since_post,
        orphan: None,
        rest: None,
        old_notice: seen.and_then(|seen| seen.maker_told),
    }
}
