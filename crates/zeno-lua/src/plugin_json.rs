//! `zeno.json`: JSON text to and from Lua values, by the same rules that carry a plugin's
//! records, events and store values (`crate::convert`).

use mlua::{Lua, Table, Value};

use crate::convert::{json_to_lua, lua_to_json};
use crate::host::Json;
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
            match serde_json::from_slice::<Json>(&text.as_bytes()) {
                // A document that is only `null` decodes to `zeno.null`, so that nil always
                // means the text was not JSON.
                Ok(Json::Null) => Ok((Value::NULL, Value::Nil)),
                Ok(decoded) => Ok((json_to_lua(lua, &decoded)?, Value::Nil)),
                Err(error) => Ok((
                    Value::Nil,
                    Value::String(lua.create_string(format!("invalid JSON: {error}"))?),
                )),
            }
        })?,
    )?;
    #[cfg(test)]
    lua.set_named_registry_value("reference.json", json.clone())?;
    raw.raw_set("json", json)
}
