//! What the usage records say of a plugin's action or command once it has run (`[telemetry]`). Recorded by
//! the daemon that runs it, so one carried here from another machine is recorded once.

use std::time::Instant;

use zeno_core::telemetry::TelemetryEvent;
use zeno_core::telemetry::event::{
    self, ActionRef, ActionSource, CommandRef, FlagName, MOST_NAMES, MintedPaneId, Outcome,
    PluginItemName, PluginName,
};
use zeno_lua::Runtime;
use zeno_lua::runtime::Caller;

use super::commands::Invocation;
use crate::clock;

/// The status a plugin command exits with when its command line does not read.
const UNREADABLE: i32 = 2;

/// A run to record when it ends, which for a handler that waits is after its request was taken.
#[derive(Debug)]
pub(super) enum Used {
    Action {
        action: ActionRef,
        source: ActionSource,
    },
    Command {
        command: CommandRef,
        /// None when the command line did not read.
        flag_names: Option<Vec<FlagName>>,
        in_pane: bool,
        pane_id: Option<MintedPaneId>,
        started: Instant,
    },
}

/// How an action `caller` asked for is recorded as having been run. None for a person at a window:
/// the app records how they picked it.
pub(crate) fn source(caller: Caller) -> Option<ActionSource> {
    match caller {
        // A hover runs no action.
        Caller::Omni | Caller::Key | Caller::Hover => None,
        Caller::Plugin => Some(ActionSource::Plugin),
        Caller::Cli | Caller::Api => Some(ActionSource::Api),
        Caller::Canvas => Some(ActionSource::CanvasBridge),
        Caller::Link => Some(ActionSource::Link),
    }
}

impl Used {
    /// None for an id no plugin registers, which can be any text at all.
    pub(super) fn action(runtime: &Runtime, id: &str, caller: Caller) -> Option<Used> {
        let source = source(caller)?;
        let registered = runtime.actions().into_iter().find(|action| action.id == id)?;
        Some(Used::Action { action: ActionRef::of_plugin(&registered.id)?, source })
    }

    /// None for a command typed at no command line, and for a word no plugin registers, which can
    /// be any text at all. `runs_here` says whether this daemon has a pane by the id given.
    pub(super) fn command(
        runtime: &Runtime,
        asked: &Invocation,
        runs_here: impl Fn(&str) -> bool,
    ) -> Option<Used> {
        if !matches!(asked.caller, Caller::Cli) {
            return None;
        }
        let (name, words) = asked.argv.split_first()?;
        let spec = runtime.commands().into_iter().find(|spec| spec.name == *name)?;
        let flag_names = spec.flags_named(words).map(|mut names| {
            if asked.json && !names.contains(&"json") {
                names.push("json");
            }
            names.into_iter().filter_map(FlagName::new).take(MOST_NAMES).collect()
        });
        let pane = asked.caller_pane.as_deref();
        Some(Used::Command {
            command: CommandRef::Plugin {
                plugin: PluginName::new(spec.plugin.as_str())?,
                command: PluginItemName::new(&spec.name)?,
            },
            flag_names,
            in_pane: pane.is_some(),
            pane_id: pane.filter(|pane| runs_here(pane)).and_then(MintedPaneId::new),
            started: clock::machine_now(),
        })
    }

    /// The record of a run that ended with the status `exit`.
    pub(super) fn ended(self, exit: i32) -> TelemetryEvent {
        match self {
            Used::Action { action, source } => TelemetryEvent::Action {
                action,
                source,
                outcome: Some(if exit == 0 { Outcome::Ok } else { Outcome::Refused }),
                pane_kind: None,
            },
            Used::Command { command, flag_names, in_pane, pane_id, started } => {
                let usage_error = flag_names.is_none() || exit == UNREADABLE;
                TelemetryEvent::CliCommand {
                    command,
                    flag_names: flag_names.filter(|_| !usage_error).unwrap_or_default(),
                    usage_error,
                    blocking: false,
                    in_pane,
                    pane_id,
                    caller: event::Caller::Unknown,
                    harness: None,
                    exit_code: exit,
                    duration_ms: u64::try_from(
                        clock::machine_now().duration_since(started).as_millis(),
                    )
                    .unwrap_or(u64::MAX),
                }
            }
        }
    }
}
