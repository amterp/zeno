//! Action calls from the control protocol and the public API.

use muster_api as api;
use muster_core::plugin_action::ActionTab;
use muster_daemon_proto as proto;
use muster_lua::command::{ActionSpec, PaneUse, Param};
use muster_lua::runtime::{Call, Caller, Outcome};

use super::Asked;
use crate::api::Cause;
use crate::session::{Reply, Shared};

const ACTION_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Invocation {
    pub(crate) action: String,
    pub(crate) args_json: String,
    pub(crate) pane: Option<String>,
    pub(crate) caller_pane: Option<String>,
    pub(crate) tab: Option<ActionTab>,
    pub(crate) caller: Caller,
    /// A person at a window asked, so the handler may ask them.
    pub(crate) interactive: bool,
    pub(crate) cause: Option<Cause>,
    /// The control connection that asked, which is shown what the handler asks the person. An
    /// action run for anything else cannot ask.
    pub(crate) connection: Option<u64>,
}

impl From<proto::RunPluginAction> for Invocation {
    fn from(asked: proto::RunPluginAction) -> Self {
        let caller = caller(asked.caller());
        Self {
            action: asked.action,
            args_json: asked.args_json,
            pane: asked.pane,
            caller_pane: asked.caller_pane,
            tab: asked.tab.map(Into::into),
            caller,
            interactive: person_at_window(caller),
            cause: None,
            connection: None,
        }
    }
}

/// Who called, as the daemon protocol says it.
pub(crate) fn caller(said: proto::PluginCaller) -> Caller {
    match said {
        proto::PluginCaller::Omni => Caller::Omni,
        proto::PluginCaller::Key => Caller::Key,
        proto::PluginCaller::Api => Caller::Api,
        proto::PluginCaller::Plugin => Caller::Plugin,
        proto::PluginCaller::Cli | proto::PluginCaller::Unspecified => Caller::Cli,
    }
}

pub(crate) fn said(caller: Caller) -> proto::PluginCaller {
    match caller {
        Caller::Omni => proto::PluginCaller::Omni,
        Caller::Key => proto::PluginCaller::Key,
        Caller::Cli => proto::PluginCaller::Cli,
        Caller::Api => proto::PluginCaller::Api,
        Caller::Plugin => proto::PluginCaller::Plugin,
    }
}

/// Whether `caller` is a person at a window: the omni bar or a key, and nothing else.
pub(crate) fn person_at_window(caller: Caller) -> bool {
    matches!(caller, Caller::Omni | Caller::Key)
}

impl Invocation {
    pub(crate) fn call(&self) -> Result<Call, Reply> {
        if self.action.is_empty() || self.action.len() > 128 {
            return Err(Reply::refused("an action name must be 1 to 128 bytes"));
        }
        if self.args_json.len() > ACTION_BYTES {
            return Err(Reply::refused("action arguments exceed 1 MiB"));
        }
        let mut call = Call::from(self.caller);
        if !self.args_json.is_empty() {
            call.args = serde_json::from_str(&self.args_json).map_err(|error| {
                Reply::refused(format!("action arguments need a JSON object: {error}"))
            })?;
        }
        call.pane.clone_from(&self.pane);
        call.caller_pane.clone_from(&self.caller_pane);
        call.tab.clone_from(&self.tab);
        call.interactive = self.interactive;
        Ok(call)
    }
}

pub(crate) fn control(shared: &Shared, mut asked: Invocation) -> Reply {
    if let Some(tab) = &asked.tab {
        if !asked.interactive || asked.pane.is_some() || tab.daemon.as_str().is_empty() {
            return Reply::refused("a tab action needs a window and a tab with a daemon");
        }
        if !shared.lock().holds_tab(tab.id.as_str()) {
            return Reply::not_there(format!("no tab {} on this daemon", tab.id));
        }
    }
    if let Some(pane) = &asked.pane {
        // A pane another machine runs is carried there, even where this daemon can name it.
        let name = {
            let session = shared.lock();
            session.resolve_pane_name(pane).and_then(|name| {
                if session.runs(&name) {
                    Ok(name)
                } else {
                    Err(Reply::not_there(format!("no pane {name} on this daemon")))
                }
            })
        };
        match name {
            Ok(name) => asked.pane = Some(name),
            Err(reason) => {
                let Some(answer) = crate::api::carry_plugin_action(shared, &asked) else {
                    return reason;
                };
                if answer.outcome() == api::Outcome::Unknown {
                    return Reply::refused(format!(
                        "{}{}",
                        proto::PLUGIN_ACTION_UNKNOWN,
                        answer.reason
                    ));
                }
                match answer.detail {
                    Some(api::answer::Detail::PluginActionOutcome(outcome)) => {
                        return Reply {
                            detail: Some(Box::new(proto::answer::Detail::PluginActionOutcome(
                                proto::PluginActionOutcome {
                                    stdout: outcome.stdout,
                                    stderr: outcome.stderr,
                                    exit: outcome.exit,
                                    json: outcome.json,
                                },
                            ))),
                            ..Reply::done()
                        };
                    }
                    _ => return Reply::refused(answer.reason),
                }
            }
        }
    }
    if asked.interactive
        && let Some(connection) = asked.connection
    {
        shared.plugins.may_ask_over(connection);
    }
    ask(shared, Asked::RunAction(asked))
}

/// Runs an action, or resumes one with the person's answer. One the plugins' thread does not
/// answer in time may still run, so it is reported as unknown rather than refused.
pub(crate) fn ask(shared: &Shared, asked: Asked) -> Reply {
    let answer = shared.plugins.ask(asked);
    if super::answer_timed_out(&answer.reason) {
        return Reply::refused(format!("{}{}", proto::PLUGIN_ACTION_UNKNOWN, answer.reason));
    }
    answer
}

pub(super) fn outcome(outcome: Outcome) -> proto::PluginActionOutcome {
    outcome_within(outcome, ACTION_BYTES, "the plugin action's output exceeds 1 MiB")
}

/// What a script given to the daemon ran to. The runtime cuts what a script prints at 1 MiB
/// and says so in a line after it, so the whole answer gets room for that and for what the
/// script returned.
pub(super) fn script_outcome(outcome: Outcome) -> proto::PluginActionOutcome {
    outcome_within(outcome, 4 * ACTION_BYTES, "what the script printed and returned exceeds 4 MiB")
}

fn outcome_within(
    outcome: Outcome,
    most_bytes: usize,
    too_much: &str,
) -> proto::PluginActionOutcome {
    let json = outcome.json.map(|json| json.to_string());
    if outcome.stdout.len() + outcome.stderr.len() + json.as_ref().map_or(0, String::len)
        > most_bytes
    {
        return proto::PluginActionOutcome {
            exit: 1,
            stderr: too_much.to_string(),
            ..Default::default()
        };
    }
    proto::PluginActionOutcome {
        stdout: outcome.stdout,
        stderr: outcome.stderr,
        exit: outcome.exit,
        json,
    }
}

pub(super) fn prompt(prompt: muster_lua::prompt::Prompt) -> proto::PluginPrompt {
    use muster_lua::prompt::Kind;
    use proto::plugin_prompt::Asks;
    proto::PluginPrompt {
        id: prompt.id,
        plugin: prompt.plugin.to_string(),
        title: prompt.asks.title,
        asks: Some(match prompt.asks.kind {
            Kind::Pick { options } => Asks::Pick(proto::PluginPick { options }),
            Kind::Input { placeholder } => Asks::Input(proto::PluginInput { placeholder }),
        }),
    }
}

pub(super) fn describe(spec: ActionSpec) -> proto::PluginActionSpec {
    let pane = match spec.pane {
        PaneUse::None => proto::PluginPaneUse::None,
        PaneUse::Optional => proto::PluginPaneUse::Optional,
        PaneUse::Required => proto::PluginPaneUse::Required,
    };
    let args = spec.args.into_iter().map(describe_param).collect();
    proto::PluginActionSpec {
        id: spec.id,
        title: spec.title,
        pane: pane.into(),
        args,
        interactive: spec.interactive,
        menus: Some(proto::PluginActionStrings {
            values: spec.menus.into_iter().map(|menu| menu.as_str().to_owned()).collect(),
        }),
        when: spec.when.map(Into::into),
        run_on: Some(spec.run_on.as_str().to_owned()),
    }
}

pub(super) fn describe_param(param: Param) -> proto::PluginParam {
    proto::PluginParam {
        name: param.name,
        r#type: param.kind.as_str().to_string(),
        values: param.values,
        required: param.required,
        default_json: param.default.map(|json| json.to_string()),
        help: param.help,
        repeatable: param.repeatable,
        variadic: param.variadic,
    }
}
