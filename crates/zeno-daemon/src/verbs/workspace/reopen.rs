//! Reopening a closed pane and putting the keyboard on it, from the workstation's daemon.

use std::time::Duration;

use zeno_core::composition::{SavedRegion, SavedTab, WindowName};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_daemon_proto as proto;
use zeno_verbs::{Detail, Ending, Reason};

use super::layout::explanation;
use super::{Owner, PaneTarget, Request, Shared, float, now_ms, refused, uncertain, update};
use crate::session;
use crate::verbs::reopen::ClosedOn;

/// How long another machine has to reopen a pane: the seconds a closed pane's programs are given
/// to end, and the time its shell takes to start.
const REOPEN_WAIT: Duration = Duration::from_secs(10);

pub(in crate::verbs) fn reopen_and_focus(
    shared: &Shared,
    closed: &str,
    closed_on: ClosedOn,
) -> Result<Ending, Ending> {
    let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
    // Found before anything is reopened, so that a workspace with no window to show the pane in
    // refuses with nothing done.
    let focused = state.parts().focused_window.as_ref();
    let window = focused
        .or_else(|| state.front_window())
        .cloned()
        .ok_or_else(|| refused(Reason::NoWindow, "this workspace holds no window"))?;
    let owner = match closed_on {
        ClosedOn::Here => Owner::local(shared, &state),
        ClosedOn::Linked(name) => Owner::named(shared, &state, &name)?,
        ClosedOn::UnknownMachine(name) => {
            return Err(refused(Reason::Unreachable, format!("no link reaches a machine {name}")));
        }
    };
    if owner.link.as_ref().is_some_and(|link| link.speaks.minor < proto::version::TAB_PART_REOPENS)
    {
        return Err(refused(
            Reason::PeerTooOld,
            format!("{} is too old to reopen a pane for another machine", owner.id),
        ));
    }
    let ask = proto::TabPartRequest {
        request: Some(Request::Reopen(session::asking_back(closed))),
        expected: None,
        create_from_pane: None,
    };
    let back = owner.send_within(shared, ask, true, REOPEN_WAIT).map_err(|ending| {
        if ending.reason == Some(Reason::NoTab) {
            refused(Reason::NoPane, explanation(&ending))
        } else {
            ending
        }
    })?;
    let (Some(reopened), Some(part)) = (back.reopened, back.tab) else {
        return Err(uncertain(format!("{} reopened the pane and did not say which", owner.id)));
    };
    let proto::Reopened { pane, callsign, .. } = reopened;
    let target = PaneTarget { owner, part, quick_terminal: false, window_float_rev: 0 };
    focus(shared, &window, &pane, &target).map_err(|ending| {
        uncertain(format!(
            "reopened pane {callsign}, then could not put the keyboard on it: {}",
            explanation(&ending)
        ))
    })?;
    Ok(Ending::done().with(Detail::Made { pane, callsign }))
}

/// Puts the keyboard on a pane just reopened, in `window` when no window holds its tab yet. A
/// linked pane may not be in this daemon's copy of that machine's panes yet, so it is not looked up
/// there.
fn focus(
    shared: &Shared,
    window: &WindowName,
    pane: &str,
    target: &PaneTarget,
) -> Result<(), Ending> {
    let (id, tab, owner) = (PaneId::new(pane), TabId::new(&target.part.tab), &target.owner.id);
    update(shared, |_, state| {
        if state.holder(&tab).is_some() {
            return state.add_region(&tab, owner, &id);
        }
        let region = SavedRegion {
            daemon: owner.clone(),
            pane: Some(id.clone()),
            keyboard: true,
            weight: None,
        };
        let saved = SavedTab { id: tab.clone(), regions: vec![region] };
        state.add_tab(window, saved, false, now_ms())
    })?;
    let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
    float::raise_in_tab(shared, &state, pane, target)?;
    update(shared, |_, state| state.focus_tab(&tab, Some((owner, &id)), now_ms()))?;
    Ok(())
}
