use std::sync::Arc;

use prost::Message;
use zeno_core::Severity;
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::intent::{PluginActionStep, PluginLinkClick, Refusal};
use zeno_core::link_rules::{self, MAX_ACTION_ARGS_BYTES, OrderedRule, Target, Template};
use zeno_core::mirror::backend::PaneId;

use crate::proto::{self, terminal_link_click::Match};

use super::{
    Backend, SESSION, SETTINGS, Session, WindowId, poison, problems, startup, workspace_sync,
};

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
        } else if !settings.link_rules_generation.is_empty()
            && let Some((_, backend)) = workstation(&session)
        {
            let supports_rules = backend.follower.connection().control().is_none_or(|control| {
                control.welcome().protocol.unwrap_or_default().minor
                    >= zeno_daemon_proto::version::PLUGIN_LINK_RULES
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
                    None if session.link_rules_candidate.is_some() => {
                        return session.link_rules_candidate.clone();
                    }
                    None => {}
                }
            }
        }
    }
    let rules = if refusal.is_empty() {
        match link_rules::ordered(&session.link_rules, &plugins) {
            Ok(rules) => rules.iter().map(write_rule).collect(),
            Err(problem) => {
                refusal = problem;
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let previous = session.link_rules_candidate.as_ref();
    let mut candidate = proto::TerminalLinkRules {
        revision: previous.map_or(0, |rules| rules.revision),
        rules,
        failures,
        refusal,
    };
    if previous != Some(&candidate) {
        candidate.revision += 1;
        session.link_rules_candidate = Some(candidate.clone());
    }
    Some(candidate)
}

fn write_rule(rule: &OrderedRule<'_>) -> proto::TerminalLinkRule {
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
        overlay_preview: false,
        pin: false,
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

pub(crate) fn clicked_terminal(
    window: WindowId,
    daemon: &str,
    pane: &str,
) -> Result<PaneKey, String> {
    let key = PaneKey::new(&DaemonId::new(daemon), &PaneId::new(pane));
    let session = poison::lock(&SESSION, "session");
    let backend = session.backends.get(&key.daemon).ok_or("the terminal's daemon has detached")?;
    poison::lock(&backend.mirror, "mirror")
        .pane(&key.pane)
        .ok_or("the clicked terminal has closed")?
        .require_terminal()?;
    if !session.can_act_on(window, &key) {
        return Err("the clicked terminal is no longer in this window".into());
    }
    Ok(key)
}

pub(crate) fn expand_click(template: String, matched: &Match) -> Result<Option<String>, String> {
    if !super::open_urls_allowed() {
        return Err("open_urls is set to deny in config.toml".into());
    }
    Ok(Template::url(template).ok().and_then(|template| {
        let captures: Vec<_> =
            matched.captures.iter().take(9).map(|capture| capture.value.as_deref()).collect();
        template.expand(&matched.text, &captures)
    }))
}

pub(crate) fn run_action(
    clicked: PaneKey,
    action: &str,
    matched: Match,
) -> Result<(DaemonId, PluginActionStep), Refusal> {
    if action.starts_with("core.") {
        return Err(Refusal::Declined("terminal link rules run plugin actions only".into()));
    }
    if matched.encoded_len() > MAX_ACTION_ARGS_BYTES {
        return Err(Refusal::Declined("a link action's arguments exceed 64 KiB".into()));
    }
    let (workstation, channel) = {
        let session = poison::lock(&SESSION, "session");
        let (daemon, backend) = workstation(&session)
            .ok_or_else(|| Refusal::Declined("the workstation daemon is not attached".into()))?;
        (daemon.clone(), Arc::clone(&backend.channel))
    };
    workspace_sync::caught_up();
    let step = channel.run_plugin_link(
        action,
        PluginLinkClick {
            pane: clicked.pane,
            daemon: clicked.daemon,
            text: matched.text,
            captures: matched.captures.into_iter().map(|capture| capture.value).collect(),
        },
    )?;
    Ok((workstation, step))
}

pub(crate) fn report(problem: &str) {
    const KEY: &str = "config-link-rules";
    if problem.is_empty() {
        problems::clear_problem(KEY, "accepted");
    } else {
        problems::raise_problem(KEY, Severity::Warning, problem);
    }
}
