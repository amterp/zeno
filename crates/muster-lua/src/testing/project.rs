use std::collections::HashMap;
use std::sync::OnceLock;

use prost_reflect::{DescriptorPool, DynamicMessage, FieldDescriptor, Kind, MapKey, Value};

use crate::host::Json;

pub(super) fn project<M: prost::Message + Default>(
    message: &str,
    value: &Json,
) -> Result<M, String> {
    let descriptor = descriptor(message);
    let reflected = record(&descriptor, value)?;
    reflected.transcode_to().map_err(|error| error.to_string())
}

pub(super) fn descriptor(message: &str) -> prost_reflect::MessageDescriptor {
    static DESCRIPTORS: OnceLock<DescriptorPool> = OnceLock::new();
    let pool = DESCRIPTORS.get_or_init(|| {
        DescriptorPool::decode(muster_api::DESCRIPTOR_SET).expect("API descriptors decode")
    });
    pool.get_message_by_name(message).expect("fixture record has a descriptor")
}

fn record(
    descriptor: &prost_reflect::MessageDescriptor,
    value: &Json,
) -> Result<DynamicMessage, String> {
    let object = value.as_object().ok_or("expected a record")?;
    let mut record = DynamicMessage::new(descriptor.clone());
    for field in descriptor.fields() {
        let Some(value) = object.get(field.name()).filter(|value| !value.is_null()) else {
            continue;
        };
        let value =
            field_value(&field, value).map_err(|error| format!("{}: {error}", field.name()))?;
        record.set_field(&field, value);
    }
    Ok(record)
}

fn field_value(field: &FieldDescriptor, value: &Json) -> Result<Value, String> {
    let kind = field.kind();
    if field.is_list() {
        if value.as_object().is_some_and(serde_json::Map::is_empty) {
            return Ok(Value::List(Vec::new()));
        }
        let list = value.as_array().ok_or("expected a list")?;
        let items = list.iter().map(|item| scalar(&kind, item)).collect::<Result<_, _>>()?;
        return Ok(Value::List(items));
    }
    if field.is_map() {
        let Kind::Message(entry) = kind else { unreachable!() };
        let kind = entry.map_entry_value_field().kind();
        let map = value.as_object().ok_or("expected a map")?;
        let items: Result<HashMap<_, _>, String> = map
            .iter()
            .map(|(key, value)| Ok((MapKey::String(key.clone()), scalar(&kind, value)?)))
            .collect();
        return Ok(Value::Map(items?));
    }
    scalar(&kind, value)
}

fn scalar(kind: &Kind, value: &Json) -> Result<Value, String> {
    let invalid = || format!("invalid {kind:?} value {value}");
    match kind {
        Kind::Bool => value.as_bool().map(Value::Bool).ok_or_else(invalid),
        Kind::String => value.as_str().map(|value| Value::String(value.into())).ok_or_else(invalid),
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => value
            .as_i64()
            .and_then(|number| i32::try_from(number).ok())
            .map(Value::I32)
            .ok_or_else(invalid),
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => {
            value.as_i64().map(Value::I64).ok_or_else(invalid)
        }
        Kind::Uint32 | Kind::Fixed32 => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .map(Value::U32)
            .ok_or_else(invalid),
        Kind::Uint64 | Kind::Fixed64 => value.as_u64().map(Value::U64).ok_or_else(invalid),
        Kind::Double => value.as_f64().map(Value::F64).ok_or_else(invalid),
        Kind::Float => {
            let number: f32 = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
            Ok(Value::F32(number))
        }
        Kind::Enum(descriptor) => {
            let number = if let Some(word) = value.as_str() {
                let suffix = format!("_{}", word.to_ascii_uppercase());
                descriptor
                    .values()
                    .find(|value| value.name().ends_with(&suffix))
                    .map(|value| value.number())
            } else {
                value.as_i64().and_then(|number| i32::try_from(number).ok())
            };
            number.map(Value::EnumNumber).ok_or_else(invalid)
        }
        Kind::Message(descriptor) => record(descriptor, value).map(Value::Message),
        Kind::Bytes => Err(invalid()),
    }
}
