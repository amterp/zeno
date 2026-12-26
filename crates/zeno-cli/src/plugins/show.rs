use std::collections::BTreeMap;
use std::io::Write;

use serde_json::{Value, json};
use zeno_daemon_proto as proto;

use super::{Target, ask_since, listed, report_json};
use crate::Trouble;

pub(super) fn run(
    name: &str,
    targets: &[Target],
    json_output: bool,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let mut found = Vec::new();
    let mut failed = Vec::new();
    for target in targets {
        match description(target, name) {
            Ok(Some(plugin)) => found.push((target, plugin)),
            Ok(None) => {}
            Err(error) => failed.push((target, error)),
        }
    }
    if found.is_empty() {
        if failed.is_empty() {
            return Err(Trouble::Refused(format!("no daemon has a plugin called {name}")));
        }
        return Err(Trouble::Refused(
            failed
                .iter()
                .map(|(target, error)| format!("{}: {}", target.machine, error.detail()))
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }
    if json_output {
        let plugins: Vec<_> =
            found.iter().map(|(target, plugin)| as_json(target, plugin)).collect();
        let failed: Vec<_> = failed
            .iter()
            .map(|(target, error)| json!({"machine": target.machine, "error": error.detail()}))
            .collect();
        let _ = writeln!(out, "{}", json!({"plugins": plugins, "failed": failed}));
    } else {
        for (target, plugin) in found {
            let _ = writeln!(out, "{}\n{}", target.machine, render(&plugin));
        }
        for (target, error) in failed {
            let _ = writeln!(out, "{}: {}", target.machine, error.detail());
        }
    }
    Ok(())
}

fn description(target: &Target, name: &str) -> Result<Option<proto::PluginDescription>, Trouble> {
    use proto::session_request::{Request, ShowPlugin};
    let asked = Request::ShowPlugin(ShowPlugin { name: name.to_string() });
    let answer = ask_since(target, asked, proto::version::SHOW_PLUGIN, "show plugin source")?;
    match (answer.outcome(), answer.detail) {
        (proto::Outcome::Done, Some(proto::answer::Detail::PluginDescription(plugin))) => {
            Ok(Some(plugin))
        }
        (proto::Outcome::Done, _) => {
            Err(Trouble::Unanswered("the daemon sent no plugin description".into()))
        }
        (proto::Outcome::NotThere, _) => Ok(None),
        _ => Err(Trouble::Refused(answer.reason)),
    }
}

fn as_json(target: &Target, plugin: &proto::PluginDescription) -> Value {
    let registrations: Vec<_> = plugin
        .registrations
        .iter()
        .map(|entry| json!({"kind": entry.kind, "name": entry.name, "at": entry.at}))
        .collect();
    let link_rules: Vec<_> = plugin
        .link_rules
        .iter()
        .map(|rule| {
            use proto::plugin_link_rule::Target;
            let mut entry = json!({
                "id": rule.id, "pattern": rule.pattern, "priority": rule.priority,
                "preview": rule.preview, "preview_kind": preview_kind(rule),
            });
            match &rule.target {
                Some(Target::Url(url)) => entry["url"] = json!(url),
                Some(Target::Action(action)) => entry["action"] = json!(action),
                None => {}
            }
            entry
        })
        .collect();
    let files: BTreeMap<_, _> =
        plugin.files.iter().map(|file| (&file.path, &file.source)).collect();
    json!({
        "machine": target.machine,
        "daemon": target.socket.display().to_string(),
        "report": plugin.report.as_ref().map(|report| {
            report_json(report, &target.machine, &target.socket.display().to_string())
        }),
        "api": plugin.api,
        "repository": plugin.repository,
        "manifest_toml": plugin.manifest_toml,
        "registrations": registrations,
        "link_rules": link_rules,
        "files": files,
    })
}

fn preview_kind(rule: &proto::PluginLinkRule) -> Option<&'static str> {
    if rule.overlay_preview.as_ref().is_some_and(|preview| preview.loads) {
        Some("function")
    } else if rule.preview.is_some() || rule.overlay_preview.is_some() {
        Some("fixed")
    } else {
        None
    }
}

fn render(plugin: &proto::PluginDescription) -> String {
    let mut lines = Vec::new();
    if let Some(report) = &plugin.report {
        lines.push(listed(report, report.name.len()));
    }
    lines.push(format!("Plugin API {}", plugin.api));
    if !plugin.repository.is_empty() {
        lines.push(format!("Repository {}", plugin.repository));
    }
    for entry in &plugin.registrations {
        lines.push(format!("  {} {} at {}", entry.kind, entry.name, entry.at));
    }
    for rule in &plugin.link_rules {
        let target = match &rule.target {
            Some(proto::plugin_link_rule::Target::Url(url)) => url,
            Some(proto::plugin_link_rule::Target::Action(action)) => action,
            None => "",
        };
        let preview =
            preview_kind(rule).map_or_else(String::new, |kind| format!(" · preview: {kind}"));
        lines.push(format!("  link rule {} · {} → {}{preview}", rule.id, rule.pattern, target));
    }
    if let Some(manifest) = &plugin.manifest_toml {
        lines.push(format!("\n--- plugin.toml ---\n{manifest}"));
    }
    for file in &plugin.files {
        lines.push(format!("\n--- {} ---\n{}", file.path, file.source));
    }
    lines.join("\n")
}
