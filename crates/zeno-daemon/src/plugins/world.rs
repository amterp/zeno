//! The daemon's panes and groups as a plugin reads them (`docs/contracts.md`, section 5.3):
//! copies made from the daemon's own records, so that no Lua runs under a lock.

use zeno_api as api;
use zeno_daemon_proto as proto;
use zeno_lua::host::Pane;

pub(crate) fn pane(
    record: &proto::Pane,
    source: &api::Source,
    machine: &str,
    hidden: bool,
) -> Pane {
    let published = crate::api::panes::pane(record, hidden, source);
    Pane { record: published, owned: true, machine: machine.to_string(), floating: None }
}

pub(crate) fn mirrored(record: &api::Pane, machine: &str) -> Pane {
    Pane { record: record.clone(), owned: false, machine: machine.to_string(), floating: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value as Json;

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
        let record = zeno_api::Pane { pane: "p1".into(), ..zeno_api::Pane::default() };
        assert!(!record.is_terminal());
        let world = mirrored(&record, "remote");
        let printed = serde_json::to_value(world).unwrap();
        assert_eq!(printed["pane"], "p1");
        assert_eq!(printed.get("body"), Some(&Json::Null));
        assert_eq!(printed["content"], "unspecified");
        assert!(printed.get("terminal").is_none());
    }

    #[test]
    fn an_owned_pane_uses_the_same_record_as_the_api() {
        let record = record();
        let source = api::Source { daemon: "local".into(), instance: 7 };
        let projected = pane(&record, &source, "laptop", false);
        let published = crate::api::panes::pane(&record, false, &source);
        assert_eq!(projected.record, published);
    }

    #[test]
    fn a_finish_nobody_saw_shows_done() {
        let record = proto::Pane {
            facts: None,
            finished_unseen: true,
            state_source: proto::StateSource::Osc7501.into(),
            ..record()
        };
        let source = api::Source { daemon: "local".into(), instance: 7 };
        let projected = pane(&record, &source, "laptop", false).record;
        assert_eq!(projected.state(), api::PaneState::Done);
        assert_eq!(projected.state_source(), api::StateSource::Osc7501);
    }
}
