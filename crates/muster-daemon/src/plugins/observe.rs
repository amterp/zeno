//! Turns what the daemon accepted into observations (`docs/lua-plugins.md`, section 4.4).
//!
//! A pane's event carries its whole record as it is now, so each observation is worked out by
//! comparing that record with the one the plugins were last told of. The comparison is kept only
//! while some plugin listens: a daemon with no listener pays one atomic load per event.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use muster_daemon_proto as proto;
use muster_lua::host::{Json, JsonMap, Kind, Observation, PaneState, StateSource, Subject};
use muster_msg::{Messaging, Store, What};

use super::Feed;
use super::world;

/// The kinds worked out from a pane's record. Any of them wanted keeps the comparison.
const PANE_KINDS: [Kind; 13] = [
    Kind::PaneOpened,
    Kind::PaneClosed,
    Kind::PaneState,
    Kind::PaneFacts,
    Kind::PaneAgent,
    Kind::PaneSession,
    Kind::PaneUnread,
    Kind::PaneMoved,
    Kind::PaneTurn,
    Kind::PaneUnreadInput,
    Kind::PaneMaker,
    Kind::PaneChanged,
    Kind::PaneHarness,
];

/// How much of a message's body a `msg.posted` carries.
const POSTED_BODY_BYTES: usize = 4 * 1024;

/// What the plugins were last told of one pane.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    agent: Option<String>,
    session: Option<String>,
    /// The context generation and the last change the harness reported.
    context_generation: u64,
    change: Option<proto::ContextChange>,
    state: PaneState,
    source: StateSource,
    state_since_ms: Option<u64>,
    episodes: muster_core::mirror::backend::PaneEpisodes,
    facts: JsonMap,
    directory: String,
    unread: Option<proto::UnreadInput>,
}

impl Seen {
    fn of(record: &proto::Pane) -> Seen {
        let (state, source, _) = world::shown(record);
        Seen {
            agent: record.harness.clone(),
            session: record.session.clone(),
            context_generation: record.context_generation,
            change: record.context_change.clone(),
            state,
            source,
            state_since_ms: record.state_since_ms,
            episodes: record.episodes(),
            facts: agent_facts(record),
            directory: record.directory.clone(),
            unread: record.unread_input.clone(),
        }
    }
}

/// The facts an agent reports, without the two the daemon measures, which change as somebody
/// types and are not news to a `pane.facts` listener.
fn agent_facts(record: &proto::Pane) -> JsonMap {
    let mut facts = world::facts(record);
    facts.remove("idle_since_ms");
    facts
}

/// The session's half: each pane as last told.
#[derive(Debug)]
pub(crate) struct PaneObserver {
    feed: Arc<Feed>,
    seen: HashMap<String, Seen>,
    /// Set while `seen` holds every pane, which it does only while some plugin listens.
    seeded: bool,
    /// Set while the daemon takes in one report, whose changes are told as one.
    holding: bool,
    /// Each pane's newest record and event number while holding.
    held: Vec<(proto::Pane, u64)>,
}

impl PaneObserver {
    pub(crate) fn new(feed: Arc<Feed>) -> PaneObserver {
        PaneObserver { feed, seen: HashMap::new(), seeded: false, holding: false, held: Vec::new() }
    }

    /// The settings some pane resolves to may have changed (`Session::plugin_settings`).
    pub(crate) fn settings_changed(&self) {
        self.feed.settings_changed();
    }

    fn listening(&mut self) -> bool {
        if PANE_KINDS.iter().any(|kind| self.feed.wants(*kind)) {
            return true;
        }
        if self.seeded {
            self.seen.clear();
            self.seeded = false;
        }
        false
    }

    /// Takes every pane as it stands as what the plugins know, so that the next change to each
    /// is told as a change. Called once some plugin listens.
    pub(crate) fn seed<'a>(&mut self, records: impl Iterator<Item = &'a proto::Pane>) {
        if !self.listening() {
            return;
        }
        self.seen = records.map(|record| (record.pane.clone(), Seen::of(record))).collect();
        self.seeded = true;
    }

    /// Holds back what changes until [`PaneObserver::release`], so that a report changing a
    /// pane's session and its facts is told with the facts under the new session.
    pub(crate) fn hold(&mut self) {
        self.holding = true;
    }

    /// Tells what changed since [`PaneObserver::hold`].
    pub(crate) fn release(&mut self) {
        self.holding = false;
        let now_ms = crate::state_since::now_ms();
        for (record, rev) in std::mem::take(&mut self.held) {
            self.changed(&record, rev, now_ms);
        }
    }

    fn release_pane(&mut self, pane: &str, now_ms: u64) {
        if let Some(index) = self.held.iter().position(|(record, _)| record.pane == pane) {
            let (record, rev) = self.held.remove(index);
            self.changed(&record, rev, now_ms);
        }
    }

    fn changed(&mut self, record: &proto::Pane, rev: u64, now_ms: u64) {
        let now = Seen::of(record);
        let Some(before) = self.seen.insert(record.pane.clone(), now.clone()) else {
            // Opened before anyone listened, and changed before the seed reached it: known from
            // here on.
            return;
        };
        for observation in changes(&before, &now, record, rev, now_ms) {
            self.feed.push(observation);
        }
    }

    /// What `payload` changed, sent to the plugins in the order section 4.4 gives. `rev` is the
    /// event's number, which orders a pane's observations; `closed_by` is who asked for a pane
    /// that closes.
    pub(crate) fn observe(
        &mut self,
        payload: &proto::event::Event,
        rev: u64,
        closed_by: Option<&str>,
    ) {
        use proto::event::Event as Payload;
        if !self.listening() {
            return;
        }
        let now_ms = crate::state_since::now_ms();
        match payload {
            Payload::PaneOpened(proto::PaneOpened { pane: Some(record) }) => {
                self.seen.insert(record.pane.clone(), Seen::of(record));
                self.feed.push(about(Kind::PaneOpened, record, rev, now_ms));
            }
            Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) if self.holding => {
                match self.held.iter_mut().find(|(held, _)| held.pane == record.pane) {
                    Some(held) => *held = (record.clone(), rev),
                    None => self.held.push((record.clone(), rev)),
                }
            }
            Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) => {
                self.changed(record, rev, now_ms);
            }
            Payload::PaneClosed(closed) => {
                self.release_pane(&closed.pane, now_ms);
                self.seen.remove(&closed.pane);
                let reason = match closed.reason() {
                    proto::CloseReason::Exited => "exited",
                    proto::CloseReason::Requested | proto::CloseReason::Unspecified => "requested",
                };
                let mut observation =
                    Observation::new(Kind::PaneClosed, Subject::Pane(closed.pane.clone()), now_ms)
                        .with("reason", reason);
                observation.rev = rev;
                if let Some(by) = closed_by {
                    observation = observation.with("by", by);
                }
                self.feed.push(observation);
            }
            _ => {}
        }
    }

    /// A closed pane can no longer be reopened.
    pub(crate) fn forgotten(&self, pane: &str) {
        let now_ms = crate::state_since::now_ms();
        self.feed.push(Observation::new(
            Kind::PaneForgotten,
            Subject::Pane(pane.to_string()),
            now_ms,
        ));
    }
}

fn about(kind: Kind, record: &proto::Pane, rev: u64, at_ms: u64) -> Observation {
    Observation {
        session: record.session.clone(),
        context_generation: record.context_generation,
        rev,
        ..Observation::new(kind, Subject::Pane(record.pane.clone()), at_ms)
    }
}

fn word(value: Option<&String>) -> Json {
    value.map_or(Json::Null, |value| Json::from(value.as_str()))
}

/// Everything one change to a pane's record says, agent first and state last, so that a listener
/// never judges one session's facts against another's.
fn changes(
    before: &Seen,
    now: &Seen,
    record: &proto::Pane,
    rev: u64,
    at_ms: u64,
) -> Vec<Observation> {
    let mut said = Vec::new();
    let about = |kind| about(kind, record, rev, at_ms);
    if before.agent != now.agent {
        said.push(
            about(Kind::PaneAgent)
                .with("from", word(before.agent.as_ref()))
                .with("to", word(now.agent.as_ref())),
        );
    }
    // An agent arriving or leaving starts a context too, which `pane.agent` has said.
    let started_over =
        now.context_generation != before.context_generation && before.agent == now.agent;
    let session_changed = before.session != now.session;
    if session_changed
        || started_over
        || before.episodes.compacting_itself != now.episodes.compacting_itself
    {
        let mut event = about(Kind::PaneSession)
            .with("from", word(before.session.as_ref()))
            .with("to", word(now.session.as_ref()))
            .with("compacting_itself", now.episodes.compacting_itself);
        if session_changed || started_over {
            let harness_said =
                now.change.as_ref().filter(|_| started_over && now.change != before.change);
            let change = match harness_said.map(proto::ContextChange::kind) {
                Some(proto::ContextChangeKind::Compacted) => "compacted",
                _ if session_changed => "new",
                _ => "cleared",
            };
            event = event.with("change", change);
        }
        said.push(event);
    }
    if before.facts != now.facts {
        let keys: std::collections::BTreeSet<&String> =
            before.facts.keys().chain(now.facts.keys()).collect();
        let changed: Vec<Json> = keys
            .into_iter()
            .filter(|key| before.facts.get(*key) != now.facts.get(*key))
            .map(|key| Json::from(key.as_str()))
            .collect();
        said.push(
            about(Kind::PaneFacts)
                .with("changed", changed)
                .with("facts", Json::Object(world::facts(record))),
        );
    }
    if (before.state, before.source, before.state_since_ms)
        != (now.state, now.source, now.state_since_ms)
        || before.episodes.in_reach != now.episodes.in_reach
        || before.episodes.rest != now.episodes.rest
        || before.episodes.block != now.episodes.block
        || before.episodes.wait != now.episodes.wait
    {
        let (_, _, activity) = world::shown(record);
        said.push(
            about(Kind::PaneState)
                .with("from", before.state.as_str())
                .with("to", now.state.as_str())
                .with("source", now.source.as_str())
                .with("from_source", before.source.as_str())
                .with("activity", activity.as_str())
                .with("state_since_ms", record.state_since_ms.map_or(Json::Null, Json::from))
                .with("in_reach", now.episodes.in_reach),
        );
    }
    if before.unread != now.unread {
        // The program that stopped reading, or the one that started again.
        let (program, bytes) = match (&now.unread, &before.unread) {
            (Some(unread), _) => (unread.program.as_str(), Json::from(unread.bytes)),
            (None, Some(unread)) => (unread.program.as_str(), Json::Null),
            (None, None) => ("", Json::Null),
        };
        said.push(about(Kind::PaneUnread).with("program", program).with("bytes", bytes));
        said.push(about(Kind::PaneUnreadInput));
    }
    if before.episodes.turn != now.episodes.turn || before.episodes.work != now.episodes.work {
        said.push(about(Kind::PaneTurn));
    }
    if before.episodes.orphan != now.episodes.orphan {
        said.push(about(Kind::PaneMaker));
    }
    if before.episodes.pending != now.episodes.pending {
        said.push(about(Kind::PaneChanged));
    }
    if before.episodes.can != now.episodes.can || before.agent != now.agent {
        said.push(about(Kind::PaneHarness));
    }
    if before.directory != now.directory {
        said.push(about(Kind::PaneMoved).with("directory", now.directory.as_str()));
    }
    said
}

/// What the plugins were last told of one group.
#[derive(Debug, Default)]
struct GroupSeen {
    latest: u64,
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

    /// Takes the service as it stands as what the plugins know.
    pub(crate) fn seed<S: Store>(&mut self, service: &Messaging<S>) {
        if !self.listening() {
            return;
        }
        self.groups = service
            .groups()
            .into_iter()
            .map(|summary| {
                let places = service.places(&summary.name);
                (summary.name, GroupSeen { latest: summary.latest, places })
            })
            .collect();
        self.seeded = true;
    }

    /// What changed in `service` since it was last observed: every entry posted, then every
    /// read cursor that moved.
    pub(crate) fn observe<S: Store>(&mut self, service: &Messaging<S>) {
        if !self.listening() {
            return;
        }
        if !self.seeded {
            self.seed(service);
            return;
        }
        let now_ms = crate::state_since::now_ms();
        let mut groups = BTreeMap::new();
        for summary in service.groups() {
            let before = self.groups.remove(&summary.name).unwrap_or_default();
            let subject = Subject::Group(summary.name.clone());
            let owned = summary.home.is_none();
            if summary.latest > before.latest {
                let entries = service.entries(&summary.name).unwrap_or_default();
                let new = entries.partition_point(|entry| entry.seq <= before.latest);
                for entry in &entries[new..] {
                    let What::Message { .. } = &entry.what else {
                        continue;
                    };
                    let entry =
                        crate::api::message_entry(entry, None, |body| clipped(body).to_string());
                    let entry = muster_api::json::message_json("muster.api.Entry", &entry);
                    let mut observation =
                        Observation::new(Kind::MsgPosted, subject.clone(), now_ms)
                            .with("entry", entry);
                    observation.owned = owned;
                    self.feed.push(observation);
                }
            }
            let places = service.places(&summary.name);
            for (member, through) in &places {
                if before.places.get(member) != Some(through) {
                    let mut observation = Observation::new(Kind::MsgRead, subject.clone(), now_ms)
                        .with("member", member.as_str())
                        .with("place", *through);
                    observation.owned = owned;
                    self.feed.push(observation);
                }
            }
            groups.insert(summary.name, GroupSeen { latest: summary.latest, places });
        }
        self.groups = groups;
    }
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
    use muster_lua::host::Wanted;

    fn feed_wanting(kinds: &[Kind]) -> Arc<Feed> {
        let feed = Arc::new(Feed::new());
        let mut wanted = Wanted::NONE;
        for kind in kinds {
            wanted.add(*kind);
        }
        feed.set_wanted(wanted);
        feed
    }

    fn record(state: proto::AgentState, session: &str) -> proto::Pane {
        proto::Pane {
            pane: "p1".into(),
            harness: Some("claude".into()),
            agent_state: state.into(),
            state_source: proto::StateSource::Hook.into(),
            session: Some(session.into()),
            ..proto::Pane::default()
        }
    }

    fn changed(record: proto::Pane) -> proto::event::Event {
        proto::event::Event::PaneChanged(proto::PaneChanged { pane: Some(record) })
    }

    #[test]
    fn a_report_that_changes_session_and_state_says_the_session_first() {
        let feed = feed_wanting(&[Kind::PaneState, Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let before = record(proto::AgentState::Idle, "s1");
        observer.seed(std::iter::once(&before));
        observer.observe(&changed(record(proto::AgentState::Working, "s2")), 7, None);

        let told = feed.take(16);
        let kinds: Vec<&str> = told.iter().map(Observation::kind_name).collect();
        assert_eq!(kinds, ["pane.session", "pane.state"]);
        assert_eq!(told[0].body["from"], "s1");
        assert_eq!(told[1].session.as_deref(), Some("s2"));
        assert_eq!(
            (told[1].body["from"].as_str(), told[1].body["to"].as_str()),
            (Some("idle"), Some("working"))
        );
        assert_eq!(told[1].rev, 7);
    }

    #[test]
    fn a_held_report_tells_its_new_facts_under_the_session_it_names() {
        let feed = feed_wanting(&[Kind::PaneFacts, Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let before = record(proto::AgentState::Idle, "s1");
        observer.seed(std::iter::once(&before));

        // As `Session::report` emits them: the facts first, still under the old session.
        let facts = Some(proto::AgentFacts { context_used: Some(40.0), ..Default::default() });
        observer.hold();
        observer.observe(&changed(proto::Pane { facts: facts.clone(), ..before.clone() }), 3, None);
        let after = proto::Pane { facts, ..record(proto::AgentState::Idle, "s2") };
        observer.observe(&changed(after), 4, None);
        assert!(feed.take(16).is_empty(), "told before the report ended");
        observer.release();

        let told = feed.take(16);
        let kinds: Vec<&str> = told.iter().map(Observation::kind_name).collect();
        assert_eq!(kinds, ["pane.session", "pane.facts"]);
        assert_eq!(told[1].session.as_deref(), Some("s2"));
        assert_eq!(told[1].rev, 4);
    }

    #[test]
    fn starting_and_stopping_a_self_compaction_does_not_report_a_context_change() {
        let feed = feed_wanting(&[Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let pane = record(proto::AgentState::Idle, "s1");
        observer.seed(std::iter::once(&pane));
        observer.observe(
            &changed(proto::Pane { compacting_itself: true, ..pane.clone() }),
            2,
            None,
        );
        observer.observe(&changed(pane), 3, None);

        let told = feed.take(16);
        assert_eq!(told.len(), 2);
        assert_eq!(told[0].body["compacting_itself"], true);
        assert_eq!(told[1].body["compacting_itself"], false);
        assert!(told.iter().all(|event| !event.body.contains_key("change")));
    }

    #[test]
    fn a_context_cleared_within_one_session_is_told_as_a_session_change() {
        let feed = feed_wanting(&[Kind::PaneSession]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let before = record(proto::AgentState::Idle, "s1");
        observer.seed(std::iter::once(&before));
        let change = |kind| {
            let mut change = proto::ContextChange { at_ms: 5, id: None, kind: 0 };
            change.set_kind(kind);
            Some(change)
        };
        let cleared = proto::Pane {
            context_generation: 1,
            context_change: change(proto::ContextChangeKind::Cleared),
            ..before.clone()
        };
        observer.observe(&changed(cleared.clone()), 2, None);
        observer.observe(&changed(cleared.clone()), 3, None);
        // Cleared again in the same millisecond, which only the generation tells apart.
        let again = proto::Pane { context_generation: 2, ..cleared.clone() };
        observer.observe(&changed(again.clone()), 4, None);
        let compacted = proto::Pane {
            context_generation: 3,
            context_change: change(proto::ContextChangeKind::Compacted),
            ..again
        };
        observer.observe(&changed(compacted.clone()), 5, None);
        // A report's clear that names no kind of change.
        observer.observe(&changed(proto::Pane { context_generation: 4, ..compacted }), 6, None);

        let told = feed.take(16);
        let changes: Vec<_> = told.iter().map(|said| said.body["change"].clone()).collect();
        assert_eq!(changes, ["cleared", "cleared", "compacted", "cleared"], "{told:?}");
        assert_eq!(
            told.iter().map(|said| said.context_generation).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(
            (told[0].body["from"].as_str(), told[0].body["to"].as_str()),
            (Some("s1"), Some("s1"))
        );
    }

    #[test]
    fn nothing_is_kept_or_sent_while_no_plugin_listens() {
        let feed = feed_wanting(&[]);
        let mut observer = PaneObserver::new(Arc::clone(&feed));
        let opened = proto::event::Event::PaneOpened(proto::PaneOpened {
            pane: Some(record(proto::AgentState::Idle, "s1")),
        });
        observer.observe(&opened, 1, None);
        assert!(observer.seen.is_empty());
        assert!(feed.take(16).is_empty());
    }

    #[test]
    fn a_body_is_cut_where_a_character_ends() {
        let long = "é".repeat(POSTED_BODY_BYTES);
        let cut = clipped(&long);
        assert!(cut.len() <= POSTED_BODY_BYTES && cut.len() >= POSTED_BODY_BYTES - 1);
        assert_eq!(clipped("short"), "short");
    }
}
