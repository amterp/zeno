//! Resolves a helper's parent and reopens helpers that closed with a parent now reopening.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zeno_api as api;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as proto;
use zeno_msg::Messaging;

use super::presence::Panes;
use super::store::Files;
use crate::api::Cause;
use crate::clock::now_ms;
use crate::session::{Handled, Orphans, Session, Shared};
use crate::settle;

const NOTHING_DUE: Duration = Duration::from_mins(1);
const ASK_AGAIN: Duration = Duration::from_mins(1);

#[derive(Debug, Default)]
pub(crate) struct Parents {
    there: HashMap<String, String>,
    asked_ms: HashMap<String, u64>,
    /// The reopening each parent's machine was last asked about, and when.
    asked_open: HashMap<String, (u64, u64)>,
}

pub(crate) fn look(shared: &Arc<Shared>, parents: &mut Parents) -> Duration {
    let orphaned_by: Vec<_> = shared.lock().orphaned_by().into_iter().map(str::to_owned).collect();
    let reopened: Vec<_> = orphaned_by
        .into_iter()
        .filter_map(|parent| {
            let (row, machine) = shared.api.linked.pane(&parent)?;
            (row.state() != zeno_api::PaneState::Unreachable)
                .then_some(row.reopened_after)
                .flatten()
                .map(|number| (parent, number, machine))
        })
        .collect();
    let mut to_confirm = Vec::new();
    if shared.lock().has_reopens() {
        shared.await_manifests_to_resume();
    }
    let (any_helpers, attended) = {
        let mut session = shared.lock();
        for (parent, number, machine) in reopened {
            let orphans = session.orphans_before(&parent, number);
            if !orphans.is_empty() {
                to_confirm.push((parent, number, machine, orphans));
            }
        }
        for helper in session.take_reopens() {
            reopen_with_parent(shared, &mut session, &helper);
        }
        (session.has_helpers(), session.attended())
    };
    // Asked again about one reopening only now and then: a helper that will not reopen would
    // otherwise be asked about again at once, each time it fails.
    let (asking_ms, again_ms) = (now_ms(), ms(ASK_AGAIN));
    parents.asked_open.retain(|_, (_, at_ms)| asking_ms.saturating_sub(*at_ms) < again_ms);
    for (parent, number, machine, orphans) in to_confirm {
        if parents.asked_open.get(&parent).is_none_or(|(asked, _)| *asked != number) {
            parents.asked_open.insert(parent.clone(), (number, asking_ms));
            reclaim_if_open(shared, parent, &machine, orphans);
        }
    }
    let feed = shared.plugins.feed();
    let all = Panes::of(shared);
    let without_helpers = Panes::attending(attended);
    let panes = if any_helpers { &all } else { &without_helpers };
    let away: HashSet<_> =
        panes.parents().map(|(_, parent)| parent).filter(|parent| !panes.exists(parent)).collect();
    parents.there.retain(|parent, _| away.contains(parent));
    parents.asked_ms.retain(|parent, _| away.contains(parent));
    find_elsewhere(shared, panes, parents);
    let now = now_ms();
    let hooks = {
        let mut messages = shared.messages();
        let super::Messages { service, helper_facts, .. } = &mut *messages;
        helper_facts.observe(panes, service, &feed, now);
        all.open()
            .filter_map(|pane| {
                service.hooks_live_until_ms(pane).map(|until_ms| (pane.clone(), until_ms))
            })
            .collect()
    };
    let next = shared.lock().refresh_pane_episodes(now, &hooks);
    if panes.closing().any(|(pane, resting)| !resting && panes.get(pane).is_none()) {
        // The startup grace can expire after the witness snapshot but before the episode refresh.
        next.min(Duration::from_secs(1))
    } else {
        next.min(NOTHING_DUE)
    }
}

/// Gives `orphans` back to `parent` if its machine, asked now, has it open: their close was already
/// reported, so it has reopened since. On the machine's own thread, since an answer can take a
/// minute.
fn reclaim_if_open(shared: &Arc<Shared>, parent: String, machine: &str, orphans: Orphans) {
    shared.plugins.carriers().queue(
        shared,
        machine,
        Box::new(move |shared| {
            if is_open_elsewhere(shared, &parent) {
                shared.lock().rejoin_orphans(&parent, &orphans);
                shared.doorbell.nudge();
            }
        }),
    );
}

fn ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn is_open_elsewhere(shared: &Shared, pane: &str) -> bool {
    let Some(carrier) = shared.api.linked.holding(pane).and_then(|reaching| reaching.carrier)
    else {
        return false;
    };
    let read =
        api::ReadPane { pane: pane.to_string(), rows: Some(api::read_pane::Rows::Newest(1)) };
    let request = api::Request {
        request: Some(api::request::Request::Api(api::ApiRequest {
            request: Some(api::api_request::Request::ReadPane(read)),
        })),
        ..api::Request::default()
    };
    let cause = Cause { connection: 0, correlation: String::new() };
    carrier.carry(request, cause, None).is_ok_and(|answer| answer.outcome() == api::Outcome::Done)
}

/// Whom a notice about `pane` reaches, when it is a helper whose parent it can reach: every
/// participant that is the agent in its parent's pane here, or the one another machine said it is.
pub(crate) fn tells(
    service: &Messaging<Files>,
    panes: &Panes,
    parents: &Parents,
    pane: &str,
) -> Vec<String> {
    let Some(parent) = panes.parent_of(pane) else { return Vec::new() };
    if panes.exists(parent) {
        return service.in_pane(parent).into_iter().map(str::to_string).collect();
    }
    parents.there.get(parent).cloned().into_iter().collect()
}

/// Asks the machines linked to this one which participant each parent not here is, for each
/// parent not yet found and not asked about in the last [`ASK_AGAIN`]. With no lock held: each
/// ask is a call over a link.
fn find_elsewhere(shared: &Shared, panes: &Panes, parents: &mut Parents) {
    let away: BTreeSet<&String> = panes
        .parents()
        .map(|(_, parent)| parent)
        .filter(|parent| !panes.exists(parent) && !parents.there.contains_key(*parent))
        .collect();
    if away.is_empty() || shared.peers.machines().is_empty() {
        return;
    }
    let now = now_ms();
    let again_ms = ms(ASK_AGAIN);
    for parent in away {
        if parents.asked_ms.get(parent).is_some_and(|asked| now.saturating_sub(*asked) < again_ms) {
            continue;
        }
        match super::whom(shared, parent).unwrap_or_default().found.as_slice() {
            [there] => {
                parents.asked_ms.remove(parent);
                parents.there.insert(parent.clone(), there.clone());
            }
            _ => {
                parents.asked_ms.insert(parent.clone(), now);
            }
        }
    }
}

/// Reopens `helper`, which closed with a parent that has just been reopened, as a request to
/// reopen it would: reserved now, under the caller's lock, and started on a thread of its own,
/// since a reopen waits for what the pane ran to end.
fn reopen_with_parent(shared: &Arc<Shared>, session: &mut Session, helper: &str) {
    let reopen = proto::pane_request::Reopen {
        pane: helper.to_string(),
        tab: Minter::new(Mint::Drawn).tab().to_string(),
    };
    let starting = match session.prepare_reopen(reopen, true) {
        Ok(Handled::Start(starting)) => starting,
        Ok(other) => unreachable!("a helper runs a terminal, got {other:?}"),
        Err(reply) => return not_reopened(helper, &reply.reason),
    };
    let slot = Arc::new(Mutex::new(Some(starting)));
    let task = settle::task();
    let spawned = std::thread::Builder::new().name("reopen helper".to_string()).spawn({
        let (shared, slot, helper) = (Arc::clone(shared), Arc::clone(&slot), helper.to_string());
        move || {
            task.here();
            let Some(mut starting) = poison::lock(&slot, "reopen").take() else { return };
            let started = starting.start();
            let reply = shared.lock().started(*starting, started);
            if reply.outcome != proto::Outcome::Done {
                not_reopened(&helper, &reply.reason);
            }
        }
    });
    if let Err(error) = spawned
        && let Some(starting) = poison::lock(&slot, "reopen").take()
    {
        let reply = session.started(*starting, Err(error));
        not_reopened(helper, &reply.reason);
    }
}

fn not_reopened(helper: &str, reason: &str) {
    log::warn(
        "daemon.helper.not_reopened",
        fields! {
            "pane" => helper,
            "reason" => reason,
            "impact" => "its parent is back without this helper, which closed with it",
            "check" => "`zeno pane reopen --list`: while the helper is listed, `zeno pane \
                        reopen --pane` with its callsign brings it back",
        },
    );
}
