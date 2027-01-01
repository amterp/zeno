//! Reopening a closed pane for a verb, on the daemon it closed on. With the keyboard asked for,
//! the workstation's daemon has that daemon reopen it and then focuses it.

use std::sync::Arc;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_verbs::{Detail, Ending, Reason, UseId};

use super::carry::Carried;
use super::{By, Verbs, far, workspace};
use crate::session::{self, Reply, Shared};

/// Where a pane to reopen closed.
pub(super) enum ClosedOn {
    Here,
    /// The machine a link calls this.
    Linked(String),
    /// A machine was named, and no link reaches one by that name.
    UnknownMachine(String),
}

/// Finds the daemon `pane` closed on: `machine` when it is given, and otherwise the one that
/// remembers closing it. `asked_by` is the machine the verb came from, which a callsign several
/// machines know means first, and which is asked when none is known to remember the pane.
pub(super) fn closed_on(
    shared: &Shared,
    pane: &str,
    machine: Option<&str>,
    asked_by: Option<&str>,
) -> ClosedOn {
    let linked = &shared.api.linked;
    if let Some(machine) = machine.filter(|machine| !machine.is_empty()) {
        if machine == shared.api.source().daemon {
            return ClosedOn::Here;
        }
        return match linked.machine(machine).or_else(|| linked.named(machine)) {
            Some(reaching) => ClosedOn::Linked(reaching.peer.name),
            None if far::reaches(shared, machine) => ClosedOn::Linked(machine.to_string()),
            None => ClosedOn::UnknownMachine(machine.to_string()),
        };
    }
    if let Some(asked_by) = asked_by.filter(|name| linked.remembers_closed(name, pane)) {
        return ClosedOn::Linked(asked_by.to_string());
    }
    // A statement of its own, so the session is let go before the links are read.
    let here = shared.lock().remembers_closed(pane);
    if here {
        return ClosedOn::Here;
    }
    let owner =
        linked.owner(pane).map(|reaching| reaching.peer.name).or_else(|| linked.closed_as(pane));
    owner.or_else(|| asked_by.map(str::to_string)).map_or(ClosedOn::Here, ClosedOn::Linked)
}

/// Reopens the pane on a thread of its own, since what ran in it is given seconds to end.
pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    by: &By,
    pane: &str,
    machine: Option<&str>,
    focus: bool,
) -> Carried {
    let work = {
        let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
        let (pane, machine, from) =
            (pane.to_string(), machine.map(str::to_string), by.from.clone());
        move || {
            let ending = if focus {
                let closed_on = closed_on(&shared, &pane, machine.as_deref(), from.as_deref());
                workspace::reopen_and_focus(&shared, &pane, closed_on)
                    .unwrap_or_else(|ending| ending)
            } else {
                let (reply, ran) = session::reopen_here(&shared, session::asking_back(&pane));
                reopened(&pane, reply, ran)
            };
            verbs.ended(use_id, ending);
        }
    };
    match std::thread::Builder::new().name("verb reopen".to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        Err(error) => {
            let why = format!("no thread to reopen the pane on: {error}");
            Carried::Ended(reopened(pane, Reply::refused(why), false))
        }
    }
}

fn reopened(pane: &str, reply: Reply, ran: bool) -> Ending {
    if let Some(proto::answer::Detail::Reopened(back)) = reply.detail.as_deref() {
        return Ending::done()
            .with(Detail::Made { pane: back.pane.clone(), callsign: back.callsign.clone() });
    }
    log::info(
        "verb.refused",
        fields! { "verb" => "reopen", "pane" => pane, "ran" => ran, "why" => reply.reason.clone() },
    );
    let ending = match reply.outcome {
        _ if ran => Ending::unknown(Reason::Interrupted),
        proto::Outcome::NotThere => Ending::refused(Reason::NoPane),
        _ => Ending::refused(Reason::Cannot),
    };
    ending.with(Detail::Explanation { message: reply.reason })
}
