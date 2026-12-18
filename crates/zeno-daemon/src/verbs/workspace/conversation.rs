//! `msg.open` and `msg.close`: a group's conversation shown in a pane, and that pane closed.

use std::time::Instant;

use zeno_core::composition::{DaemonId, SavedRegion, SavedTab};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto::{self as proto, ConversationTarget, making, pane_request};
use zeno_lua::host::{Guards, Intent, NewPlacement};
use zeno_verbs::{Detail, Ending, Expect, Reason, UseId};

use super::{
    NewPaneWork, Owner, PART_WAIT, Shared, WindowName, WorkspaceState, float, layout, now_ms,
    pane_target, refused, uncertain, update,
};
use crate::clock::machine_now;
use crate::messages::NoConversation;
use crate::session::{self, Reply};
use crate::verbs::{Heard, Verbs};

/// Who the close of a pane on another machine is asked as.
const ASKER: &str = "@zeno";

pub(super) fn validate_open(
    group: &str,
    hidden: bool,
    placement: &NewPlacement,
) -> Result<(), Ending> {
    zeno_msg::check_group(zeno_msg::split_machine(group).map_or(group, |(name, _)| name))
        .map_err(|_| refused(Reason::Invalid, format!("no group can be called {group}")))?;
    if hidden {
        return if placement.is_empty() {
            Ok(())
        } else {
            Err(refused(Reason::Invalid, "a hidden conversation takes no placement"))
        };
    }
    float::validate_new_pane(&NewPaneWork { placement: placement.clone(), ..Default::default() })
}

pub(super) fn validate_close(group: Option<&String>, pane: Option<&String>) -> Result<(), Ending> {
    match (group, pane) {
        (Some(_), None) => Ok(()),
        (None, Some(pane)) => {
            session::valid_name("pane", pane).map_err(|why| refused(Reason::Invalid, why))
        }
        _ => Err(refused(Reason::Invalid, "msg.close takes a group or a pane, and one of them")),
    }
}

pub(super) fn open(
    shared: &Shared,
    state: &WorkspaceState,
    group: &str,
    hidden: bool,
    placement: &NewPlacement,
) -> Result<Ending, Ending> {
    let target = target(shared, group, true)?;
    let minimized = placement.minimized == Some(true);
    if let Some(pane) = showing(shared, &target) {
        return found(shared, state, &pane, hidden || minimized);
    }
    if hidden {
        return open_hidden(shared, target);
    }
    let mut placement = placement.clone();
    if placement.is_empty() {
        let window = layout::window_id(state, None)?;
        if state.window(&window).is_some_and(|record| record.active_tab.is_none()) {
            return open_in_new_tab(shared, state, &window, target);
        }
        placement.split = Some("right".to_string());
    }
    let work = NewPaneWork { placement, conversation: Some(target), ..Default::default() };
    let made = float::new_pane(shared, state, None, &work)?;
    if let (false, Some(Detail::Made { pane, .. })) = (minimized, &made.detail) {
        focus(shared, pane).map_err(|ending| {
            uncertain(format!(
                "opened pane {pane}, then could not move the keyboard to it: {}",
                layout::explanation(&ending)
            ))
        })?;
    }
    Ok(made)
}

pub(super) fn close(
    verbs: &Verbs,
    shared: &Shared,
    use_id: &UseId,
    group: Option<&str>,
    pane: Option<&str>,
    deadline: Instant,
) -> Result<Ending, Ending> {
    let pane = match (group, pane) {
        (Some(group), _) => {
            let target = target(shared, group, false)?;
            showing(shared, &target).ok_or_else(|| {
                refused(Reason::NoPane, format!("no conversation pane is open for {group}"))
            })?
        }
        (None, pane) => {
            let pane = pane.unwrap_or_default();
            if !is_conversation(shared, pane) {
                let why = format!("{pane} is not an open conversation pane");
                return Err(refused(Reason::NoPane, why));
            }
            pane.to_string()
        }
    };
    let here = {
        let mut session = shared.lock();
        session.runs(&pane).then(|| session.close_expecting(&pane, &Expect::default()))
    };
    match here {
        Some(Ok(())) => Ok(Ending::done()),
        Some(Err(_)) => Err(refused(Reason::NoPane, format!("pane {pane} has closed"))),
        None => close_elsewhere(verbs, use_id, pane, deadline),
    }
}

/// Closes a pane on a linked machine with the verb that closes any pane there, and waits for how
/// it ends.
fn close_elsewhere(
    verbs: &Verbs,
    use_id: &UseId,
    pane: String,
    deadline: Instant,
) -> Result<Ending, Ending> {
    let wait = PART_WAIT.min(deadline.saturating_duration_since(machine_now()));
    let give_up_after_ms = u64::try_from(wait.as_millis()).ok();
    let no_answer = format!("the machine holding pane {pane} did not say whether it closed");
    let guards = Guards { give_up_after_ms, ..Guards::default() };
    let intent = Intent::Close { pane, with_parent: false, guards };
    let calling = verbs.call_for_program(ASKER, &use_id.0, intent);
    if let Some(ending) = calling.called.ending {
        return Ok(ending);
    }
    let until = machine_now() + wait;
    while let Some(hearing) = &calling.hearing {
        match hearing.recv_timeout(until.saturating_duration_since(machine_now())) {
            Ok(Heard::Ended(ending)) => return Ok(ending),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Err(uncertain(no_answer))
}

/// The conversation `group` names here. With `for_person`, refused where the person is not in the
/// group, whose conversation they could neither read nor post to.
fn target(shared: &Shared, group: &str, for_person: bool) -> Result<ConversationTarget, Ending> {
    let found = shared.messages().conversation(group).map_err(|why| match why {
        NoConversation::NoGroup => {
            refused(Reason::NoGroup, format!("no group is called {group} here"))
        }
        NoConversation::Several(named) => refused(
            Reason::Invalid,
            format!(
                "{group} is the name of a group on more than one machine, so name the one you \
                 mean: {}",
                named.join(", ")
            ),
        ),
        NoConversation::HomeUnknown => refused(
            Reason::Cannot,
            format!("the machine keeping {group} has not said which daemon it is yet"),
        ),
    })?;
    if for_person && !found.has_person {
        return Err(refused(
            Reason::NotMember,
            format!("the person is not in {group}, so it has no conversation to show them"),
        ));
    }
    Ok(found.target)
}

/// The open pane showing `target`, here or on a linked machine.
fn showing(shared: &Shared, target: &ConversationTarget) -> Option<String> {
    let here = shared.lock().conversation_pane(target);
    here.or_else(|| shared.api.linked.conversation_pane(&target.daemon, &target.group))
}

fn is_conversation(shared: &Shared, pane: &str) -> bool {
    let here = shared.lock().pane_record(pane).map(|held| held.conversation().is_some());
    here.unwrap_or_else(|| {
        shared.api.linked.pane(pane).is_some_and(|(pane, _)| pane.conversation().is_some())
    })
}

fn callsign(shared: &Shared, pane: &str) -> String {
    let here = shared.lock().pane_record(pane).map(|held| held.callsign.clone());
    here.unwrap_or_else(|| shared.api.linked.pane(pane).and_then(|(pane, _)| pane.callsign))
        .unwrap_or_default()
}

/// Brings forward the pane already showing a conversation, or with `undisturbed` leaves it and the
/// keyboard as they are.
fn found(
    shared: &Shared,
    state: &WorkspaceState,
    pane: &str,
    undisturbed: bool,
) -> Result<Ending, Ending> {
    let ending = if undisturbed {
        Ending::done().again()
    } else if show_and_focus(shared, state, pane)? {
        Ending::done()
    } else {
        focus(shared, pane)?
    };
    Ok(ending.with(Detail::Made { pane: pane.to_string(), callsign: callsign(shared, pane) }))
}

fn focus(shared: &Shared, pane: &str) -> Result<Ending, Ending> {
    let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
    float::focus_pane(shared, &state, pane, &pane_target(shared, &state, pane)?)
}

/// Shows the hidden tab holding `pane` (local or linked), places it in the focused window when no
/// window holds that tab, and focuses `pane`. Returns false when `pane` was not in a hidden tab.
fn show_and_focus(shared: &Shared, state: &WorkspaceState, pane: &str) -> Result<bool, Ending> {
    let held = pane_target(shared, state, pane)?;
    let id = PaneId::new(pane);
    let floats = state
        .float(Some(&held.owner.id), &id)
        .is_some_and(|(_, entry)| entry.rev >= held.window_float_rev);
    if !held.part.hidden || floats {
        return Ok(false);
    }
    let window = layout::window_id(state, None)?;
    if let Some(link) = held.owner.link.as_ref() {
        if link.speaks.minor < proto::version::TAB_PART_HIDES {
            return Err(refused(
                Reason::PeerTooOld,
                format!("{} is too old to show its hidden tab {}", held.owner.id, held.part.tab),
            ));
        }
        let write = proto::tab_request::Request::SetHidden(proto::tab_request::SetHidden {
            tab: held.part.tab.clone(),
            hidden: false,
            label: None,
        });
        let request =
            proto::tab_part_request::Request::TabWrite(proto::TabRequest { request: Some(write) });
        held.owner.ask(shared, request, Some(held.part.clone()))?;
    } else {
        let shown = {
            let mut session = shared.lock();
            let shown = session.show_pane(pane);
            session.state_changed();
            shown
        };
        if !matches!(shown.outcome, proto::Outcome::Done | proto::Outcome::AlreadySo) {
            return Err(refused(Reason::Cannot, shown.reason));
        }
    }
    let tab = TabId::new(&held.part.tab);
    let after_show = |ending: Ending| {
        uncertain(format!(
            "showed hidden tab {tab} for conversation pane {pane}, then could not focus it: {}",
            layout::explanation(&ending)
        ))
    };
    update(shared, |_, state| {
        if state.holder(&tab).is_some() {
            return state.add_region(&tab, &held.owner.id, &id);
        }
        state.add_tab(&window, tab_of(&held.owner.id, &tab, &id), false, now_ms())
    })
    .map_err(after_show)?;
    let state = shared.workspace.now().map_err(|why| after_show(refused(Reason::Cannot, why)))?;
    let fresh = pane_target(shared, &state, pane).map_err(after_show)?;
    float::raise_in_tab(shared, &state, pane, &fresh).map_err(after_show)?;
    update(shared, |_, state| state.focus_tab(&tab, Some((&held.owner.id, &id)), now_ms()))
        .map_err(after_show)?;
    Ok(true)
}

/// A tab as a window keeps it, holding `pane` alone.
fn tab_of(daemon: &DaemonId, tab: &TabId, pane: &PaneId) -> SavedTab {
    let region = SavedRegion {
        daemon: daemon.clone(),
        pane: Some(pane.clone()),
        keyboard: true,
        weight: None,
    };
    SavedTab { id: tab.clone(), regions: vec![region] }
}

/// Makes the pane in a tab of its own, for a window with none to split.
fn open_in_new_tab(
    shared: &Shared,
    state: &WorkspaceState,
    window: &WindowName,
    target: ConversationTarget,
) -> Result<Ending, Ending> {
    let mut mint = Minter::new(Mint::Drawn);
    let (tab, pane) = (mint.tab(), mint.pane());
    let placement = proto::Placement { r#where: Some(making::new_tab(tab.to_string(), false)) };
    let callsign = create(shared, pane.as_str(), placement, target, None)?;
    let saved = tab_of(&Owner::local(shared, state).id, &tab, &pane);
    update(shared, |_, state| state.add_tab(window, saved, true, now_ms())).map_err(|ending| {
        uncertain(format!(
            "opened pane {pane} in tab {tab}, then could not place the tab: {}",
            layout::explanation(&ending)
        ))
    })?;
    Ok(Ending::done().with(Detail::Made { pane: pane.to_string(), callsign }))
}

fn open_hidden(shared: &Shared, target: ConversationTarget) -> Result<Ending, Ending> {
    let mut mint = Minter::new(Mint::Drawn);
    let (tab, pane) = (mint.tab(), mint.pane());
    let placement = proto::Placement { r#where: Some(making::new_tab(tab.to_string(), true)) };
    let callsign = create(shared, pane.as_str(), placement, target, None)?;
    Ok(Ending::done().with(Detail::Made { pane: pane.to_string(), callsign }))
}

/// Makes a conversation pane on this daemon and returns its callsign. `expected` is the tab as the
/// placement was worked out from.
pub(super) fn create(
    shared: &Shared,
    pane: &str,
    placement: proto::Placement,
    target: ConversationTarget,
    expected: Option<&proto::Tab>,
) -> Result<String, Ending> {
    let create = pane_request::CreateConversation {
        pane: pane.to_string(),
        placement: Some(placement),
        conversation: Some(target),
        callsigns_elsewhere: Vec::new(),
    };
    let Reply { outcome, reason, detail, .. } =
        shared.lock().create_conversation_against(expected, create);
    if outcome != proto::Outcome::Done {
        return Err(refused(Reason::Cannot, reason));
    }
    Ok(match detail.as_deref() {
        Some(proto::answer::Detail::Created(created)) => created.callsign.clone(),
        _ => String::new(),
    })
}
