use std::collections::BTreeMap;

use muster_lua::host::{Kind, Observation, Subject};
use muster_msg::Messaging;

use super::presence::Panes;
use super::store::Files;
use crate::plugins::Feed;

#[derive(Debug, Default)]
pub(crate) struct Facts {
    rests: BTreeMap<String, RestWitness>,
    pub(crate) person_in_reach: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RestWitness {
    pub(crate) idle_since_ms: Option<u64>,
    pub(crate) turn: Option<u64>,
}

impl Facts {
    pub(super) fn observe(
        &mut self,
        panes: &Panes,
        _messages: &Messaging<Files>,
        _feed: &Feed,
        _now_ms: u64,
    ) {
        self.rests.clear();
        for (pane, at_rest) in panes.closing() {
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
    }

    /// Publishes whether the person is in reach. Called after holdings are populated so a plugin
    /// woken by `person.reach` on startup or after a handoff never sees an empty holdings table.
    pub(super) fn observe_person_reach(
        &mut self,
        panes: &Panes,
        messages: &Messaging<Files>,
        feed: &Feed,
        now_ms: u64,
    ) {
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
}
