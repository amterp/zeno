//! API messages as JSON, using the field and variant names from the schema.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use prost_reflect::{
    DescriptorPool, DynamicMessage, EnumDescriptor, Kind, MapKey, OneofDescriptor,
    ReflectMessage as _, Value as ReflectValue,
};
use serde_json::{Value, json};

// Built lazily so clients that never reflect messages pay nothing.
static POOL: OnceLock<DescriptorPool> = OnceLock::new();

/// Decodes the schema now rather than at the first message, which would otherwise pay for it: a few
/// milliseconds of CPU, and four times that in a debug build.
pub fn load_schema() {
    descriptor_pool();
}

/// Whether this process has decoded the schema.
pub fn schema_is_loaded() -> bool {
    POOL.get().is_some()
}

fn descriptor_pool() -> &'static DescriptorPool {
    POOL.get_or_init(|| {
        DescriptorPool::decode(crate::DESCRIPTOR_SET)
            .expect("zeno_api::DESCRIPTOR_SET decodes into a DescriptorPool")
    })
}

pub fn message_json(full_name: &str, message: &impl prost::Message) -> Value {
    dynamic_message_json(&dynamic_message(full_name, message))
}

pub fn oneof_json(
    full_name: &str,
    message: &impl prost::Message,
    name: &str,
) -> serde_json::Map<String, Value> {
    let message = dynamic_message(full_name, message);
    let oneof = message
        .descriptor()
        .oneofs()
        .find(|oneof| !oneof.is_synthetic() && oneof.name() == name)
        .unwrap_or_else(|| panic!("zeno_api schema declares no {full_name}.{name} oneof"));
    let mut map = serde_json::Map::new();
    add_oneof(&message, &oneof, &mut map);
    map
}

fn dynamic_message(full_name: &str, message: &impl prost::Message) -> DynamicMessage {
    let descriptor = descriptor_pool()
        .get_message_by_name(full_name)
        .unwrap_or_else(|| panic!("zeno_api schema declares no {full_name}"));
    let bytes = message.encode_to_vec();
    DynamicMessage::decode(descriptor, bytes.as_slice())
        .unwrap_or_else(|error| panic!("{full_name} failed to decode into DynamicMessage: {error}"))
}

fn dynamic_message_json(message: &DynamicMessage) -> Value {
    let descriptor = message.descriptor();
    if descriptor.full_name() == "zeno.api.Value" {
        return message
            .transcode_to::<crate::Value>()
            .expect("the API value schema matches")
            .into();
    }
    let mut map = serde_json::Map::new();
    for field in descriptor.fields() {
        if field.containing_oneof().is_some_and(|oneof| !oneof.is_synthetic()) {
            continue;
        }
        let value = if field.supports_presence() && !message.has_field(&field) {
            Value::Null
        } else {
            reflect_value_json(&field.kind(), message.get_field(&field).as_ref())
        };
        map.insert(field.name().to_string(), value);
    }
    for oneof in descriptor.oneofs().filter(|oneof| !oneof.is_synthetic()) {
        add_oneof(message, &oneof, &mut map);
    }
    Value::Object(map)
}

fn add_oneof(
    message: &DynamicMessage,
    oneof: &OneofDescriptor,
    map: &mut serde_json::Map<String, Value>,
) {
    let arm = oneof.fields().find(|field| message.has_field(field));
    let name = arm.map(|field| {
        let value = reflect_value_json(&field.kind(), message.get_field(&field).as_ref());
        map.insert(field.name().to_string(), value);
        field.name().to_string()
    });
    map.insert(oneof.name().to_string(), json!(name));
}

fn reflect_value_json(kind: &Kind, value: &ReflectValue) -> Value {
    match value {
        ReflectValue::Bool(flag) => Value::Bool(*flag),
        ReflectValue::I32(number) => json!(*number),
        ReflectValue::I64(number) => json!(*number),
        ReflectValue::U32(number) => json!(*number),
        ReflectValue::U64(number) => json!(*number),
        ReflectValue::F32(number) => serde_json::to_value(number).unwrap_or(Value::Null),
        ReflectValue::F64(number) => serde_json::to_value(number).unwrap_or(Value::Null),
        ReflectValue::String(text) => Value::String(text.clone()),
        ReflectValue::Bytes(bytes) => Value::String(encode_base64(bytes)),
        ReflectValue::EnumNumber(number) => match kind {
            Kind::Enum(enum_desc) => enum_value_json(enum_desc, *number),
            _ => json!(*number),
        },
        ReflectValue::Message(nested) => dynamic_message_json(nested),
        ReflectValue::List(items) => {
            Value::Array(items.iter().map(|item| reflect_value_json(kind, item)).collect())
        }
        ReflectValue::Map(entries) => {
            let value_kind = match kind {
                Kind::Message(entry) => entry.map_entry_value_field().kind(),
                other => other.clone(),
            };
            let ordered: BTreeMap<String, Value> = entries
                .iter()
                .map(|(key, entry)| {
                    (map_key_to_string(key), reflect_value_json(&value_kind, entry))
                })
                .collect();
            Value::Object(ordered.into_iter().collect())
        }
    }
}

fn map_key_to_string(key: &MapKey) -> String {
    match key {
        MapKey::Bool(flag) => flag.to_string(),
        MapKey::I32(number) => number.to_string(),
        MapKey::I64(number) => number.to_string(),
        MapKey::U32(number) => number.to_string(),
        MapKey::U64(number) => number.to_string(),
        MapKey::String(text) => text.clone(),
    }
}

fn enum_prefix(enum_name: &str) -> String {
    let mut prefix = String::with_capacity(enum_name.len() + 4);
    for (index, ch) in enum_name.chars().enumerate() {
        if ch.is_ascii_uppercase() && index > 0 {
            prefix.push('_');
        }
        prefix.push(ch.to_ascii_uppercase());
    }
    prefix.push('_');
    prefix
}

fn enum_value_json(enum_desc: &EnumDescriptor, number: i32) -> Value {
    let Some(value) = enum_desc.get_value(number) else {
        return json!(number);
    };
    let prefix = enum_prefix(enum_desc.name());
    let stripped = value.name().strip_prefix(&prefix).unwrap_or(value.name());
    Value::String(stripped.to_ascii_lowercase())
}

fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 { ALPHABET[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use prost_reflect::MessageDescriptor;

    use super::*;

    #[test]
    fn a_message_oneof_has_a_marker_and_proto_optionals_do_not() {
        let mut entry = crate::Entry::default();
        assert_eq!(
            message_json("zeno.api.Entry", &entry),
            json!({"at_ms": 0, "number": 0, "what": null})
        );

        let post = crate::Post { via: Some("tool".into()), ..crate::Post::default() };
        let expected_post = message_json("zeno.api.Post", &post);
        assert_eq!(expected_post["via"], "tool");
        assert_eq!(expected_post["answered_by"], Value::Null);
        assert!(expected_post.get("_via").is_none());
        assert!(expected_post.get("_answered_by").is_none());
        entry.what = Some(crate::entry::What::Post(post));
        assert_eq!(
            message_json("zeno.api.Entry", &entry),
            json!({"at_ms": 0, "number": 0, "what": "post", "post": expected_post})
        );
    }

    fn populate_message(descriptor: &MessageDescriptor) -> DynamicMessage {
        let mut msg = DynamicMessage::new(descriptor.clone());
        for field in descriptor.fields() {
            if field.is_map() {
                let Kind::Message(entry) = field.kind() else { unreachable!() };
                let value = sample_reflect_value(&entry.map_entry_value_field().kind());
                let mut map = HashMap::new();
                map.insert(MapKey::String("k".to_string()), value);
                msg.set_field(&field, ReflectValue::Map(map));
            } else if field.is_list() {
                msg.set_field(
                    &field,
                    ReflectValue::List(vec![sample_reflect_value(&field.kind())]),
                );
            } else {
                msg.set_field(&field, sample_reflect_value(&field.kind()));
            }
        }
        msg
    }

    fn sample_reflect_value(kind: &Kind) -> ReflectValue {
        match kind {
            Kind::Bool => ReflectValue::Bool(true),
            Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => ReflectValue::I32(1),
            Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => ReflectValue::I64(2),
            Kind::Uint32 | Kind::Fixed32 => ReflectValue::U32(3),
            Kind::Uint64 | Kind::Fixed64 => ReflectValue::U64(4),
            Kind::Float => ReflectValue::F32(1.5),
            Kind::Double => ReflectValue::F64(2.5),
            Kind::String => ReflectValue::String("sample".to_string()),
            Kind::Bytes => ReflectValue::Bytes(prost::bytes::Bytes::from_static(b"hi")),
            Kind::Enum(enum_desc) => {
                let value = enum_desc.values().nth(1).unwrap_or_else(|| enum_desc.default_value());
                ReflectValue::EnumNumber(value.number())
            }
            Kind::Message(nested) => ReflectValue::Message(populate_message(nested)),
        }
    }

    fn assert_all_descriptor_fields_present(
        descriptor: &MessageDescriptor,
        value: &Value,
        seen_enums: &mut BTreeSet<String>,
    ) {
        let object = value
            .as_object()
            .unwrap_or_else(|| panic!("{} did not serialize to an object", descriptor.full_name()));
        for oneof in descriptor.oneofs().filter(|oneof| !oneof.is_synthetic()) {
            let present: Vec<_> =
                oneof.fields().filter(|arm| object.contains_key(arm.name())).collect();
            assert_eq!(present.len(), 1, "{} must project exactly one arm", oneof.full_name());
            assert_eq!(object[oneof.name()], present[0].name());
        }
        for field in descriptor.fields() {
            let name = field.name();
            let in_real_oneof = field.containing_oneof().is_some_and(|oneof| !oneof.is_synthetic());
            if in_real_oneof && !object.contains_key(name) {
                continue;
            }
            let projected = object.get(name).unwrap_or_else(|| {
                panic!("missing field {}.{name} in JSON projection", descriptor.full_name())
            });
            match field.kind() {
                Kind::Message(nested) if field.is_map() => {
                    assert!(
                        projected.is_object(),
                        "{}.{name} must be an object",
                        descriptor.full_name()
                    );
                    let value_kind = nested.map_entry_value_field().kind();
                    if let Kind::Enum(enum_desc) = value_kind {
                        check_enum_prefixes(&enum_desc, seen_enums);
                    }
                }
                Kind::Message(nested) if field.is_list() => {
                    let first =
                        projected.as_array().and_then(|items| items.first()).unwrap_or_else(|| {
                            panic!("{}.{name} must be a non-empty list", descriptor.full_name())
                        });
                    assert_all_descriptor_fields_present(&nested, first, seen_enums);
                }
                Kind::Message(nested) => {
                    assert_all_descriptor_fields_present(&nested, projected, seen_enums);
                }
                Kind::Enum(enum_desc) => {
                    check_enum_prefixes(&enum_desc, seen_enums);
                }
                _ => {}
            }
        }
    }

    fn check_enum_prefixes(enum_desc: &EnumDescriptor, seen: &mut BTreeSet<String>) {
        if !seen.insert(enum_desc.full_name().to_string()) {
            return;
        }
        let prefix = enum_prefix(enum_desc.name());
        for value in enum_desc.values() {
            assert!(
                value.name().starts_with(&prefix),
                "enum value {}.{} does not start with expected prefix {prefix:?}",
                enum_desc.full_name(),
                value.name()
            );
            let json = enum_value_json(enum_desc, value.number());
            let text = json.as_str().expect("known enum value projects to string");
            assert!(!text.is_empty(), "empty stripped enum name for {}", value.name());
        }
    }

    #[test]
    fn schema_projection_covers_every_pane_source_and_ended_field_and_enum() {
        let pool = descriptor_pool();
        let mut seen_enums = BTreeSet::new();
        for name in ["zeno.api.Pane", "zeno.api.SourceStatus", "zeno.api.Source", "zeno.api.Ended"]
        {
            let descriptor = pool.get_message_by_name(name).expect("descriptor exists");
            let populated = populate_message(&descriptor);
            let projected = dynamic_message_json(&populated);
            assert_all_descriptor_fields_present(&descriptor, &projected, &mut seen_enums);
            // A oneof keeps only the arm set last, so each arm gets a pass of its own.
            for oneof in descriptor.oneofs().filter(|oneof| !oneof.is_synthetic()) {
                for arm in oneof.fields() {
                    let mut populated = populate_message(&descriptor);
                    populated.set_field(&arm, sample_reflect_value(&arm.kind()));
                    let projected = dynamic_message_json(&populated);
                    assert!(
                        projected.get(arm.name()).is_some(),
                        "{} is not projected",
                        arm.full_name()
                    );
                    assert_all_descriptor_fields_present(&descriptor, &projected, &mut seen_enums);
                }
            }
        }
        assert!(seen_enums.contains("zeno.api.PaneState"));
        assert!(seen_enums.contains("zeno.api.StateSource"));
        assert!(seen_enums.contains("zeno.api.ProgramStatus.Kind"));
        assert!(seen_enums.contains("zeno.api.Ended.Reason"));
    }
}
