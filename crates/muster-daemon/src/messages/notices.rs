//! Muster's notices (`@muster`) that go in a group kept on another machine: a stall seen here of a
//! member in a group kept there, or a helper here telling its maker in the group the two share
//! there. Only a group's home appends to it, so the home is asked to post the notice
//! ([`muster_msg::Call::Muster`]), and this machine's members are reached from the answer.
//!
//! Also the notices for the person about an agent, which go in their group with it wherever that
//! is kept.

use std::sync::{Arc, Mutex};

use muster_core::diagnostics::poison;
use muster_msg::{Away, Settled};

use super::presence::Panes;
use super::{Delivered, activities_of, peer, ring, told, words};
use crate::session::Shared;

/// Why a group's home did not post Muster's notice.
#[derive(Debug)]
pub(super) struct Unposted {
    pub(super) why: String,
    /// The home was asked and its answer never came: it may have posted the notice all the same.
    pub(super) lost: bool,
    /// The home was never asked this time.
    pub(super) unasked: bool,
    pub(super) operation_not_found: bool,
}

impl Unposted {
    fn because(why: String) -> Self {
        Self { why, lost: false, unasked: false, operation_not_found: false }
    }

    fn unasked(why: String) -> Self {
        Self { unasked: true, ..Self::because(why) }
    }
}

/// Calls `settled` once the home has posted the notice, or with why not. A
/// home speaking a protocol before 1.`since_minor` is not asked: it would drop what the notice
/// carries that it does not know.
pub(super) fn post_at_home_then(
    shared: &Arc<Shared>,
    away: Away,
    since_minor: u32,
    told_event: &'static str,
    bytes: usize,
    settled: impl FnOnce(Result<(), Unposted>) + Send + 'static,
) {
    let machine = away.machine.clone();
    let Some(link) = shared.peers.to(&machine) else {
        settled(Err(Unposted::unasked(format!(
            "no link to {machine}, where the group is kept, is up"
        ))));
        return;
    };
    if link.speaks.minor < since_minor {
        let speaks = format!("{}.{}", link.speaks.major, link.speaks.minor);
        settled(Err(Unposted::unasked(format!(
            "{machine}'s muster-daemon speaks protocol {speaks}, before 1.{since_minor}, which \
             this notice needs its group's home to speak"
        ))));
        return;
    }
    let shared = Arc::clone(shared);
    // Taken by whichever runs: the thread, or this call when no thread could be started.
    let settled = Arc::new(Mutex::new(Some(settled)));
    let settled_here = Arc::clone(&settled);
    let started = std::thread::Builder::new().name("muster-notice".to_string()).spawn(move || {
        let (settle, holding) = peer::call_away(&shared, &away);
        let rang = ring(&shared, holding);
        let result = match settle.result {
            Ok(Settled::Posted(posted)) => {
                let activities = activities_of(&shared, &posted.reached, &Panes::of(&shared));
                told(told_event, Some(bytes), &Delivered { posted, rang, activities });
                Ok(())
            }
            Ok(other) => Err(Unposted::because(format!("{machine} answered {other:?}"))),
            Err(refusal) => Err(Unposted {
                why: words(&refusal),
                lost: matches!(refusal, muster_msg::Refusal::Unanswered { .. }),
                unasked: matches!(refusal, muster_msg::Refusal::Unreachable { .. }),
                operation_not_found: matches!(refusal, muster_msg::Refusal::OperationNotFound),
            }),
        };
        if let Some(settled) = poison::lock(&settled, "daemon.msg.notice").take() {
            settled(result);
        }
    });
    if let Err(error) = started
        && let Some(settled) = poison::lock(&settled_here, "daemon.msg.notice").take()
    {
        settled(Err(Unposted::unasked(format!(
            "no thread could be started to ask the group's home: {error}"
        ))));
    }
}
