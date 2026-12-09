//! Panes a daemon was asked to make and has not confirmed (`muster_core::unconfirmed`), for the
//! window: each is a warning in the roster, a second split of the pane it came from is refused,
//! and each is settled once its daemon shows it.
//!
//! `UNCONFIRMED` is held across reading the mirror, keeping a pane, and raising or clearing its
//! problem, so a pane's event cannot fall between them: the mirror holds a pane before its event
//! is announced, and the announcement waits for the lock. Raising takes `PROBLEMS` and then
//! `SESSION`, so `UNCONFIRMED` is taken before both and never under either.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use muster_core::composition::{DaemonId, PaneKey};
use muster_core::diagnostics::{clock, log, poison};
use muster_core::fields;
use muster_core::intent::Refusal;
use muster_core::mirror::backend::PaneId;
use muster_core::unconfirmed::{self, Settled, Unconfirmed};

use super::problems::{clear_problem, raise_problem_with_remedy};
use super::{SESSION, patience};

static UNCONFIRMED: Mutex<Unconfirmed> = Mutex::new(Unconfirmed::new());

/// How long a pane is kept for a daemon that never mentions it, in patiences: a pane's process
/// starts well within that, so past it the pane was not made.
const KEPT_FOR_PATIENCES: u32 = 3;

fn allowance() -> Duration {
    patience(muster_daemon_client::follow::PATIENCE).saturating_mul(KEPT_FOR_PATIENCES)
}

/// Refuses a split of `from` while the pane the last one asked for is unconfirmed.
pub(super) fn refuse_split_again(from: &PaneKey) -> Result<(), Refusal> {
    let kept = poison::lock(&UNCONFIRMED, "unconfirmed");
    match kept.split_from(from) {
        Some(made) => Err(Refusal::Declined(unconfirmed::split_again(from, made))),
        None => Ok(()),
    }
}

/// A request to make `made` was not answered in time. Kept and said, unless its daemon's events
/// already showed it.
pub(super) fn unanswered(made: &PaneKey, from: Option<PaneKey>) {
    {
        let mut kept = poison::lock(&UNCONFIRMED, "unconfirmed");
        if held(&made.daemon, std::slice::from_ref(&made.pane)).contains(&made.pane) {
            return;
        }
        let problem = kept.unanswered(made.clone(), from, clock::monotonic_now());
        raise_problem_with_remedy(&problem.key, problem.severity, &problem.detail, None);
    }
    log::warn(
        "pane.unconfirmed",
        fields! {
            "pane" => made.to_string(),
            "impact" => "the window does not know whether the pane was made, so it says so in \
                         the roster and refuses another split of the same pane until it knows",
            "check" => "whether the machine's link is slow or stalled; the pane appears when its \
                        daemon's event arrives",
        },
    );
    let allowance = allowance();
    let spawned = std::thread::Builder::new().name("muster-unconfirmed".into()).spawn(move || {
        std::thread::sleep(allowance);
        let nanos = u64::try_from(allowance.as_nanos()).unwrap_or(u64::MAX);
        let mut kept = poison::lock(&UNCONFIRMED, "unconfirmed");
        let settled = kept.expire(clock::monotonic_now(), nanos);
        clear(settled);
    });
    if let Err(error) = spawned {
        log::warn(
            "pane.unconfirmed.unwatched",
            fields! {
                "pane" => made.to_string(),
                "error" => error.to_string(),
                "impact" => "the pane is settled only when its daemon shows it or is let go of",
                "check" => "how many threads this process has; the system refused one",
            },
        );
    }
}

/// `daemon` showed what it holds, in an event or the description a reconnect brings.
pub(super) fn seen(daemon: &DaemonId) {
    let mut kept = poison::lock(&UNCONFIRMED, "unconfirmed");
    let waiting = kept.kept_on(daemon);
    if waiting.is_empty() {
        return;
    }
    let held = held(daemon, &waiting);
    let settled = kept.seen(daemon, |pane| held.contains(pane));
    clear(settled);
}

/// The window stopped following `daemon`.
pub(super) fn let_go(daemon: &DaemonId) {
    let mut kept = poison::lock(&UNCONFIRMED, "unconfirmed");
    let settled = kept.let_go(daemon);
    clear(settled);
}

/// Forgets every kept pane, for a process starting over.
pub(super) fn forget() {
    *poison::lock(&UNCONFIRMED, "unconfirmed") = Unconfirmed::new();
}

/// Which of `panes` the window's mirror of `daemon` holds.
fn held(daemon: &DaemonId, panes: &[PaneId]) -> BTreeSet<PaneId> {
    let session = poison::lock(&SESSION, "session");
    let Some(backend) = session.backends.get(daemon) else { return BTreeSet::new() };
    let mirror = poison::lock(&backend.mirror, "mirror");
    panes.iter().filter(|pane| mirror.pane(pane).is_some()).cloned().collect()
}

/// Clears what was settled. Called with `UNCONFIRMED` held, so that a problem is never cleared
/// before the call that raised it has finished.
fn clear(settled: Vec<(String, Settled)>) {
    for (key, why) in settled {
        clear_problem(&key, why.as_str());
    }
}
