//! Resolves a helper's maker and reopens helpers that closed with a maker now reopening.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::names::{Mint, Minter};
use muster_daemon_proto as proto;
use muster_lua::host::{Busy as Hearing, Kind};
use muster_msg::{Activity, Messaging};

use super::now_ms;
use super::presence::Panes;
use super::store::Files;
use crate::session::{Handled, Session, Shared};

const NOTHING_DUE: Duration = Duration::from_mins(1);
const ASK_AGAIN: Duration = Duration::from_mins(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub(crate) reason: String,
    pub(crate) since_ms: u64,
    pub(crate) noticed: bool,
}

/// A notice a daemon from before the helper plugin carried during handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Need {
    Blocked,
    Stuck,
}

impl Need {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Need::Blocked => "blocked",
            Need::Stuck => "stuck",
        }
    }

    pub(crate) fn still_holds(self, pane: &proto::Pane) -> bool {
        match self {
            Need::Blocked => {
                pane.agent_state() == proto::AgentState::Blocked && pane.unread_input.is_none()
            }
            Need::Stuck => pane.unread_input.is_some(),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Makers {
    there: HashMap<String, String>,
    asked_ms: HashMap<String, u64>,
}

impl Makers {
    pub(super) fn participant_elsewhere(&self, maker: &str) -> Option<&str> {
        self.there.get(maker).map(String::as_str)
    }

    pub(super) fn can_hear(
        &self,
        service: &Messaging<Files>,
        panes: &Panes,
        helper: &str,
        maker: &str,
        now_ms: u64,
    ) -> Hearing {
        if panes.exists(maker) {
            return local_hearing(service, panes, maker, now_ms);
        }
        match self.there.get(maker) {
            Some(name) if service.group_told_in(name, helper).is_none() => Hearing::Free,
            _ => Hearing::Unknown,
        }
    }
}

pub(super) fn local_hearing(
    service: &Messaging<Files>,
    panes: &Panes,
    maker: &str,
    now_ms: u64,
) -> Hearing {
    let at_work = panes.get(maker).is_some_and(|maker| {
        matches!(maker.activity, Some(Activity::Working | Activity::Blocked | Activity::Stuck))
    });
    let hooked = service.in_pane(maker).into_iter().any(|name| service.hooked(name, now_ms, panes));
    if at_work && !hooked { Hearing::Busy } else { Hearing::Free }
}

pub(crate) fn look(shared: &Arc<Shared>, makers: &mut Makers) -> Duration {
    let orphaned_by: Vec<_> = shared.lock().orphaned_by().into_iter().map(str::to_owned).collect();
    let reopened: Vec<_> = orphaned_by
        .into_iter()
        .filter_map(|maker| {
            let (row, _) = shared.api.linked.pane(&maker)?;
            (row.state() != muster_api::PaneState::Unreachable)
                .then_some(row.reopened_after)
                .flatten()
                .map(|number| (maker, number))
        })
        .collect();
    let (fresh, any_helpers, attended) = {
        let mut session = shared.lock();
        for (maker, number) in reopened {
            session.adopt_helpers(&maker, Some(number));
        }
        for helper in session.take_reopens() {
            reopen_with_maker(shared, &mut session, &helper);
        }
        (session.take_orphans(), session.has_helpers(), session.attended())
    };
    let feed = shared.plugins.feed();
    let all = Panes::of(shared);
    let without_helpers = Panes::attending(attended);
    let panes = if any_helpers { &all } else { &without_helpers };
    let away: HashSet<_> =
        panes.makers().map(|(_, maker)| maker).filter(|maker| !panes.exists(maker)).collect();
    makers.there.retain(|maker, _| away.contains(maker));
    makers.asked_ms.retain(|maker, _| away.contains(maker));
    find_elsewhere(shared, panes, makers);
    let now = now_ms();
    let hooks = {
        let mut messages = shared.messages();
        let super::Messages { service, helper_facts, .. } = &mut *messages;
        helper_facts.orphaned(&fresh);
        helper_facts.observe(panes, service, makers, &feed, now);
        all.open()
            .filter_map(|pane| {
                service.hooks_live_until_ms(pane).map(|until_ms| (pane.clone(), until_ms))
            })
            .collect()
    };
    let next = shared.lock().refresh_pane_episodes(now, &hooks);
    if feed.wants(Kind::PaneLifecycle)
        && panes.closing().any(|(pane, resting)| !resting && panes.get(pane).is_none())
    {
        // There is no report when the grace for an expected agent expires.
        next.min(Duration::from_secs(1))
    } else {
        next.min(NOTHING_DUE)
    }
}

/// Whom a notice about `pane` reaches, when it is a helper whose maker it can reach: every
/// participant that is the agent in its maker's pane here, or the one another machine said it is.
pub(crate) fn tells(
    service: &Messaging<Files>,
    panes: &Panes,
    makers: &Makers,
    pane: &str,
) -> Vec<String> {
    let Some(maker) = panes.maker_of(pane) else { return Vec::new() };
    if panes.exists(maker) {
        return service.in_pane(maker).into_iter().map(str::to_string).collect();
    }
    makers.there.get(maker).cloned().into_iter().collect()
}

/// Asks the machines linked to this one which participant each maker not here is, for each
/// maker not yet found and not asked about in the last [`ASK_AGAIN`]. With no lock held: each
/// ask is a call over a link.
fn find_elsewhere(shared: &Shared, panes: &Panes, makers: &mut Makers) {
    let away: BTreeSet<&String> = panes
        .makers()
        .map(|(_, maker)| maker)
        .filter(|maker| !panes.exists(maker) && !makers.there.contains_key(*maker))
        .collect();
    if away.is_empty() || shared.peers.machines().is_empty() {
        return;
    }
    let now = now_ms();
    let again_ms = u64::try_from(ASK_AGAIN.as_millis()).unwrap_or(u64::MAX);
    for maker in away {
        if makers.asked_ms.get(maker).is_some_and(|asked| now.saturating_sub(*asked) < again_ms) {
            continue;
        }
        match super::whom(shared, maker).unwrap_or_default().found.as_slice() {
            [there] => {
                makers.asked_ms.remove(maker);
                makers.there.insert(maker.clone(), there.clone());
            }
            _ => {
                makers.asked_ms.insert(maker.clone(), now);
            }
        }
    }
}

/// Reopens `helper`, which closed with a maker that has just been reopened, as a request to
/// reopen it would: reserved now, under the caller's lock, and started on a thread of its own,
/// since a reopen waits for what the pane ran to end.
fn reopen_with_maker(shared: &Arc<Shared>, session: &mut Session, helper: &str) {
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
    let spawned = std::thread::Builder::new().name("reopen helper".to_string()).spawn({
        let (shared, slot, helper) = (Arc::clone(shared), Arc::clone(&slot), helper.to_string());
        move || {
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
            "impact" => "its maker is back without this helper, which closed with it",
            "check" => "`muster pane reopen --list`: while the helper is listed, `muster pane \
                        reopen --pane` with its callsign brings it back",
        },
    );
}
