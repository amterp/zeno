//! What a plugin is before any of its code runs: its `plugin.toml`, its files, and where it
//! came from (`docs/lua-plugins.md`, section 5).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use crate::PLUGIN_API;
use crate::duration;
use crate::host::{Json, JsonMap, PluginId};

pub const FILE_BYTES: u64 = 1024 * 1024;
pub const PLUGIN_FILES: usize = 256;
pub const ALL_FILES_BYTES: u64 = 8 * 1024 * 1024;

/// Where a plugin came from. A later layer's plugin replaces an earlier one of the same name,
/// whole, and handlers run in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Shipped in the daemon's data directory.
    Builtin,
    /// From an installed package.
    Package,
    /// From `~/.muster/plugins/`.
    Local,
    /// The `init.lua` beside `config.toml`.
    User,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Builtin => "builtin",
            Layer::Package => "package",
            Layer::Local => "local",
            Layer::User => "user",
        }
    }
}

/// Why a plugin could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError(pub String);

impl fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// `plugin.toml`: what a plugin is, read without running any code.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub name: PluginId,
    pub version: String,
    /// The lowest plugin API version the plugin runs on.
    pub api: u32,
    pub summary: String,
    /// What the person loses while the plugin is broken, as a sentence without its full stop.
    pub impact: Option<String>,
    /// The keys it reads from `[plugins.<name>]`.
    pub settings: BTreeMap<String, SettingSpec>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SettingSpec {
    pub kind: SettingType,
    pub optional: bool,
    pub default: Option<Json>,
    /// The words an `enum` setting may be.
    pub values: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingType {
    String,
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

const MANIFEST_KEYS: &[&str] = &["name", "version", "api", "summary", "impact", "settings"];
const SETTING_KEYS: &[&str] = &["type", "optional", "default", "values"];
const SETTING_TYPES: &str = "string, int, number, bool, duration, percent or enum";

impl Manifest {
    /// The name the `plugin.toml` in `directory` gives, when that much of it can be read: a
    /// plugin that fails to load is still installed under it.
    pub fn name_in(directory: &Path) -> Option<PluginId> {
        let text = std::fs::read_to_string(directory.join("plugin.toml")).ok()?;
        let table: toml::Table = text.parse().ok()?;
        PluginId::new(table.get("name")?.as_str()?).ok()
    }

    pub fn parse(text: &str) -> Result<Manifest, LoadError> {
        let refuse = |message: String| LoadError(format!("plugin.toml: {message}"));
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
            Some(toml::Value::Integer(api)) => u32::try_from(*api)
                .ok()
                .filter(|api| *api >= 1)
                .ok_or_else(|| refuse("`api` must be 1 or more".to_string()))?,
            Some(_) => return Err(refuse("`api` must be a whole number".to_string())),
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
}

impl SettingSpec {
    fn parse(key: &str, spec: &toml::Value) -> Result<SettingSpec, String> {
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
        let unchecked = SettingSpec { kind, optional, default: None, values };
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

    /// Whether a value is one this setting takes.
    pub fn check(&self, key: &str, value: &Json) -> Result<(), String> {
        let right = match self.kind {
            SettingType::String => value.is_string(),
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

fn toml_to_json(value: &toml::Value) -> Json {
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

/// A plugin ready to load: its manifest and the text of every Lua file in it.
///
/// The files are held, not their paths, so that the runtime never reads a disk: a daemon loads
/// pushed code from its cache and a test loads from memory through the same value.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSource {
    pub manifest: Manifest,
    pub layer: Layer,
    /// Each `.lua` file by its path inside the plugin, with `/` between parts.
    pub files: BTreeMap<String, String>,
}

impl PluginSource {
    pub fn id(&self) -> &PluginId {
        &self.manifest.name
    }

    /// A plugin from text already in hand.
    pub fn in_memory(
        manifest: &str,
        files: &[(&str, &str)],
        layer: Layer,
    ) -> Result<PluginSource, LoadError> {
        let source = PluginSource {
            manifest: Manifest::parse(manifest)?,
            layer,
            files: files
                .iter()
                .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
                .collect(),
        };
        source.checked()
    }

    /// The `user` plugin, from the text of an `init.lua` and whatever it requires.
    pub fn user(files: &[(&str, &str)]) -> Result<PluginSource, LoadError> {
        let source = PluginSource {
            manifest: Manifest::user(),
            layer: Layer::User,
            files: files
                .iter()
                .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
                .collect(),
        };
        source.checked()
    }

    /// Reads a plugin from a directory holding `plugin.toml` and `init.lua`.
    pub fn from_dir(directory: &Path, layer: Layer) -> Result<PluginSource, LoadError> {
        let manifest_path = directory.join("plugin.toml");
        let manifest = std::fs::read_to_string(&manifest_path).map_err(|error| {
            LoadError(format!("{} could not be read: {error}", manifest_path.display()))
        })?;
        let source = PluginSource {
            manifest: Manifest::parse(&manifest)?,
            layer,
            files: read_lua_files(directory)?,
        };
        source.checked()
    }

    /// Reads what a person pointed at: a plugin's directory, a directory holding only an
    /// `init.lua`, or an `init.lua` itself. The last two are the `user` plugin.
    pub fn from_path(path: &Path) -> Result<PluginSource, LoadError> {
        if path.is_dir() {
            if path.join("plugin.toml").exists() {
                return PluginSource::from_dir(path, Layer::Local);
            }
            let source = PluginSource {
                manifest: Manifest::user(),
                layer: Layer::User,
                files: read_lua_files(path)?,
            };
            return source.checked().map_err(|error| {
                LoadError(format!(
                    "{error}. {} has no plugin.toml, so it was read as the `user` plugin",
                    path.display()
                ))
            });
        }
        let text = std::fs::read_to_string(path)
            .map_err(|error| LoadError(format!("{} could not be read: {error}", path.display())))?;
        PluginSource::user(&[("init.lua", &text)])
    }

    fn checked(self) -> Result<PluginSource, LoadError> {
        if !self.files.contains_key("init.lua") {
            return Err(LoadError(format!("the `{}` plugin has no init.lua", self.manifest.name)));
        }
        if let Some((path, _)) = self.files.iter().find(|(_, text)| text.starts_with('\u{1b}')) {
            return Err(LoadError(format!(
                "{path} is compiled Lua, and a plugin is loaded from source only"
            )));
        }
        Ok(self)
    }

    /// The file a dotted module name stands for: `lib.thresholds` is `lib/thresholds.lua`.
    pub fn module(&self, name: &str) -> Result<(String, &str), String> {
        let well_formed = !name.is_empty()
            && name.split('.').all(|part| {
                !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
        if !well_formed {
            return Err(format!(
                "`{name}` is not a module name: a plugin requires its own files by dotted name, \
                 as in require(\"lib.thresholds\")"
            ));
        }
        let path = format!("{}.lua", name.replace('.', "/"));
        match self.files.get(&path) {
            Some(text) => Ok((path, text)),
            None => Err(format!("module `{name}` not found: the plugin has no {path}")),
        }
    }

    /// The plugin's test files, `tests/*.lua`, in name order.
    pub fn tests(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files
            .iter()
            .filter(|(path, _)| path.strip_prefix("tests/").is_some_and(|name| !name.contains('/')))
            .map(|(path, text)| (path.as_str(), text.as_str()))
    }
}

fn read_lua_files(directory: &Path) -> Result<BTreeMap<String, String>, LoadError> {
    let root = directory.canonicalize().map_err(|error| {
        LoadError(format!("{} could not be read: {error}", directory.display()))
    })?;
    let mut files = BTreeMap::new();
    let mut total = 0;
    collect(&root, &root, 0, &mut files, &mut total)?;
    Ok(files)
}

fn collect(
    root: &Path,
    directory: &Path,
    depth: usize,
    files: &mut BTreeMap<String, String>,
    total: &mut u64,
) -> Result<(), LoadError> {
    let unreadable = |path: &Path, error: std::io::Error| {
        LoadError(format!("{} could not be read: {error}", path.display()))
    };
    if depth > 8 {
        return Err(LoadError(format!("{} is nested too deep for a plugin", directory.display())));
    }
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .map_err(|error| unreadable(directory, error))?
        .collect::<Result<_, _>>()
        .map_err(|error| unreadable(directory, error))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        // Resolved before it is read, so that a link out of the plugin is refused, not followed.
        let resolved = path.canonicalize().map_err(|error| unreadable(&path, error))?;
        if !resolved.starts_with(root) {
            return Err(LoadError(format!(
                "{} is a link that leaves the plugin's directory, and a plugin holds its own files",
                path.display()
            )));
        }
        if resolved.is_dir() {
            collect(root, &path, depth + 1, files, total)?;
            continue;
        }
        if path.extension().is_none_or(|extension| extension != "lua") {
            continue;
        }
        let size = std::fs::metadata(&resolved).map_err(|error| unreadable(&path, error))?.len();
        *total += size;
        if size > FILE_BYTES || *total > ALL_FILES_BYTES || files.len() >= PLUGIN_FILES {
            return Err(LoadError(format!(
                "{} takes the plugin past its limits: {PLUGIN_FILES} files, {} KiB a file, {} MiB in all",
                path.display(),
                FILE_BYTES / 1024,
                ALL_FILES_BYTES / 1024 / 1024
            )));
        }
        let bytes = std::fs::read(&resolved).map_err(|error| unreadable(&path, error))?;
        let text = String::from_utf8(bytes).map_err(|_| {
            LoadError(format!(
                "{} is not UTF-8 text, and a plugin is loaded from source only",
                path.display()
            ))
        })?;
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        files.insert(relative, text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const COMPACTION: &str = r#"
        name = "compaction"
        version = "1.0.0"
        api = 1
        summary = "Compacts an agent's context past a threshold."
        impact = "Threshold compaction is off"

        [settings]
        compact_at = { type = "percent", optional = true }
        settle = { type = "duration", default = "10s" }
        mode = { type = "enum", values = ["gentle", "eager"], default = "gentle" }
    "#;

    fn refusal(manifest: &str) -> String {
        Manifest::parse(manifest).unwrap_err().0
    }

    #[test]
    fn a_manifest_reads_as_what_it_declares() {
        let manifest = Manifest::parse(COMPACTION).unwrap();
        assert_eq!(manifest.name.as_str(), "compaction");
        assert_eq!(manifest.api, 1);
        assert_eq!(manifest.impact.as_deref(), Some("Threshold compaction is off"));
        assert_eq!(manifest.settings["settle"].default, Some(json!("10s")));
        assert!(manifest.settings["compact_at"].optional);
    }

    #[test]
    fn each_wrong_manifest_is_refused_in_words_that_name_the_fault() {
        assert!(refusal("name = ").contains("not TOML"));
        assert!(refusal("api = 1").contains("no `name`"));
        assert!(refusal("name = \"Bad-Name\"\napi = 1").contains("not a plugin name"));
        assert!(refusal("name = \"user\"\napi = 1").contains("no other plugin may take it"));
        assert!(refusal("name = \"x\"").contains("no `api`"));
        assert!(refusal("name = \"x\"\napi = \"1\"").contains("whole number"));
        assert!(refusal("name = \"x\"\napi = 0").contains("1 or more"));
        assert!(
            refusal("name = \"x\"\napi = 1\nauthor = \"me\"").contains("`author` is not a key")
        );
        assert!(
            refusal("name = \"x\"\napi = 1\n[settings]\na = { type = \"colour\" }")
                .contains("type `colour`")
        );
        assert!(
            refusal("name = \"x\"\napi = 1\n[settings]\na = { type = \"int\", min = 1 }")
                .contains("has `min`")
        );
        assert!(
            refusal("name = \"x\"\napi = 1\n[settings]\na = { type = \"int\", default = \"one\" }")
                .contains("its default")
        );
        assert!(
            refusal("name = \"x\"\napi = 1\n[settings]\na = { type = \"enum\" }")
                .contains("lists its `values`")
        );
        assert!(
            refusal("name = \"x\"\napi = 1\n[settings]\nenabled = { type = \"bool\" }")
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
    fn a_module_name_resolves_inside_the_plugin_and_nowhere_else() {
        let source =
            PluginSource::user(&[("init.lua", ""), ("lib/thresholds.lua", "return 1")]).unwrap();
        assert_eq!(source.module("lib.thresholds").unwrap().0, "lib/thresholds.lua");
        for outside in
            ["..secrets", "/etc/passwd", "lib/thresholds", "lib..x", "", "lib.missing", "../x"]
        {
            assert!(source.module(outside).is_err(), "{outside:?} resolved");
        }
    }

    #[test]
    fn a_plugin_without_init_lua_or_with_bytecode_is_refused() {
        assert!(PluginSource::user(&[("lib/a.lua", "")]).unwrap_err().0.contains("no init.lua"));
        assert!(
            PluginSource::user(&[("init.lua", "\u{1b}Lua\u{54}")])
                .unwrap_err()
                .0
                .contains("compiled Lua")
        );
    }

    #[test]
    fn a_directory_is_read_with_its_nested_files_and_a_link_out_is_refused() {
        let scratch =
            std::env::temp_dir().join(format!("muster-lua-loader-{}", std::process::id()));
        let plugin = scratch.join("toy");
        std::fs::create_dir_all(plugin.join("lib")).unwrap();
        std::fs::create_dir_all(plugin.join("tests")).unwrap();
        std::fs::write(plugin.join("plugin.toml"), "name = \"toy\"\napi = 1").unwrap();
        std::fs::write(plugin.join("init.lua"), "-- init").unwrap();
        std::fs::write(plugin.join("lib/util.lua"), "return {}").unwrap();
        std::fs::write(plugin.join("tests/basic.lua"), "-- test").unwrap();
        std::fs::write(plugin.join("README.md"), "not Lua").unwrap();

        let source = PluginSource::from_path(&plugin).unwrap();
        assert_eq!(source.layer, Layer::Local);
        assert_eq!(
            source.files.keys().collect::<Vec<_>>(),
            ["init.lua", "lib/util.lua", "tests/basic.lua"]
        );
        assert_eq!(source.tests().map(|(path, _)| path).collect::<Vec<_>>(), ["tests/basic.lua"]);

        std::fs::write(scratch.join("outside.lua"), "return 'secret'").unwrap();
        std::os::unix::fs::symlink(scratch.join("outside.lua"), plugin.join("lib/escape.lua"))
            .unwrap();
        let refused = PluginSource::from_path(&plugin).unwrap_err().0;
        assert!(refused.contains("leaves the plugin's directory"), "{refused}");

        std::fs::remove_dir_all(&scratch).unwrap();
    }
}
