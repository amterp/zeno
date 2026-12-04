//! Values crossing between Lua and JSON: the store, settings, events and the world a handler
//! reads are all JSON on the Rust side.

use mlua::{Lua, Table, Value};

use crate::host::{Json, JsonMap};

/// How deep a table may nest when it is turned into JSON. A table that holds itself would
/// otherwise never end.
const DEEPEST: usize = 32;

pub(crate) fn json_to_lua(lua: &Lua, json: &Json) -> mlua::Result<Value> {
    Ok(match json {
        Json::Null => Value::Nil,
        Json::Bool(flag) => Value::Boolean(*flag),
        Json::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(integer), _) => Value::Integer(integer),
            (None, Some(float)) => Value::Number(float),
            (None, None) => Value::Nil,
        },
        Json::String(text) => Value::String(lua.create_string(text)?),
        Json::Array(items) => {
            let table = lua.create_table()?;
            for (index, item) in items.iter().enumerate() {
                table.raw_set(index + 1, json_to_lua(lua, item)?)?;
            }
            Value::Table(table)
        }
        Json::Object(fields) => Value::Table(map_to_lua(lua, fields)?),
    })
}

pub(crate) fn map_to_lua(lua: &Lua, fields: &JsonMap) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for (key, value) in fields {
        table.raw_set(key.as_str(), json_to_lua(lua, value)?)?;
    }
    Ok(table)
}

/// Turns a Lua value into JSON, or says which part of it JSON cannot hold.
///
/// A table with a sequence and nothing else is an array, and any other table is an object
/// whose keys must be strings. An empty table is an object.
pub(crate) fn lua_to_json(value: &Value) -> Result<Json, String> {
    to_json(value, 0)
}

fn to_json(value: &Value, depth: usize) -> Result<Json, String> {
    match value {
        Value::Nil => Ok(Json::Null),
        Value::Boolean(flag) => Ok(Json::Bool(*flag)),
        Value::Integer(integer) => Ok(Json::from(*integer)),
        Value::Number(float) => serde_json::Number::from_f64(*float)
            .map(Json::Number)
            .ok_or_else(|| format!("{float} is not a number JSON can hold")),
        Value::String(text) => match text.to_str() {
            Ok(text) => Ok(Json::String(text.to_string())),
            Err(_) => Err("a string that is not UTF-8".to_string()),
        },
        Value::Table(table) => {
            if depth >= DEEPEST {
                return Err(format!("a table nested more than {DEEPEST} deep, or holding itself"));
            }
            table_to_json(table, depth)
        }
        other => Err(format!("a {} value", other.type_name())),
    }
}

fn table_to_json(table: &Table, depth: usize) -> Result<Json, String> {
    let length = table.raw_len();
    let mut fields = JsonMap::new();
    let mut entries = 0;
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|error| error.to_string())?;
        entries += 1;
        match &key {
            Value::String(key) => {
                let key = key.to_str().map_err(|_| "a key that is not UTF-8".to_string())?;
                fields.insert(key.to_string(), to_json(&value, depth + 1)?);
            }
            Value::Integer(index)
                if usize::try_from(*index).is_ok_and(|i| (1..=length).contains(&i)) => {}
            other => {
                return Err(format!("a table key that is a {}, not a string", other.type_name()));
            }
        }
    }
    if length == 0 {
        return Ok(Json::Object(fields));
    }
    if entries != length {
        return Err("a table that is both a list and a set of named fields".to_string());
    }
    let mut items = Vec::with_capacity(length);
    for index in 1..=length {
        let item: Value = table.raw_get(index).map_err(|error| error.to_string())?;
        items.push(to_json(&item, depth + 1)?);
    }
    Ok(Json::Array(items))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn through_lua(source: &str) -> Result<Json, String> {
        let lua = Lua::new();
        let value: Value = lua.load(source).eval().unwrap();
        lua_to_json(&value)
    }

    #[test]
    fn lua_values_become_the_json_they_look_like() {
        assert_eq!(
            through_lua(
                r#"return { name = "otter", count = 2, ratio = 0.5, on = true, list = { 1, "two" }, empty = {} }"#
            ),
            Ok(
                json!({ "name": "otter", "count": 2, "ratio": 0.5, "on": true, "list": [1, "two"], "empty": {} })
            )
        );
    }

    #[test]
    fn what_json_cannot_hold_is_named() {
        assert!(through_lua("return { [1] = 'a', x = 'b' }").unwrap_err().contains("both a list"));
        assert!(through_lua("return { [true] = 1 }").unwrap_err().contains("boolean"));
        assert!(through_lua("return { f = print }").unwrap_err().contains("function"));
        assert!(through_lua("return 0/0").unwrap_err().contains("not a number"));
        assert!(
            through_lua("local t = {}; t.me = t; return t").unwrap_err().contains("holding itself")
        );
    }

    #[test]
    fn json_comes_back_as_the_lua_it_was() {
        let lua = Lua::new();
        let original = json!({ "a": [1, 2.5, "x", false], "b": { "c": null } });
        let value = json_to_lua(&lua, &original).unwrap();
        assert_eq!(lua_to_json(&value), Ok(json!({ "a": [1, 2.5, "x", false], "b": {} })));
    }
}
