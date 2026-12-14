//! A plugin's `plugin.toml`, read the one way the daemon that loads the plugin and the app that
//! checks its settings both read it (`docs/lua-plugins.md`, section 5).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::plugin_setting::SettingSpec;

type JsonMap = Map<String, Json>;

/// A plugin's name, which is its id everywhere: `[a-z][a-z0-9_]{0,31}`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PluginId(String);

impl PluginId {
    /// The id of the plugin made from the `init.lua` beside `config.toml`.
    pub const USER: &'static str = "user";

    pub fn new(name: &str) -> Result<PluginId, String> {
        if name == "core" {
            return Err("`core` is reserved for built-in actions".to_string());
        }
        let mut characters = name.chars();
        let starts_right = characters.next().is_some_and(|first| first.is_ascii_lowercase());
        let rest_is_right =
            characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if starts_right && rest_is_right && name.len() <= 32 {
            Ok(PluginId(name.to_string()))
        } else {
            Err(format!(
                "`{name}` is not a plugin name: a name starts with a lowercase letter and holds \
                 at most 32 lowercase letters, digits and underscores"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether the plugin named `name` can be kept in a directory called `directory`. Muster sends a
/// plugin to a daemon under its directory's name, and a daemon takes it only when that name is a
/// plugin name and the one its `plugin.toml` gives, so `muster plugin check`, a package's check
/// and a daemon all ask this.
pub fn check_directory_name(directory: &str, name: &PluginId) -> Result<(), String> {
    if directory == name.as_str() {
        return Ok(());
    }
    let what = match PluginId::new(directory) {
        Ok(_) => format!("the directory `{directory}` holds the plugin `{name}`"),
        Err(problem) => format!("the directory {problem}"),
    };
    Err(format!(
        "{what}. Muster sends a plugin to a daemon under its directory's name, so call the \
         directory `{name}`, as its plugin.toml does"
    ))
}

impl fmt::Display for PluginId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion {
    major: u32,
    minor: u32,
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.major, self.minor)
    }
}

impl FromStr for ApiVersion {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        fn component(text: &str) -> Option<u32> {
            if text.bytes().all(|byte| byte.is_ascii_digit()) { text.parse().ok() } else { None }
        }

        let error = "`api` must be a version such as \"0.2\"";
        let (major, minor) = text.split_once('.').ok_or(error)?;
        Ok(Self { major: component(major).ok_or(error)?, minor: component(minor).ok_or(error)? })
    }
}

pub const PLUGIN_API: ApiVersion = ApiVersion { major: 0, minor: 5 };
pub const PLUGIN_API_MINIMUM: ApiVersion = ApiVersion { major: 0, minor: 3 };

/// `plugin.toml`: what a plugin is, read without running any code.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub name: PluginId,
    pub version: String,
    /// The lowest plugin API version the plugin runs on.
    pub api: ApiVersion,
    pub summary: String,
    /// What the person loses while the plugin is broken, as a sentence without its full stop.
    pub impact: Option<String>,
    /// The keys it reads from `[plugins.<name>]`.
    pub settings: BTreeMap<String, SettingSpec>,
}

const MANIFEST_KEYS: &[&str] = &["name", "version", "api", "summary", "impact", "settings"];

impl Manifest {
    /// The name the `plugin.toml` in `directory` gives, when that much of it can be read: a
    /// plugin that fails to load is still installed under it.
    pub fn name_in(directory: &Path) -> Option<PluginId> {
        let text = std::fs::read_to_string(directory.join("plugin.toml")).ok()?;
        let table: toml::Table = text.parse().ok()?;
        PluginId::new(table.get("name")?.as_str()?).ok()
    }

    pub fn parse(text: &str) -> Result<Manifest, String> {
        let refuse = |message: String| format!("plugin.toml: {message}");
        let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
            refuse(format!("it is not TOML: {}", error.message()))
        })?;
        if let Some(unknown) = table.keys().find(|key| !MANIFEST_KEYS.contains(&key.as_str())) {
            return Err(refuse(format!(
                "`{unknown}` is not a key a plugin.toml has. The keys are {}",
                MANIFEST_KEYS.join(", ")
            )));
        }
        let text_of = |key: &str| match table.get(key) {
            Some(toml::Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(refuse(format!("`{key}` must be a string"))),
            None => Ok(None),
        };
        let name = text_of("name")?.ok_or_else(|| refuse("it has no `name`".to_string()))?;
        let name = PluginId::new(&name).map_err(refuse)?;
        if name.as_str() == PluginId::USER {
            return Err(refuse(
                "`user` is the name of the plugin made from init.lua, and no other plugin may take it"
                    .to_string(),
            ));
        }
        let api = match table.get("api") {
            Some(toml::Value::String(api)) => {
                api.parse().map_err(|error: &str| refuse(error.into()))?
            }
            Some(_) => {
                return Err(refuse(format!(
                    "`api` must be a string: write `api = \"{PLUGIN_API}\"`, with the quotes"
                )));
            }
            None => {
                return Err(refuse(format!(
                    "it has no `api`, the lowest plugin API version the plugin runs on. This \
                     Muster's is {PLUGIN_API}"
                )));
            }
        };
        let mut settings = BTreeMap::new();
        match table.get("settings") {
            Some(toml::Value::Table(declared)) => {
                for (key, spec) in declared {
                    if key == "enabled" {
                        return Err(refuse(
                            "`enabled` is a setting every plugin has, and a plugin does not declare it"
                                .to_string(),
                        ));
                    }
                    let spec = SettingSpec::parse(key, spec).map_err(&refuse)?;
                    settings.insert(key.clone(), spec);
                }
            }
            Some(_) => return Err(refuse("`settings` must be a table".to_string())),
            None => {}
        }
        Ok(Manifest {
            name,
            version: text_of("version")?.unwrap_or_default(),
            api,
            summary: text_of("summary")?.unwrap_or_default(),
            impact: text_of("impact")?,
            settings,
        })
    }

    /// The manifest of the plugin made from `init.lua`, which has no `plugin.toml`.
    pub fn user() -> Manifest {
        Manifest {
            name: PluginId::new(PluginId::USER).expect("`user` is a plugin name"),
            version: String::new(),
            api: PLUGIN_API,
            summary: String::new(),
            impact: None,
            settings: BTreeMap::new(),
        }
    }

    fn is_user(&self) -> bool {
        self.name.as_str() == PluginId::USER
    }

    /// The plugin's settings from what was given and what it declared: each default, then each
    /// given value, checked against its declared type. An optional setting given as `"none"`
    /// has no value.
    pub fn settle(&self, given: &JsonMap) -> Result<JsonMap, String> {
        let mut settled: JsonMap = self
            .settings
            .iter()
            .filter_map(|(key, spec)| Some((key.clone(), spec.default.clone()?)))
            .collect();
        for (key, value) in given {
            self.check_setting(key, value)?;
            let turned_off = key != "enabled"
                && !self.is_user()
                && value == "none"
                && self.settings.get(key).is_some_and(|spec| spec.optional);
            if turned_off {
                settled.remove(key);
            } else {
                settled.insert(key.clone(), value.clone());
            }
        }
        if let Some((missing, _)) =
            self.settings.iter().find(|(key, spec)| !spec.optional && !settled.contains_key(*key))
        {
            return Err(format!(
                "`{missing}` has no value: the `{}` plugin declares it without a default, and it \
                 is not optional",
                self.name
            ));
        }
        Ok(settled)
    }

    /// Whether the plugin takes `value` for `key`: `enabled` as true or false, any key for the
    /// `user` plugin, and otherwise a key it declares, with a value of its type or `"none"` for
    /// an optional one.
    pub fn check_setting(&self, key: &str, value: &Json) -> Result<(), String> {
        if key == "enabled" {
            return if value.is_boolean() {
                Ok(())
            } else {
                Err("`enabled` must be true or false".to_string())
            };
        }
        if self.is_user() {
            return Ok(());
        }
        let Some(spec) = self.settings.get(key) else {
            return Err(format!("`{key}` is not a setting the `{}` plugin declares", self.name));
        };
        if spec.optional && value == "none" {
            return Ok(());
        }
        spec.check(key, value)
    }

    /// Like [`check_setting`](Self::check_setting), for a non-root placement (pane, directory, or
    /// harness): also refuses settings declared with `scope = "root"`.
    pub fn check_pane_setting(&self, key: &str, value: &Json) -> Result<(), String> {
        if self.settings.get(key).is_some_and(SettingSpec::is_root_only) {
            return Err(format!(
                "`{key}` of `{}` is root-only and cannot be set per pane, directory, or harness; \
                 set `[plugins.{}] {key}` instead",
                self.name, self.name
            ));
        }
        self.check_setting(key, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_setting::SettingScope;
    use serde_json::json;
    const COMPACTION: &str = r#"
        name = "compaction"
        version = "1.0.0"
        api = "0.2"
        summary = "Compacts an agent's context past a threshold."
        impact = "Threshold compaction is off"

        [settings]
        compact_at = { type = "percent", optional = true }
        settle = { type = "duration", default = "10s" }
        mode = { type = "enum", values = ["gentle", "eager"], default = "gentle" }
    "#;

    fn refusal(manifest: &str) -> String {
        Manifest::parse(manifest).unwrap_err()
    }

    #[test]
    fn a_manifest_reads_as_what_it_declares() {
        let manifest = Manifest::parse(COMPACTION).unwrap();
        assert_eq!(manifest.name.as_str(), "compaction");
        assert_eq!(manifest.api, "0.2".parse::<ApiVersion>().unwrap());
        assert_eq!(manifest.impact.as_deref(), Some("Threshold compaction is off"));
        assert_eq!(manifest.settings["settle"].default, Some(json!("10s")));
        assert!(manifest.settings["compact_at"].optional);
    }

    #[test]
    fn core_is_reserved_for_built_in_actions() {
        let manifest_with_name =
            |name: &str| COMPACTION.replace("name = \"compaction\"", &format!("name = \"{name}\""));
        assert!(refusal(&manifest_with_name("core")).contains("reserved for built-in actions"));
        let accepted = Manifest::parse(&manifest_with_name("core_tools")).unwrap();
        assert_eq!(accepted.name.as_str(), "core_tools");
    }

    #[test]
    fn each_wrong_manifest_is_refused_in_words_that_name_the_fault() {
        assert!(refusal("name = ").contains("not TOML"));
        assert!(refusal("api = \"0.2\"").contains("no `name`"));
        assert!(refusal("name = \"Bad-Name\"\napi = \"0.2\"").contains("not a plugin name"));
        assert!(refusal("name = \"user\"\napi = \"0.2\"").contains("no other plugin may take it"));
        assert!(refusal("name = \"x\"").contains("no `api`"));
        assert!(refusal("name = \"x\"\napi = \"1\"").contains("a version such as \"0.2\""));
        for number in ["1", "0.2"] {
            assert!(
                refusal(&format!("name = \"x\"\napi = {number}"))
                    .contains(&format!("write `api = \"{PLUGIN_API}\"`, with the quotes"))
            );
        }
        assert!(
            refusal("name = \"x\"\napi = \"0.2\"\nauthor = \"me\"")
                .contains("`author` is not a key")
        );
        assert!(
            refusal("name = \"x\"\napi = \"0.2\"\n[settings]\na = { type = \"colour\" }")
                .contains("type `colour`")
        );
        assert!(
            refusal("name = \"x\"\napi = \"0.2\"\n[settings]\na = { type = \"int\", min = 1 }")
                .contains("has `min`")
        );
        assert!(
            refusal(
                "name = \"x\"\napi = \"0.2\"\n[settings]\na = { type = \"int\", default = \"one\" }"
            )
            .contains("its default")
        );
        assert!(
            refusal("name = \"x\"\napi = \"0.2\"\n[settings]\na = { type = \"enum\" }")
                .contains("lists its `values`")
        );
        assert!(
            refusal("name = \"x\"\napi = \"0.2\"\n[settings]\nenabled = { type = \"bool\" }")
                .contains("every plugin has")
        );
    }

    #[test]
    fn settings_take_defaults_then_what_was_given() {
        let manifest = Manifest::parse(COMPACTION).unwrap();
        let given = json!({ "compact_at": 85, "mode": "eager", "enabled": false });
        assert_eq!(
            Json::Object(manifest.settle(given.as_object().unwrap()).unwrap()),
            json!({ "compact_at": 85, "settle": "10s", "mode": "eager", "enabled": false })
        );
    }

    #[test]
    fn a_setting_of_the_wrong_type_or_an_undeclared_one_is_refused() {
        let manifest = Manifest::parse(COMPACTION).unwrap();
        let settle = |given: Json| manifest.settle(given.as_object().unwrap()).unwrap_err();
        assert!(settle(json!({ "compact_at": 140 })).contains("from 0 to 100"));
        assert!(settle(json!({ "settle": 10 })).contains("a duration"));
        assert!(settle(json!({ "mode": "wild" })).contains("one of gentle, eager"));
        assert!(settle(json!({ "nudge_at": 70 })).contains("not a setting"));
        assert!(settle(json!({ "enabled": "yes" })).contains("true or false"));
    }

    #[test]
    fn an_optional_setting_given_as_none_has_no_value() {
        let manifest = Manifest::parse(COMPACTION).unwrap();
        let given = json!({ "compact_at": "none" });
        assert!(!manifest.settle(given.as_object().unwrap()).unwrap().contains_key("compact_at"));
    }

    #[test]
    fn the_user_plugin_takes_any_setting() {
        let given = json!({ "whatever": [1, 2] });
        assert_eq!(
            Json::Object(Manifest::user().settle(given.as_object().unwrap()).unwrap()),
            given
        );
    }

    #[test]
    fn root_scoped_settings_parse_and_refuse_pane_placement() {
        let manifest = Manifest::parse(
            r#"
            name = "stalls"
            api = "0.2"

            [settings]
            after = { type = "duration", default = "2m", scope = "root" }
            long_block_after = { type = "duration", default = "2h" }
            "#,
        )
        .unwrap();
        assert_eq!(manifest.settings["after"].scope, SettingScope::Root);
        assert_eq!(manifest.settings["long_block_after"].scope, SettingScope::Pane);
        assert!(manifest.check_setting("after", &json!("5m")).is_ok());
        assert!(manifest.check_pane_setting("long_block_after", &json!("1h")).is_ok());
        let refused = manifest.check_pane_setting("after", &json!("5m")).unwrap_err();
        assert!(refused.contains("[plugins.stalls] after"), "{refused}");

        let bad = refusal(
            r#"
            name = "stalls"
            api = "0.2"
            [settings]
            after = { type = "duration", scope = "group" }
            "#,
        );
        assert!(bad.contains("`scope`"), "{bad}");
    }
}
