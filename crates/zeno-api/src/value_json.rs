use serde_json::Value as Json;

use crate::{Null, Value, ValueList, ValueObject, value::Kind};

impl TryFrom<&Json> for Value {
    type Error = &'static str;

    fn try_from(json: &Json) -> Result<Self, Self::Error> {
        let kind = match json {
            Json::Null => Kind::Null(Null {}),
            Json::Bool(flag) => Kind::Bool(*flag),
            Json::Number(number) => {
                if let Some(integer) = number.as_i64() {
                    Kind::Integer(integer)
                } else if number.is_f64() {
                    Kind::Number(number.as_f64().expect("a JSON float"))
                } else {
                    return Err("an integer must fit in a signed 64-bit value");
                }
            }
            Json::String(text) => Kind::String(text.clone()),
            Json::Array(items) => Kind::List(ValueList {
                items: items.iter().map(Value::try_from).collect::<Result<_, _>>()?,
            }),
            Json::Object(fields) => Kind::Object(ValueObject {
                fields: fields
                    .iter()
                    .map(|(key, value)| Value::try_from(value).map(|value| (key.clone(), value)))
                    .collect::<Result<_, _>>()?,
            }),
        };
        Ok(Value { kind: Some(kind) })
    }
}

impl From<Value> for Json {
    fn from(value: Value) -> Self {
        match value.kind {
            Some(Kind::Null(_)) | None => Self::Null,
            Some(Kind::Bool(flag)) => Self::Bool(flag),
            Some(Kind::Integer(integer)) => Self::from(integer),
            Some(Kind::Number(number)) => Self::from(number),
            Some(Kind::String(text)) => Self::String(text),
            Some(Kind::List(list)) => Self::Array(list.items.into_iter().map(Self::from).collect()),
            Some(Kind::Object(object)) => Self::Object(
                object.fields.into_iter().map(|(key, value)| (key, Self::from(value))).collect(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_value_keeps_whole_integers_and_floats_with_whole_values() {
        let original = json!({"numbers": [9_007_199_254_740_993_i64, 1.0, null]});
        let value = Value::try_from(&original).unwrap();
        let as_json = Json::from(value);
        assert_eq!(as_json, original);
        assert_eq!(as_json["numbers"][0].as_i64(), Some(9_007_199_254_740_993));
        assert!(as_json["numbers"][1].as_number().unwrap().is_f64());
    }
}
