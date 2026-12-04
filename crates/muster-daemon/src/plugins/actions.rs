//! Action calls from the control protocol and the public API.

use muster_api as api;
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
    pub(crate) caller: Caller,
    pub(crate) cause: Option<Cause>,
}

impl From<proto::RunPluginAction> for Invocation {
    fn from(asked: proto::RunPluginAction) -> Self {
        let caller = match asked.caller() {
            proto::PluginCaller::Omni => Caller::Omni,
            proto::PluginCaller::Key => Caller::Key,
            proto::PluginCaller::Cli | proto::PluginCaller::Unspecified => Caller::Cli,
        };
        Self {
            action: asked.action,
            args_json: asked.args_json,
            pane: asked.pane,
            caller,
            cause: None,
        }
    }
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
        Ok(call)
    }
}

pub(crate) fn control(shared: &Shared, mut asked: Invocation) -> Reply {
    if let Some(pane) = &asked.pane {
        let name = shared.lock().resolve_pane_name(pane);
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
    let answer = shared.plugins.ask(Asked::RunAction(asked));
    if answer.reason == super::ASK_TIMED_OUT {
        return Reply::refused(format!("{}{}", proto::PLUGIN_ACTION_UNKNOWN, answer.reason));
    }
    answer
}

pub(super) fn outcome(outcome: Outcome) -> proto::PluginActionOutcome {
    let json = outcome.json.map(|json| json.to_string());
    if outcome.stdout.len() + outcome.stderr.len() + json.as_ref().map_or(0, String::len)
        > ACTION_BYTES
    {
        return proto::PluginActionOutcome {
            exit: 1,
            stderr: "the plugin action's output exceeds 1 MiB".to_string(),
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

pub(super) fn describe(spec: ActionSpec) -> proto::PluginActionSpec {
    let pane = match spec.pane {
        PaneUse::None => proto::PluginPaneUse::None,
        PaneUse::Optional => proto::PluginPaneUse::Optional,
        PaneUse::Required => proto::PluginPaneUse::Required,
    };
    let args = spec.args.into_iter().map(describe_param).collect();
    proto::PluginActionSpec { id: spec.id, title: spec.title, pane: pane.into(), args }
}

pub(super) fn describe_param(param: Param) -> proto::PluginParam {
    proto::PluginParam {
        name: param.name,
        r#type: param.kind.as_str().to_string(),
        values: param.values,
        required: param.required,
        default_json: param.default.map(|json| json.to_string()),
        help: param.help,
    }
}
