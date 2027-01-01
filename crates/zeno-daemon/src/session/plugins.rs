use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Weak};

use proto::event::Event as Payload;
use zeno_core::compaction::{Resolved, Withheld};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto::{self as proto, compaction as thresholds, pane_request};
use zeno_detect::Manifests;

use crate::api::Cause;
use crate::clock;
use crate::pane::PaneIo;

use super::{Reply, Session};

/// This daemon's panes and windows, as a plugin reads them.
#[derive(Debug)]
pub(crate) struct OwnWorkspace {
    pub(crate) panes: Vec<Arc<zeno_lua::host::Pane>>,
    pub(crate) closed: Vec<zeno_lua::host::ClosedPane>,
    pub(crate) workspace: zeno_lua::workspace::Workspace,
    /// The panes floating over a tab, on any machine, by pane.
    pub(crate) tab_floats: BTreeMap<String, zeno_lua::workspace::PaneFloat>,
    /// Whether this is the machine whose windows show the panes.
    pub(crate) has_workspace: bool,
    /// When the first of `closed` can no longer be reopened.
    until_ms: Option<u64>,
    /// When each terminal was last typed into, which changes with no lock taken.
    typed_at_ms: Vec<(Weak<PaneIo>, Option<u64>)>,
}

impl OwnWorkspace {
    /// Whether what changes with no change to the session is still as it was read.
    pub(crate) fn is_current(&self, now_ms: u64) -> bool {
        self.until_ms.is_none_or(|until_ms| now_ms < until_ms)
            && self.typed_at_ms.iter().all(|(io, typed_at_ms)| {
                io.upgrade().is_some_and(|io| io.last_input_at_ms() == *typed_at_ms)
            })
    }

    pub(crate) fn reads_as(&self, other: &OwnWorkspace) -> bool {
        self.panes == other.panes
            && self.closed == other.closed
            && self.workspace == other.workspace
            && self.tab_floats == other.tab_floats
            && self.has_workspace == other.has_workspace
    }
}

/// The thresholds the `compaction` plugin's settings give the pane `record` describes, and why
/// its nudge is withheld. Each is a percent or a count of tokens, or `"none"` for off.
pub(super) fn applying(
    placed: &crate::plugins::PlacedPluginSettings,
    record: &proto::Pane,
    own: &HashMap<String, String>,
    manifests: Option<&Manifests>,
) -> (zeno_core::compaction::Effective, Option<Withheld>) {
    let pane = crate::plugins::PluginSettingsPane {
        own,
        ..crate::plugins::PluginSettingsPane::of(record)
    };
    let resolve = |key: &str| placed.resolve_key(crate::plugins::COMPACTION, key, pane, manifests);
    let percent = |key| match resolve(key) {
        Some((value, source)) => Resolved { value: whole_percent(&value), source },
        None => Resolved::unset(),
    };
    let tokens = |key| match resolve(key) {
        Some((value, source)) => Resolved { value: value.as_u64().filter(|n| *n > 0), source },
        None => Resolved::unset(),
    };
    let effective = zeno_core::compaction::Effective {
        compact_at: percent("compact_at"),
        nudge_at: percent("nudge_at"),
        compact_at_tokens: tokens("compact_at_tokens"),
        nudge_at_tokens: tokens("nudge_at_tokens"),
    };
    // A pane with no agent has nobody to nudge, which is not its harness's doing.
    let withheld = effective.nudge_withheld(record.harness.is_none() || record.agent_compacts);
    (effective, withheld)
}

/// A threshold's value as the percent it sets, or none for `"none"` and anything the plugin
/// would refuse.
/// A pane's own plugin setting the plugin running does not take: the plugin, the key, and why.
type UnusedSetting = (String, String, String);

fn whole_percent(value: &serde_json::Value) -> Option<u8> {
    // Rounded before the range is checked, as the `compaction` plugin reads it, so the two agree
    // on 0.6 and on 0.
    let percent = value.as_f64()?.round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "between 1 and 100"
    )]
    (1.0..=100.0).contains(&percent).then_some(percent as u8)
}

impl Session {
    pub(crate) fn holds_tab(&self, tab: &str) -> bool {
        self.tab_index(tab).is_some()
    }

    pub(crate) fn set_plugin_order(&mut self, plugins: Vec<String>) {
        self.plugin_order = plugins;
    }

    pub(crate) fn set_plugin_decoration(
        &mut self,
        plugin: &zeno_lua::host::PluginId,
        pane: &str,
        key: String,
        value: Option<zeno_lua::host::Decoration>,
        cause: Option<Cause>,
    ) -> Result<(), zeno_lua::host::Refused> {
        self.set_decoration(plugin.as_str(), pane, key, value, cause)
    }

    /// Draws, changes or clears one decoration of a pane. `owner` is a plugin's name, or a name
    /// no plugin can have for one the daemon draws itself.
    pub(super) fn set_decoration(
        &mut self,
        owner: &str,
        pane: &str,
        key: String,
        value: Option<zeno_lua::host::Decoration>,
        cause: Option<Cause>,
    ) -> Result<(), zeno_lua::host::Refused> {
        use proto::pane_decoration::{Kind, Tone as WireTone};
        use zeno_lua::host::{DecorationKind, Refused, Tone, caps};

        let index = self.pane_index(pane).ok_or_else(|| Refused::because("no_pane"))?;
        let record = &mut self.panes[index].record;
        let before =
            record.decorations.iter().position(|held| held.plugin == owner && held.key == key);
        if let Some(value) = value {
            let new = proto::PaneDecoration {
                plugin: owner.to_string(),
                key,
                kind: match value.kind {
                    DecorationKind::Badge => Kind::Badge,
                    DecorationKind::Subtitle => Kind::Subtitle,
                    DecorationKind::Status => Kind::Status,
                }
                .into(),
                text: value.text,
                tone: match value.tone {
                    Tone::Neutral => WireTone::Neutral,
                    Tone::Info => WireTone::Info,
                    Tone::Ok => WireTone::Ok,
                    Tone::Warn => WireTone::Warn,
                    Tone::Error => WireTone::Error,
                }
                .into(),
                progress_percent: value.progress_percent.map(u32::from),
                color: value.color,
            };
            if let Some(at) = before {
                if record.decorations[at] == new {
                    return Ok(());
                }
                record.decorations[at] = new;
            } else {
                if record.decorations.len() >= caps::DECORATIONS_PER_PANE
                    || record.decorations.iter().filter(|held| held.plugin == new.plugin).count()
                        >= caps::DECORATIONS_PER_PLUGIN_PER_PANE
                {
                    return Err(Refused::because("too_many_decorations"));
                }
                record.decorations.push(new);
                record.decorations.sort_by_key(|decoration| {
                    self.plugin_order
                        .iter()
                        .position(|id| id == &decoration.plugin)
                        .unwrap_or(usize::MAX)
                });
            }
        } else if let Some(at) = before {
            record.decorations.remove(at);
        } else {
            return Ok(());
        }

        let record = record.clone();
        let previous_cause = std::mem::replace(&mut self.cause, cause);
        self.emit_volatile(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        self.cause = previous_cause;
        Ok(())
    }

    /// Sets or takes off one of a plugin's own tags.
    pub(crate) fn set_plugin_tag(
        &mut self,
        plugin: &zeno_lua::host::PluginId,
        pane: &str,
        name: String,
        on: bool,
        cause: Option<Cause>,
    ) -> Result<(), zeno_lua::host::Refused> {
        use zeno_lua::host::{Refused, caps};

        let index = self.pane_index(pane).ok_or_else(|| Refused::because("no_pane"))?;
        let record = &mut self.panes[index].record;
        let tag = proto::PaneTag { plugin: plugin.to_string(), name };
        let held = record.tags.iter().position(|held| *held == tag);
        match held {
            Some(at) if !on => {
                record.tags.remove(at);
            }
            None if on => {
                let own = record.tags.iter().filter(|held| held.plugin == tag.plugin).count();
                caps::check_tags(own, record.tags.len())?;
                record.tags.push(tag);
            }
            _ => return Ok(()),
        }
        let record = record.clone();
        let previous_cause = std::mem::replace(&mut self.cause, cause);
        self.emit_volatile(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        self.cause = previous_cause;
        Ok(())
    }

    pub(crate) fn remove_plugin_marks(&mut self, plugin: &str) {
        let changed: Vec<_> = self
            .panes
            .iter_mut()
            .filter_map(|pane| {
                let record = &mut pane.record;
                let old = record.decorations.len() + record.tags.len();
                record.decorations.retain(|held| held.plugin != plugin);
                record.tags.retain(|held| held.plugin != plugin);
                (record.decorations.len() + record.tags.len() != old).then(|| record.clone())
            })
            .collect();
        for record in changed {
            self.emit_volatile(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    pub(crate) fn set_plugin_actions(&mut self, actions: proto::PluginActions) {
        if self.plugin_actions != actions {
            self.plugin_actions = actions.clone();
            self.emit_volatile(Payload::PluginActionsChanged(actions));
        }
    }

    /// Each pane's plugin settings, using this daemon's pushed configuration.
    pub(crate) fn plugin_settings(
        &self,
        linked: &[zeno_lua::host::PanePlacement],
    ) -> zeno_lua::host::Settings {
        use crate::plugins::PluginSettingsPane;

        let owns: Vec<HashMap<String, String>> =
            self.panes.iter().map(|pane| self.usable_own(&pane.record).0).collect();
        let local = self
            .panes
            .iter()
            .zip(&owns)
            .map(|(pane, own)| PluginSettingsPane { own, ..PluginSettingsPane::of(&pane.record) });
        let local_ids: HashSet<&str> = self
            .panes
            .iter()
            .map(|pane| pane.record.pane.as_str())
            .chain(self.closed.iter().map(|closed| closed.pane.name.as_str()))
            .collect();
        let no_own = HashMap::new();
        let linked =
            linked.iter().filter(|pane| !local_ids.contains(pane.pane.as_str())).map(|pane| {
                PluginSettingsPane {
                    id: &pane.pane,
                    harness: pane.harness.as_deref(),
                    cwd: Path::new(&pane.directory),
                    own: &no_own,
                }
            });
        self.pushed_plugin_settings
            .resolve(local.chain(linked), self.detecting.manifests().as_deref())
    }

    pub(crate) fn linked_pane_settings(
        &self,
        placement: &zeno_lua::host::PanePlacement,
    ) -> Option<BTreeMap<String, zeno_lua::host::JsonMap>> {
        if self.pane_index(&placement.pane).is_some()
            || self.closed.iter().any(|closed| closed.pane.name == placement.pane)
        {
            return None;
        }
        Some(
            self.pushed_plugin_settings
                .for_linked_pane(placement, self.detecting.manifests().as_deref()),
        )
    }

    /// A pane's own plugin settings that the plugin now running takes, and each it does not,
    /// with why. One kept when another plugin of that name ran, or before an update renamed its
    /// key, would otherwise fail the plugin for every pane; it is kept on the record, so a plugin
    /// that declares it again takes it again.
    pub(super) fn usable_own(
        &self,
        record: &proto::Pane,
    ) -> (HashMap<String, String>, Vec<UnusedSetting>) {
        let mut usable = HashMap::new();
        let mut unusable = Vec::new();
        for (plugin, json) in &record.plugin_settings {
            let Some(manifest) = self.plugin_manifests.get(plugin) else {
                usable.insert(plugin.clone(), json.clone());
                continue;
            };
            let Ok(serde_json::Value::Object(mut table)) = serde_json::from_str(json) else {
                continue;
            };
            table.retain(|key, value| match manifest.check_pane_setting(key, value) {
                Ok(()) => true,
                Err(why) => {
                    unusable.push((plugin.clone(), key.clone(), why));
                    false
                }
            });
            if !table.is_empty() {
                usable.insert(plugin.clone(), serde_json::Value::Object(table).to_string());
            }
        }
        (usable, unusable)
    }

    /// This machine's home directory, which a `[[directory]]` path under `~` is under.
    pub(crate) fn home(&self) -> &Path {
        &self.home
    }

    /// Takes the plugin settings an app pushed, already placed on this machine. The worker loads
    /// with them next, so it is not told.
    pub(crate) fn set_pushed_plugin_settings(
        &mut self,
        placed: crate::plugins::PlacedPluginSettings,
    ) {
        self.pushed_plugin_settings = placed;
        self.plugin_placements.clear();
        for index in 0..self.panes.len() {
            self.refresh_compaction(index);
        }
    }

    /// Tells the plugins their settings may have changed when a pane opened, or moved to
    /// another harness or directory, while the pushed settings depend on those or the pane has
    /// settings of its own, as one brought back by a restart does. Called as the record is
    /// published and before the plugins are told of it, so that they take the settings before
    /// they hear of the change.
    pub(super) fn place_for_plugins(
        &mut self,
        (pane, agent, cwd): (String, Option<String>, String),
    ) {
        let placement = (agent, cwd);
        if self.plugin_placements.get(&pane) != Some(&placement) {
            self.plugin_placements.insert(pane, placement);
            self.plugins.settings_changed();
        }
    }

    /// Every pane this daemon runs, and every closed one it can still reopen, as a plugin reads
    /// them; `machine` is this daemon's id.
    pub(crate) fn plugin_workspace(
        &self,
        source: &zeno_api::Source,
        machine: &str,
        peers: &[Arc<crate::messages::peer::Link>],
    ) -> OwnWorkspace {
        let now_ms = clock::now_ms();
        let has_workspace = self.workspace().is_some();
        let terminals = self.panes.iter().filter_map(|pane| pane.body.terminal());
        let typed_at_ms = terminals
            .map(|terminal| (Arc::downgrade(&terminal.io), terminal.io.last_input_at_ms()))
            .collect();
        let panes =
            self.panes
                .iter()
                .map(|pane| {
                    let record = &pane.record;
                    let hidden = self.hidden(&record.pane);
                    let mut observed = crate::plugins::plugin_pane(record, source, machine, hidden);
                    observed.record.last_input_at_ms = observed.record.last_input_at_ms.max(
                        pane.body.terminal().and_then(|terminal| terminal.io.last_input_at_ms()),
                    );
                    if !has_workspace && let Some(float) = &record.window_float {
                        observed.floating = Some(zeno_lua::workspace::PaneFloat {
                            scope: zeno_lua::workspace::FloatScope::Window,
                            window: Some(float.window_id.clone()),
                            tab: None,
                            rect: None,
                            minimized: None,
                            order: None,
                        });
                    }
                    Arc::new(observed)
                })
                .collect();
        let reopenable =
            || self.closed.iter().filter(|closed| closed.reopening || closed.until_ms > now_ms);
        let until_ms =
            reopenable().filter(|closed| !closed.reopening).map(|closed| closed.until_ms).min();
        let closed = reopenable()
            .map(|closed| closed.api_record(source.clone()))
            .chain(self.back_next_run.iter().cloned())
            .map(|record| zeno_lua::host::ClosedPane { record, owned: true })
            .collect();
        let workspace = self.workspace().map_or_else(Default::default, |workspace| {
            let socket = self.socket_path().to_string_lossy();
            crate::plugins::workspace::project(workspace, &socket, |tab| {
                self.tab_record(&tab.id)
                    .as_ref()
                    .map(|part| (None, super::workspace::tab_metadata(part)))
                    .into_iter()
                    .chain(tab.regions.iter().filter_map(|region| {
                        let part = peers
                            .iter()
                            .find(|peer| peer.peer.name == region.daemon)?
                            .tab_metadata(&tab.id)?;
                        Some((Some(region.daemon.clone()), part))
                    }))
                    .collect()
            })
        });
        let tab_parts = self
            .tabs
            .iter()
            .filter(|tab| !tab.hidden)
            .map(|tab| super::workspace::tab_metadata(&tab.record()))
            .chain(peers.iter().flat_map(|peer| peer.all_tab_metadata()))
            .collect();
        let tab_floats = crate::plugins::workspace::collect_tab_floats(self.workspace(), tab_parts);
        OwnWorkspace { panes, closed, workspace, tab_floats, has_workspace, until_ms, typed_at_ms }
    }

    /// Sets or removes the settings a plugin has for one pane alone, each checked against the
    /// plugin's `plugin.toml` before any is kept.
    pub(super) fn set_plugin_settings(&mut self, set: &pane_request::SetPluginSettings) -> Reply {
        let Some(index) = self.pane_index(&set.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", set.pane));
        };
        let Some(manifest) = self.plugin_manifests.get(&set.plugin) else {
            let mut running: Vec<&str> = self.plugin_manifests.keys().map(String::as_str).collect();
            if running.is_empty() {
                running.push("none yet");
            }
            return Reply::refused(format!(
                "no plugin called `{}` runs on this daemon, so nothing would read a setting for \
                 it. Running: {}.",
                set.plugin,
                running.join(", ")
            ));
        };
        if let Some(both) = set.unset.iter().find(|key| set.set_json.contains_key(*key)) {
            return Reply::refused(format!(
                "`{both}` is both set and removed, so nothing was changed. Say one of them."
            ));
        }
        let held = self.panes[index].record.plugin_settings.get(&set.plugin);
        let mut table: zeno_lua::host::JsonMap =
            held.and_then(|json| serde_json::from_str(json).ok()).unwrap_or_default();
        for (key, text) in &set.set_json {
            let value = match serde_json::from_str(text) {
                Ok(value) => value,
                Err(error) => {
                    return Reply::refused(format!(
                        "the value given for `{}.{key}` is not JSON ({error}), so nothing was \
                         changed",
                        set.plugin
                    ));
                }
            };
            if let Err(why) = manifest.check_pane_setting(key, &value) {
                return Reply::refused(format!("{why}, so nothing was changed"));
            }
            table.insert(key.clone(), value);
        }
        for key in &set.unset {
            table.remove(key);
        }
        let changed = if table.is_empty() {
            None
        } else {
            Some(serde_json::Value::Object(table).to_string())
        };
        let record = &mut self.panes[index].record;
        if record.plugin_settings.get(&set.plugin) == changed.as_ref() {
            return Reply::already();
        }
        match changed {
            Some(json) => record.plugin_settings.insert(set.plugin.clone(), json),
            None => record.plugin_settings.remove(&set.plugin),
        };
        let record = record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        self.plugins.settings_changed();
        if set.plugin == crate::plugins::COMPACTION {
            self.refresh_compaction(index);
        }
        self.persister.changed();
        Reply::done()
    }

    /// Takes the built-in plugins' `plugin.toml` before the worker has loaded any plugin, so a
    /// pane's setting for a built-in plugin is checked and kept from the daemon's first request.
    /// What the worker loads replaces them.
    pub(crate) fn seed_plugin_manifests(
        &mut self,
        manifests: BTreeMap<String, zeno_lua::loader::Manifest>,
    ) {
        if self.plugin_manifests.is_empty() {
            self.plugin_manifests = manifests;
        }
    }

    /// Takes the `plugin.toml` of each plugin the worker loaded.
    pub(crate) fn set_plugin_manifests(
        &mut self,
        manifests: BTreeMap<String, zeno_lua::loader::Manifest>,
    ) {
        if self.plugin_manifests == manifests {
            return;
        }
        self.plugin_manifests = manifests;
        for index in 0..self.panes.len() {
            for (plugin, key, why) in self.usable_own(&self.panes[index].record).1 {
                log::warn(
                    "plugin.pane_setting.unused",
                    fields! {
                        "pane" => self.panes[index].record.pane.clone(),
                        "plugin" => plugin,
                        "key" => key,
                        "why" => why,
                        "impact" => "the plugin runs as if this pane did not set the key; the \
                                     value is kept, and taken again by a plugin that declares it",
                        "check" => "whether a local plugin or a package replaced the one the \
                                    setting was made for; `zeno plugin set --unset` drops it",
                    },
                );
            }
            self.refresh_compaction(index);
        }
    }

    /// Works out again which thresholds apply to pane `index`: after the pushed settings, its
    /// own, its agent or its directory changed, and on each report of its context.
    pub(super) fn refresh_compaction(&mut self, index: usize) {
        let own = self.usable_own(&self.panes[index].record).0;
        let (effective, withheld) = applying(
            &self.pushed_plugin_settings,
            &self.panes[index].record,
            &own,
            self.detecting.manifests().as_deref(),
        );
        let pane = &mut self.panes[index];
        // Only a terminal holds an agent to compact.
        if pane.body.terminal().is_none() {
            return;
        }
        let record = &mut pane.record;
        let applied = Some(thresholds::applied(&effective, withheld));
        if record.compaction != applied {
            if let Some(why) = withheld {
                log::info(
                    "daemon.compact.nudge_suppressed",
                    fields! {
                        "pane" => record.pane,
                        "agent" => record.harness.clone().unwrap_or_default(),
                        "nudge_at" => effective.nudge_at.value.unwrap_or_default(),
                        "compact_at" => effective.compact_at.value.unwrap_or_default(),
                        "nudge_at_tokens" => effective.nudge_at_tokens.value.unwrap_or_default(),
                        "compact_at_tokens" => effective.compact_at_tokens.value.unwrap_or_default(),
                        "why" => match why {
                            Withheld::AtOrAboveCompactAt => {
                                "the pane is compacted at or below each of the nudge's thresholds"
                            }
                            Withheld::HarnessCannotCompact => {
                                "its manifest says no way to compact it"
                            }
                        },
                    },
                );
            }
            record.compaction = applied;
            let record = record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            self.plugins.settings_changed();
        }
        self.pending_changed(index);
    }
}
