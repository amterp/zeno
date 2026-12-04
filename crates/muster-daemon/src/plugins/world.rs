//! The daemon's panes and groups as a plugin reads them (`docs/lua-plugins.md`, section 11.2):
//! copies made from the daemon's own records, so that no Lua runs under a lock.

use muster_daemon_proto as proto;
use muster_lua::host::{
    Activity, Can, Group, Json, JsonMap, Member, Orphan, Pane, PaneState, Pending, StateSource,
    Unread, Wait,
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
    Pane {
        id: record.pane.clone(),
        callsign: record.callsign.clone().unwrap_or_default(),
        name: record.label.as_deref().map(str::trim).unwrap_or_default().to_string(),
        title: record.title.clone(),
        directory: record.cwd.clone(),
        machine: machine.to_string(),
        owned: true,
        harness: record.agent.clone(),
        session: record.session_id.clone(),
        state,
        state_source,
        since_ms: record.state_since_ms.unwrap_or_default(),
        activity,
        wait: facts.and_then(|facts| facts.waiting.clone()).map(|reason| Wait {
            reason,
            since_ms: record.state_since_ms.unwrap_or_default(),
            ran_out: false,
        }),
        orphan: (record.maker_closed).then(|| record.maker.clone()).flatten().map(|maker| Orphan {
            maker,
            since_ms: 0,
            called: None,
        }),
        facts: self::facts(record),
        can: Can {
            compact: record.agent_compacts,
            compact_focus: record.agent_compacts && compact_focus,
            clear: record.agent_clears,
            read_prompt: false,
        },
        pending: match record.pending_compaction() {
            proto::PendingCompaction::None => Pending::None,
            proto::PendingCompaction::Queued => Pending::Compaction,
            proto::PendingCompaction::FollowUp => Pending::FollowUp,
        },
        unread: record
            .unread_input
            .as_ref()
            .map(|unread| Unread { program: unread.program.clone(), bytes: unread.bytes.into() }),
        maker: record.maker.clone(),
        helpers,
        quiet: record.quiet,
        hidden,
        context: record.context,
        // The date a dialog's Return or Esc left in place, so it names one block throughout.
        block_since_ms: (record.agent_state() == proto::AgentState::Blocked)
            .then_some(record.state_since_ms)
            .flatten(),
        ..Pane::default()
    }
}

/// A pane another machine runs, as a plugin here reads it from this daemon's mirror of that
/// machine (`daemon/api/linked.rs`), on the machine the link calls `machine`. The mirror carries
/// the API's view of a pane, so what only the owning daemon knows is absent: its queued
/// compaction, whether its harness can compact, and its helpers. The owning daemon checks
/// those when an intent reaches it.
pub(crate) fn mirrored(pane: &muster_api::Pane, machine: &str) -> Pane {
    use muster_api::PaneState as Shown;
    let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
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
            muster_api::StateSource::Process | muster_api::StateSource::Unspecified => {
                StateSource::Process
            }
        }
    };
    let since_ms = pane.since_ms.unwrap_or_default();
    let mut facts = JsonMap::new();
    if let Some(said) = &pane.facts {
        if let Some(percent) = said.context_used {
            facts.insert("context_used".to_string(), Json::from(f64::from(percent)));
        }
        if let Some(tokens) = said.context_tokens {
            facts.insert("context_tokens".to_string(), Json::from(tokens));
        }
    }
    for (key, value) in
        [("idle_since_ms", pane.idle_since_ms), ("last_input_ms", pane.last_input_ms)]
    {
        if let Some(value) = value {
            facts.insert(key.to_string(), Json::from(value));
        }
    }
    Pane {
        id: pane.pane.clone(),
        callsign: pane.callsign.clone(),
        name: pane.name.clone(),
        title: pane.title.clone(),
        directory: pane.directory.clone(),
        machine: machine.to_string(),
        owned: false,
        harness: said(&pane.harness),
        session: said(&pane.session),
        state,
        state_source,
        since_ms,
        activity,
        wait: pane.facts.as_ref().and_then(|facts| said(&facts.waiting)).map(|reason| Wait {
            reason,
            since_ms,
            ran_out: false,
        }),
        facts,
        maker: said(&pane.maker),
        quiet: pane.quiet,
        hidden: pane.hidden,
        context: pane.context,
        block_since_ms: (state == PaneState::Blocked).then_some(since_ms),
        ..Pane::default()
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

/// What the agent has said about itself, and when the pane last rested and was typed in. A key
/// is absent until it has been said.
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
    put("last_input_ms", record.last_input_ms.map(Json::from));
    facts
}

/// A group as a plugin reads it, from the messaging service's summary. `owned` when it is kept
/// here rather than copied from its home.
pub(crate) fn group(summary: &GroupSummary, here: &str) -> Group {
    Group {
        id: summary.name.clone(),
        name: summary.name.clone(),
        home: summary.home.clone().unwrap_or_else(|| here.to_string()),
        owned: summary.home.is_none(),
        members: summary
            .members
            .iter()
            .map(|name| Member {
                name: name.clone(),
                pane: None,
                kind: if name == muster_msg::HUMAN { "human" } else { "agent" }.to_string(),
            })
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
            label: Some(" builder ".into()),
            cwd: "/src".into(),
            agent: Some("claude".into()),
            agent_state: proto::AgentState::Idle.into(),
            state_source: proto::StateSource::Hook.into(),
            session_id: Some("s1".into()),
            idle_since_ms: Some(10),
            facts: Some(proto::AgentFacts {
                context_tokens: Some(1200),
                waiting: Some("the build".into()),
                ..proto::AgentFacts::default()
            }),
            ..proto::Pane::default()
        }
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
        assert!(!pane.facts.contains_key("last_input_ms"));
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
