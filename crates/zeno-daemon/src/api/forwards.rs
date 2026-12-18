//! `forward.add` to `forward.open`: a program's SSH forwards on the daemon that holds the links.

use api::forward_request::Request as Asked;
use zeno_api as api;
use zeno_lua::forward::ForwardChange;
use zeno_lua::host::{Guards, Intent};
use zeno_verbs::{Ending, Reason};

use super::{Caller, NO_SUCH_REQUEST, intents, refused};
use crate::session::Shared;

pub(super) fn handle(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::ForwardRequest,
) {
    let (operation, change) = match asked.request {
        Some(Asked::Add(api::AddForward { operation, machine, reverse, listen, to })) => {
            (operation, Ok(ForwardChange::Add { machine, reverse, listen, to }))
        }
        Some(Asked::Remove(api::RemoveForward { operation, id })) => {
            (operation, Ok(ForwardChange::Remove { id }))
        }
        Some(Asked::Open(api::OpenForward { operation, pane, port })) => {
            let port = port.map(|port| {
                let fits = u16::try_from(port).ok().filter(|port| *port != 0);
                fits.ok_or_else(|| format!("{port} is no TCP port; nothing was forwarded"))
            });
            (operation, port.transpose().map(|port| ForwardChange::Open { pane, port }))
        }
        Some(Asked::List(api::ListForwards { machine })) => {
            let machine = (!machine.is_empty()).then_some(machine);
            let answer = match crate::verbs::forward::list(shared, machine.as_deref()) {
                Ok(forwards) => api::Answer {
                    correlation,
                    outcome: api::Outcome::Done.into(),
                    detail: Some(api::answer::Detail::Forwards(api::Forwards { forwards })),
                    ..api::Answer::default()
                },
                Err(reason) => {
                    let refusal = intents::refusal_for(&Ending::refused(reason));
                    refused(correlation, refusal, Reason::as_str(reason))
                }
            };
            return shared.api.answer(caller.connection, answer);
        }
        None => {
            let answer = refused(correlation, api::Refusal::Unsupported, NO_SUCH_REQUEST);
            return shared.api.answer(caller.connection, answer);
        }
    };
    let intent = change.map(|change| Intent::Forward { change, guards: Guards::default() });
    intents::under_operation(shared, caller, correlation, &operation, intent);
}
