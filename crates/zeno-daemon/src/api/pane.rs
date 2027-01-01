//! `pane.new`: a pane made for a program, under an operation id (`crate::operations`).
//!
//! The pane is composed as `zeno pane new` composes one with no window
//! (`zeno_daemon_proto::making`) and started through the session's own create, so the API and
//! the CLI make the same pane from the same ask. What the operation came to depends on which side
//! of the command's exec a failure fell: before it nothing ran, and the operation is forgotten so
//! that the client may ask again; after it the command may have done something, and the
//! operation is remembered as uncertain so that no retry runs it a second time.

pub(super) mod canvas;

use std::convert::Infallible;
use std::path::Path;

use prost::Message;
use zeno_api as api;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto::{self as proto, making};
use zeno_lua::host::NewPaneType;

use super::hub::Reach;
use super::{Caller, refused};
use crate::api::Cause;
use crate::clock;
use crate::operations::{self, Begun, CarriedOut};
use crate::persist::Made;
use crate::session::{self, Handled, Session, Shared, Starting};
use crate::test_hold;
use crate::verbs::opens_on;

/// Lets a debug build hold a pane between its command starting and its placement during a test.
const HOLD_STARTED_PANE: &str = "ZENO_DAEMON_API_HOLD_STARTED_PANE";
const UNCERTAIN_STARTED_PANE: &str = "a request with this operation id started its pane's command, and the pane was then \
     lost, so whether the command did anything is unknown. Asking again with this id \
     never runs it again; a new id does";

pub(super) fn new(shared: &Shared, caller: &Caller, correlation: String, asked: &api::NewPane) {
    if has_placement(asked) {
        if caller.reach != Reach::Linked {
            shared.api.answer(
                caller.connection,
                refused(correlation, api::Refusal::Unsupported, super::NO_SUCH_REQUEST),
            );
            return;
        }
        super::intents::new_pane(shared, caller, correlation, asked);
        return;
    }
    let operation = Operation {
        client: &caller.client,
        id: &asked.operation,
        cause: Cause { connection: caller.connection, correlation },
    };
    let answer = made(shared, caller, &operation, asked).unwrap_or_else(|answer| *answer);
    // Under a hold of the lock after the one the pane was placed under, as a control connection
    // answers: the work letting go of that one left on the pane's terminal is done, so the answer
    // means the pane is there.
    let _session = shared.lock();
    shared.api.answer(caller.connection, answer);
}

/// Sends a request for a new pane on to the other machine that its type opens on, and answers the
/// caller. False, having done nothing, for a request that names its machine or its parent, for a
/// pane that opens here, and for one with a place in the workspace, whose verb finds its machine.
///
/// What a type says can change before a program asks again, so where the request went is remembered
/// here, and a repeat goes there.
pub(super) fn sent_where_its_type_opens(
    shared: &Shared,
    caller: &Caller,
    request: &api::Request,
) -> bool {
    let Some(api::request::Request::Pane(api::PaneRequest {
        request: Some(api::pane_request::Request::New(asked)),
    })) = &request.request
    else {
        return false;
    };
    if caller.reach != Reach::Linked
        || has_placement(asked)
        || !asked.machine.is_empty()
        || !asked.helper_of.is_empty()
    {
        return false;
    }
    let remembered = {
        let session = shared.lock();
        session.pane_operations.carried_out(&caller.client, &asked.operation, clock::now_ms())
    };
    let to = match remembered {
        Some(CarriedOut::Here) => return false,
        Some(CarriedOut::By(daemon)) => daemon,
        None => {
            let typed = NewPaneType::read(asked.r#type.clone(), &asked.args_json).ok();
            let opens_on =
                typed.and_then(|typed| opens_on::machine_for(shared, None, None, &typed));
            match opens_on.filter(|daemon| *daemon != shared.api.source().daemon) {
                Some(daemon) => daemon,
                None => return false,
            }
        }
    };
    let operation = Operation {
        client: &caller.client,
        id: &asked.operation,
        cause: Cause { connection: caller.connection, correlation: request.correlation.clone() },
    };
    let answer = sent(shared, &operation, asked, to).unwrap_or_else(|answer| *answer);
    shared.api.answer(caller.connection, answer);
    true
}

/// Has the daemon `to` make the pane `asked` for, or the one that an earlier request with this
/// operation id was sent to.
fn sent(
    shared: &Shared,
    operation: &Operation<'_>,
    asked: &api::NewPane,
    to: String,
) -> Result<api::Answer, Box<api::Answer>> {
    operation.check_id("a new pane", "nothing was made")?;
    let (to, repeats) = {
        let mut session = shared.lock();
        let asked_for = operations::fingerprint(&asked.encode_to_vec());
        let (client, id) = (operation.client, operation.id);
        match session.pane_operations.send(client, id, asked_for, &to, clock::now_ms()) {
            Begun::SentTo(earlier) => (earlier, true),
            begun => {
                let undone = "nothing was made";
                answered(&mut session, operation, begun, undone, UNCERTAIN_STARTED_PANE)?;
                // Nothing is saved until the panes are back, so a stop before then would forget it.
                if session.restoring() {
                    operation.forget(&mut session);
                    let why = format!("the daemon is still restoring its panes; {undone}");
                    return Err(Box::new(operation.refused(api::Refusal::Unavailable, why)));
                }
                session.state_changed();
                (to, false)
            }
        }
    };
    let request = api::Request {
        correlation: operation.cause.correlation.clone(),
        request: Some(api::request::Request::Pane(api::PaneRequest {
            request: Some(api::pane_request::Request::New(api::NewPane {
                machine: to.clone(),
                ..asked.clone()
            })),
        })),
    };
    let connection = operation.cause.connection;
    let answer = shared.api.linked.machine(&to).map(|reaching| {
        super::carrying::carry(connection, operation.client, request, "pane.new", &reaching)
    });
    let answer = match answer {
        Some(answer) if !repeats || answer.outcome() != api::Outcome::NotSent => answer,
        None if !repeats => operation.refused(api::Refusal::NotFound, no_such_machine(shared, &to)),
        _ => unknown(
            operation.cause.correlation.clone(),
            &format!(
                "an earlier request with this operation id was sent to the machine {to}, which \
                 cannot be asked now, so whether it made the pane is unknown; ask again with the \
                 same id once that machine is connected"
            ),
        ),
    };
    let mut session = shared.lock();
    match &answer.detail {
        _ if answer.outcome() == api::Outcome::Unknown => {
            session.pane_operations.uncertain(operation.client, operation.id);
        }
        Some(api::answer::Detail::Made(made)) => {
            let made = Made { pane: made.pane.clone(), callsign: made.callsign.clone() };
            session.pane_operations.done(operation.client, operation.id, made);
        }
        _ => operation.forget(&mut session),
    }
    session.state_changed();
    Ok(answer)
}

fn no_such_machine(shared: &Shared, machine: &str) -> String {
    let this = shared.api.source().daemon;
    format!("this daemon is {this} and answers for no machine {machine}; nothing was made")
}

pub(super) fn has_placement(asked: &api::NewPane) -> bool {
    asked.tab.is_some()
        || asked.window.is_some()
        || asked.split.is_some()
        || asked.floating.is_some()
        || asked.scope.is_some()
        || asked.rect.is_some()
        || asked.minimized.is_some()
        || asked.beside.is_some()
        || asked.ratio.is_some()
}

/// Makes the pane `asked` for, answering that it did, or answers why it did not.
fn made(
    shared: &Shared,
    caller: &Caller,
    operation: &Operation<'_>,
    asked: &api::NewPane,
) -> Result<api::Answer, Box<api::Answer>> {
    checked(shared, operation, asked)?;
    let mut session = shared.lock();
    let asked_for = operations::fingerprint(&asked.encode_to_vec());
    begun(&mut session, operation, asked_for, "nothing was made", UNCERTAIN_STARTED_PANE)?;
    let (mut starting, pane) = match starting(&mut session, caller, operation, asked) {
        Ok(starting) => starting,
        Err(refusal) => {
            operation.forget(&mut session);
            return Err(refusal);
        }
    };
    drop(session);

    // Outside the lock, as a control connection starts a pane: starting waits for the process
    // to change directory and exec.
    let started = starting.start();
    let ran = matches!(started, Ok(Some(_)));
    if ran && cfg!(debug_assertions) && std::env::var_os(HOLD_STARTED_PANE).is_some() {
        test_hold::mark_and_wait(&shared.socket.path.with_extension("api-started.hold"));
    }
    let mut session = shared.lock();
    session.cause = Some(operation.cause.clone());
    let reply = session.started(*starting, started);
    session.cause = None;
    let correlation = operation.cause.correlation.clone();
    let answer = if reply.outcome == proto::Outcome::Done {
        let callsign = match reply.detail.as_deref() {
            Some(proto::answer::Detail::Created(created)) => created.callsign.clone(),
            _ => String::new(),
        };
        let made = Made { pane, callsign };
        session.pane_operations.done(operation.client, operation.id, made.clone());
        made_answer(correlation, api::Outcome::Done, made)
    } else if ran {
        session.pane_operations.uncertain(operation.client, operation.id);
        unknown(
            correlation,
            &format!(
                "the pane's command started, and then the pane was lost: {}. Whether the command \
                 did anything is unknown; asking again with this operation id never runs it \
                 again, and a new id does",
                reply.reason
            ),
        )
    } else {
        operation.forget(&mut session);
        refused(correlation, api::Refusal::Unspecified, reply.reason)
    };
    session.state_changed();
    Ok(answer)
}

/// Refuses what no daemon state could make right.
fn checked(
    shared: &Shared,
    operation: &Operation<'_>,
    asked: &api::NewPane,
) -> Result<(), Box<api::Answer>> {
    let refuse = |refusal, reason| Err(Box::new(operation.refused(refusal, reason)));
    operation.check_id("a new pane", "nothing was made")?;
    let this = shared.api.source().daemon;
    if !asked.machine.is_empty() && asked.machine != this {
        return refuse(api::Refusal::NotFound, no_such_machine(shared, &asked.machine));
    }
    if !asked.directory.is_empty() && !Path::new(&asked.directory).is_absolute() {
        return refuse(
            api::Refusal::Invalid,
            format!(
                "the directory {:?} is not an absolute path, and a daemon has no directory of \
                 the client's to resolve it against; nothing was made",
                asked.directory
            ),
        );
    }
    Ok(())
}

/// Begins the operation, which asks for what `asked_for` fingerprints, or answers a repeat of it.
/// `undone` says what a refusal leaves undone.
fn begun(
    session: &mut Session,
    operation: &Operation<'_>,
    asked_for: u64,
    undone: &str,
    uncertain: &str,
) -> Result<(), Box<api::Answer>> {
    let (client, id, now) = (operation.client, operation.id, clock::now_ms());
    let begun = session.pane_operations.begin(client, id, asked_for, now);
    answered(session, operation, begun, undone, uncertain)
}

/// Goes on with an operation that is new, or answers what was asked before.
fn answered(
    session: &mut Session,
    operation: &Operation<'_>,
    begun: Begun<Made>,
    undone: &str,
    uncertain: &str,
) -> Result<(), Box<api::Answer>> {
    let correlation = operation.cause.correlation.clone();
    // A repeat is answered from its record whatever the session is doing: refusing it while the
    // daemon hands over would say nothing happened of an operation that did.
    Err(Box::new(match begun {
        Begun::New => {
            let Some(why) = session.unavailable() else { return Ok(()) };
            operation.forget(session);
            operation.refused(api::Refusal::Unavailable, format!("{why}; {undone}"))
        }
        Begun::Done(made) => made_answer(correlation, api::Outcome::AlreadySo, made),
        // `sent` asks for one that was sent on, and never comes here with it.
        Begun::UnderWay | Begun::SentTo(_) => unknown(
            correlation,
            "a request with this operation id is still being carried out; ask again with the \
             same id for what it came to",
        ),
        Begun::Uncertain => unknown(correlation, uncertain),
        Begun::Reused => operation.refused(
            api::Refusal::OperationReused,
            format!(
                "the operation id {:?} was used for a different request in the last day; {undone}",
                operation.id
            ),
        ),
        Begun::Full => {
            log::warn(
                "daemon.api.operations_full",
                fields! {
                    "client" => operation.client,
                    "held" => operations::CAPACITY,
                    "impact" => "programs cannot make panes through the API until the oldest \
                                 operation is a day old",
                    "check" => "which program is making panes in such numbers",
                },
            );
            operation.refused(
                api::Refusal::Unavailable,
                format!(
                    "this daemon remembers {} operations from the last day, as many as it holds, \
                     and forgets none early; ask again later, {undone}",
                    operations::CAPACITY
                ),
            )
        }
    }))
}

/// `pane.reopen`: a closed pane brought back for a program, under an operation id as `pane.new`
/// makes one, through the session's own reopen, so the API and `zeno pane reopen` bring back the
/// same pane.
pub(super) fn reopen(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::ReopenPane,
) {
    let operation = Operation {
        client: &caller.client,
        id: &asked.operation,
        cause: Cause { connection: caller.connection, correlation },
    };
    let answer = reopened(shared, caller, &operation, asked).unwrap_or_else(|answer| *answer);
    let _session = shared.lock();
    shared.api.answer(caller.connection, answer);
}

/// `pane.reopenable`: what a reopen can bring back. Another machine's daemon is told only of this
/// one's, as it is of open panes.
pub(super) fn reopenable(shared: &Shared, caller: &Caller, correlation: String) {
    let mut panes = {
        let mut session = shared.lock();
        session.forget_expired_closed();
        session.api_reopenable_panes().panes
    };
    if caller.reach == Reach::Linked {
        panes.extend(shared.api.linked.reopenable());
    }
    panes.sort_by_key(|closed| std::cmp::Reverse(closed.closed_at_ms));
    let answer = api::Answer {
        correlation,
        outcome: api::Outcome::Done.into(),
        detail: Some(api::answer::Detail::Reopenable(api::ReopenablePanes { panes })),
        ..api::Answer::default()
    };
    shared.api.answer(caller.connection, answer);
}

fn reopened(
    shared: &Shared,
    caller: &Caller,
    operation: &Operation<'_>,
    asked: &api::ReopenPane,
) -> Result<api::Answer, Box<api::Answer>> {
    let refuse =
        |refusal, reason: &str| Err(Box::new(operation.refused(refusal, reason.to_string())));
    operation.check_id("a reopen", "nothing was reopened")?;
    if asked.pane.is_empty() {
        return refuse(
            api::Refusal::Invalid,
            "a reopen names the pane by its id or callsign; nothing was reopened",
        );
    }
    let this = shared.api.source().daemon;
    if !asked.machine.is_empty() && asked.machine != this {
        return refuse(
            api::Refusal::NotFound,
            &format!(
                "this daemon is {this} and answers for no machine {}; nothing was reopened",
                asked.machine
            ),
        );
    }
    // Without the machine, which says only how the request found this daemon, so that a repeat
    // that names it and one that does not are one operation. Apart from a new pane's: the two
    // requests' bytes could otherwise read alike.
    let unaddressed = api::ReopenPane { machine: String::new(), ..asked.clone() };
    let asked_for = operations::fingerprint(
        &[b"pane.reopen\0".as_slice(), &unaddressed.encode_to_vec()].concat(),
    );
    shared.await_manifests_to_resume();
    let mut session = shared.lock();
    begun(&mut session, operation, asked_for, "nothing was reopened", UNCERTAIN_STARTED_PANE)?;
    let reopen = session::asking_back(&asked.pane);
    let service = proto::request::Service::Pane(proto::PaneRequest {
        request: Some(proto::pane_request::Request::Reopen(reopen)),
    });
    session.cause = Some(operation.cause.clone());
    let handled = session.handle(service, &caller.outbox);
    session.cause = None;
    let starting = match handled {
        Handled::Start(_) | Handled::Reopen(_) => handled,
        Handled::Reply(reply) => {
            operation.forget(&mut session);
            let refusal = match reply.outcome {
                proto::Outcome::NotThere => api::Refusal::NotFound,
                _ => api::Refusal::Unspecified,
            };
            return Err(Box::new(operation.refused(refusal, reply.reason)));
        }
        other => unreachable!("a reopen is started or refused, never {other:?}"),
    };
    drop(session);

    let answer =
        session::carry_out(shared, starting, Some(&operation.cause), |session, reply, ran| {
            let correlation = operation.cause.correlation.clone();
            match reply.detail.as_deref() {
                Some(proto::answer::Detail::Reopened(reopened)) => {
                    let made =
                        Made { pane: reopened.pane.clone(), callsign: reopened.callsign.clone() };
                    session.pane_operations.done(operation.client, operation.id, made.clone());
                    made_answer(correlation, api::Outcome::Done, made)
                }
                _ if ran => {
                    session.pane_operations.uncertain(operation.client, operation.id);
                    unknown(
                        correlation,
                        &format!(
                            "the pane started again, and was then lost: {}. Whether its agent did \
                         anything meanwhile is unknown; the pane can be reopened again with a new \
                         operation id",
                            reply.reason
                        ),
                    )
                }
                _ => {
                    operation.forget(session);
                    refused(correlation, api::Refusal::Unspecified, reply.reason)
                }
            }
        });
    Ok(answer)
}

/// The pane's create, checked and its names reserved by the session's own create, with the
/// pane's id: or why it was refused, before anything ran.
fn starting(
    session: &mut Session,
    caller: &Caller,
    operation: &Operation<'_>,
    asked: &api::NewPane,
) -> Result<(Box<Starting>, String), Box<api::Answer>> {
    let mut drawn = Minter::new(Mint::Drawn);
    let minted = making::Minted { pane: drawn.pane().to_string(), tab: drawn.tab().to_string() };
    let held = |pane: &str| Ok::<_, Infallible>(session.held(pane));
    let create = match making::create(composed(asked), held, minted) {
        Ok(create) => create,
        Err(making::Unmade::NotHeld(pane)) => {
            let reason = format!("this daemon holds no pane {pane}; nothing was made");
            return Err(Box::new(operation.refused(api::Refusal::NotFound, reason)));
        }
        Err(making::Unmade::Lookup(never)) => match never {},
    };
    let pane = create.pane.clone();
    let service = proto::request::Service::Pane(proto::PaneRequest {
        request: Some(proto::pane_request::Request::Create(create)),
    });
    session.cause = Some(operation.cause.clone());
    let handled = session.handle(service, &caller.outbox);
    session.cause = None;
    match handled {
        Handled::Start(starting) => Ok((starting, pane)),
        Handled::Reply(reply) => {
            let refusal = match reply.outcome {
                proto::Outcome::NotThere => api::Refusal::NotFound,
                _ => super::intents::refusal_as(reply.refused_as),
            };
            Err(Box::new(operation.refused(refusal, reply.reason)))
        }
        other => unreachable!("a create is started or refused, never {other:?}"),
    }
}

/// The operation a request carries out, and who asked for it.
struct Operation<'a> {
    client: &'a str,
    id: &'a str,
    cause: Cause,
}

impl Operation<'_> {
    fn check_id(&self, request: &str, undone: &str) -> Result<(), Box<api::Answer>> {
        let reason = if self.id.is_empty() {
            format!("{request} needs an operation id, which makes asking again safe; {undone}")
        } else if let Err(why) = api::client_name::check(self.client) {
            format!("{why}; {undone}")
        } else {
            return Ok(());
        };
        Err(Box::new(self.refused(api::Refusal::Invalid, reason)))
    }

    /// Nothing was carried out, so the client may ask again under the same id.
    fn forget(&self, session: &mut Session) {
        session.pane_operations.forget(self.client, self.id);
    }

    fn refused(&self, refusal: api::Refusal, reason: String) -> api::Answer {
        refused(self.cause.correlation.clone(), refusal, reason)
    }
}

/// What `zeno pane new` would ask for this pane. A helper starts from its parent, in its
/// directory and hidden in the tab its helpers share, and is quiet unless asked otherwise, as
/// `--helper` makes one.
fn composed(asked: &api::NewPane) -> making::NewPane {
    let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
    let parent = said(&asked.helper_of);
    let helper = parent.is_some();
    making::NewPane {
        beside: parent.clone(),
        hidden: helper || asked.hidden,
        show_in_sidebar: asked.show_in_sidebar,
        quiet: asked.quiet.unwrap_or(helper),
        cwd: said(&asked.directory),
        run: said(&asked.run),
        name: said(&asked.name),
        env: asked.env.clone().into_iter().collect(),
        parent,
        pane_type: asked.r#type.clone(),
        args_json: asked.args_json.clone(),
        ..making::NewPane::default()
    }
}

fn made_answer(correlation: String, outcome: api::Outcome, made: Made) -> api::Answer {
    api::Answer {
        correlation,
        outcome: outcome.into(),
        detail: Some(api::answer::Detail::Made(api::MadePane {
            pane: made.pane,
            callsign: made.callsign,
        })),
        ..api::Answer::default()
    }
}

fn unknown(correlation: String, reason: &str) -> api::Answer {
    api::Answer {
        correlation,
        outcome: api::Outcome::Unknown.into(),
        reason: reason.to_string(),
        ..api::Answer::default()
    }
}
