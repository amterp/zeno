//! The daemon's panes and groups as a plugin reads them (`docs/contracts.md`, section 5.3):
//! copies made from the daemon's own records, so that no Lua runs under a lock.

use muster_daemon_proto as proto;
use muster_lua::host::{
    Activity, Can, Episode, Group, GroupHome, Json, JsonMap, Member, Orphan, Pane, PaneState,
    Pending, StateSource, Turn, Unread, UnreadInput, Wait, Work,
};
use muster_msg::GroupSummary;

/// A pane this daemon runs, as a plugin reads it. `helpers` are the callsigns of the panes made
/// for it.
pub(crate) fn pane(
    record: &proto::Pane,
    machine: &str,
    hidden: bool,
    helpers: Vec<String>,
    compact_focus: bool,
) -> Pane {
    let (state, state_source, activity) = shown(record);
    let facts = record.facts.as_ref();
    let mut pane =
        Pane {
            id: record.pane.clone(),
            callsign: record.callsign.clone().unwrap_or_default(),
            name: record.name.as_deref().map(str::trim).unwrap_or_default().to_string(),
            title: record.title.clone(),
            directory: record.directory.clone(),
            machine: machine.to_string(),
            owned: true,
            harness: record.harness.clone(),
            session: record.session.clone(),
            state,
            state_source,
            state_since_ms: record.state_since_ms,
            last_input_at_ms: record.last_input_at_ms,
            activity,
            wait: facts.and_then(|facts| facts.waiting.clone()).map(|reason| Wait {
                reason,
                since_ms: record.state_since_ms.unwrap_or_default(),
                ran_out: false,
                ..Wait::default()
            }),
            orphan: (record.maker_closed)
                .then(|| record.maker.clone())
                .flatten()
                .map(|maker| Orphan { maker, since_ms: 0, called: None, ..Orphan::default() }),
            facts: self::facts(record),
            can: Can {
                compact: record.agent_compacts,
                compact_focus: record.agent_compacts && compact_focus,
                clear: record.agent_clears,
                read_prompt: false,
                r#type: false,
            },
            unread: record.unread_input.as_ref().map(|unread| Unread {
                program: unread.program.clone(),
                bytes: unread.bytes.into(),
            }),
            maker: record.maker.clone(),
            helpers,
            quiet: record.quiet,
            hidden,
            context_generation: record.context_generation,
            ..Pane::default()
        };
    let published = crate::api::panes::pane(record, hidden, &muster_api::Source::default());
    pane.kind_fields = kind_fields(&published);
    publish_episodes(&mut pane, &published);
    pane
}

/// A pane another machine runs, as a plugin here reads it from this daemon's mirror of that
/// machine (`daemon/api/linked.rs`), on the machine the link calls `machine`. The mirror carries
/// the API's view of a pane, so what only the owning daemon knows is absent: its queued
/// compaction, whether its harness can compact, and its helpers. The owning daemon checks
/// those when an intent reaches it.
pub(crate) fn mirrored(pane: &muster_api::Pane, machine: &str) -> Pane {
    use muster_api::PaneState as Shown;
    let state = match pane.state() {
        Shown::Working => PaneState::Working,
        Shown::Blocked => PaneState::Blocked,
        Shown::Idle => PaneState::Idle,
        Shown::Waiting => PaneState::Waiting,
        Shown::Stuck => PaneState::Stuck,
        Shown::Done => PaneState::Done,
        Shown::Unreachable => PaneState::Unreachable,
        Shown::Unspecified | Shown::Unknown => PaneState::Unknown,
    };
    let activity = match state {
        PaneState::Working => Activity::Working,
        PaneState::Blocked => Activity::Blocked,
        PaneState::Idle => Activity::Idle,
        PaneState::Waiting => Activity::Waiting,
        PaneState::Stuck => Activity::Stuck,
        PaneState::Done | PaneState::Unknown | PaneState::Unreachable => Activity::Unknown,
    };
    let state_source = if state == PaneState::Unreachable {
        StateSource::Link
    } else {
        match pane.state_source() {
            muster_api::StateSource::Hook => StateSource::Hook,
            muster_api::StateSource::Screen => StateSource::Screen,
            muster_api::StateSource::Osc7501 => StateSource::Osc7501,
            muster_api::StateSource::Link => StateSource::Link,
            muster_api::StateSource::Process | muster_api::StateSource::Unspecified => {
                StateSource::Process
            }
        }
    };
    let since_ms = pane.state_since_ms.unwrap_or_default();
    let mut facts = JsonMap::new();
    if let Some(said) = &pane.facts {
        if let Some(percent) = said.context_used {
            facts.insert("context_used".to_string(), Json::from(f64::from(percent)));
        }
        if let Some(tokens) = said.context_tokens {
            facts.insert("context_tokens".to_string(), Json::from(tokens));
        }
    }
    let mut view = Pane {
        id: pane.pane.clone(),
        callsign: pane.callsign.clone().unwrap_or_default(),
        name: pane.name.clone().unwrap_or_default(),
        title: pane.title.clone(),
        directory: pane.directory.clone(),
        machine: machine.to_string(),
        owned: false,
        harness: pane.harness.clone(),
        session: pane.session.clone(),
        state,
        state_source,
        kind_fields: kind_fields(pane),
        state_since_ms: pane.state_since_ms,
        last_input_at_ms: pane.last_input_at_ms,
        activity,
        facts,
        maker: pane.maker.clone(),
        quiet: pane.quiet,
        hidden: pane.hidden,
        context_generation: pane.context_generation,
        block_since_ms: (state == PaneState::Blocked).then_some(since_ms),
        ..Pane::default()
    };
    publish_episodes(&mut view, pane);
    view
}

fn kind_fields(pane: &muster_api::Pane) -> JsonMap {
    let kind = muster_api::Pane { kind: pane.kind.clone(), ..muster_api::Pane::default() };
    muster_api::json::oneof_json("muster.api.Pane", &kind, "kind")
}

#[expect(clippy::too_many_lines, reason = "the fields of one pane episode record")]
fn publish_episodes(pane: &mut Pane, published: &muster_api::Pane) {
    use muster_api::{
        PanePending,
        pane_turn::By,
        pane_wait::{EndsOn, Source},
    };
    pane.last_state = Some(published.last_state()).and_then(|state| {
        use muster_api::PaneState as Shown;
        Some(match state {
            Shown::Working => PaneState::Working,
            Shown::Blocked => PaneState::Blocked,
            Shown::Idle => PaneState::Idle,
            Shown::Waiting => PaneState::Waiting,
            Shown::Stuck => PaneState::Stuck,
            Shown::Done => PaneState::Done,
            Shown::Unreachable => PaneState::Unreachable,
            Shown::Unknown => PaneState::Unknown,
            Shown::Unspecified => return None,
        })
    });
    pane.in_reach = published.in_reach;
    pane.compacting_itself = published.compacting_itself;
    let episode = |episode: muster_api::PaneEpisode| Episode {
        number: episode.number,
        since_ms: episode.since_ms,
    };
    pane.rest = published.rest.map(episode);
    pane.block = published.block.map(episode);
    pane.turn = published.turn.map_or_else(Turn::default, |turn| Turn {
        number: Some(turn.number),
        since_ms: Some(turn.since_ms),
        by: Some(
            match turn.by() {
                By::Typed => "typed",
                By::Message => "message",
                By::Chore => "chore",
                By::Unknown | By::Unspecified => "unknown",
            }
            .to_string(),
        ),
        ..Turn::default()
    });
    pane.work = published.work.map(|work| Work {
        number: work.number,
        since_ms: work.since_ms,
        reported: work.reported,
    });
    if let Some(wait) = &published.wait {
        pane.wait = Some(Wait {
            number: Some(wait.number),
            since_ms: wait.since_ms,
            reason: wait.reason.clone(),
            source: match wait.source() {
                Source::Declared => Some("declared".to_string()),
                Source::Screen => Some("screen".to_string()),
                Source::Unspecified => None,
            },
            ends_on: match wait.ends_on() {
                EndsOn::Message => Some("message".to_string()),
                EndsOn::Exit => Some("exit".to_string()),
                EndsOn::Unspecified => None,
            },
            limit_ms: wait.limit_ms,
            ran_out: wait.ran_out,
        });
    }
    if let Some(orphan) = &published.orphan {
        pane.orphan = Some(Orphan {
            number: Some(orphan.number),
            since_ms: orphan.since_ms,
            maker: orphan.maker.clone(),
            maker_label: orphan.maker_label.clone(),
            maker_closing: Some(orphan.maker_closing),
            kept: orphan.kept,
            called: None,
        });
    }
    pane.unread_input = published.unread_input.as_ref().map(|unread| UnreadInput {
        number: unread.number,
        since_ms: unread.since_ms,
        program: unread.program.clone(),
        bytes: unread.bytes,
        pid: unread.pid,
    });
    pane.pending = published
        .pending
        .iter()
        .filter_map(|&kind| {
            Some(match PanePending::try_from(kind).ok()? {
                PanePending::Compaction => Pending::Compaction,
                PanePending::FollowUp => Pending::FollowUp,
                PanePending::Line => Pending::Line,
                PanePending::Unspecified => return None,
            })
        })
        .collect();
    if let Some(can) = published.can {
        pane.can = Can {
            compact: can.compact,
            compact_focus: can.compact_focus,
            clear: can.clear,
            r#type: can.r#type,
            ..Can::default()
        };
    }
}

/// The state a pane shows, where that came from, and the state without `done`.
pub(crate) fn shown(record: &proto::Pane) -> (PaneState, StateSource, Activity) {
    use proto::PaneState as Shown;
    let state = match record.shown_state() {
        Shown::Unknown => PaneState::Unknown,
        Shown::Working => PaneState::Working,
        Shown::Blocked => PaneState::Blocked,
        Shown::Idle => PaneState::Idle,
        Shown::Waiting => PaneState::Waiting,
        Shown::Stuck => PaneState::Stuck,
        Shown::Done => PaneState::Done,
    };
    let waiting = record.facts.as_ref().is_some_and(|facts| facts.waiting.is_some());
    let activity = match record.state() {
        Shown::Idle if waiting => Activity::Waiting,
        Shown::Working => Activity::Working,
        Shown::Blocked => Activity::Blocked,
        Shown::Idle => Activity::Idle,
        Shown::Stuck => Activity::Stuck,
        Shown::Unknown | Shown::Waiting | Shown::Done => Activity::Unknown,
    };
    let source = match record.state_source() {
        proto::StateSource::Hook => StateSource::Hook,
        proto::StateSource::Screen => StateSource::Screen,
        proto::StateSource::Osc7501 => StateSource::Osc7501,
        proto::StateSource::Process | proto::StateSource::Unspecified => StateSource::Process,
    };
    (state, source, activity)
}

/// What the agent has said about itself, and when the pane last rested.
pub(crate) fn facts(record: &proto::Pane) -> JsonMap {
    let mut facts = JsonMap::new();
    let mut put = |key: &str, value: Option<Json>| {
        if let Some(value) = value {
            facts.insert(key.to_string(), value);
        }
    };
    if let Some(said) = &record.facts {
        put("context_used", said.context_used.map(|percent| Json::from(f64::from(percent))));
        put("context_tokens", said.context_tokens.map(Json::from));
        put("subagents", Some(Json::from(said.subagents)));
        put("waiting", said.waiting.clone().map(Json::from));
        put("model", said.model.clone().map(Json::from));
        put("effort", said.effort.clone().map(Json::from));
        put("cost_usd", said.cost_usd.map(Json::from));
        for (key, value) in &said.other {
            put(key, Some(Json::from(value.clone())));
        }
    }
    put("idle_since_ms", record.idle_since_ms.map(Json::from));
    facts
}

/// A group as a plugin reads it, from the messaging service's summary. `owned` when it is kept
/// here rather than copied from its home.
pub(crate) fn group(summary: &GroupSummary, home: GroupHome) -> Group {
    let mut policy = serde_json::to_value(&summary.policy)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    policy.remove("paused");
    policy.insert("delivery".into(), Json::from(summary.policy.delivery.word()));
    Group {
        group: summary.name.clone(),
        home,
        owned: summary.home.is_none(),
        paused: summary.policy.paused,
        policy,
        members: summary
            .members
            .iter()
            .map(|name| Member { name: name.clone(), pane: None })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> proto::Pane {
        proto::Pane {
            pane: "p1".into(),
            callsign: Some("otter".into()),
            name: Some(" builder ".into()),
            directory: "/src".into(),
            harness: Some("claude".into()),
            agent_state: proto::AgentState::Idle.into(),
            state_source: proto::StateSource::Hook.into(),
            session: Some("s1".into()),
            idle_since_ms: Some(10),
            last_input_at_ms: Some(8),
            facts: Some(proto::AgentFacts {
                context_tokens: Some(1200),
                waiting: Some("the build".into()),
                ..proto::AgentFacts::default()
            }),
            ..proto::Pane::default()
        }
    }

    #[test]
    fn a_linked_pane_of_unknown_kind_keeps_its_identity_without_a_terminal() {
        let record = muster_api::Pane { pane: "p1".into(), ..muster_api::Pane::default() };
        assert!(!record.is_terminal());
        let world = mirrored(&record, "remote");
        let printed = serde_json::to_value(world).unwrap();
        assert_eq!(printed["id"], "p1");
        assert_eq!(printed.get("kind"), Some(&Json::Null));
        assert!(printed.get("terminal").is_none());
    }

    #[test]
    fn a_pane_carries_its_facts_and_where_its_state_came_from() {
        let pane = pane(&record(), "laptop", false, vec!["fox".into()], true);
        assert_eq!(
            (pane.callsign.as_str(), pane.name.as_str(), pane.session.as_deref()),
            ("otter", "builder", Some("s1"))
        );
        assert_eq!(
            (pane.state, pane.state_source, pane.activity),
            (PaneState::Waiting, StateSource::Hook, Activity::Waiting)
        );
        assert_eq!(pane.facts["context_tokens"], 1200);
        assert_eq!(pane.facts["idle_since_ms"], 10);
        assert_eq!(pane.last_input_at_ms, Some(8));
        assert!(!pane.facts.contains_key("last_input_at_ms"));
        assert_eq!(pane.wait.unwrap().reason, "the build");
        assert_eq!(pane.helpers, ["fox"]);
    }

    /// A compaction can keep something only where there is a compaction at all.
    #[test]
    fn a_compaction_takes_a_focus_only_where_the_agent_compacts() {
        let compacts = proto::Pane { agent_compacts: true, ..record() };
        assert!(pane(&compacts, "laptop", false, Vec::new(), true).can.compact_focus);
        assert!(!pane(&compacts, "laptop", false, Vec::new(), false).can.compact_focus);
        let cannot = proto::Pane { agent_compacts: false, ..record() };
        assert!(!pane(&cannot, "laptop", false, Vec::new(), true).can.compact_focus);
    }

    #[test]
    fn a_finish_nobody_saw_shows_done_and_leaves_the_activity_idle() {
        let record = proto::Pane {
            facts: None,
            finished_unseen: true,
            state_source: proto::StateSource::Osc7501.into(),
            ..record()
        };
        assert_eq!(shown(&record), (PaneState::Done, StateSource::Osc7501, Activity::Idle));
    }
}
