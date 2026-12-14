use muster_core::Severity;
use muster_core::composition::DaemonId;
use muster_core::link_rules::{self, OrderedRule, Target, Template};

use crate::proto;

use super::{Backend, SESSION, SETTINGS, Session, poison, problems, startup};

fn workstation(session: &Session) -> Option<(&DaemonId, &Backend)> {
    let local = |id| {
        session.backends.get_key_value(id).filter(|(_, backend)| backend.remote_host.is_none())
    };
    let configured = poison::lock(&startup::CONFIGURED_DAEMONS, "settings");
    configured
        .iter()
        .flatten()
        .find_map(|daemon| local(&daemon.id))
        .or_else(|| session.backends.iter().find(|(_, backend)| backend.remote_host.is_none()))
}

pub(crate) fn candidate(bootstrap: bool) -> Option<proto::TerminalLinkRules> {
    let mut session = poison::lock(&SESSION, "session");
    let settings = poison::lock(&SETTINGS, "daemon-settings");
    let mut refusal = String::new();
    let mut failures = Vec::new();
    let mut plugins = Vec::new();
    if let Some(settings) = settings.as_ref() {
        if !settings.plugin_code.unread.is_empty() {
            refusal = "Some plugin files could not be read. See the configuration log.".into();
        } else if let Some((_, backend)) = workstation(&session) {
            let supports_rules = backend.follower.connection().control().is_none_or(|control| {
                control.welcome().protocol.unwrap_or_default().minor
                    >= muster_daemon_proto::version::PLUGIN_LINK_RULES
            });
            if supports_rules {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let published = mirror
                    .plugin_link_rules()
                    .filter(|published| published.generation == settings.link_rules_generation);
                match published {
                    Some(published) => {
                        match &published.rules {
                            Ok(rules) => plugins.clone_from(rules),
                            Err(problem) => refusal.clone_from(problem),
                        }
                        failures.extend(published.failures.iter().map(|failure| {
                            proto::TerminalLinkFailure {
                                plugin: failure.plugin.clone(),
                                detail: failure.detail.clone(),
                            }
                        }));
                    }
                    None if !bootstrap => return None,
                    None => {}
                }
            }
        }
    }
    let rules = if refusal.is_empty() {
        match link_rules::ordered(&session.link_rules, &plugins) {
            Ok(rules) => rules.into_iter().map(write_rule).collect(),
            Err(problem) => {
                refusal = problem;
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    session.link_rules_revision += 1;
    Some(proto::TerminalLinkRules {
        revision: session.link_rules_revision,
        rules,
        failures,
        refusal,
    })
}

fn write_rule(rule: OrderedRule<'_>) -> proto::TerminalLinkRule {
    let (label, plugin, rule) = match rule {
        OrderedRule::Config(config) => (config.label(), String::new(), &config.rule),
        OrderedRule::Plugin(plugin) => (plugin.label(), plugin.plugin.clone(), &plugin.rule),
    };
    let (url, action) = match &rule.target {
        Target::Url(url) => (Some(url.source().to_string()), None),
        Target::Action(action) => (None, Some(action.clone())),
    };
    proto::TerminalLinkRule {
        label,
        plugin,
        pattern: rule.pattern.clone(),
        preview: rule.preview.as_ref().map(|preview| preview.source().to_string()),
        url,
        action,
    }
}

pub(super) fn changed(daemon: &DaemonId) {
    let workstation_changed = workstation(&poison::lock(&SESSION, "session"))
        .is_some_and(|(workstation, _)| workstation == daemon);
    if workstation_changed {
        crate::handler::announce_appearance();
    }
}

pub(crate) fn expand(request: proto::ExpandLinkPreview) -> proto::TerminalLinkPreview {
    let text = if request.url {
        Template::url(request.template)
    } else {
        Template::preview(request.template)
    }
    .ok()
    .and_then(|template| {
        let captures: Vec<_> =
            request.captures.iter().take(9).map(|capture| capture.value.as_deref()).collect();
        template.expand_preview(&request.text, &captures)
    });
    proto::TerminalLinkPreview { text }
}

pub(crate) fn report(request: proto::ReportLinkRules) {
    const KEY: &str = "config-link-rules";
    if request.problem.is_empty() {
        problems::clear_problem(KEY, "accepted");
    } else {
        problems::raise_problem(KEY, Severity::Warning, &request.problem);
    }
}
