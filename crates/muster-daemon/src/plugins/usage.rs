//! What the usage records say of a plugin's action once it has run (`[telemetry]`). Recorded by
//! the daemon that runs it, so one carried here from another machine is recorded once.

use muster_core::telemetry::TelemetryEvent;
use muster_core::telemetry::event::{ActionRef, ActionSource, Outcome};
use muster_lua::Runtime;
use muster_lua::runtime::Caller;

/// A run to record when it ends, which for a handler that waits is after its request was taken.
#[derive(Debug)]
pub(super) enum Used {
    Action { action: ActionRef, source: ActionSource },
}

/// How an action `caller` asked for is recorded as having been run. None for a person at a window:
/// the app records how they picked it.
pub(crate) fn source(caller: Caller) -> Option<ActionSource> {
    match caller {
        Caller::Omni | Caller::Key => None,
        Caller::Plugin => Some(ActionSource::Plugin),
        Caller::Cli | Caller::Api => Some(ActionSource::Api),
    }
}

impl Used {
    /// None for an id no plugin registers, which can be any text at all.
    pub(super) fn action(runtime: &Runtime, id: &str, caller: Caller) -> Option<Used> {
        let source = source(caller)?;
        let registered = runtime.actions().into_iter().find(|action| action.id == id)?;
        Some(Used::Action { action: ActionRef::of_plugin(&registered.id)?, source })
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
        }
    }
}
