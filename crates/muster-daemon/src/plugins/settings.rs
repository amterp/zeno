//! The `compaction` plugin's settings, worked out from the thresholds this daemon already applies
//! to each pane (`record.compaction`), until plugin settings are pushed to the daemon on their own
//! (`docs/lua-plugins.md`, section 13).
//!
//! A pane's table is laid over the root's, so a threshold off for one pane and set at the root is
//! said as `"none"`, which is how an optional setting is turned off (`Manifest::settle`).

use muster_core::compaction::{Setting, Thresholds};
use muster_daemon_proto as proto;
use muster_lua::host::{JsonMap, PluginSettings, Settings};
use serde_json::Value as Json;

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

    #[test]
    fn a_pane_with_no_thresholds_applied_reads_the_root() {
        let shell = proto::Pane { pane: "p3".to_string(), ..Default::default() };
        let settings = compaction(Thresholds::default(), [&shell]);
        assert!(settings.plugins[COMPACTION].panes.is_empty());
    }
}
