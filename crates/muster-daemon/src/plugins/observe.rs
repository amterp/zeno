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
const PANE_KINDS: [Kind; 8] = [
    Kind::PaneOpened,
    Kind::PaneClosed,
    Kind::PaneState,
    Kind::PaneFacts,
    Kind::PaneAgent,
    Kind::PaneSession,
    Kind::PaneUnread,
    Kind::PaneMoved,
];

/// How much of a message's body a `msg.posted` carries.
const POSTED_BODY_BYTES: usize = 4 * 1024;

/// What the plugins were last told of one pane.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    agent: Option<String>,
    session: Option<String>,
    state: PaneState,
    source: StateSource,
    facts: JsonMap,
    directory: String,
    unread: Option<(String, u32)>,
}

impl Seen {
    fn of(record: &proto::Pane) -> Seen {
        let (state, source, _) = world::shown(record);
        Seen {
            agent: record.agent.clone(),
            session: record.session_id.clone(),
            state,
            source,
            facts: agent_facts(record),
            directory: record.cwd.clone(),
            unread: record
                .unread_input
                .as_ref()
                .map(|unread| (unread.program.clone(), unread.bytes)),
        }
    }
}

/// The facts an agent reports, without the two the daemon measures, which change as somebody
/// types and are not news to a `pane.facts` listener.
fn agent_facts(record: &proto::Pane) -> JsonMap {
    let mut facts = world::facts(record);
    facts.remove("idle_since_ms");
    facts.remove("last_input_ms");
    facts
}

/// The session's half: each pane as last told.
#[derive(Debug)]
pub(crate) struct PaneObserver {
    feed: Arc<Feed>,
    seen: HashMap<String, Seen>,
    /// Set while `seen` holds every pane, which it does only while some plugin listens.
    seeded: bool,
}

impl PaneObserver {
    pub(crate) fn new(feed: Arc<Feed>) -> PaneObserver {
        PaneObserver { feed, seen: HashMap::new(), seeded: false }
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
            Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) => {
                let now = Seen::of(record);
                let Some(before) = self.seen.insert(record.pane.clone(), now.clone()) else {
                    // Opened before anyone listened, and changed before the seed reached it:
                    // known from here on.
                    return;
                };
                for observation in changes(&before, &now, record, rev, now_ms) {
                    self.feed.push(observation);
                }
            }
            Payload::PaneClosed(closed) => {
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
        session: record.session_id.clone(),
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
    let context = record.context_change.as_ref().map(proto::ContextChange::kind);
    if before.session != now.session {
        let change = match context {
            Some(proto::ContextChangeKind::Cleared) => "cleared",
            Some(proto::ContextChangeKind::Compacted) => "compacted",
            _ => "new",
        };
        said.push(
            about(Kind::PaneSession)
                .with("from", word(before.session.as_ref()))
                .with("to", word(now.session.as_ref()))
                .with("change", change),
        );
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
    if (before.state, before.source) != (now.state, now.source) {
        let (_, _, activity) = world::shown(record);
        said.push(
            about(Kind::PaneState)
                .with("from", before.state.as_str())
                .with("to", now.state.as_str())
                .with("source", now.source.as_str())
                .with("from_source", before.source.as_str())
                .with("activity", activity.as_str())
                .with("since_ms", record.state_since_ms.unwrap_or_default()),
        );
    }
    if before.unread != now.unread {
        // The program that stopped reading, or the one that started again.
        let (program, bytes) = match (&now.unread, &before.unread) {
            (Some((program, bytes)), _) => (program.as_str(), Json::from(*bytes)),
            (None, Some((program, _))) => (program.as_str(), Json::Null),
            (None, None) => ("", Json::Null),
        };
        said.push(about(Kind::PaneUnread).with("program", program).with("bytes", bytes));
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
                    let What::Message { author, to, body, urgent, .. } = &entry.what else {
                        continue;
                    };
                    let mut observation =
                        Observation::new(Kind::MsgPosted, subject.clone(), now_ms)
                            .with("seq", entry.seq)
                            .with("from", author.as_str())
                            .with("to", to.clone())
                            .with("urgent", *urgent)
                            .with("body", clipped(body));
                    observation.owned = owned;
                    self.feed.push(observation);
                }
            }
            let places = service.places(&summary.name);
            for (member, through) in &places {
                if before.places.get(member) != Some(through) {
                    let mut observation = Observation::new(Kind::MsgRead, subject.clone(), now_ms)
                        .with("by", member.as_str())
                        .with("through", *through);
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
            agent: Some("claude".into()),
            agent_state: state.into(),
            state_source: proto::StateSource::Hook.into(),
            session_id: Some(session.into()),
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
