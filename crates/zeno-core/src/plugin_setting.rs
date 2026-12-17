//! The settings a plugin declares in its `plugin.toml`, and whether a value is one it takes.
//!
//! Here rather than in the Lua runtime so that the app, which runs no Lua, refuses a
//! `config.toml` whose `[plugins]` values a plugin would refuse, with the same words.

use serde_json::Value as Json;

use crate::duration;

#[derive(Clone, Debug, PartialEq)]
pub struct SettingSpec {
    pub kind: SettingType,
    pub optional: bool,
    pub default: Option<Json>,
    /// The words an `enum` setting may be.
    pub values: Vec<String>,
    /// Where the setting may be placed: `"pane"` (default, allowed at root, harness, directory,
    /// and pane) or `"root"` (allowed only under `[plugins.<name>]`).
    pub scope: SettingScope,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingScope {
    #[default]
    Pane,
    Root,
}

impl SettingScope {
    fn parse(word: &str) -> Option<SettingScope> {
        Some(match word {
            "pane" => SettingScope::Pane,
            "root" => SettingScope::Root,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingType {
    String,
    StringList,
    Int,
    Number,
    Bool,
    Duration,
    Percent,
    Enum,
}

impl SettingType {
    fn parse(word: &str) -> Option<SettingType> {
        Some(match word {
            "string" => SettingType::String,
            "string_list" => SettingType::StringList,
            "int" => SettingType::Int,
            "number" => SettingType::Number,
            "bool" => SettingType::Bool,
            "duration" => SettingType::Duration,
            "percent" => SettingType::Percent,
            "enum" => SettingType::Enum,
            _ => return None,
        })
    }
}

const SETTING_KEYS: &[&str] = &["type", "optional", "default", "values", "scope"];
const SETTING_TYPES: &str = "string, string_list, int, number, bool, duration, percent or enum";

impl SettingSpec {
    pub fn parse(key: &str, spec: &toml::Value) -> Result<SettingSpec, String> {
        let toml::Value::Table(spec) = spec else {
            return Err(format!("the setting `{key}` must be a table with a `type`"));
        };
        if let Some(unknown) = spec.keys().find(|field| !SETTING_KEYS.contains(&field.as_str())) {
            return Err(format!(
                "the setting `{key}` has `{unknown}`, and a setting has only {}",
                SETTING_KEYS.join(", ")
            ));
        }
        let kind = match spec.get("type") {
            Some(toml::Value::String(word)) => SettingType::parse(word).ok_or_else(|| {
                format!("the setting `{key}` has type `{word}`, which is not {SETTING_TYPES}")
            })?,
            _ => return Err(format!("the setting `{key}` needs a `type`: {SETTING_TYPES}")),
        };
        let optional = match spec.get("optional") {
            Some(toml::Value::Boolean(optional)) => *optional,
            Some(_) => {
                return Err(format!("the setting `{key}`: `optional` must be true or false"));
            }
            None => false,
        };
        let values = match spec.get("values") {
            Some(toml::Value::Array(values)) => values
                .iter()
                .map(|value| value.as_str().map(str::to_string))
                .collect::<Option<Vec<String>>>()
                .ok_or_else(|| {
                    format!("the setting `{key}`: `values` must be a list of strings")
                })?,
            Some(_) => {
                return Err(format!("the setting `{key}`: `values` must be a list of strings"));
            }
            None => Vec::new(),
        };
        if (kind == SettingType::Enum) == values.is_empty() {
            return Err(format!(
                "the setting `{key}`: an `enum` setting lists its `values`, and no other type does"
            ));
        }
        let scope = match spec.get("scope") {
            Some(toml::Value::String(word)) => SettingScope::parse(word).ok_or_else(|| {
                format!("the setting `{key}`: `scope` must be \"root\" or \"pane\"")
            })?,
            Some(_) => {
                return Err(format!("the setting `{key}`: `scope` must be \"root\" or \"pane\""));
            }
            None => SettingScope::Pane,
        };
        let unchecked = SettingSpec { kind, optional, default: None, values, scope };
        let default = match spec.get("default") {
            Some(default) => {
                let default = toml_to_json(default);
                unchecked.check(key, &default).map_err(|error| format!("its default: {error}"))?;
                Some(default)
            }
            None => None,
        };
        Ok(SettingSpec { default, ..unchecked })
    }

    pub fn is_root_only(&self) -> bool {
        self.scope == SettingScope::Root
    }

    /// Whether a value is one this setting takes.
    pub fn check(&self, key: &str, value: &Json) -> Result<(), String> {
        let right = match self.kind {
            SettingType::String => value.is_string(),
            SettingType::StringList => {
                value.as_array().is_some_and(|items| items.iter().all(Json::is_string))
            }
            SettingType::Int => value.is_i64() || value.is_u64(),
            SettingType::Number => value.is_number(),
            SettingType::Bool => value.is_boolean(),
            SettingType::Duration => {
                value.as_str().is_some_and(|text| duration::parse(text).is_ok())
            }
            SettingType::Percent => {
                value.as_f64().is_some_and(|percent| (0.0..=100.0).contains(&percent))
            }
            SettingType::Enum => {
                value.as_str().is_some_and(|word| self.values.iter().any(|allowed| allowed == word))
            }
        };
        if right {
            return Ok(());
        }
        let wanted = match self.kind {
            SettingType::String => "a string".to_string(),
            SettingType::StringList => "a list of strings".to_string(),
            SettingType::Int => "a whole number".to_string(),
            SettingType::Number => "a number".to_string(),
            SettingType::Bool => "true or false".to_string(),
            SettingType::Duration => "a duration such as \"10s\" or \"2m\"".to_string(),
            SettingType::Percent => "a number from 0 to 100".to_string(),
            SettingType::Enum => format!("one of {}", self.values.join(", ")),
        };
        let or_none = if self.optional { ", or \"none\"" } else { "" };
        Err(format!("`{key}` is {value}, and it must be {wanted}{or_none}"))
    }
}

pub fn toml_to_json(value: &toml::Value) -> Json {
    match value {
        toml::Value::String(text) => Json::String(text.clone()),
        toml::Value::Integer(integer) => Json::from(*integer),
        toml::Value::Float(float) => {
            serde_json::Number::from_f64(*float).map_or(Json::Null, Json::Number)
        }
        toml::Value::Boolean(flag) => Json::Bool(*flag),
        toml::Value::Datetime(datetime) => Json::String(datetime.to_string()),
        toml::Value::Array(items) => Json::Array(items.iter().map(toml_to_json).collect()),
        toml::Value::Table(table) => Json::Object(
            table.iter().map(|(key, value)| (key.clone(), toml_to_json(value))).collect(),
        ),
    }
}
