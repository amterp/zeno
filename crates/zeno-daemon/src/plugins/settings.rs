//! Every plugin's settings, resolved for each pane (`docs/lua-plugins.md`, section 13).
//!
//! An app pushes the `[plugins]` settings as `config.toml` places them ([`Pushed`]), and each key
//! resolves on its own for a pane: what the pane has for itself (`Pane.plugin_settings`), then
//! the longest `[[directory]]` holding its directory, then its harness, then the root.
//!
//! A pane's table is laid over the root's, so a threshold off for one pane and set at the root is
//! said as `"none"`, which is how an optional setting is turned off (`Manifest::settle`).

use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use zeno_core::compaction::Source;
use zeno_core::config::PaneLimits;
use zeno_daemon_proto as proto;
use zeno_detect::{Agent, Manifests};
use zeno_lua::Limits;
use zeno_lua::host::{DEFAULT_MAX_SPAWNS, JsonMap, PanePlacement, Settings};

/// How many panes whose type runs code a daemon makes, unless `[plugins] max_typed_panes` says.
pub(crate) const DEFAULT_MAX_TYPED_PANES: usize = 100;

fn held_to(given: u64, allowed: &RangeInclusive<u64>) -> u64 {
    given.clamp(*allowed.start(), *allowed.end())
}

/// Plugin settings by plugin name.
type Tables = BTreeMap<String, JsonMap>;

/// The `[plugins]` settings an app pushed (`SetPlugins.settings_json`): `[plugins.<name>]` at
/// `plugins`, `plugins.<name>` in `[harness.<h>]` at `harness`, and in each `[[directory]]` at
/// `directory`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pushed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_spawns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    threads: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pane_lists_mib: Option<usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    plugins: Tables,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    harness: BTreeMap<String, Tables>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    directory: Vec<Directory>,
    /// `[lua]`: the budgets every plugin runs under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lua: Option<Lua>,
    /// The limits of panes whose type runs code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pane_limits: Option<PaneLimits>,
    /// `[plugin_ui]`: what plugins and clients may publish as overlays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin_ui: Option<zeno_core::overlay::Limits>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lua {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handler_instructions: Option<u64>,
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
            .find(|block| !zeno_core::compaction::is_directory_path(&block.path))
        {
            return Err(format!(
                "a pushed `[[directory]]` has the path {:?}, which is neither absolute nor under \
                 `~`",
                block.path
            ));
        }
        Ok(pushed)
    }

    /// Drops every setting of `plugin` but whether it is on.
    pub(crate) fn keep_only_enabled(&mut self, plugin: &str) {
        let everywhere = std::iter::once(&mut self.plugins)
            .chain(self.harness.values_mut())
            .chain(self.directory.iter_mut().map(|directory| &mut directory.plugins));
        for tables in everywhere {
            if let Some(table) = tables.get_mut(plugin) {
                table.retain(|key, _| key == "enabled");
            }
        }
    }

    /// How many plugins run at once, unless that is left to the daemon.
    pub(crate) fn threads(&self) -> Option<usize> {
        let allowed = zeno_core::config::PLUGIN_THREADS;
        self.threads.map(|threads| threads.clamp(*allowed.start(), *allowed.end()))
    }

    /// The budgets every plugin runs under: the defaults, with what `[lua]` set in their place.
    /// Each is held to the range the config file's reader allows, since another client could
    /// send anything.
    pub(crate) fn limits(&self) -> Limits {
        let mut limits = Limits {
            max_spawns: self.max_spawns.unwrap_or(DEFAULT_MAX_SPAWNS),
            loaded_card_bytes: self.overlay_limits().max_card_bytes,
            ..Limits::default()
        };
        if let Some(mib) = self.pane_lists_mib {
            let allowed = zeno_core::config::PANE_LISTS_MIB;
            limits.pane_lists_bytes = mib.clamp(*allowed.start(), *allowed.end()) * 1024 * 1024;
        }
        let lua = self.lua.unwrap_or_default();
        if let Some(mib) = lua.memory_mib {
            let bytes = mib.clamp(1, 1024).saturating_mul(1024 * 1024);
            limits.memory_bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
        }
        if let Some(instructions) = lua.handler_instructions {
            limits.handler_instructions = instructions.clamp(1_000_000, 1_000_000_000);
        }
        let panes = self.pane_limits.unwrap_or_default();
        let bytes = |given: u64, allowed: RangeInclusive<u64>, unit: u64| {
            usize::try_from(held_to(given, &allowed) * unit).unwrap_or(usize::MAX)
        };
        if let Some(mib) = panes.memory_mib {
            limits.pane_memory_bytes = bytes(mib, PaneLimits::MEMORY_MIB, 1024 * 1024);
        }
        if let Some(kib) = panes.fields_kib {
            limits.pane_fields_bytes = bytes(kib, PaneLimits::FIELDS_KIB, 1024);
        }
        limits
    }

    /// How many panes whose type runs code this daemon makes.
    pub(crate) fn max_typed_panes(&self) -> usize {
        let given = self.pane_limits.and_then(|limits| limits.max_panes);
        let held = given.map(|most| held_to(most, &PaneLimits::MAX_PANES));
        held.and_then(|most| usize::try_from(most).ok()).unwrap_or(DEFAULT_MAX_TYPED_PANES)
    }

    /// The overlay limits: the defaults, or what `[plugin_ui]` set, each held to the range the
    /// config file's reader allows.
    pub(crate) fn overlay_limits(&self) -> zeno_core::overlay::Limits {
        let Some(set) = self.plugin_ui.clone() else {
            return zeno_core::overlay::Limits::default();
        };
        zeno_core::overlay::Limits {
            allow_spotlight: set.allow_spotlight,
            stack_gap_pt: if set.stack_gap_pt.is_finite() {
                set.stack_gap_pt.clamp(0.0, 64.0)
            } else {
                zeno_core::overlay::DEFAULT_GAP_PT
            },
            max_stack_height_pct: set.max_stack_height_pct.clamp(1, 100),
            max_window_coverage_pct: set.max_window_coverage_pct.clamp(1, 100),
            max_overlays_per_publisher: set.max_overlays_per_publisher.clamp(1, 64),
            max_card_bytes: set
                .max_card_bytes
                .clamp(256, zeno_core::overlay::Limits::MOST_CARD_BYTES as usize),
            max_updates_per_second: set.max_updates_per_second.clamp(1, 1000),
            link_preview_delay_ms: set.link_preview_delay_ms,
        }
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
            .map(|block| physical(zeno_core::compaction::expanded(&block.path, home)))
            .collect();
        Placed { pushed: self.clone(), paths }
    }
}

/// `path` as this machine names it, with its symbolic links followed. A directory that does not
/// exist yet has the part of its path that does followed, so a rule for `/tmp/scratch` written
/// before anybody makes `scratch` still holds the pane later started in `/private/tmp/scratch`.
pub(crate) fn physical(path: PathBuf) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path.as_path();
    let found = loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            break Some(real);
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            break None;
        };
        missing.push(name.to_owned());
        existing = parent;
    };
    match found {
        Some(real) => missing.iter().rev().fold(real, |path, name| path.join(name)),
        None => path,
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
    /// settings, its harness (including any harnesses it extends and their aliases) and its
    /// directories set.
    pub(crate) fn resolve<'a>(
        &self,
        panes: impl IntoIterator<Item = PaneAt<'a>>,
        manifests: Option<&Manifests>,
    ) -> Settings {
        let mut settings = Settings::default();
        for (name, root) in &self.pushed.plugins {
            settings.plugins.entry(name.clone()).or_default().root.clone_from(root);
        }
        let mut placements = self.is_scoped().then(BTreeMap::new);
        for pane in panes {
            if let Some(placements) = &mut placements {
                placements.insert(
                    pane.id.to_string(),
                    PanePlacement {
                        pane: pane.id.to_string(),
                        harness: pane.harness.map(str::to_string),
                        directory: pane.cwd.to_string_lossy().into_owned(),
                    },
                );
            }
            for (name, table) in
                self.for_pane(pane.harness, manifests, pane.cwd, &own_tables(pane.own))
            {
                settings.plugins.entry(name).or_default().panes.insert(pane.id.to_string(), table);
            }
        }
        settings.pane_placements = placements.map(Arc::new);
        settings
    }

    pub(crate) fn for_linked_pane(
        &self,
        placement: &PanePlacement,
        manifests: Option<&Manifests>,
    ) -> Tables {
        self.for_pane(
            placement.harness.as_deref(),
            manifests,
            Path::new(&placement.directory),
            &Tables::new(),
        )
    }

    /// What `key` of `plugin` comes to for `pane`, and where it was set: the pane's own setting,
    /// then the longest `[[directory]]` holding its directory that sets it, then its harness's
    /// block (checking the variant's own id and aliases, then each extended harness nearest first),
    /// then `[plugins.<name>]`. None when nothing sets it, which leaves the plugin's default.
    pub(crate) fn resolve_key(
        &self,
        plugin: &str,
        key: &str,
        pane: PaneAt<'_>,
        manifests: Option<&Manifests>,
    ) -> Option<(Json, Source)> {
        let in_table = |tables: &Tables| tables.get(plugin)?.get(key).cloned();
        if let Some(value) = in_table(&own_tables(pane.own)) {
            return Some((value, Source::Pane));
        }
        // The order `for_pane` lays them in, read from the end, so that the two agree when two
        // blocks name one directory by paths of the same depth, as a link and its target can.
        for (_, block) in self.holding(pane.cwd).into_iter().rev() {
            if let Some(value) = in_table(&block.plugins) {
                return Some((value, Source::Directory(block.path.clone())));
            }
        }
        if let Some(harness) = pane.harness {
            for name in harness_chain(harness, manifests) {
                if let Some((table_key, value)) = self
                    .pushed
                    .harness
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&name))
                    .and_then(|(k, tables)| in_table(tables).map(|v| (k, v)))
                {
                    return Some((value, Source::Harness(table_key.clone())));
                }
            }
        }
        Some((in_table(&self.pushed.plugins)?, Source::Root))
    }

    /// The keys that resolve differently for a pane running `harness` in `cwd` with `own`
    /// settings of its own, by plugin.
    fn for_pane(
        &self,
        harness: Option<&str>,
        manifests: Option<&Manifests>,
        cwd: &Path,
        own: &Tables,
    ) -> Tables {
        let mut tables = Tables::new();
        let mut lay = |from: &Tables| {
            for (name, table) in from {
                let into = tables.entry(name.clone()).or_default();
                into.extend(table.iter().map(|(key, value)| (key.clone(), value.clone())));
            }
        };
        if let Some(harness) = harness {
            for name in harness_chain(harness, manifests).into_iter().rev() {
                if let Some((_, from)) =
                    self.pushed.harness.iter().find(|(k, _)| k.eq_ignore_ascii_case(&name))
                {
                    lay(from);
                }
            }
        }
        for (_, block) in self.holding(cwd) {
            lay(&block.plugins);
        }
        lay(own);
        tables
    }

    /// The `[[directory]]` blocks holding `cwd`, the most specific last: by path length, and of
    /// two the same length, in the file's order.
    fn holding(&self, cwd: &Path) -> Vec<(&PathBuf, &Directory)> {
        let mut holding: Vec<(&PathBuf, &Directory)> = self
            .paths
            .iter()
            .zip(&self.pushed.directory)
            .filter(|(path, _)| cwd.starts_with(path))
            .collect();
        holding.sort_by_key(|(path, _)| path.components().count());
        holding
    }
}

/// The `[harness.<name>]` keys to check for `harness`, most specific first.
fn harness_chain(harness: &str, manifests: Option<&Manifests>) -> Vec<String> {
    match manifests {
        Some(manifests) => manifests.harness_chain(&Agent::new(harness)),
        None => vec![harness.to_string()],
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

/// The harness whose settings block covers the pane: its agent's, or that of the agent that
/// crashed in it, so that what a block says of crashes holds for the crashed pane.
pub(crate) fn settings_harness(record: &proto::Pane) -> Option<&str> {
    let crashed = || record.crash.as_ref().map(|crash| crash.harness.as_str());
    record.harness.as_deref().or_else(crashed).filter(|harness| !harness.is_empty())
}

impl<'a> PaneAt<'a> {
    pub(crate) fn of(record: &'a proto::Pane) -> PaneAt<'a> {
        PaneAt {
            id: &record.pane,
            harness: settings_harness(record),
            cwd: Path::new(&record.directory),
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

/// The id of the shipped compaction plugin, whose thresholds the daemon publishes on each
/// pane's record (`Pane.compaction`).
pub(crate) const COMPACTION: &str = "compaction";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crashed_pane_keeps_the_settings_of_the_harness_that_crashed() {
        let crash = proto::PaneCrash { harness: "claude".to_string(), ..Default::default() };
        let mut record = proto::Pane { crash: Some(crash), ..Default::default() };
        assert_eq!(settings_harness(&record), Some("claude"));
        record.harness = Some("codex".to_string());
        assert_eq!(settings_harness(&record), Some("codex"), "an agent in the pane wins");
        assert_eq!(settings_harness(&proto::Pane::default()), None);
    }

    #[test]
    fn a_directory_not_made_yet_is_named_through_the_part_of_its_path_that_exists() {
        let scratch = std::env::temp_dir();
        let real = std::fs::canonicalize(&scratch).expect("the temporary directory exists");
        let later = Path::new("zeno-not-made-yet").join("inside");
        assert_eq!(physical(scratch.join(&later)), real.join(&later));
        assert_eq!(physical(scratch), real);
    }

    #[test]
    fn a_directory_is_named_through_its_symbolic_links() {
        let scratch =
            std::env::temp_dir().join(format!("zeno-physical-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let real = scratch.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, scratch.join("link")).unwrap();
        let real = std::fs::canonicalize(&real).unwrap();
        assert_eq!(physical(scratch.join("link")), real);
        assert_eq!(physical(scratch.join("link").join("later")), real.join("later"));
        let _ = std::fs::remove_dir_all(&scratch);
    }

    fn pushed(json: &str) -> Placed {
        Pushed::parse(json).unwrap().placed(Path::new("/Users/somebody"), |path| path)
    }

    /// Two blocks naming one directory, as a link and its target do once both are made physical,
    /// give the plugin and `Pane.compaction` the same answer: the later block's.
    #[test]
    fn two_blocks_for_one_directory_resolve_alike_for_the_plugin_and_the_record() {
        let pushed = Pushed::parse(
            r#"{ "directory": [
                { "path": "/src/link", "plugins": { "tidy": { "after": "1m" } } },
                { "path": "/src/real", "plugins": { "tidy": { "after": "2m" } } }
            ] }"#,
        )
        .unwrap();
        let placed = pushed.placed(Path::new("/home"), |_| PathBuf::from("/src/real"));
        let own = HashMap::new();
        let pane = PaneAt { id: "p1", harness: None, cwd: Path::new("/src/real/x"), own: &own };
        let (value, _) = placed.resolve_key("tidy", "after", pane, None).unwrap();
        assert_eq!(value, "2m");
        let settings = placed.resolve([pane], None);
        assert_eq!(settings.plugins["tidy"].panes["p1"]["after"], "2m");
    }

    #[test]
    fn each_key_resolves_on_its_own_most_specific_first() {
        let placed = pushed(
            r#"{
                "plugins": { "tidy": { "after": "10m", "loud": true } },
                "harness": { "claude": { "tidy": { "after": "20m", "loud": false } } },
                "directory": [
                    { "path": "~/src", "plugins": { "tidy": { "after": "30m" } } },
                    { "path": "~/src/zeno", "plugins": { "tidy": { "enabled": false } } }
                ]
            }"#,
        );
        let deep = Path::new("/Users/somebody/src/zeno/crates");
        let none = HashMap::new();
        let mine = HashMap::from([("tidy".to_string(), r#"{ "after": "1m" }"#.to_string())]);
        let at = |id, harness, cwd, own| PaneAt { id, harness: Some(harness), cwd, own };
        let settings = placed.resolve(
            [
                at("p1", "claude", deep, &none),
                at("p2", "codex", Path::new("/Users/somebody/src/other"), &none),
                at("p3", "codex", Path::new("/tmp"), &none),
                at("p4", "claude", deep, &mine),
            ],
            None,
        );
        let tidy = &settings.plugins["tidy"];
        assert_eq!(tidy.root["after"], Json::from("10m"));
        let p1 = &tidy.panes["p1"];
        assert_eq!(p1["after"], Json::from("30m"), "a directory beats the harness");
        assert_eq!(p1["loud"], Json::from(false), "the harness answers what no directory says");
        assert_eq!(p1["enabled"], Json::from(false), "the longest directory adds its own");
        assert_eq!(tidy.panes["p2"].get("enabled"), None, "only under ~/src/zeno");
        assert!(!tidy.panes.contains_key("p3"), "nothing differs from the root");
        assert_eq!(tidy.panes["p4"]["after"], Json::from("1m"), "the pane's own beats them all");
        assert_eq!(tidy.panes["p4"]["loud"], Json::from(false), "and passes on what it omits");
    }

    #[test]
    fn lua_sets_the_budgets_and_leaves_the_rest_at_their_defaults() {
        let pushed =
            Pushed::parse(r#"{ "lua": { "memory_mib": 4, "handler_instructions": 2000000 } }"#)
                .unwrap();
        let limits = pushed.limits();
        assert_eq!(limits.memory_bytes, 4 * 1024 * 1024);
        assert_eq!(limits.handler_instructions, 2_000_000);
        assert_eq!(limits.init_instructions, Limits::default().init_instructions);
        assert_eq!(Pushed::default().limits(), Limits::default());
        let limits = Pushed::parse(r#"{ "pane_lists_mib": 8 }"#).unwrap().limits();
        assert_eq!(limits.pane_lists_bytes, 8 * 1024 * 1024);
        let pushed = Pushed::parse(r#"{ "plugin_ui": { "max_card_bytes": 300 } }"#).unwrap();
        assert_eq!(pushed.limits().loaded_card_bytes, 300);
        assert!(Pushed::parse(r#"{ "lua": { "memory": 4 } }"#).is_err(), "an unknown budget");
    }

    #[test]
    fn pushed_settings_are_refused_when_malformed() {
        assert!(Pushed::parse("[]").is_err());
        assert!(Pushed::parse(r#"{ "plugin": {} }"#).is_err(), "an unknown table");
        assert!(Pushed::parse(r#"{ "directory": [{ "path": "src" }] }"#).is_err(), "relative");
        assert_eq!(Pushed::parse("").unwrap(), Pushed::default());
    }

    #[test]
    fn one_key_resolves_with_where_it_was_set() {
        let placed = pushed(
            r#"{
                "plugins": { "compaction": { "compact_at": 85, "nudge_at": 60 } },
                "harness": { "codex": { "compaction": { "compact_at": "none" } } },
                "directory": [
                    { "path": "~/src", "plugins": { "compaction": { "nudge_at": 70 } } },
                    { "path": "~/src/zeno", "plugins": { "compaction": { "nudge_at": 50 } } },
                    { "path": "~/src/mu", "plugins": { "compaction": { "nudge_at": 10 } } }
                ]
            }"#,
        );
        let none = HashMap::new();
        let mine = HashMap::from([("compaction".to_string(), r#"{"compact_at":90}"#.to_string())]);
        let deep = Path::new("/Users/somebody/src/zeno/crates");
        let at = |harness, own| PaneAt { id: "p1", harness, cwd: deep, own };
        let key = |pane, key| placed.resolve_key("compaction", key, pane, None);

        assert_eq!(
            key(at(Some("codex"), &none), "nudge_at"),
            Some((Json::from(50), Source::Directory("~/src/zeno".to_string()))),
            "the longest directory wins, compared by whole components"
        );
        assert_eq!(
            key(at(Some("codex"), &none), "compact_at"),
            Some((Json::from("none"), Source::Harness("codex".to_string()))),
            "off is said where it is set, and beats the root"
        );
        assert_eq!(
            key(at(Some("claude"), &none), "compact_at"),
            Some((Json::from(85), Source::Root))
        );
        assert_eq!(
            key(at(Some("codex"), &mine), "compact_at"),
            Some((Json::from(90), Source::Pane))
        );
        assert_eq!(key(at(None, &none), "enabled"), None, "nothing sets it");
    }

    #[test]
    fn harness_settings_resolve_through_extends_chain_and_aliases() {
        let dir = std::env::temp_dir().join(format!("zeno-settings-chain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, body) in [
            (
                "base",
                "id = \"base\"\naliases = [\"base-alias\"]\nmin_engine_version = 23\n\
                 [[rules]]\nid = \"idle\"\nstate = \"idle\"\npriority = 10\n\
                 region = \"whole_recent\"\ncontains = [\"$\"]\n",
            ),
            (
                "child",
                "id = \"child\"\nextends = \"base\"\naliases = [\"child-alias\"]\n\
                 min_engine_version = 23\n",
            ),
            ("grand", "id = \"grand\"\nextends = \"child\"\nmin_engine_version = 23\n"),
        ] {
            let sub = dir.join(name);
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("manifest.toml"), body).unwrap();
        }
        let (manifests, warnings) = Manifests::load(&zeno_detect::Sources {
            harnesses: Some(&dir),
            ..zeno_detect::Sources::default()
        });
        assert!(warnings.is_empty(), "{warnings:?}");

        let placed = pushed(
            r#"{
                "plugins": { "compaction": { "compact_at": 90, "nudge_at": 80, "other": 1 } },
                "harness": {
                    "base-alias": { "compaction": { "compact_at": 70, "nudge_at": 60, "other": 2 } },
                    "base": { "compaction": { "compact_at": 75 } },
                    "child": { "compaction": { "nudge_at": 55 } },
                    "grand": { "compaction": { "compact_at": 50 } }
                }
            }"#,
        );
        let none = HashMap::new();
        let at = |harness| PaneAt {
            id: "p1",
            harness: Some(harness),
            cwd: Path::new("/tmp"),
            own: &none,
        };

        // Grandchild: own compact_at (50), child's nudge_at (55), base-alias's other (2).
        assert_eq!(
            placed.resolve_key("compaction", "compact_at", at("grand"), Some(&manifests)),
            Some((Json::from(50), Source::Harness("grand".to_string())))
        );
        assert_eq!(
            placed.resolve_key("compaction", "nudge_at", at("grand"), Some(&manifests)),
            Some((Json::from(55), Source::Harness("child".to_string())))
        );
        assert_eq!(
            placed.resolve_key("compaction", "other", at("grand"), Some(&manifests)),
            Some((Json::from(2), Source::Harness("base-alias".to_string())))
        );

        // Child: base's canonical compact_at (75) beats base-alias (70).
        assert_eq!(
            placed.resolve_key("compaction", "compact_at", at("child"), Some(&manifests)),
            Some((Json::from(75), Source::Harness("base".to_string())))
        );

        // Resolved pane table matches resolve_key.
        let settings = placed.resolve([at("grand")], Some(&manifests));
        let p1 = &settings.plugins["compaction"].panes["p1"];
        assert_eq!(p1["compact_at"], Json::from(50));
        assert_eq!(p1["nudge_at"], Json::from(55));
        assert_eq!(p1["other"], Json::from(2));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
