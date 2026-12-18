//! `msg.open` and `msg.close`: a group's conversation shown in a pane, and that pane closed.

use std::time::Instant;

use zeno_core::composition::{SavedRegion, SavedTab};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto::{self as proto, ConversationTarget, making, pane_request};
use zeno_lua::host::{Guards, Intent, NewPlacement};
use zeno_verbs::{Detail, Ending, Expect, Reason, UseId};

use super::{
    NewPaneWork, PART_WAIT, Shared, WorkspaceState, float, layout, now_ms, pane_target, refused,
    uncertain, update,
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
    if let Some(pane) = showing(shared, &target) {
        return found(shared, state, &pane, hidden);
    }
    if hidden {
        return open_hidden(shared, target);
    }
    let mut placement = placement.clone();
    if placement.is_empty() {
        placement.split = Some("right".to_string());
    }
    let minimized = placement.minimized == Some(true);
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

/// Brings forward the pane already showing a conversation, unless it was asked for hidden.
fn found(
    shared: &Shared,
    state: &WorkspaceState,
    pane: &str,
    hidden: bool,
) -> Result<Ending, Ending> {
    let ending = if hidden {
        Ending::done().again()
    } else {
        let shown = show(shared, state, pane)?;
        let focused = focus(shared, pane)?;
        if shown { Ending::done() } else { focused }
    };
    Ok(ending.with(Detail::Made { pane: pane.to_string(), callsign: callsign(shared, pane) }))
}

fn focus(shared: &Shared, pane: &str) -> Result<Ending, Ending> {
    let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
    float::focus_pane(shared, &state, pane, &pane_target(shared, &state, pane)?)
}

/// Shows the hidden tab holding `pane`, in the focused window when none holds that tab. False for
/// a pane that was not hidden, and for one on a linked machine, whose tab this daemon cannot show.
fn show(shared: &Shared, state: &WorkspaceState, pane: &str) -> Result<bool, Ending> {
    let held = pane_target(shared, state, pane)?;
    let id = PaneId::new(pane);
    let floats = state
        .float(Some(&held.owner.id), &id)
        .is_some_and(|(_, entry)| entry.rev >= held.window_float_rev);
    if !held.part.hidden || floats || held.owner.link.is_some() {
        return Ok(false);
    }
    let window = layout::window_id(state, None)?;
    let shown = {
        let mut session = shared.lock();
        let shown = session.show_pane(pane);
        session.state_changed();
        shown
    };
    if !matches!(shown.outcome, proto::Outcome::Done | proto::Outcome::AlreadySo) {
        return Err(refused(Reason::Cannot, shown.reason));
    }
    let tab = TabId::new(&pane_target(shared, state, pane)?.part.tab);
    update(shared, |_, state| {
        if state.holder(&tab).is_some() {
            return state.add_region(&tab, &held.owner.id, &id);
        }
        let region = SavedRegion {
            daemon: held.owner.id.clone(),
            pane: Some(id.clone()),
            keyboard: true,
            weight: None,
        };
        state.add_tab(&window, SavedTab { id: tab.clone(), regions: vec![region] }, false, now_ms())
    })?;
    Ok(true)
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
