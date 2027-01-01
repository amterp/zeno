use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use crate::host::{Json, Kind, Observation, Pane, Subject};
use crate::records::drop_empty_directory;
use zeno_api as api;

static EMPTY_FACTS: LazyLock<Json> =
    LazyLock::new(|| api::json::message_json("zeno.api.Facts", &api::Facts::default()));

pub const CHANGE_KINDS: &[Kind] = &[
    Kind::PaneChanged,
    Kind::PaneState,
    Kind::PaneFacts,
    Kind::PaneSession,
    Kind::PaneHarness,
    Kind::PaneMoved,
    Kind::PaneUnreadInput,
    Kind::PaneTurn,
    Kind::PaneParent,
];

fn about(kind: Kind, pane: &api::Pane, owned: bool, at_ms: u64) -> Observation {
    Observation { owned, ..Observation::new(kind, Subject::Pane(pane.pane.clone()), at_ms) }
}

pub fn opened(pane: &api::Pane, owned: bool, at_ms: u64) -> Observation {
    about(Kind::PaneOpened, pane, owned, at_ms)
}

pub fn linked_change(before: Option<&api::Pane>, pane: Pane, at_ms: u64) -> Vec<Observation> {
    let mut events = match before {
        Some(before) => changed(before, &pane.record, false, at_ms),
        None => vec![opened(&pane.record, false, at_ms)],
    };
    if !events.is_empty() {
        let pane = Arc::new(pane);
        for event in &mut events {
            event.linked_pane = Some(Arc::clone(&pane));
        }
    }
    events
}

pub fn linked_close(pane: Pane, at_ms: u64, reason: Option<&str>, by: Option<&str>) -> Observation {
    let mut event = closed(&pane.record, false, at_ms, reason, by);
    event.linked_pane = Some(Arc::new(pane));
    event
}

pub fn closed(
    pane: &api::Pane,
    owned: bool,
    at_ms: u64,
    reason: Option<&str>,
    by: Option<&str>,
) -> Observation {
    let last = pane_json(pane, owned);
    let mut observation = about(Kind::PaneClosed, pane, owned, at_ms).with("last", last);
    if let Some(reason) = reason {
        observation = observation.with("reason", reason);
    }
    if let Some(by) = by {
        observation = observation.with("by", by);
    }
    observation
}

/// A pane's record as Lua reads it.
fn pane_json(pane: &api::Pane, owned: bool) -> Json {
    let mut record = api::json::message_json("zeno.api.Pane", pane);
    let fields = record.as_object_mut().expect("a pane is a JSON object");
    fields.insert("owned".into(), owned.into());
    drop_empty_directory(fields);
    record
}

fn fields_changed<'a>(before: &'a Json, after: &'a Json) -> BTreeSet<&'a str> {
    let keys = |value: &'a Json| value.as_object().into_iter().flat_map(serde_json::Map::keys);
    keys(before)
        .chain(keys(after))
        .filter_map(|name| (before.get(name) != after.get(name)).then_some(name.as_str()))
        .collect()
}

pub fn changed(before: &api::Pane, after: &api::Pane, owned: bool, at_ms: u64) -> Vec<Observation> {
    let (old, now) = (pane_json(before, owned), pane_json(after, owned));
    let mut fields = fields_changed(&old, &now);
    fields.remove("title");
    fields.remove("type_title");
    fields.remove("last_input_at_ms");
    if fields.is_empty() {
        return Vec::new();
    }
    let pane_after = (owned && fields.contains("facts")).then(|| Arc::new(after.clone()));
    let about =
        |kind| Observation { pane_after: pane_after.clone(), ..about(kind, after, owned, at_ms) };
    let any = |names: &[&str]| names.iter().any(|name| fields.contains(name));
    let from_to = |kind, field: &str| {
        about(kind).with("from", old[field].clone()).with("to", now[field].clone())
    };
    let mut events = Vec::new();
    if any(&["harness", "can"]) {
        events.push(from_to(Kind::PaneHarness, "harness"));
    }
    if any(&["session", "context_generation", "compacting_itself"]) {
        let mut event = from_to(Kind::PaneSession, "session");
        if any(&["session", "context_generation"]) {
            let change = match now["context_change"]["kind"]
                .as_str()
                .filter(|_| fields.contains("context_change"))
            {
                Some("compacted") => "compacted",
                _ if before.session != after.session => "new",
                _ => "cleared",
            };
            event = event.with("change", change);
        }
        events.push(event);
    }
    if fields.contains("facts") {
        let old_facts = if old["facts"].is_null() { &*EMPTY_FACTS } else { &old["facts"] };
        let new_facts = if now["facts"].is_null() { &*EMPTY_FACTS } else { &now["facts"] };
        let changed: Vec<_> =
            fields_changed(old_facts, new_facts).into_iter().map(Json::from).collect();
        events.push(about(Kind::PaneFacts).with("changed", changed));
    }
    if fields.contains("directory") {
        events.push(from_to(Kind::PaneMoved, "directory"));
    }
    if fields.contains("unread_input") {
        events.push(about(Kind::PaneUnreadInput));
    }
    if any(&["turn", "work"]) {
        events.push(
            about(Kind::PaneTurn).with("by", now["turn"]["by"].as_str().unwrap_or("unknown")),
        );
    }
    if any(&["parent", "orphan"]) {
        events.push(about(Kind::PaneParent));
    }
    if any(&["state", "state_source", "in_reach", "rest", "block", "wait", "crash", "asks"]) {
        events.push(
            from_to(Kind::PaneState, "state")
                .with("from_source", old["state_source"].clone())
                .with("source", now["state_source"].clone()),
        );
    }
    let changed: Vec<_> = fields.into_iter().map(Json::from).collect();
    events.push(about(Kind::PaneChanged).with("changed", changed));
    events
}

#[cfg(test)]
mod tests {
    use prost_reflect::{
        DescriptorPool, DynamicMessage, FieldDescriptor, Kind as FieldKind, Value,
    };
    use serde_json::json;

    use super::*;

    fn value(kind: &FieldKind) -> Value {
        match kind {
            FieldKind::Bool => Value::Bool(true),
            FieldKind::String => Value::String("changed".into()),
            FieldKind::Uint64 => Value::U64(1),
            FieldKind::Enum(kind) => Value::EnumNumber(kind.values().nth(1).unwrap().number()),
            FieldKind::Message(kind) => Value::Message(DynamicMessage::new(kind.clone())),
            other => panic!("choose a changed value for {other:?}"),
        }
    }

    fn changed_value(field: &FieldDescriptor) -> Value {
        let new = value(&field.kind());
        if field.is_list() { Value::List(vec![new]) } else { new }
    }

    #[test]
    fn each_schema_field_fires_its_pane_events() {
        let descriptors = DescriptorPool::decode(api::DESCRIPTOR_SET).unwrap();
        let pane = descriptors.get_message_by_name("zeno.api.Pane").unwrap();
        let before = api::Pane::default();
        for field in pane.fields() {
            let mut after = DynamicMessage::new(pane.clone());
            after.set_field(&field, changed_value(&field));
            let after = after.transcode_to::<api::Pane>().unwrap();
            let events = changed(&before, &after, false, 42);
            let narrower = match field.name() {
                "title" | "type_title" | "last_input_at_ms" => {
                    assert!(events.is_empty(), "{field:?}: {events:?}");
                    continue;
                }
                "can" | "harness" => Some(Kind::PaneHarness),
                "session" | "context_generation" | "compacting_itself" => Some(Kind::PaneSession),
                "facts" => Some(Kind::PaneFacts),
                "directory" => Some(Kind::PaneMoved),
                "unread_input" => Some(Kind::PaneUnreadInput),
                "turn" | "work" => Some(Kind::PaneTurn),
                "parent" | "orphan" => Some(Kind::PaneParent),
                "state" | "state_source" | "in_reach" | "rest" | "block" | "wait" | "crash"
                | "asks" => Some(Kind::PaneState),
                _ => None,
            };
            let kinds: Vec<_> = events.iter().map(|event| event.kind).collect();
            let wanted: Vec<_> = narrower.into_iter().chain([Kind::PaneChanged]).collect();
            assert_eq!(kinds, wanted, "{}", field.name());
            let mut names = vec![field.name()];
            if field.containing_oneof().is_some_and(|oneof| !oneof.is_synthetic()) {
                names.push("body");
                names.sort_unstable();
            }
            assert_eq!(events.last().unwrap().body["changed"], json!(names), "{field:?}");
            for event in &events {
                assert_eq!(event.at_ms, 42);
                assert!(!event.owned);
                assert!(event.body.keys().all(|key| event.kind.fields().contains(&key.as_str())));
            }
        }
    }
}
