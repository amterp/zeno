use std::collections::BTreeMap;

use muster_msg::{GroupDefaults, Policy};
use serde::Deserialize;

use crate::host::{Json, JsonMap};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Declaration {
    default: Option<Json>,
    named: BTreeMap<String, Json>,
}

pub(crate) fn parse(value: Json) -> Result<GroupDefaults, String> {
    let declaration: Declaration = serde_json::from_value(value).map_err(|err| err.to_string())?;
    let default = declaration.default.map(policy).transpose()?;
    let named = declaration
        .named
        .into_iter()
        .map(|(name, value)| {
            let policy = policy(value).map_err(|error| format!("policy for `{name}`: {error}"))?;
            Ok((name, policy))
        })
        .collect::<Result<_, String>>()?;
    GroupDefaults::new(default, named)
}

fn policy(value: Json) -> Result<Policy, String> {
    let Json::Object(fields) = value else {
        return Err("expected a table of policy fields".to_string());
    };
    let Json::Object(mut merged) =
        serde_json::to_value(Policy::default()).expect("a policy serializes")
    else {
        unreachable!("a policy serializes as an object");
    };
    for (key, mut value) in fields {
        let default =
            merged.get_mut(&key).ok_or_else(|| format!("unknown policy field `{key}`"))?;
        if default.is_array() || key == "may_override" {
            empty_list(&mut value);
        }
        if key == "delivery" {
            value = match value.as_str() {
                Some("now") => value,
                Some("when_idle") => Json::from("when-idle"),
                _ => return Err("delivery is 'now' or 'when_idle'".to_string()),
            };
        }
        if default.is_object()
            && let Json::Object(roles) = &mut value
        {
            for recipients in roles.values_mut() {
                empty_list(recipients);
            }
        }
        *default = value;
    }
    serde_json::from_value(Json::Object(merged)).map_err(|err| err.to_string())
}

fn empty_list(value: &mut Json) {
    if value.as_object().is_some_and(JsonMap::is_empty) {
        *value = Json::Array(Vec::new());
    }
}
