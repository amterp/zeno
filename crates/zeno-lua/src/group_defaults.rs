use std::collections::BTreeMap;

use serde::Deserialize;
use zeno_msg::{GroupDefaults, PolicyFields};

use crate::host::{Json, JsonMap};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Declaration {
    default: Option<Json>,
    named: BTreeMap<String, Json>,
}

pub(crate) fn parse(value: Json) -> Result<GroupDefaults, String> {
    let declaration: Declaration = serde_json::from_value(value).map_err(|err| err.to_string())?;
    let default = declaration.default.map(fields).transpose()?.unwrap_or_default();
    let named = declaration
        .named
        .into_iter()
        .map(|(name, value)| {
            let fields = fields(value).map_err(|error| format!("policy for `{name}`: {error}"))?;
            Ok((name, fields))
        })
        .collect::<Result<_, String>>()?;
    GroupDefaults::new(default, named)
}

/// A Lua table of policy fields, where an empty table is an empty list and `delivery` is spelled
/// as `zeno msg group policy` spells it.
pub(crate) fn fields(value: Json) -> Result<PolicyFields, String> {
    let Json::Object(mut fields) = value else {
        return Err("expected a table of policy fields".to_string());
    };
    for (key, value) in &mut fields {
        match key.as_str() {
            "membership" | "may_override" => empty_list(value),
            "ring" | "allow" => {
                if let Json::Object(roles) = value {
                    roles.values_mut().for_each(empty_list);
                }
            }
            "delivery" => {
                *value = match value.as_str() {
                    Some("now") => Json::from("now"),
                    Some("when_idle") => Json::from("when-idle"),
                    _ => return Err("delivery is 'now' or 'when_idle'".to_string()),
                };
            }
            "paused" => {}
            _ => return Err(format!("unknown policy field `{key}`")),
        }
    }
    serde_json::from_value(Json::Object(fields)).map_err(|err| err.to_string())
}

fn empty_list(value: &mut Json) {
    if value.as_object().is_some_and(JsonMap::is_empty) {
        *value = Json::Array(Vec::new());
    }
}
