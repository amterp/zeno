use std::collections::BTreeSet;

use prost_reflect::DescriptorPool;

use super::*;

const CURRENT: &str = include_str!("../../../../../corpus/conformance/api-events.jsonl");
const SHIPPED: &str = include_str!("../../../../../corpus/api-baseline/api-events.jsonl");
const SHIPPED_VERSION: &str = include_str!("../../../../../corpus/api-baseline/VERSION");

fn recorded_snapshot(
    epoch: u64,
    through: u64,
    source: Option<&api::Source>,
    linked: Option<&api::Source>,
) -> api::Snapshot {
    api::Snapshot {
        epoch,
        through,
        topics: vec![
            api::Topic::Panes.into(),
            api::Topic::Machines.into(),
            api::Topic::Plugins.into(),
        ],
        sources: vec![
            api::SourceStatus {
                source: source.cloned(),
                state: api::SourceState::Current.into(),
                ..api::SourceStatus::default()
            },
            api::SourceStatus {
                source: linked.cloned(),
                state: api::SourceState::Current.into(),
                ..api::SourceStatus::default()
            },
        ],
        panes: vec![api::Pane {
            pane: "p0".into(),
            source: source.cloned(),
            ..api::Pane::default()
        }],
        machine_links: vec![api::MachineLink {
            name: "devenv".into(),
            state: api::MachineLinkState::Connected.into(),
            detail: String::new(),
            source: linked.cloned(),
        }],
        ..api::Snapshot::default()
    }
}

#[test]
fn json_stream_matches_the_recording() {
    use api::event::Event::{
        IntentEnded, MachineLinkChanged, MachineRemoved, PaneAppeared, PaneChanged, PaneClosed,
        PaneTypeEvent, PluginEvent, PluginRecordRemoved, PluginRecordSet, SourceChanged,
    };

    let epoch = u64::MAX;
    let through = 9_007_199_254_740_993;
    let source = Some(api::Source { daemon: "d1".into(), instance: 7 });
    let linked = Some(api::Source { daemon: "d2".into(), instance: 8 });
    let snapshot = recorded_snapshot(epoch, through, source.as_ref(), linked.as_ref());
    let pane = api::Pane {
        harness: Some("sprocket".into()),
        show_in_sidebar: Some(false),
        ..sample_pane()
    };
    let events = [
        PaneAppeared(api::PaneAppeared {
            pane: Some(Box::new(api::Pane { name: None, ..pane.clone() })),
        }),
        PaneChanged(api::PaneChanged { pane: Some(Box::new(pane)) }),
        SourceChanged(api::SourceChanged {
            status: Some(api::SourceStatus {
                source: linked.clone(),
                state: 99,
                ..api::SourceStatus::default()
            }),
        }),
        MachineRemoved(api::MachineRemoved { source: linked.clone() }),
        PluginRecordSet(api::PluginRecord {
            source: source.clone(),
            plugin: "review".into(),
            namespace: "checks".into(),
            key: "results".into(),
            pane: Some("p1".into()),
            set_at_ms: 1_700_000_007_000,
            value: Some(api::Value::try_from(&json!([null, through])).unwrap()),
            durable: true,
        }),
        PluginEvent(api::PluginEvent {
            source: source.clone(),
            plugin: "review".into(),
            namespace: "checks".into(),
            name: "finished".into(),
            pane: Some("p1".into()),
            at_ms: 1_700_000_008_000,
            value: Some(api::Value::try_from(&json!({"passed": true})).unwrap()),
        }),
        PluginRecordRemoved(api::PluginRecordRemoved {
            source: source.clone(),
            plugin: "review".into(),
            namespace: "checks".into(),
            key: "results".into(),
            pane: Some("p1".into()),
            at_ms: 1_700_000_009_000,
        }),
        IntentEnded(api::IntentEnded {
            pane: "p1".into(),
            verb: "compact".into(),
            operation: "tidy-p1".into(),
            submission: 2,
            client: "lookout".into(),
            outcome: "refused".into(),
            reason: "guard".into(),
            guard: "context_generation".into(),
            step: "line".into(),
        }),
        PaneClosed(recorded_close()),
        PaneTypeEvent(recorded_type_event()),
        MachineLinkChanged(api::MachineLinkChanged {
            link: Some(api::MachineLink {
                name: "devenv".into(),
                state: api::MachineLinkState::Unreachable.into(),
                detail: "connection lost".into(),
                source: linked,
            }),
            removed: false,
        }),
    ];

    let mut output = Vec::new();
    let mut number = through;
    emit_line(&mut output, &format_snapshot(&snapshot, api::version::API, true)).unwrap();
    for event in events {
        number += 1;
        let event = api::Event {
            epoch,
            number,
            source: source.clone(),
            event: Some(event),
            ..api::Event::default()
        };
        emit_line(&mut output, &format_event(&event, true).expect("a streamed event")).unwrap();
    }
    let ended = api::Ended {
        epoch,
        reached: number,
        reason: api::ended::Reason::Replaced.into(),
        detail: "a newer daemon took over".into(),
    };
    emit_line(&mut output, &format_ended(&ended, true)).unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), CURRENT);
}

fn recorded_type_event() -> api::PaneTypeEvent {
    api::PaneTypeEvent {
        pane: "p1".into(),
        revision: "5f3a90c17be2d604.12".into(),
        what: Some(api::pane_type_event::What::Event(api::TypeEvent {
            name: "opened".into(),
            value: Some(api::Value::try_from(&json!({"path": "notes.md"})).unwrap()),
        })),
    }
}

fn recorded_close() -> api::PaneClosed {
    api::PaneClosed {
        pane: "p1".into(),
        reopenable: Some(true),
        reopenable_pane: None,
        reason: Some("requested".into()),
        by: Some("p2".into()),
    }
}

#[test]
fn json_recording_covers_each_streamed_event_once() {
    let pool = DescriptorPool::decode(api::DESCRIPTOR_SET).unwrap();
    let event = pool.get_message_by_name("zeno.api.Event").unwrap();
    let payload = event.oneofs().find(|oneof| oneof.name() == "event").unwrap();
    // `zeno events --json` streams panes, plugins, and linked-machine state changes, plus
    // events sent to any subscription. `machine_changed` arrives on `TOPIC_MACHINES` as well,
    // and is deliberately omitted (only link-state transitions are streamed). The command
    // reports a pane leaving the set of open panes. Forgetting its reopen record is quiet.
    let skipped = [
        "group_made",
        "group_changed",
        "group_deleted",
        "logged",
        "unread",
        "plugin_holdings",
        "asking",
        "presence",
        "shown",
        "places",
        "machine_changed",
        "pane_forgotten",
        "workspace_changed",
    ];
    let expected: BTreeSet<_> = payload
        .fields()
        .filter(|field| !skipped.contains(&field.name()))
        .map(|field| field.name().to_owned())
        .collect();

    let mut types = CURRENT.lines().map(|line| {
        serde_json::from_str::<Value>(line).unwrap()["type"].as_str().unwrap().to_owned()
    });
    assert_eq!(types.next().as_deref(), Some("snapshot"));
    assert_eq!(types.next_back().as_deref(), Some("ended"));
    let recorded: Vec<_> = types.collect();
    assert_eq!(recorded.iter().cloned().collect::<BTreeSet<_>>(), expected);
    assert_eq!(recorded.len(), expected.len(), "one line per event");
}

#[test]
fn json_recording_changes_only_with_the_api_version() {
    let (major, minor) = SHIPPED_VERSION.trim().split_once('.').unwrap();
    let shipped = (major.parse().unwrap(), minor.parse().unwrap());
    let current = (api::version::API.major, api::version::API.minor);
    assert!(current >= shipped, "the API version precedes the published stream");
    if current == shipped {
        assert_eq!(CURRENT, SHIPPED, "the JSON event stream changed at the published API version");
    }
}
