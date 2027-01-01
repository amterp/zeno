//! Values crossing between Lua and JSON: the store, settings, events and the world a handler
//! reads are all JSON on the Rust side.

use mlua::{LightUserData, Lua, Table, Value};

use crate::host::{Json, JsonMap};

/// How deep a table may nest when it is turned into JSON. A table that holds itself would
/// otherwise never end.
const DEEPEST: usize = 32;
const ARRAY_TAG: &str = "zeno.array";

/// The prelude keeps this key private, so conversion reads its proxies without calling a metamethod.
pub(crate) fn readonly_source() -> LightUserData {
    static KEY: u8 = 0;
    LightUserData(std::ptr::from_ref(&KEY).cast_mut().cast())
}

pub(crate) fn mark_array(lua: &Lua, table: Table) -> mlua::Result<Table> {
    let metatable = if let Some(metatable) = lua.named_registry_value::<Option<Table>>(ARRAY_TAG)? {
        metatable
    } else {
        let metatable = lua.create_table()?;
        metatable.raw_set(ARRAY_TAG, true)?;
        metatable.raw_set("__metatable", false)?;
        lua.set_named_registry_value(ARRAY_TAG, metatable.clone())?;
        metatable
    };
    if let Some(existing) = table.metatable() {
        if existing != metatable {
            return Err(mlua::Error::runtime("zeno.array: expected a plain table"));
        }
    } else {
        table.set_metatable(Some(metatable))?;
    }
    Ok(table)
}

pub(crate) fn json_to_lua(lua: &Lua, json: &Json) -> mlua::Result<Value> {
    json_to_lua_with_null(lua, json, &Value::Nil)
}

pub(crate) fn json_to_lua_with_null(lua: &Lua, json: &Json, null: &Value) -> mlua::Result<Value> {
    Ok(match json {
        Json::Null => null.clone(),
        Json::Bool(flag) => Value::Boolean(*flag),
        Json::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(integer), _) => Value::Integer(integer),
            (None, Some(float)) => Value::Number(float),
            (None, None) => Value::Nil,
        },
        Json::String(text) => Value::String(lua.create_string(text)?),
        Json::Array(items) => {
            let table = mark_array(lua, lua.create_table()?)?;
            for (index, item) in items.iter().enumerate() {
                let value = if item.is_null() {
                    Value::NULL
                } else {
                    json_to_lua_with_null(lua, item, null)?
                };
                table.raw_set(index + 1, value)?;
            }
            Value::Table(table)
        }
        Json::Object(fields) => Value::Table(map_to_lua_with_null(lua, fields, null)?),
    })
}

pub(crate) fn map_to_lua(lua: &Lua, fields: &JsonMap) -> mlua::Result<Table> {
    map_to_lua_with_null(lua, fields, &Value::Nil)
}

fn map_to_lua_with_null(lua: &Lua, fields: &JsonMap, null: &Value) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for (key, value) in fields {
        table.raw_set(key.as_str(), json_to_lua_with_null(lua, value, null)?)?;
    }
    Ok(table)
}

/// Turns a Lua value into JSON, or says which part of it JSON cannot hold.
///
/// A table with a sequence and nothing else is an array, and any other table is an object
/// whose keys must be strings. An empty table is an object.
pub(crate) fn lua_to_json(value: &Value) -> Result<Json, String> {
    lua_to_json_beside(value, 0)
}

/// [`lua_to_json`] for a table whose `taken_bytes` of text were taken out of it first, which
/// count toward its limit all the same.
pub(crate) fn lua_to_json_beside(value: &Value, taken_bytes: usize) -> Result<Json, String> {
    let mut room = Room { values: MOST_VALUES, text_bytes: MOST_TEXT_BYTES };
    room.text(taken_bytes)?;
    to_json(value, 0, &mut room)
}

/// How much one conversion may produce. A table can hold one subtable or one string many
/// times over, so what it turns into is not bounded by the memory Lua was allowed.
const MOST_VALUES: usize = 100_000;
const MOST_TEXT_BYTES: usize = 4 * 1024 * 1024;

struct Room {
    values: usize,
    text_bytes: usize,
}

impl Room {
    fn take(left: &mut usize, wanted: usize) -> Result<(), String> {
        *left = left.checked_sub(wanted).ok_or_else(|| {
            format!(
                "more than {MOST_VALUES} values or {MOST_TEXT_BYTES} bytes of text, counting \
                 each place a table or string appears"
            )
        })?;
        Ok(())
    }

    fn value(&mut self) -> Result<(), String> {
        Room::take(&mut self.values, 1)
    }

    fn text(&mut self, bytes: usize) -> Result<(), String> {
        Room::take(&mut self.text_bytes, bytes)
    }
}

fn to_json(value: &Value, depth: usize, room: &mut Room) -> Result<Json, String> {
    room.value()?;
    match value {
        Value::Nil => Ok(Json::Null),
        Value::LightUserData(tag) if tag.0.is_null() => Ok(Json::Null),
        Value::Boolean(flag) => Ok(Json::Bool(*flag)),
        Value::Integer(integer) => Ok(Json::from(*integer)),
        Value::Number(float) => serde_json::Number::from_f64(*float)
            .map(Json::Number)
            .ok_or_else(|| format!("{float} is not a number JSON can hold")),
        Value::String(text) => {
            room.text(text.as_bytes().len())?;
            match text.to_str() {
                Ok(text) => Ok(Json::String(text.to_string())),
                Err(_) => Err("a string that is not UTF-8".to_string()),
            }
        }
        Value::Table(table) => {
            if depth >= DEEPEST {
                return Err(format!("a table nested more than {DEEPEST} deep, or holding itself"));
            }
            table_to_json(table, depth, room)
        }
        other => Err(format!("a {} value", other.type_name())),
    }
}

/// The table that a read-only one shows, or `table` itself. A read-only table is empty to code that
/// reads it raw.
pub(crate) fn held_table(table: &Table) -> Table {
    let source = table
        .metatable()
        .and_then(|metatable| metatable.raw_get::<Option<Table>>(readonly_source()).ok().flatten());
    source.unwrap_or_else(|| table.clone())
}

fn table_to_json(table: &Table, depth: usize, room: &mut Room) -> Result<Json, String> {
    let table = held_table(table);
    let length = table.raw_len();
    let mut fields = JsonMap::new();
    let mut entries = 0;
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|error| error.to_string())?;
        entries += 1;
        match &key {
            Value::String(key) => {
                room.text(key.as_bytes().len())?;
                let key = key.to_str().map_err(|_| "a key that is not UTF-8".to_string())?;
                fields.insert(key.to_string(), to_json(&value, depth + 1, room)?);
            }
            Value::Integer(index)
                if usize::try_from(*index).is_ok_and(|i| (1..=length).contains(&i)) => {}
            other => {
                return Err(format!("a table key that is a {}, not a string", other.type_name()));
            }
        }
    }
    let marked_array = table
        .metatable()
        .is_some_and(|metatable| metatable.raw_get::<bool>(ARRAY_TAG).unwrap_or(false));
    if length == 0 && !marked_array {
        return Ok(Json::Object(fields));
    }
    if entries != length || !fields.is_empty() {
        return Err("a table that is both a list and a set of named fields".to_string());
    }
    // Checked before the list is allocated, which `length` alone would size.
    if length > room.values {
        return room.value().and(Room::take(&mut room.values, length)).map(|()| Json::Null);
    }
    let mut items = Vec::with_capacity(length);
    for index in 1..=length {
        let item: Value = table.raw_get(index).map_err(|error| error.to_string())?;
        items.push(to_json(&item, depth + 1, room)?);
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
    fn a_table_that_unfolds_past_the_limit_is_refused_before_it_is_built() {
        let doubled = "local t = { 'x' }; for _ = 1, 24 do t = { t, t } end; return t";
        assert!(through_lua(doubled).unwrap_err().contains("more than 100000 values"));
        let repeated = "local s = string.rep('x', 1024 * 1024); return { s, s, s, s, s }";
        assert!(through_lua(repeated).unwrap_err().contains("bytes of text"));
    }

    #[test]
    fn json_comes_back_as_the_lua_it_was() {
        let lua = Lua::new();
        let original = json!({ "a": [1, 2.5, "x", false, null, []], "b": { "c": null } });
        let value = json_to_lua(&lua, &original).unwrap();
        assert_eq!(
            lua_to_json(&value),
            Ok(json!({ "a": [1, 2.5, "x", false, null, []], "b": {} }))
        );
    }
}
