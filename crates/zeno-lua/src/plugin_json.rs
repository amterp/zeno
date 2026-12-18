//! `zeno.json`: JSON text to and from Lua values, by the same rules that carry a plugin's
//! records, events and store values (`crate::convert`).

use std::cell::RefCell;
use std::fmt;

use mlua::{Lua, Table, Value};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::convert::{lua_to_json, mark_array};
use crate::plugin::located;

pub(crate) fn register(lua: &Lua, raw: &Table) -> mlua::Result<()> {
    let json = lua.create_table()?;
    json.raw_set(
        "encode",
        located(lua, |lua, value: Value| {
            let encoded = lua_to_json(&value).map_err(|error| {
                mlua::Error::runtime(format!("zeno.json.encode: the value holds {error}"))
            })?;
            lua.create_string(encoded.to_string())
        })?,
    )?;
    json.raw_set(
        "decode",
        located(lua, |lua, text: Value| {
            let Value::String(text) = text else {
                return Err(mlua::Error::runtime(format!(
                    "zeno.json.decode: expected a string, got {}",
                    text.type_name()
                )));
            };
            decode(lua, &text.as_bytes())
        })?,
    )?;
    #[cfg(test)]
    lua.set_named_registry_value("reference.json", json.clone())?;
    raw.raw_set("json", json)
}

/// Builds Lua values as the text is parsed, rather than a whole JSON tree first, so the
/// plugin's memory limit applies to what the text holds.
fn decode(lua: &Lua, text: &[u8]) -> mlua::Result<(Value, Value)> {
    let raised = RefCell::new(None);
    let mut parser = serde_json::Deserializer::from_slice(text);
    let parsed = ToLua { lua, raised: &raised }.deserialize(&mut parser).and_then(|value| {
        parser.end()?;
        Ok(value)
    });
    if let Some(error) = raised.into_inner() {
        return Err(error);
    }
    match parsed {
        Ok(value) => Ok((value, Value::Nil)),
        Err(error) => {
            Ok((Value::Nil, Value::String(lua.create_string(format!("invalid JSON: {error}"))?)))
        }
    }
}

/// One JSON value as Lua: arrays marked with `zeno.array`, `null` as `zeno.null`, which an
/// object drops so the field reads as nil. A Lua error, such as running out of memory, is
/// kept in `raised` and raised as itself once parsing stops.
#[derive(Clone, Copy)]
struct ToLua<'a> {
    lua: &'a Lua,
    raised: &'a RefCell<Option<mlua::Error>>,
}

impl ToLua<'_> {
    fn lua<T, E: de::Error>(self, result: mlua::Result<T>) -> Result<T, E> {
        result.map_err(|error| {
            let message = error.to_string();
            self.raised.borrow_mut().get_or_insert(error);
            E::custom(message)
        })
    }
}

impl<'de> DeserializeSeed<'de> for ToLua<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ToLua<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::NULL)
    }

    fn visit_bool<E: de::Error>(self, flag: bool) -> Result<Value, E> {
        Ok(Value::Boolean(flag))
    }

    fn visit_i64<E: de::Error>(self, integer: i64) -> Result<Value, E> {
        Ok(Value::Integer(integer))
    }

    #[allow(clippy::cast_precision_loss)]
    fn visit_u64<E: de::Error>(self, integer: u64) -> Result<Value, E> {
        Ok(i64::try_from(integer).map_or(Value::Number(integer as f64), Value::Integer))
    }

    fn visit_f64<E: de::Error>(self, float: f64) -> Result<Value, E> {
        Ok(Value::Number(float))
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Value, E> {
        self.lua(self.lua.create_string(text).map(Value::String))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let table =
            self.lua(self.lua.create_table().and_then(|table| mark_array(self.lua, table)))?;
        let mut index = 0;
        while let Some(item) = items.next_element_seed(self)? {
            index += 1;
            self.lua(table.raw_set(index, item))?;
        }
        Ok(Value::Table(table))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Value, A::Error> {
        let table = self.lua(self.lua.create_table())?;
        while let Some(key) = fields.next_key::<String>()? {
            let value = fields.next_value_seed(self)?;
            if value != Value::NULL {
                self.lua(table.raw_set(key, value))?;
            }
        }
        Ok(Value::Table(table))
    }
}
