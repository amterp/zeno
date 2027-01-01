//! Turns what the daemon accepted into observations (`docs/lua-plugins.md`, section 4.4).
//!
//! Lua reads the same pane record as an API client. Compare accepted records to work out which
//! listeners to tell. Hold the changes from one report so its facts and session arrive together.

use std::collections::BTreeMap;
use std::sync::Arc;

use zeno_api as api;
use zeno_lua::host::{Kind, Observation, Subject};
use zeno_msg::{Messaging, Store, What};

use super::{Feed, ToWorker, pane_deltas};

const POSTED_BODY_BYTES: usize = 4 * 1024;

#[derive(Debug)]
pub(crate) struct PaneObserver {
    feed: Arc<Feed>,
    holding: bool,
    held: Vec<(Option<api::Pane>, api::Pane)>,
}

impl PaneObserver {
    pub(crate) fn new(feed: Arc<Feed>) -> Self {
        Self { feed, holding: false, held: Vec::new() }
    }

    pub(crate) fn settings_changed(&self) {
        self.feed.settings_changed();
    }

    pub(crate) fn hold(&mut self) {
        self.holding = true;
    }

    pub(crate) fn release(&mut self) {
        self.holding = false;
        let now_ms = crate::clock::now_ms();
        let batch = std::mem::take(&mut self.held)
            .into_iter()
            .flat_map(|(before, after)| pane_observations(before.as_ref(), &after, now_ms))
            .collect();
        self.feed.push_batch(batch);
    }

    pub(crate) fn take(&mut self, before: Option<api::Pane>, after: &api::Pane) {
        if !wants_pane_observation(&self.feed, before.as_ref()) {
            return;
        }
        if self.holding {
            if let Some((_, latest)) =
                self.held.iter_mut().find(|(_, pane)| pane.pane == after.pane)
            {
                latest.clone_from(after);
            } else {
                self.held.push((before, after.clone()));
            }
        } else {
            self.feed.push_batch(pane_observations(before.as_ref(), after, crate::clock::now_ms()));
        }
    }

    pub(crate) fn closed(&mut self, pane: &api::Pane, reason: &str, by: Option<&str>) {
        let now_ms = crate::clock::now_ms();
        let mut batch = self.held.iter().position(|(_, held)| held.pane == pane.pane).map_or_else(
            Vec::new,
            |index| {
                let (before, after) = self.held.remove(index);
                pane_observations(before.as_ref(), &after, now_ms)
            },
        );
        if self.feed.wants(Kind::PaneClosed) {
            batch.push(pane_deltas::closed(pane, true, now_ms, Some(reason), by));
        }
        self.feed.push_batch(batch);
    }

    pub(crate) fn forgotten(&self, pane: &str) {
        let now_ms = crate::clock::now_ms();
        self.feed.push(Observation::new(
            Kind::PaneForgotten,
            Subject::Pane(pane.to_string()),
            now_ms,
        ));
    }
}

pub(crate) fn wants_pane_observation(feed: &Feed, before: Option<&api::Pane>) -> bool {
    if before.is_some() {
        feed.wants_any(pane_deltas::CHANGE_KINDS)
    } else {
        feed.wants(Kind::PaneOpened)
    }
}

fn pane_observations(
    before: Option<&api::Pane>,
    after: &api::Pane,
    at_ms: u64,
) -> Vec<Observation> {
    before.map_or_else(
        || vec![pane_deltas::opened(after, true, at_ms)],
        |before| pane_deltas::changed(before, after, true, at_ms),
    )
}

/// What the plugins were last told of one group.
#[derive(Debug, Default)]
struct GroupSeen {
    latest: u64,
    /// How far a member here had read when the group's entries were not all here. The link brings
    /// them again, and those up to this one are not new.
    read_before: u64,
    places: BTreeMap<String, u64>,
}

/// The messaging service's half: each group's newest entry and where each member has read.
#[derive(Debug)]
pub(crate) struct MessageObserver {
    feed: Arc<Feed>,
    groups: BTreeMap<String, GroupSeen>,
    seeded: bool,
}

impl MessageObserver {
    pub(crate) fn new(feed: Arc<Feed>) -> MessageObserver {
        MessageObserver { feed, groups: BTreeMap::new(), seeded: false }
    }

    fn listening(&mut self) -> bool {
        if self.feed.wants(Kind::MsgPosted) || self.feed.wants(Kind::MsgRead) {
            return true;
        }
        if self.seeded {
            self.groups.clear();
            self.seeded = false;
        }
        false
    }

    /// Queues an observation some plugin wants.
    pub(crate) fn push(&self, observation: Observation) {
        self.feed.push(observation);
    }

    /// Has the worker send the person's answer to the machine whose plugin raised its banner.
    /// Never waits: the messaging lock is held.
    pub(crate) fn carry_banner_answer(&self, answer: zeno_msg::BannerAnswer) {
        self.feed.tell_worker(ToWorker::CarryBannerAnswer(Box::new(answer)));
    }

    /// Takes the service as it stands as what the plugins know.
    pub(crate) fn seed<S: Store>(&mut self, service: &Messaging<S>) {
        // Once seeded, `observe` keeps up with the service.
        if !self.listening() || self.seeded {
            return;
        }
        self.groups = service
            .groups()
            .into_iter()
            .map(|summary| {
                let places = service.read_through(&summary.name);
                let read_before = places.values().copied().max().unwrap_or_default();
                (summary.name, GroupSeen { latest: summary.latest, read_before, places })
            })
            .collect();
        self.seeded = true;
    }

    /// What changed in `service` since it was last observed: every entry posted, then every
    /// read cursor that moved.
    pub(crate) fn observe<S: Store>(
        &mut self,
        service: &Messaging<S>,
        place: impl Fn(&mut zeno_api::Entry),
    ) {
        if !self.listening() {
            return;
        }
        if !self.seeded {
            self.seed(service);
            return;
        }
        let now_ms = crate::clock::now_ms();
        let mut groups = BTreeMap::new();
        for summary in service.groups() {
            let before = self.groups.remove(&summary.name).unwrap_or_default();
            let subject = Subject::Group(summary.name.clone());
            let owned = summary.home.is_none();
            let told = before.latest.max(before.read_before);
            if summary.latest > told {
                let entries = service.entries(&summary.name).unwrap_or_default();
                let new = entries.partition_point(|entry| entry.seq <= told);
                for entry in &entries[new..] {
                    let What::Message { .. } = &entry.what else {
                        continue;
                    };
                    let mut entry =
                        crate::api::message_entry(entry, None, |body| clipped(body).to_string());
                    place(&mut entry);
                    let entry = zeno_api::json::message_json("zeno.api.Entry", &entry);
                    let mut observation =
                        Observation::new(Kind::MsgPosted, subject.clone(), now_ms)
                            .with("entry", entry);
                    observation.owned = owned;
                    self.feed.push(observation);
                }
            }
            let places = service.read_through(&summary.name);
            for (member, through) in &places {
                if before.places.get(member) != Some(through) {
                    let mut observation = Observation::new(Kind::MsgRead, subject.clone(), now_ms)
                        .with("member", member.as_str())
                        .with("place", *through);
                    observation.owned = owned;
                    self.feed.push(observation);
                }
            }
            // A group deleted and made again starts over once its entries are here.
            let read_before =
                if summary.latest < before.read_before { before.read_before } else { 0 };
            let latest = summary.latest;
            groups.insert(summary.name, GroupSeen { latest, read_before, places });
        }
        self.groups = groups;
    }
}

pub(crate) fn message_posted(
    feed: &Feed,
    group: &str,
    entry: &api::Entry,
    owned: bool,
    at_ms: u64,
) {
    if !feed.wants(Kind::MsgPosted) {
        return;
    }
    let Some(api::entry::What::Post(post)) = &entry.what else { return };
    let mut entry = entry.clone();
    entry.what = Some(api::entry::What::Post(api::Post {
        body: clipped(&post.body).to_owned(),
        ..post.clone()
    }));
    let entry = api::json::message_json("zeno.api.Entry", &entry);
    let mut observation =
        Observation::new(Kind::MsgPosted, Subject::Group(group.to_owned()), at_ms)
            .with("entry", entry);
    observation.owned = owned;
    feed.push(observation);
}

/// The first 4 KiB of a body, cut where a character ends.
fn clipped(body: &str) -> &str {
    if body.len() <= POSTED_BODY_BYTES {
        return body;
    }
    let mut end = POSTED_BODY_BYTES;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    &body[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeno_lua::host::Wanted;

    fn feed_wanting(kinds: &[Kind]) -> Arc<Feed> {
        let feed = Arc::new(Feed::new());
        let mut wanted = Wanted::NONE;
        for kind in kinds {
            wanted.add(*kind);
        }
        feed.set_wanted(wanted);
        feed
    }

    fn record(state: api::PaneState, session: &str) -> api::Pane {
        api::Pane {
            pane: "p1".into(),
            harness: Some("claude".into()),
            state: state.into(),
            state_source: api::StateSource::Hook.into(),
            session: Some(session.into()),
            ..api::Pane::default()
        }
    }

    #[test]
    fn a_report_that_changes_session_and_state_says_the_session_first() {
        let feed = feed_wanting(&[Kind::PaneState, Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let before = record(api::PaneState::Idle, "s1");
        observer.take(Some(before), &record(api::PaneState::Working, "s2"));

        let told = feed.take(16);
        let kinds: Vec<&str> = told.iter().map(Observation::kind_name).collect();
        assert_eq!(kinds, ["pane.session", "pane.state"]);
        assert_eq!(told[0].body["from"], "s1");
        assert_eq!(told[0].body["to"], "s2");
        assert_eq!(told[1].body["from"], "idle");
        assert_eq!(told[1].body["to"], "working");
    }

    #[test]
    fn a_held_report_tells_its_new_facts_under_the_session_it_names() {
        let feed = feed_wanting(&[Kind::PaneFacts, Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let before = record(api::PaneState::Idle, "s1");
        let facts = Some(api::Facts { context_used: Some(40.0), ..Default::default() });
        let reported = api::Pane { facts: facts.clone(), ..before.clone() };
        observer.hold();
        observer.take(Some(before), &reported);
        let after = api::Pane { facts, ..record(api::PaneState::Idle, "s2") };
        observer.take(Some(reported), &after);
        assert!(feed.take(16).is_empty(), "told before the report ended");
        observer.release();

        let told = feed.take(16);
        let kinds: Vec<&str> = told.iter().map(Observation::kind_name).collect();
        assert_eq!(kinds, ["pane.session", "pane.facts"]);
        assert_eq!(told[0].body["to"], "s2");
        assert_eq!(told[1].body["changed"], serde_json::json!(["context_used"]));
    }

    #[test]
    fn starting_and_stopping_a_self_compaction_does_not_report_a_context_change() {
        let feed = feed_wanting(&[Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let pane = record(api::PaneState::Idle, "s1");
        let compacting = api::Pane { compacting_itself: true, ..pane.clone() };
        observer.take(Some(pane.clone()), &compacting);
        observer.take(Some(compacting), &pane);

        let told = feed.take(16);
        assert_eq!(told.len(), 2);
        assert!(told.iter().all(|event| !event.body.contains_key("change")));
    }

    #[test]
    fn a_context_cleared_within_one_session_is_told_as_a_session_change() {
        let feed = feed_wanting(&[Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let before = record(api::PaneState::Idle, "s1");
        let change =
            |kind: api::ContextChangeKind| Some(api::ContextChange { at_ms: 5, kind: kind.into() });
        let cleared = api::Pane {
            context_generation: 1,
            context_change: change(api::ContextChangeKind::Cleared),
            ..before.clone()
        };
        observer.take(Some(before), &cleared);
        observer.take(Some(cleared.clone()), &cleared);
        let again = api::Pane { context_generation: 2, ..cleared.clone() };
        observer.take(Some(cleared), &again);
        let compacted = api::Pane {
            context_generation: 3,
            context_change: change(api::ContextChangeKind::Compacted),
            ..again.clone()
        };
        observer.take(Some(again), &compacted);
        observer.take(Some(compacted.clone()), &api::Pane { context_generation: 4, ..compacted });

        let told = feed.take(16);
        let changes: Vec<_> = told.iter().map(|said| said.body["change"].clone()).collect();
        assert_eq!(changes, ["cleared", "cleared", "compacted", "cleared"], "{told:?}");
        assert_eq!(told[0].body["from"], "s1");
        assert_eq!(told[0].body["to"], "s1");
    }

    #[test]
    fn nothing_is_kept_or_sent_while_no_plugin_listens() {
        let feed = feed_wanting(&[]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        observer.hold();
        observer.take(None, &record(api::PaneState::Idle, "s1"));
        assert!(observer.held.is_empty());
        assert!(feed.take(16).is_empty());
    }

    #[test]
    fn a_close_has_its_last_record_and_who_closed_it() {
        let feed = feed_wanting(&[Kind::PaneClosed]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        observer.closed(&record(api::PaneState::Idle, "s1"), "requested", Some("person"));
        let [event] = feed.take(16).try_into().expect("one event");
        let event: Observation = event;
        assert_eq!(event.body["last"]["pane"], "p1");
        assert_eq!(event.body["last"]["session"], "s1");
        assert_eq!(event.body["reason"], "requested");
        assert_eq!(event.body["by"], "person");
    }

    #[test]
    fn a_body_is_cut_where_a_character_ends() {
        let long = "é".repeat(POSTED_BODY_BYTES);
        let cut = clipped(&long);
        assert!(cut.len() <= POSTED_BODY_BYTES && cut.len() >= POSTED_BODY_BYTES - 1);
        assert_eq!(clipped("short"), "short");
    }
}

#[cfg(test)]
#[test]
fn every_public_event_kind_has_a_producer() {
    let sources = [
        include_str!("observe.rs"),
        include_str!("worker.rs"),
        include_str!("workspace.rs"),
        include_str!("../api/linked.rs"),
        include_str!("../api/type_events.rs"),
        include_str!("../messages/helper_facts.rs"),
        include_str!("../messages/holding.rs"),
        include_str!("../../../zeno-lua/src/host.rs"),
        include_str!("../../../zeno-lua/src/instance.rs"),
        include_str!("../../../zeno-lua/src/pane_events.rs"),
        include_str!("../../../zeno-lua/src/runtime.rs"),
    ];
    let production: Vec<String> = sources
        .iter()
        .map(|source| {
            source.split("#[cfg(test)]\nmod ").next().unwrap().split_whitespace().collect()
        })
        .collect();
    for kind in Kind::NAMED {
        let literal = format!("Observation{{kind:Kind::{kind:?},");
        let from_literal = production.iter().any(|source| source.contains(&literal));
        let from_constructor = ["Observation::new", "about", "from_to"].iter().any(|constructor| {
            let call = format!("{constructor}(Kind::{kind:?}");
            production.iter().any(|source| {
                source
                    .match_indices(&call)
                    .any(|(start, call)| source[start + call.len()..].starts_with([',', ')']))
            })
        });
        assert!(from_literal || from_constructor, "{} is accepted without a producer", kind.name());
        assert!(
            kind.fields().iter().all(|field| !["kind", "at_ms", "pane", "group"].contains(field))
        );
    }
}
