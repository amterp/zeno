//! Every plugin's settings, resolved for each pane (`docs/lua-plugins.md`, section 13).
//!
//! An app pushes the `[plugins]` settings as `config.toml` places them ([`Pushed`]), and each key
//! resolves on its own for a pane: what the pane has for itself (`Pane.plugin_settings`), then
//! the longest `[[directory]]` holding its directory, then its harness, then the root. The `compaction` plugin's thresholds are not pushed that way yet:
//! they come from what this daemon already applies to each pane (`record.compaction`).
//!
//! A pane's table is laid over the root's, so a threshold off for one pane and set at the root is
//! said as `"none"`, which is how an optional setting is turned off (`Manifest::settle`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use muster_core::compaction::{Setting, Thresholds};
use muster_daemon_proto as proto;
use muster_lua::host::{JsonMap, PluginSettings, Settings};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

/// Plugin settings by plugin name.
type Tables = BTreeMap<String, JsonMap>;

/// The `[plugins]` settings an app pushed (`SetPlugins.settings_json`): `[plugins.<name>]` at
/// `plugins`, `plugins.<name>` in `[harness.<h>]` at `harness`, and in each `[[directory]]` at
/// `directory`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pushed {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    plugins: Tables,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    harness: BTreeMap<String, Tables>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    directory: Vec<Directory>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Directory {
    /// Absolute, or under `~`, as `[[directory]]`'s `path` is.
    path: String,
    #[serde(default)]
    plugins: Tables,
}

impl Pushed {
    /// The settings in `json`; none for an empty string.
    pub(crate) fn parse(json: &str) -> Result<Pushed, String> {
        if json.trim().is_empty() {
            return Ok(Pushed::default());
        }
        let value = serde_json::from_str(json)
            .map_err(|error| format!("the pushed plugin settings are not JSON: {error}"))?;
        Pushed::from_json(value)
    }

    pub(crate) fn from_json(value: Json) -> Result<Pushed, String> {
        if !value.is_object() {
            return Err(format!("the pushed plugin settings are {value}, not a JSON object"));
        }
        let pushed: Pushed = serde_json::from_value(value)
            .map_err(|error| format!("the pushed plugin settings are malformed: {error}"))?;
        if let Some(block) = pushed
            .directory
            .iter()
            .find(|block| !muster_core::compaction::is_directory_path(&block.path))
        {
            return Err(format!(
                "a pushed `[[directory]]` has the path {:?}, which is neither absolute nor under \
                 `~`",
                block.path
            ));
        }
        Ok(pushed)
    }

    pub(crate) fn to_json(&self) -> Json {
        serde_json::to_value(self).unwrap_or_default()
    }

    /// These settings on a machine whose home is `home`, with each directory as `physical`
    /// names it, as a pane's directory is reported.
    pub(crate) fn placed(&self, home: &Path, physical: impl Fn(PathBuf) -> PathBuf) -> Placed {
        let paths = self
            .directory
            .iter()
            .map(|block| physical(muster_core::compaction::expanded(&block.path, home)))
            .collect();
        Placed { pushed: self.clone(), paths }
    }
}

/// [`Pushed`] with its directories placed on this machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Placed {
    pushed: Pushed,
    /// One for each of `pushed.directory`, in order.
    paths: Vec<PathBuf>,
}

impl Placed {
    /// Whether a pane's harness or directory can change what its settings are.
    pub(crate) fn is_scoped(&self) -> bool {
        !self.pushed.harness.is_empty() || !self.pushed.directory.is_empty()
    }

    /// Every plugin's settings: the root's, and for each pane in `panes` the keys its own
    /// settings, its harness and its directories set.
    pub(crate) fn resolve<'a>(&self, panes: impl IntoIterator<Item = PaneAt<'a>>) -> Settings {
        let mut settings = Settings::default();
        for (name, root) in &self.pushed.plugins {
            settings.plugins.entry(name.clone()).or_default().root.clone_from(root);
        }
        for pane in panes {
            for (name, table) in self.for_pane(pane.harness, pane.cwd, &own_tables(pane.own)) {
                settings.plugins.entry(name).or_default().panes.insert(pane.id.to_string(), table);
            }
        }
        settings
    }

    /// The keys that resolve differently for a pane running `harness` in `cwd` with `own`
    /// settings of its own, by plugin.
    fn for_pane(&self, harness: Option<&str>, cwd: &Path, own: &Tables) -> Tables {
        let mut tables = Tables::new();
        let mut lay = |from: &Tables| {
            for (name, table) in from {
                let into = tables.entry(name.clone()).or_default();
                into.extend(table.iter().map(|(key, value)| (key.clone(), value.clone())));
            }
        };
        if let Some(from) = harness.and_then(|harness| self.pushed.harness.get(harness)) {
            lay(from);
        }
        let mut holding: Vec<(&PathBuf, &Directory)> = self
            .paths
            .iter()
            .zip(&self.pushed.directory)
            .filter(|(path, _)| cwd.starts_with(path))
            .collect();
        // The longest last, so that its keys are the ones left standing.
        holding.sort_by_key(|(path, _)| path.components().count());
        for (_, block) in holding {
            lay(&block.plugins);
        }
        lay(own);
        tables
    }
}

/// What [`Placed::resolve`] needs of one pane.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaneAt<'a> {
    pub(crate) id: &'a str,
    pub(crate) harness: Option<&'a str>,
    pub(crate) cwd: &'a Path,
    /// `Pane.plugin_settings`: each plugin's own keys as JSON text.
    pub(crate) own: &'a HashMap<String, String>,
}

impl<'a> PaneAt<'a> {
    pub(crate) fn of(record: &'a proto::Pane) -> PaneAt<'a> {
        PaneAt {
            id: &record.pane,
            harness: record.agent.as_deref(),
            cwd: Path::new(&record.cwd),
            own: &record.plugin_settings,
        }
    }
}

/// A pane's own settings as tables. The daemon checked each before keeping it, so one that does
/// not read is not there.
fn own_tables(own: &HashMap<String, String>) -> Tables {
    own.iter()
        .filter_map(|(name, json)| Some((name.clone(), serde_json::from_str(json).ok()?)))
        .collect()
}

/// `settings` with the `compaction` plugin's thresholds from `compaction` laid over it: the
/// thresholds come from the daemon's own rules, and every other key, `enabled` among them, from
/// the push.
pub(crate) fn with_compaction(mut settings: Settings, compaction: Settings) -> Settings {
    for (name, from) in compaction.plugins {
        let into = settings.plugins.entry(name).or_default();
        into.root.extend(from.root);
        for (pane, table) in from.panes {
            into.panes.entry(pane).or_default().extend(table);
        }
    }
    settings
}

/// The id the shipped compaction plugin is known by.
pub(crate) const COMPACTION: &str = "compaction";

/// The settings `root` and the thresholds applied to each pane in `panes` give the plugin.
pub(crate) fn compaction<'a>(
    root: Thresholds,
    panes: impl IntoIterator<Item = &'a proto::Pane>,
) -> Settings {
    let table = |compact_at: Option<u32>, nudge_at: Option<u32>| {
        JsonMap::from_iter([
            ("compact_at".to_string(), percent(compact_at)),
            ("nudge_at".to_string(), percent(nudge_at)),
        ])
    };
    let setting = |setting: Setting| match setting {
        Setting::At(percent) => Some(u32::from(percent)),
        Setting::Off => None,
    };
    let root_table = table(root.compact_at.and_then(setting), root.nudge_at.and_then(setting));
    let panes = panes
        .into_iter()
        .filter_map(|record| {
            let applied = record.compaction.as_ref()?;
            let threshold = |threshold: &Option<proto::AppliedThreshold>| {
                threshold.as_ref().and_then(|threshold| threshold.percent)
            };
            Some((
                record.pane.clone(),
                table(threshold(&applied.compact_at), threshold(&applied.nudge_at)),
            ))
        })
        .collect();
    let mut settings = Settings::default();
    settings.plugins.insert(COMPACTION.to_string(), PluginSettings { root: root_table, panes });
    if cfg!(debug_assertions) {
        let mut helpers = PluginSettings::default();
        for (name, variable) in [
            ("settle", "MUSTER_DAEMON_HELPER_SETTLE_MS"),
            ("wait_after", "MUSTER_DAEMON_HELPER_WAIT_MS"),
        ] {
            if let Some(ms) =
                std::env::var(variable).ok().and_then(|value| value.trim().parse::<u64>().ok())
            {
                helpers.root.insert(name.to_string(), Json::from(format!("{ms}ms")));
                if name == "settle" {
                    let escalate_ms = ms.saturating_mul(180);
                    helpers.root.insert(
                        "escalate_after".to_string(),
                        Json::from(format!("{escalate_ms}ms")),
                    );
                }
            }
        }
        settings.plugins.insert("helpers".to_string(), helpers);
    }
    settings
}

fn percent(percent: Option<u32>) -> Json {
    percent.map_or_else(|| Json::from("none"), Json::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, compact_at: Option<u32>, nudge_at: Option<u32>) -> proto::Pane {
        let threshold = |percent| Some(proto::AppliedThreshold { percent, ..Default::default() });
        proto::Pane {
            pane: id.to_string(),
            compaction: Some(proto::AppliedCompaction {
                compact_at: threshold(compact_at),
                nudge_at: threshold(nudge_at),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn each_pane_gets_the_thresholds_applied_to_it_and_none_for_off() {
        let root = Thresholds { compact_at: Some(Setting::At(85)), nudge_at: None };
        let records = [pane("p1", Some(50), None), pane("p2", None, Some(60))];
        let settings = compaction(root, &records);
        let compaction = &settings.plugins[COMPACTION];
        assert_eq!(compaction.root["compact_at"], Json::from(85));
        assert_eq!(compaction.root["nudge_at"], Json::from("none"));
        assert_eq!(compaction.panes["p1"]["compact_at"], Json::from(50));
        assert_eq!(compaction.panes["p1"]["nudge_at"], Json::from("none"));
        assert_eq!(compaction.panes["p2"]["compact_at"], Json::from("none"), "off beats the root");
        assert_eq!(compaction.panes["p2"]["nudge_at"], Json::from(60));
    }

    fn pushed(json: &str) -> Placed {
        Pushed::parse(json).unwrap().placed(Path::new("/Users/somebody"), |path| path)
    }

    #[test]
    fn each_key_resolves_on_its_own_most_specific_first() {
        let placed = pushed(
            r#"{
                "plugins": { "tidy": { "after": "10m", "loud": true } },
                "harness": { "claude": { "tidy": { "after": "20m", "loud": false } } },
                "directory": [
                    { "path": "~/src", "plugins": { "tidy": { "after": "30m" } } },
                    { "path": "~/src/muster", "plugins": { "tidy": { "enabled": false } } }
                ]
            }"#,
        );
        let deep = Path::new("/Users/somebody/src/muster/crates");
        let none = HashMap::new();
        let mine = HashMap::from([("tidy".to_string(), r#"{ "after": "1m" }"#.to_string())]);
        let at = |id, harness, cwd, own| PaneAt { id, harness: Some(harness), cwd, own };
        let settings = placed.resolve([
            at("p1", "claude", deep, &none),
            at("p2", "codex", Path::new("/Users/somebody/src/other"), &none),
            at("p3", "codex", Path::new("/tmp"), &none),
            at("p4", "claude", deep, &mine),
        ]);
        let tidy = &settings.plugins["tidy"];
        assert_eq!(tidy.root["after"], Json::from("10m"));
        let p1 = &tidy.panes["p1"];
        assert_eq!(p1["after"], Json::from("30m"), "a directory beats the harness");
        assert_eq!(p1["loud"], Json::from(false), "the harness answers what no directory says");
        assert_eq!(p1["enabled"], Json::from(false), "the longest directory adds its own");
        assert_eq!(tidy.panes["p2"].get("enabled"), None, "only under ~/src/muster");
        assert!(!tidy.panes.contains_key("p3"), "nothing differs from the root");
        assert_eq!(tidy.panes["p4"]["after"], Json::from("1m"), "the pane's own beats them all");
        assert_eq!(tidy.panes["p4"]["loud"], Json::from(false), "and passes on what it omits");
    }

    #[test]
    fn pushed_settings_are_refused_when_malformed() {
        assert!(Pushed::parse("[]").is_err());
        assert!(Pushed::parse(r#"{ "plugin": {} }"#).is_err(), "an unknown table");
        assert!(Pushed::parse(r#"{ "directory": [{ "path": "src" }] }"#).is_err(), "relative");
        assert_eq!(Pushed::parse("").unwrap(), Pushed::default());
    }

    #[test]
    fn the_daemons_thresholds_join_the_pushed_compaction_settings() {
        let placed = pushed(
            r#"{ "directory": [{ "path": "/w", "plugins": { "compaction": { "enabled": false } } }] }"#,
        );
        let mut record = pane("p1", Some(50), None);
        record.cwd = "/w".to_string();
        let resolved = placed.resolve([PaneAt::of(&record)]);
        let settings = with_compaction(resolved, compaction(Thresholds::default(), [&record]));
        let p1 = &settings.plugins[COMPACTION].panes["p1"];
        assert_eq!(p1["enabled"], Json::from(false));
        assert_eq!(p1["compact_at"], Json::from(50));
    }

    #[test]
    fn a_pane_with_no_thresholds_applied_reads_the_root() {
        let shell = proto::Pane { pane: "p3".to_string(), ..Default::default() };
        let settings = compaction(Thresholds::default(), [&shell]);
        assert!(settings.plugins[COMPACTION].panes.is_empty());
    }
}
