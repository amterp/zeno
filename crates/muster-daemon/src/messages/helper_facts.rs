use std::collections::{BTreeMap, BTreeSet};

use muster_lua::host::{Kind, Observation, Subject};
use muster_msg::Messaging;

use super::presence::Panes;
use super::store::Files;
use crate::plugins::Feed;
use crate::session::Orphaned;

#[derive(Debug, Default)]
pub(crate) struct Facts {
    rests: BTreeMap<String, RestWitness>,
    orphans: BTreeMap<String, (u64, String)>,
    pub(crate) person_in_reach: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RestWitness {
    pub(crate) idle_since_ms: Option<u64>,
    pub(crate) turn: Option<u64>,
}

impl Facts {
    pub(super) fn orphaned(&mut self, new: &[Orphaned]) {
        self.orphans.extend(new.iter().map(|closed| {
            (closed.maker.clone(), (closed.closing.unwrap_or(0), closed.called.clone()))
        }));
    }

    pub(super) fn observe(
        &mut self,
        panes: &Panes,
        messages: &Messaging<Files>,
        feed: &Feed,
        now_ms: u64,
    ) {
        let mut makers = BTreeSet::new();
        self.rests.clear();
        for (pane, at_rest) in panes.closing() {
            if let Some(maker) = panes.orphaned_maker(pane) {
                makers.insert(maker);
            }
            if at_rest {
                let seen = panes.get(pane);
                self.rests.insert(
                    pane.clone(),
                    RestWitness {
                        idle_since_ms: seen.and_then(|seen| seen.idle_since_ms),
                        turn: seen.map(|seen| seen.io.turn_serial()),
                    },
                );
            }
        }
        self.orphans.retain(|maker, _| makers.contains(maker.as_str()));

        let in_reach = messages.human_in_reach(panes);
        if self.person_in_reach != in_reach {
            self.person_in_reach = in_reach;
            feed.push(
                Observation::new(Kind::PersonReach, Subject::None, now_ms)
                    .with("in_reach", in_reach),
            );
        }
    }

    pub(crate) fn rest_witness(&self, pane: &str) -> Option<RestWitness> {
        self.rests.get(pane).copied()
    }

    pub(super) fn orphan_name(&self, maker: &str, closing: u64, panes: &Panes) -> Option<String> {
        let (number, name) = self.orphans.get(maker)?;
        (*number == closing
            && panes.closing().any(|(pane, _)| panes.orphaned_maker(pane) == Some(maker)))
        .then(|| name.clone())
    }
}
