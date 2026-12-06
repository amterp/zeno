//! The daemon's panes and groups as a plugin reads them (`docs/contracts.md`, section 5.3):
//! copies made from the daemon's own records, so that no Lua runs under a lock.

use muster_api as api;
use muster_daemon_proto as proto;
use muster_lua::host::{Activity, Json, JsonMap, LegacyPane, Pane, PaneState, StateSource, Unread};

pub(crate) fn pane(
    record: &proto::Pane,
    source: &api::Source,
    machine: &str,
    hidden: bool,
    helpers: Vec<String>,
) -> Pane {
    let published = crate::api::panes::pane(record, hidden, source);
    let legacy = LegacyPane {
        activity: shown(record).2,
        helpers,
        unread: record
            .unread_input
            .as_ref()
            .map(|unread| Unread { program: unread.program.clone(), bytes: unread.bytes.into() }),
        facts: [
            ("idle_since_ms".into(), record.idle_since_ms.map(Json::from)),
            ("compacting".into(), published.compacting_itself.then_some(Json::Bool(true))),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect(),
        ..LegacyPane::default()
    };
    Pane { record: published, owned: true, machine: machine.to_string(), legacy }
}

pub(crate) fn mirrored(record: &api::Pane, machine: &str) -> Pane {
    let legacy = LegacyPane {
        activity: Activity::parse(
            record
                .state()
                .as_str_name()
                .trim_start_matches("PANE_STATE_")
                .to_ascii_lowercase()
                .as_str(),
        )
        .unwrap_or(Activity::Unknown),
        block_since_ms: record.block.map(|block| block.since_ms),
        unread: record
            .unread_input
            .as_ref()
            .map(|unread| Unread { program: unread.program.clone(), bytes: unread.bytes.into() }),
        ..LegacyPane::default()
    };
    Pane { record: record.clone(), owned: false, machine: machine.to_string(), legacy }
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
    fn an_owned_pane_uses_the_same_record_as_the_api() {
        let record = record();
        let source = api::Source { daemon: "local".into(), instance: 7 };
        let projected = pane(&record, &source, "laptop", false, vec!["fox".into()]);
        let published = crate::api::panes::pane(&record, false, &source);
        assert_eq!(projected.record, published);
        assert_eq!(projected.legacy.helpers, ["fox"]);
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
