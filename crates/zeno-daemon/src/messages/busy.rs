//! Live facts about a participant on a linked machine, queried when an action needs them.

use zeno_api::PaneState;
use zeno_msg::{Liveness, Settled};

use super::peer;
use super::presence::Panes;
use crate::session::Shared;

/// With no shared group to query, confirm the parent's pane state with its daemon.
pub(super) fn first_notice_busy(
    shared: &Shared,
    pane: &str,
    machine: &str,
    delivers_at_work: bool,
) -> Option<bool> {
    let (record, peer) = shared.api.linked.connected_pane(pane)?;
    if peer.name != machine {
        return None;
    }
    let busy = match record.state() {
        PaneState::Working => !delivers_at_work || record.in_reach != Some(true),
        PaneState::Blocked | PaneState::Stuck => true,
        _ => record.in_reach == Some(false),
    };
    if busy {
        return Some(true);
    }
    crate::verbs::remote_pane_state_holds(shared, machine, &record).map(|holds| !holds)
}

pub(super) fn member_there(shared: &Shared, name: &str, group: &str) -> Option<zeno_msg::Member> {
    let (_, machine) = zeno_msg::split_machine(name)?;
    let panes = Panes::of(shared);
    let asked = {
        let messages = shared.messages();
        let service = &messages.service;
        service
            .who(Some(group), &panes)
            .ok()
            .and_then(|members| Some((members, service.route_who(Some(group)).ok()?)))
    };
    let (mut members, away) = asked?;
    for away in away.into_iter().filter(|away| away.machine == machine) {
        let (settle, holding) = peer::call_away(shared, &away);
        super::ring(shared, holding);
        if let Ok(Settled::Members(heard)) = settle.result {
            zeno_msg::heard(&mut members, &away.machine, &heard);
        }
    }
    members
        .into_iter()
        .find(|member| member.name == name && member.liveness != Liveness::Unreachable)
}
