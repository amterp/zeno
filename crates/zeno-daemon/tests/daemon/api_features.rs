//! The advertised API and the history of fields a supported older client may lack.

use std::collections::{BTreeMap, BTreeSet};

use prost_reflect::{DescriptorPool, FieldDescriptor, Kind, MessageDescriptor};
use zeno_api as api;
use zeno_api::features::{Feature, Manifest};
use zeno_api::version::{API, SERVES_FROM};
use zeno_baseline::{compile, proto_dir};

fn current_schema() -> DescriptorPool {
    DescriptorPool::decode(api::DESCRIPTOR_SET).expect("the API descriptor set compiles")
}

fn baseline_schema() -> DescriptorPool {
    // The release script moves the protocol baseline before it runs the gate.
    let shipped = conformance::repo_root().join("corpus/api-baseline");
    DescriptorPool::from_file_descriptor_set(compile(&shipped, "zeno_api.proto")).unwrap()
}

fn message(field: &FieldDescriptor) -> MessageDescriptor {
    let Kind::Message(message) = field.kind() else {
        panic!("{} does not carry a message", field.full_name());
    };
    message
}

fn requests(schema: &DescriptorPool) -> BTreeMap<String, MessageDescriptor> {
    let request = schema.get_message_by_name("zeno.api.Request").unwrap();
    let mut requests = BTreeMap::new();
    let spaces = request.oneofs().find(|oneof| oneof.name() == "request").unwrap();
    for namespace in spaces.fields() {
        let namespace_type = message(&namespace);
        let arms = namespace_type.oneofs().find(|oneof| oneof.name() == "request").unwrap();
        for arm in arms.fields() {
            requests.insert(format!("{}.{}", namespace.name(), arm.name()), message(&arm));
        }
    }
    requests
}

fn request_fields(
    message: &MessageDescriptor,
    prefix: &str,
    ancestors: &mut Vec<String>,
    fields: &mut BTreeMap<(String, String), FieldDescriptor>,
) {
    let full_name = message.full_name().to_string();
    if ancestors.contains(&full_name) {
        return;
    }
    ancestors.push(full_name);
    for field in message.fields() {
        let entry = format!("{prefix}.{}", field.name());
        let nested = field.kind();
        fields.insert((field.full_name().to_string(), entry.clone()), field);
        if let Kind::Message(nested) = nested {
            let value = if nested.is_map_entry() {
                nested.map_entry_value_field().kind()
            } else {
                Kind::Message(nested)
            };
            if let Kind::Message(value) = value {
                request_fields(&value, &entry, ancestors, fields);
            }
        }
    }
    ancestors.pop();
}

fn is_added(field: &FieldDescriptor, baseline: &DescriptorPool) -> bool {
    baseline
        .get_message_by_name(field.parent_message().full_name())
        .is_some_and(|old| old.get_field(field.number()).is_none())
}

fn answer_fields(schema: &DescriptorPool) -> BTreeMap<String, FieldDescriptor> {
    let mut pending: Vec<_> = ["zeno.api.HelloAnswer", "zeno.api.DaemonMessage"]
        .into_iter()
        .map(|name| schema.get_message_by_name(name).unwrap())
        .collect();
    let mut seen = BTreeSet::new();
    let mut fields = BTreeMap::new();
    while let Some(message) = pending.pop() {
        if seen.insert(message.full_name().to_string()) {
            for field in message.fields() {
                if let Kind::Message(nested) = field.kind() {
                    pending.push(nested);
                }
                if !message.is_map_entry() {
                    fields.insert(field.full_name().to_string(), field);
                }
            }
        }
    }
    fields
}

fn validate_entries(
    rows: &[Feature],
    shipped: &[Feature],
    advertised: &[String],
    unserved: &[String],
    (floor, current): (u32, u32),
    is_field: impl Fn(&Feature) -> bool,
    issues: &mut Vec<String>,
) {
    for row in rows {
        if row.minor <= floor || row.minor > current {
            issues.push(format!(
                "{} has minor {} outside ({floor}, {current}]",
                row.field, row.minor
            ));
        }
        if !is_field(row) {
            issues.push(format!("{} is not a field covered by {}", row.field, row.entry));
        }
        if !advertised.contains(&row.entry) && !unserved.contains(&row.entry) {
            issues.push(format!("Welcome does not advertise {} for {}", row.entry, row.field));
        }
        if advertised.contains(&row.entry) && unserved.contains(&row.entry) {
            issues.push(format!("Welcome advertises {}, which is unserved", row.entry));
        }
    }
    for row in shipped.iter().filter(|row| row.minor > floor) {
        if !rows.contains(row) {
            issues.push(format!("the shipped row for {} ({}) is missing", row.field, row.entry));
        }
    }
}

fn validate(
    schema: &DescriptorPool,
    baseline: &DescriptorPool,
    manifest: &Manifest,
    shipped: &Manifest,
    features: &api::Features,
    versions: (u32, u32),
) -> Vec<String> {
    let (floor, current) = versions;
    let mut inputs = BTreeMap::new();
    let old_requests = requests(baseline);
    let mut issues = Vec::new();
    for (name, request) in requests(schema) {
        let mut fields = BTreeMap::new();
        request_fields(&request, &name, &mut Vec::new(), &mut fields);
        if current > floor && old_requests.contains_key(&name) {
            for ((field_name, entry), field) in &fields {
                if is_added(field, baseline)
                    && !manifest.options.iter().any(|row| {
                        row.field == *field_name && row.entry == *entry && row.minor == current
                    })
                {
                    issues.push(format!("new request field {field_name} needs option {entry}"));
                }
            }
        }
        inputs.extend(fields);
    }
    let outputs = answer_fields(schema);
    validate_entries(
        &manifest.options,
        &shipped.options,
        &features.options,
        &manifest.unserved,
        versions,
        |row| inputs.contains_key(&(row.field.clone(), row.entry.clone())),
        &mut issues,
    );
    validate_entries(
        &manifest.fields,
        &shipped.fields,
        &features.fields,
        &manifest.unserved,
        versions,
        |row| outputs.contains_key(&row.field),
        &mut issues,
    );
    if current > floor {
        for (name, field) in outputs {
            if is_added(&field, baseline)
                && !manifest.fields.iter().any(|row| row.field == name && row.minor == current)
            {
                issues.push(format!("new answer or event field {name} needs coverage"));
            }
        }
    }
    issues
}

pub(crate) fn verify_welcome(features: &api::Features) {
    let schema = current_schema();
    let manifest = api::features::manifest();
    let mut advertised_requests = features.requests.clone();
    advertised_requests.sort_unstable();
    let schema_requests: Vec<String> = requests(&schema).into_keys().collect();
    let served: Vec<String> =
        schema_requests.iter().filter(|name| manifest.serves(name)).cloned().collect();
    assert_eq!(advertised_requests, served);
    let entries: BTreeSet<&str> = manifest
        .options
        .iter()
        .chain(&manifest.fields)
        .map(|row| row.entry.as_str())
        .chain(schema_requests.iter().map(String::as_str))
        .collect();
    for unserved in &manifest.unserved {
        assert!(
            entries.contains(unserved.as_str()),
            "{unserved} is unserved but names no request in the schema or entry in the manifest"
        );
    }
    let mut advertised_topics = features.topics.clone();
    advertised_topics.sort_unstable();
    let topic = schema.get_enum_by_name("zeno.api.Topic").unwrap();
    let mut topics: Vec<_> =
        topic.values().map(|value| value.number()).filter(|number| *number != 0).collect();
    topics.sort_unstable();
    assert_eq!(advertised_topics, topics);

    let shipped_path = proto_dir().join(format!("zeno_api.v{}.baseline.features.toml", API.major));
    let shipped = Manifest::parse(&std::fs::read_to_string(shipped_path).unwrap()).unwrap();
    let issues = validate(
        &schema,
        &baseline_schema(),
        api::features::manifest(),
        &shipped,
        features,
        (SERVES_FROM.minor, API.minor),
    );
    assert!(issues.is_empty(), "{}", issues.join("\n"));
}

fn fixture_field(field: &str, entry: &str, minor: u32) -> Feature {
    Feature { field: field.to_string(), entry: entry.to_string(), minor }
}

#[test]
fn a_new_field_requires_coverage_except_at_the_floor() {
    let schema = current_schema();
    let file = schema.files().next().unwrap();
    let mut old = file.file_descriptor_proto().clone();
    for (message, field) in [("NewPost", "recommended"), ("Pane", "program_status")] {
        old.message_type
            .iter_mut()
            .find(|candidate| candidate.name() == message)
            .unwrap()
            .field
            .retain(|candidate| candidate.name() != field);
    }
    let mut baseline = DescriptorPool::new();
    baseline.add_file_descriptor_proto(old).unwrap();
    let empty = Manifest::default();
    let features = api::Features::default();
    let current = API.minor;
    let issues = validate(&schema, &baseline, &empty, &empty, &features, (current - 1, current));
    assert_eq!(
        issues,
        [
            "new request field zeno.api.NewPost.recommended needs option msg.post.recommended",
            "new answer or event field zeno.api.Pane.program_status needs coverage",
        ]
    );
    assert!(validate(&schema, &baseline, &empty, &empty, &features, (current, current)).is_empty());

    let manifest = Manifest {
        unserved: Vec::new(),
        options: vec![fixture_field(
            "zeno.api.NewPost.recommended",
            "msg.post.recommended",
            current,
        )],
        fields: vec![fixture_field("zeno.api.Pane.program_status", "pane.program_status", current)],
    };
    let features = api::Features {
        options: vec!["msg.post.recommended".to_string()],
        fields: vec!["pane.program_status".to_string()],
        ..api::Features::default()
    };
    assert!(
        validate(&schema, &baseline, &manifest, &empty, &features, (current - 1, current))
            .is_empty()
    );
}

#[test]
fn a_shipped_row_stays_required_after_the_baseline_learns_its_field() {
    let schema = current_schema();
    let empty = Manifest::default();
    let shipped = Manifest {
        fields: vec![fixture_field(
            "zeno.api.Pane.session_transcript",
            "pane.session_transcript",
            7,
        )],
        ..Manifest::default()
    };
    let features =
        api::Features { fields: vec!["pane.session_transcript".to_string()], ..Default::default() };
    let issues = validate(&schema, &schema, &empty, &shipped, &features, (6, API.minor));
    assert_eq!(
        issues,
        [
            "the shipped row for zeno.api.Pane.session_transcript (pane.session_transcript) is missing"
        ]
    );
    assert!(validate(&schema, &schema, &shipped, &shipped, &features, (6, API.minor)).is_empty());
}

#[test]
fn the_manifest_requires_a_real_field_and_an_advertised_entry() {
    let schema = current_schema();
    let manifest = Manifest {
        unserved: Vec::new(),
        options: vec![fixture_field("zeno.api.NewPost.missing", "msg.post.missing", 7)],
        fields: vec![fixture_field("zeno.api.Pane.program_status", "pane.unknown", 7)],
    };
    let features =
        api::Features { options: vec!["msg.post.missing".to_string()], ..Default::default() };
    let issues =
        validate(&schema, &schema, &manifest, &Manifest::default(), &features, (6, API.minor));
    assert_eq!(
        issues,
        [
            "zeno.api.NewPost.missing is not a field covered by msg.post.missing",
            "Welcome does not advertise pane.unknown for zeno.api.Pane.program_status",
        ]
    );
}

#[test]
fn a_row_at_the_floor_has_become_unnecessary() {
    let schema = current_schema();
    let manifest = Manifest {
        fields: vec![fixture_field(
            "zeno.api.Pane.session_transcript",
            "pane.session_transcript",
            7,
        )],
        ..Default::default()
    };
    let features =
        api::Features { fields: vec!["pane.session_transcript".to_string()], ..Default::default() };
    let issues = validate(&schema, &schema, &manifest, &manifest, &features, (7, API.minor));
    assert_eq!(
        issues,
        [format!("zeno.api.Pane.session_transcript has minor 7 outside (7, {}]", API.minor)]
    );
}
