use std::collections::BTreeSet;

use prost_reflect::DescriptorPool;

use super::*;

const CURRENT: &str = include_str!("../../../../../corpus/conformance/api-events.jsonl");
const SHIPPED: &str = include_str!("../../../../../corpus/api-baseline/api-events.jsonl");
const SHIPPED_VERSION: &str = include_str!("../../../../../corpus/api-baseline/VERSION");

#[test]
#[expect(clippy::too_many_lines, reason = "the recording holds one of every streamed event")]
fn json_stream_matches_the_recording() {
    use api::event::Event::{
        IntentEnded, MachineRemoved, PaneAppeared, PaneChanged, PaneClosed, PluginEvent,
        PluginRecordRemoved, PluginRecordSet, SourceChanged,
    };

    let epoch = u64::MAX;
    let through = 9_007_199_254_740_993;
    let source = Some(api::Source { daemon: "d1".into(), instance: 7 });
    let linked = Some(api::Source { daemon: "d2".into(), instance: 8 });
    let snapshot = api::Snapshot {
        epoch,
        through,
        topics: vec![api::Topic::Panes.into(), api::Topic::Plugins.into()],
        sources: vec![
            api::SourceStatus {
                source: source.clone(),
                state: api::SourceState::Current.into(),
                ..api::SourceStatus::default()
            },
            api::SourceStatus {
                source: linked.clone(),
                state: api::SourceState::Current.into(),
                ..api::SourceStatus::default()
            },
        ],
        panes: vec![api::Pane {
            pane: "p0".into(),
            source: source.clone(),
            ..api::Pane::default()
        }],
        ..api::Snapshot::default()
    };
    let pane = api::Pane { harness: Some("sprocket".into()), ..sample_pane() };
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
        MachineRemoved(api::MachineRemoved { source: linked }),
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
        PaneClosed(api::PaneClosed { pane: "p1".into() }),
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

#[test]
fn json_recording_covers_each_streamed_event_once() {
    let pool = DescriptorPool::decode(api::DESCRIPTOR_SET).unwrap();
    let event = pool.get_message_by_name("muster.api.Event").unwrap();
    let payload = event.oneofs().find(|oneof| oneof.name() == "event").unwrap();
    // `muster events --json` asks for panes and plugins. Include events sent to any subscription.
    let other_topics = [
        "group_made",
        "group_changed",
        "group_deleted",
        "logged",
        "unread",
        "asking",
        "presence",
        "shown",
        "places",
        "machine_changed",
        "machine_link_changed",
    ];
    let expected: BTreeSet<_> = payload
        .fields()
        .filter(|field| !other_topics.contains(&field.name()))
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
