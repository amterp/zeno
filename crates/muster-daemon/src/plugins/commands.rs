use muster_api as api;
use muster_daemon_proto as proto;
use muster_lua::command::{CommandSpec, RunsOn};
use muster_lua::runtime::{Call, Caller};

use super::{Asked, actions, answer_timed_out};
use crate::api::Cause;
use crate::session::{Reply, Shared};

const COMMAND_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Invocation {
    pub(crate) argv: Vec<String>,
    pub(crate) cwd: String,
    pub(crate) caller_pane: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) json: bool,
    pub(crate) caller: Caller,
    pub(crate) cause: Option<Cause>,
}

impl From<proto::RunPluginCommand> for Invocation {
    fn from(asked: proto::RunPluginCommand) -> Self {
        Self {
            argv: asked.argv,
            cwd: asked.cwd,
            caller_pane: asked.pane,
            target: None,
            json: asked.json,
            caller: Caller::Cli,
            cause: None,
        }
    }
}

impl Invocation {
    pub(crate) fn validate(&self) -> Result<(), Reply> {
        let bytes = self.argv.iter().map(String::len).sum::<usize>();
        if self.argv.len() > 4096 || bytes.saturating_add(self.cwd.len()) > COMMAND_BYTES {
            return Err(Reply::refused("plugin command arguments exceed their limit"));
        }
        Ok(())
    }

    pub(crate) fn call(&self) -> Call {
        Call {
            pane: self.caller_pane.clone(),
            caller_pane: self.caller_pane.clone(),
            cwd: Some(self.cwd.clone()),
            command_pane: self.target.clone(),
            json: self.json,
            ..Call::from(self.caller)
        }
    }
}

pub(crate) fn resolve(
    shared: &Shared,
    asked: &mut Invocation,
    own_only: bool,
) -> Result<(), Reply> {
    asked.validate()?;
    if own_only {
        if asked.target.is_none() {
            return Err(Reply::refused("a linked daemon must name a pane owned here"));
        }
        return check_local_target(shared, asked);
    }
    if asked.target.is_some() {
        return Ok(());
    }
    let resolved = |pane: &str| {
        let linked = shared.api.linked.pane_records();
        shared.lock().resolve_plugin_pane(pane, &linked)
    };
    match shared.plugins.command_target(&asked.argv, asked.caller_pane.as_deref())? {
        RunsOn::Receiver => {}
        RunsOn::DaemonOf(pane) => asked.target = Some(resolved(&pane)?),
        RunsOn::CallersDaemon => {
            let Some(caller) = &asked.caller_pane else { return Ok(()) };
            let pane = resolved(caller)?;
            if !shared.lock().runs(&pane) {
                return Err(Reply::refused(format!(
                    "this command runs on the daemon that owns the pane it is called from, and \
                     {caller} is not on this one; nothing was run. Send the command to the daemon \
                     that owns {caller}"
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn control(shared: &Shared, mut asked: Invocation) -> Reply {
    if let Err(reply) = resolve(shared, &mut asked, false) {
        return reply;
    }
    if let Some(answer) = crate::api::carry_plugin_command(shared, &asked) {
        return match answer.detail {
            Some(api::answer::Detail::PluginCommandOutcome(outcome)) => Reply {
                detail: Some(Box::new(proto::answer::Detail::PluginCommandOutcome(
                    proto::PluginActionOutcome {
                        stdout: outcome.stdout,
                        stderr: outcome.stderr,
                        exit: outcome.exit,
                        json: outcome.json,
                    },
                ))),
                ..Reply::done()
            },
            _ if answer.outcome() == api::Outcome::Unknown => unknown(&answer.reason),
            _ => Reply::refused(answer.reason),
        };
    }
    if let Err(reply) = check_local_target(shared, &asked) {
        return reply;
    }
    let answer = shared.plugins.ask(Asked::RunCommand(asked));
    if answer_timed_out(&answer.reason) { unknown(&answer.reason) } else { answer }
}

pub(crate) fn check_local_target(shared: &Shared, asked: &Invocation) -> Result<(), Reply> {
    if let Some(target) = &asked.target
        && !shared.lock().runs(target)
    {
        return Err(Reply::not_there(format!("no pane {target} on this daemon")));
    }
    Ok(())
}

fn unknown(reason: &str) -> Reply {
    Reply::refused(format!("{}{reason}", proto::PLUGIN_ACTION_UNKNOWN))
}

pub(super) fn describe(spec: CommandSpec) -> proto::PluginCommandSpec {
    proto::PluginCommandSpec {
        name: spec.name,
        plugin: spec.plugin.to_string(),
        summary: spec.summary,
        flags: spec.flags.into_iter().map(actions::describe_param).collect(),
        args: spec.args.into_iter().map(actions::describe_param).collect(),
        subcommands: spec.subcommands.into_iter().map(describe).collect(),
    }
}
