//! Live facts about a participant on a linked machine, queried when an action needs them.

use zeno_msg::{Activity, Liveness, Settled};

use super::peer;
use super::presence::Panes;
use crate::session::Shared;

/// Whether `name`, on another machine, is at work, at a dialog or stuck, as the machines with
/// members in `group` say of it; nothing when none of them answered for it.
pub(super) fn busy_there(shared: &Shared, name: &str, group: &str) -> Option<bool> {
    let member = member_there(shared, name, group)?;
    Some(matches!(member.activity, Some(Activity::Working | Activity::Blocked | Activity::Stuck)))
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
