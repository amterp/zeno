use std::path::Path;

use zeno_core::composition::{DaemonId, SavedRegion, SavedTab, WindowName};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::floating::{Bounds, Change as FloatEdit, StackPosition};
use zeno_core::intent::Side;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::names::{Mint, Minter};
use zeno_core::spanning::{self, Spot};
use zeno_daemon_client::convert;
use zeno_daemon_proto::floating::read_bounds;
use zeno_daemon_proto::{
    self as proto, FloatingBounds, TabPartRequest, floating_pane, making, pane_request, placement,
    window_float_request::{self, Ask as FloatAsk, Then},
};
use zeno_lua::host::NewPlacement;
use zeno_lua::workspace::{Change, FloatScope, Rect};
use zeno_verbs::{Detail, Ending, Outcome, Reason};

use super::layout::{
    Copy, explanation, move_destination, move_pane, move_tree, pane_after_move, parts, read_part,
    repair_departure, swap, tab_parts, tiled_tab, tree, window_id, write_parts,
};
use super::{
    NewPaneWork, Owner, PART_WAIT, PaneTarget, Request, Shared, WorkspaceState, local_part, now_ms,
    pane_target, refused, selected_pane, state_refusal, uncertain, update,
};
use crate::session::{self, workspace as session_workspace};
use crate::workspace::{FloatChange, FloatingBounds as StateBounds, Refused, WindowFloatingEntry};

pub(super) fn validate_bounds(pane: &str, rect: Rect) -> Result<Bounds, Ending> {
    let numbers = [rect.x_fraction, rect.y_fraction, rect.width_fraction, rect.height_fraction];
    if !numbers.iter().all(|value| value.is_finite()) {
        return Err(state_refusal(&Refused::BoundsNotNumbers(PaneId::new(pane))));
    }
    #[expect(clippy::cast_possible_truncation, reason = "fractions are f32 on the wire")]
    let bounds = Bounds {
        x_fraction: rect.x_fraction as f32,
        y_fraction: rect.y_fraction as f32,
        width_fraction: rect.width_fraction as f32,
        height_fraction: rect.height_fraction as f32,
    };
    if ![bounds.x_fraction, bounds.y_fraction, bounds.width_fraction, bounds.height_fraction]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(state_refusal(&Refused::BoundsNotNumbers(PaneId::new(pane))));
    }
    if !bounds.is_inside_tab() {
        return Err(state_refusal(&Refused::BoundsOutsideWindow(PaneId::new(pane))));
    }
    Ok(bounds)
}

pub(super) fn parse_scope(scope: Option<&str>) -> Result<Option<FloatScope>, Ending> {
    match scope {
        None => Ok(None),
        Some("tab") => Ok(Some(FloatScope::Tab)),
        Some("window") => Ok(Some(FloatScope::Window)),
        Some(other) => {
            Err(refused(Reason::Invalid, format!("scope must be `tab` or `window`, not `{other}`")))
        }
    }
}

pub(super) fn validate_pane_move(change: &Change) -> Result<(), Ending> {
    let Change::PaneMove {
        pane,
        tab,
        window,
        split,
        floating,
        scope,
        rect,
        minimized,
        onto,
        new_tab,
        name,
    } = change
    else {
        unreachable!("validate_pane_move takes PaneMove");
    };
    let parsed_scope = parse_scope(scope.as_deref())?;
    let floats = floating.is_some() || scope.is_some() || rect.is_some() || minimized.is_some();
    if *new_tab
        && (tab.is_some() || window.is_some() || split.is_some() || onto.is_some() || floats)
    {
        return Err(refused(
            Reason::Invalid,
            "new_tab is a destination of its own, and takes only a name for the tab",
        ));
    }
    if name.is_some() && !new_tab {
        return Err(refused(Reason::Invalid, "name is for the tab new_tab makes"));
    }
    if onto.is_some() && (tab.is_some() || window.is_some() || floats) {
        return Err(refused(
            Reason::Invalid,
            "onto names the pane to go beside, and takes only a split side",
        ));
    }
    if *new_tab || onto.is_some() {
        return Ok(());
    }
    if tab.is_none()
        && window.is_none()
        && split.is_none()
        && floating.is_none()
        && rect.is_none()
        && minimized.is_none()
    {
        return Err(refused(
            Reason::Invalid,
            "pane.move needs a tab, a window, a split side, a pane to go onto, new_tab, or a \
             floating option",
        ));
    }
    if parsed_scope.is_some() && *floating != Some(true) {
        return Err(refused(Reason::Invalid, "scope requires floating = true"));
    }
    if *floating == Some(true) {
        if split.is_some() {
            return Err(refused(Reason::Invalid, "floating = true cannot be combined with split"));
        }
        if parsed_scope == Some(FloatScope::Window) && tab.is_some() {
            return Err(refused(
                Reason::Invalid,
                "window-scoped floating cannot be combined with tab",
            ));
        }
    }
    if *floating == Some(false) && (parsed_scope.is_some() || rect.is_some() || minimized.is_some())
    {
        return Err(refused(
            Reason::Invalid,
            "floating = false cannot be combined with scope, rect, or minimized",
        ));
    }
    if let Some(rect) = *rect {
        validate_bounds(pane, rect)?;
    }
    Ok(())
}

impl NewPaneWork {
    /// The id its caller drew for the pane, or a new one.
    fn named_or_drawn(&self) -> PaneId {
        self.pane.as_ref().map_or_else(|| Minter::new(Mint::Drawn).pane(), PaneId::new)
    }
}

pub(super) fn validate_new_pane(work: &NewPaneWork) -> Result<(), Ending> {
    let named = |kind: &str, name: &str| {
        session::valid_name(kind, name).map_err(|why| refused(Reason::Invalid, why))
    };
    if let Some(directory) = &work.directory
        && !Path::new(directory).is_absolute()
    {
        return Err(refused(Reason::Invalid, "the working directory must be absolute"));
    }
    if work.helper_of.is_some() || work.hidden {
        return Err(refused(
            Reason::Invalid,
            "workspace placement cannot be combined with hidden or helper_of",
        ));
    }
    let placement = &work.placement;
    if let Some(tab) = &placement.tab {
        named("tab", tab)?;
    }
    if let Some(window) = &placement.window {
        named("window", window)?;
    }
    if let Some(split) = &placement.split
        && Side::parse(split).is_none()
    {
        return Err(refused(Reason::Invalid, format!("no split side is called {split}")));
    }
    let parsed_scope = parse_scope(placement.scope.as_deref())?;
    if placement.floating == Some(false)
        && (parsed_scope.is_some() || placement.rect.is_some() || placement.minimized.is_some())
    {
        return Err(refused(
            Reason::Invalid,
            "floating = false cannot be combined with scope, rect, or minimized",
        ));
    }
    if placement.floating == Some(true) {
        if placement.split.is_some() {
            return Err(refused(Reason::Invalid, "floating = true cannot be combined with split"));
        }
    } else {
        if parsed_scope.is_some() {
            return Err(refused(Reason::Invalid, "scope requires floating = true"));
        }
        if placement.rect.is_some() || placement.minimized.is_some() {
            return Err(refused(Reason::Invalid, "rect and minimized require floating = true"));
        }
    }
    if let Some(rect) = placement.rect {
        validate_bounds("new", rect)?;
    }
    if let Some(beside) = &placement.beside {
        named("pane", beside)?;
        if placement.split.is_none() {
            return Err(refused(
                Reason::Invalid,
                "beside names the pane to split, so it needs split",
            ));
        }
        if placement.tab.is_some() || placement.window.is_some() {
            return Err(refused(
                Reason::Invalid,
                "beside says which tab and window, so it takes neither",
            ));
        }
    }
    if let Some(ratio) = placement.ratio_percent {
        if placement.split.is_none() {
            return Err(refused(Reason::Invalid, "ratio is a split's, so it needs split"));
        }
        if !(1..=99).contains(&ratio) {
            return Err(refused(Reason::Invalid, "ratio must be above 0 and below 1"));
        }
    }
    Ok(())
}

fn state_bounds(bounds: Bounds) -> StateBounds {
    StateBounds {
        x_fraction: bounds.x_fraction,
        y_fraction: bounds.y_fraction,
        width_fraction: bounds.width_fraction,
        height_fraction: bounds.height_fraction,
    }
}

fn wire_bounds(bounds: Bounds) -> FloatingBounds {
    FloatingBounds {
        x_fraction: bounds.x_fraction,
        y_fraction: bounds.y_fraction,
        width_fraction: bounds.width_fraction,
        height_fraction: bounds.height_fraction,
    }
}

fn bounds_from_state(bounds: StateBounds) -> Bounds {
    Bounds {
        x_fraction: bounds.x_fraction,
        y_fraction: bounds.y_fraction,
        width_fraction: bounds.width_fraction,
        height_fraction: bounds.height_fraction,
    }
}

/// The place for a pane floated over `tab`, or over `window` whichever tab it shows, when the
/// request names none: the next one free of the panes floating there. The ones over a tab are those
/// `copies` and this daemon's own part of it know of, so this waits for no other machine.
fn free_place(
    shared: &Shared,
    state: &WorkspaceState,
    window: Option<&WindowName>,
    tab: Option<&TabId>,
    copies: &[Copy],
) -> Bounds {
    let window = window.or_else(|| state.holder(tab?)).and_then(|window| state.window(window));
    let over_window = window
        .into_iter()
        .flat_map(|window| &window.floating)
        .map(|float| bounds_from_state(float.bounds));
    let tab = tab.or_else(|| window?.active_tab.as_ref());
    let own_part = tab.and_then(|tab| shared.lock().tab_record(tab.as_str()));
    let over_tab = own_part
        .iter()
        .chain(copies.iter().map(|copy| &copy.tab))
        .filter_map(|part| part.floating.as_ref())
        .flat_map(|floating| &floating.panes)
        .filter_map(|float| float.bounds.map(read_bounds));
    Bounds::for_new(over_window.chain(over_tab))
}

pub(super) fn tab_float_entry<'a>(
    part: &'a proto::Tab,
    pane: &str,
) -> Option<(usize, &'a proto::FloatingPane, usize)> {
    let panes = &part.floating.as_ref()?.panes;
    let index = panes.iter().position(
        |entry| matches!(&entry.member, Some(floating_pane::Member::Pane(id)) if id == pane),
    )?;
    Some((index, &panes[index], panes.len()))
}

pub(super) fn is_tab_float(part: &proto::Tab, pane: &str) -> bool {
    tab_float_entry(part, pane).is_some()
}

pub(super) fn focus_pane(
    shared: &Shared,
    state: &WorkspaceState,
    id: &str,
    pane: &PaneTarget,
) -> Result<Ending, Ending> {
    let pane_id = PaneId::new(id);
    if state
        .float(Some(&pane.owner.id), &pane_id)
        .is_some_and(|(_, e)| e.rev >= pane.window_float_rev)
    {
        return update(shared, |_, state| state.focus_float(&pane.owner.id, &pane_id, now_ms()));
    }
    if pane.part.hidden {
        return Err(refused(
            Reason::NoPane,
            format!("pane {id} is hidden; `zeno pane show {id}` brings it back"),
        ));
    }
    raise_in_tab(shared, state, id, pane)?;
    let tab = TabId::new(&pane.part.tab);
    update(shared, |session, state| {
        let still_in_tab = if pane.owner.link.is_none() {
            session.pane_tab_record(id).is_some_and(|record| record.tab == pane.part.tab)
        } else {
            shared.api.linked.pane(id).is_some_and(|(record, _)| !record.hidden)
        };
        if !still_in_tab {
            return Err(Refused::NoSuchPane(PaneId::new(id)));
        }
        state.focus_tab(&tab, Some((&pane.owner.id, &pane_id)), now_ms())
    })
}

/// Restores and raises a pane that floats over its tab. Does nothing to one that is tiled.
pub(super) fn raise_in_tab(
    shared: &Shared,
    state: &WorkspaceState,
    id: &str,
    pane: &PaneTarget,
) -> Result<(), Ending> {
    let Some((index, entry, total)) = tab_float_entry(&pane.part, id) else { return Ok(()) };
    let mut edits = Vec::new();
    if entry.minimized {
        edits.push(FloatEdit::Minimized(false));
    }
    if index + 1 < total {
        edits.push(FloatEdit::StackPosition(StackPosition::Front));
    }
    if !edits.is_empty() {
        apply_tab_float_edits(shared, state, pane, &PaneId::new(id), &edits)?;
    }
    Ok(())
}

pub(super) fn set_rect(
    shared: &Shared,
    state: &WorkspaceState,
    id: &str,
    source: &PaneTarget,
    rect: Rect,
) -> Result<Ending, Ending> {
    let bounds = validate_bounds(id, rect)?;
    if source.quick_terminal {
        return Err(refused(Reason::Cannot, "the quick terminal has its own panel"));
    }
    let pane_id = PaneId::new(id);
    if state
        .float(Some(&source.owner.id), &pane_id)
        .is_some_and(|(_, e)| e.rev >= source.window_float_rev)
    {
        return update(shared, |_, state| {
            state.set_float(&source.owner.id, &pane_id, FloatChange::Bounds(state_bounds(bounds)))
        });
    }
    if is_tab_float(&source.part, id) {
        return apply_tab_float_edits(
            shared,
            state,
            source,
            &pane_id,
            &[FloatEdit::Bounds(bounds)],
        );
    }
    Err(refused(Reason::Invalid, format!("pane {id} is not floating")))
}

pub(super) fn move_pane_with_float(
    shared: &Shared,
    state: &WorkspaceState,
    change: &Change,
    source: PaneTarget,
) -> Result<Ending, Ending> {
    let Change::PaneMove {
        pane: id,
        tab,
        window,
        split,
        floating,
        scope,
        rect,
        minimized,
        onto,
        new_tab,
        name,
    } = change
    else {
        unreachable!("move_pane_with_float takes PaneMove");
    };
    if source.quick_terminal {
        return Err(refused(Reason::Cannot, "the quick terminal has its own panel"));
    }
    let pane_id = PaneId::new(id);
    let parsed_scope = parse_scope(scope.as_deref())?;
    let bounds = rect.map(|rect| validate_bounds(id, rect)).transpose()?;
    let ws_float = state
        .float(Some(&source.owner.id), &pane_id)
        .filter(|(_, e)| e.rev >= source.window_float_rev)
        .map(|(w, e)| (w.window_id.clone(), e.bounds, e.minimized, e.rev));
    if *new_tab {
        if ws_float.is_some() {
            return Err(refused(
                Reason::Invalid,
                format!(
                    "pane {pane_id} floats over a window; tile it with floating = false before \
                     moving it into a tab of its own"
                ),
            ));
        }
        return super::layout::move_to_new_tab(shared, state, &pane_id, source, name.as_deref());
    }
    if let Some(onto) = onto {
        return move_onto(shared, state, &pane_id, source, onto, split.as_deref(), ws_float);
    }

    match floating {
        Some(true) if parsed_scope == Some(FloatScope::Window) => float_over_window(
            shared,
            state,
            &pane_id,
            &source,
            window.as_deref(),
            bounds,
            *minimized,
            ws_float.as_ref(),
        ),
        Some(true) => float_over_tab(
            shared,
            state,
            &pane_id,
            source,
            tab.as_deref(),
            window.as_deref(),
            bounds,
            *minimized,
            ws_float.as_ref(),
        ),
        Some(false) => unfloat_pane(
            shared,
            state,
            &pane_id,
            source,
            tab.as_deref(),
            window.as_deref(),
            split.as_deref(),
            ws_float,
        ),
        None => move_without_floating_flag(
            shared,
            state,
            &pane_id,
            source,
            tab.as_deref(),
            window.as_deref(),
            split.as_deref(),
            bounds,
            *minimized,
            ws_float,
        ),
    }
}

#[allow(clippy::too_many_arguments, reason = "all fields come from PaneMove")]
fn move_without_floating_flag(
    shared: &Shared,
    state: &WorkspaceState,
    pane_id: &PaneId,
    source: PaneTarget,
    tab: Option<&str>,
    window: Option<&str>,
    split: Option<&str>,
    bounds: Option<Bounds>,
    minimized: Option<bool>,
    ws_float: Option<(WindowName, StateBounds, bool, u64)>,
) -> Result<Ending, Ending> {
    let has_dest = tab.is_some() || window.is_some() || split.is_some();
    let has_float_edit = bounds.is_some() || minimized.is_some();
    if !has_dest {
        if ws_float.is_some() {
            return update_window_float_fields(
                shared,
                &source.owner.id,
                pane_id,
                bounds,
                minimized,
            );
        }
        if is_tab_float(&source.part, pane_id.as_str()) {
            let mut edits = Vec::new();
            if let Some(bounds) = bounds {
                edits.push(FloatEdit::Bounds(bounds));
            }
            if let Some(minimized) = minimized {
                edits.push(FloatEdit::Minimized(minimized));
            }
            return apply_tab_float_edits(shared, state, &source, pane_id, &edits);
        }
        return Err(refused(
            Reason::Invalid,
            format!("pane {pane_id} is not floating; pass floating = true to float it"),
        ));
    }
    if has_float_edit {
        if ws_float.is_some() && window.is_some() && tab.is_none() && split.is_none() {
            return float_over_window(
                shared,
                state,
                pane_id,
                &source,
                window,
                bounds,
                minimized,
                ws_float.as_ref(),
            );
        }
        if is_tab_float(&source.part, pane_id.as_str()) && split.is_none() {
            return float_over_tab(
                shared,
                state,
                pane_id,
                source,
                tab,
                window,
                bounds,
                minimized,
                ws_float.as_ref(),
            );
        }
        if ws_float.is_some() {
            return Err(refused(
                Reason::Invalid,
                format!(
                    "pane {pane_id} floats over a window; pass floating = true with scope = \
                     \"tab\" to float it over a tab"
                ),
            ));
        }
        return Err(refused(
            Reason::Invalid,
            format!("pane {pane_id} is not floating; pass floating = true to float it"),
        ));
    }
    move_to_tile(shared, state, pane_id, source, (tab, window, split), None, ws_float)
}

/// Moves a pane to a tile, and forgets the window it floated over when it floated over one.
/// `beside` is the pane a split goes beside, where the destination tab's selected pane is not it.
fn move_to_tile(
    shared: &Shared,
    state: &WorkspaceState,
    pane_id: &PaneId,
    source: PaneTarget,
    destination: (Option<&str>, Option<&str>, Option<&str>),
    beside: Option<&PaneId>,
    ws_float: Option<(WindowName, StateBounds, bool, u64)>,
) -> Result<Ending, Ending> {
    let (tab, window, split) = destination;
    let Some((wf_win, _, _, rev)) = ws_float else {
        return move_pane(shared, state, pane_id.as_str(), source, destination, beside);
    };
    let dest_window = window.or_else(|| tab.is_none().then_some(wf_win.as_str()));
    let owner = source.owner.id.clone();
    move_pane(shared, state, pane_id.as_str(), source, (tab, dest_window, split), beside)?;
    update(shared, |_, state| drop_float_if_present(state, &owner, pane_id, rev)).map_err(
        |ending| {
            uncertain(format!(
                "pane {pane_id} moved, then its window float entry could not be dropped: {}",
                explanation(&ending)
            ))
        },
    )?;
    Ok(Ending::done())
}

/// `pane.move` with `onto`: beside that pane on the `split` side, or with no side, trading
/// places with it in one tab and landing to its right across tabs.
fn move_onto(
    shared: &Shared,
    state: &WorkspaceState,
    pane_id: &PaneId,
    source: PaneTarget,
    onto: &str,
    split: Option<&str>,
    ws_float: Option<(WindowName, StateBounds, bool, u64)>,
) -> Result<Ending, Ending> {
    if onto == pane_id.as_str() {
        return Ok(Ending::done().again());
    }
    let anchor = PaneId::new(onto);
    let tab = tiled_tab(state, &anchor, &pane_target(shared, state, onto)?)?;
    let tiled = ws_float.is_none() && !is_tab_float(&source.part, pane_id.as_str());
    if split.is_none() && tiled && tab == source.part.tab {
        return swap(shared, state, &tab, pane_id, &anchor);
    }
    let destination = (Some(tab.as_str()), None, Some(split.unwrap_or("right")));
    move_to_tile(shared, state, pane_id, source, destination, Some(&anchor), ws_float)
}

fn update_window_float_fields(
    shared: &Shared,
    owner: &DaemonId,
    pane_id: &PaneId,
    bounds: Option<Bounds>,
    minimized: Option<bool>,
) -> Result<Ending, Ending> {
    update(shared, |_, state| {
        let mut changed = false;
        if let Some(bounds) = bounds {
            changed |=
                state.set_float(owner, pane_id, FloatChange::Bounds(state_bounds(bounds)))?;
        }
        if let Some(minimized) = minimized {
            changed |= state.set_float(owner, pane_id, FloatChange::Minimized(minimized))?;
        }
        Ok(changed)
    })
}

#[allow(clippy::too_many_arguments, reason = "two-step window float needs source and options")]
fn float_over_window(
    shared: &Shared,
    state: &WorkspaceState,
    pane_id: &PaneId,
    source: &PaneTarget,
    window: Option<&str>,
    bounds: Option<Bounds>,
    minimized: Option<bool>,
    ws_float: Option<&(WindowName, StateBounds, bool, u64)>,
) -> Result<Ending, Ending> {
    let source_tab = TabId::new(&source.part.tab);
    let own_window = match ws_float {
        Some((held, _, _, _)) => Some(held),
        None if source.part.hidden => None,
        None => state.holder(&source_tab),
    };
    let win = match (window, own_window) {
        (None, Some(own)) => own.clone(),
        _ => window_id(state, window)?,
    };
    if !state.window(&win).is_some_and(|record| record.open) {
        return Err(state_refusal(&Refused::WindowClosed(win)));
    }
    let identity = shared
        .lock()
        .workspace()
        .map(|ws| ws.daemon_identity.clone())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refused(Reason::Cannot, "the workstation daemon has no identity"))?;
    let bounds = bounds.unwrap_or_else(|| {
        ws_float
            .as_ref()
            .map(|(_, b, _, _)| bounds_from_state(*b))
            .or_else(|| {
                tab_float_entry(&source.part, pane_id.as_str())
                    .and_then(|(_, entry, _)| entry.bounds.map(read_bounds))
            })
            .unwrap_or_else(|| free_place(shared, state, Some(&win), None, &[]))
    });
    let same_window = ws_float.as_ref().is_some_and(|(w, _, _, _)| *w == win);
    let minimized = minimized.unwrap_or_else(|| {
        if same_window { ws_float.as_ref().is_some_and(|(_, _, m, _)| *m) } else { false }
    });
    let stale_tab = if !source.part.hidden && state.tab(&source_tab).is_some() {
        Some((source_tab, pane_after_move(&source.part, pane_id)))
    } else {
        stale_region_tab(state, &source.owner.id, pane_id).map(|tab| (tab, None))
    };
    let source_copies = match &stale_tab {
        Some((tab, _)) if state.tab(tab).is_some_and(|saved| saved.regions.len() > 1) => {
            tab_parts(shared, state, tab.as_str())?
        }
        _ => Vec::new(),
    };

    let (ws_changed, rev) = put_window_float_entry(
        shared,
        &win,
        &source.owner.id,
        pane_id,
        bounds,
        minimized,
        source.window_float_rev,
    )?;

    let ask = proto::WindowFloatRequest {
        ask: Some(FloatAsk::Float(window_float_request::Float {
            pane: pane_id.to_string(),
            workstation_daemon: identity,
            window_id: win.to_string(),
            rev,
        })),
    };
    let owner_reply = ask_window_float(shared, &source.owner, ask);
    let owner_done = match owner_reply {
        Ok(reply) if reply.outcome() == proto::Outcome::Done => true,
        Ok(reply) if reply.outcome() == proto::Outcome::AlreadySo => false,
        Ok(reply) => {
            if ws_float.is_none() {
                let _ = session_workspace::change(shared, |_, state| {
                    state.drop_float(&source.owner.id, pane_id, rev)
                });
            }
            return Err(refused(Reason::Cannot, reply.reason));
        }
        Err(message) => {
            // Link dropped mid-step: both steps are idempotent under the same rev, so a retry
            // under the same operation finishes cleanly without doubling.
            return Err(Ending::gave_up(Reason::Unreachable).with(Detail::Explanation { message }));
        }
    };

    let mut cleaned = false;
    if let Some((tab, replacement)) = stale_tab {
        let after_float = |ending: Ending| {
            uncertain(format!(
                "pane {pane_id} floated over {win}, then tab {tab} could not be updated: {}",
                explanation(&ending)
            ))
        };
        if !source_copies.is_empty() {
            repair_departure(shared, source_copies, &tab, pane_id, &source.owner.id)
                .map_err(after_float)?;
        }
        update(shared, |_, state| {
            state.remove_pane_from_tab(&tab, &source.owner.id, pane_id, replacement.clone())
        })
        .map_err(after_float)?;
        cleaned = true;
    }
    Ok(if ws_changed || owner_done || cleaned { Ending::done() } else { Ending::done().again() })
}

fn put_window_float_entry(
    shared: &Shared,
    win: &WindowName,
    owner: &DaemonId,
    pane_id: &PaneId,
    bounds: Bounds,
    minimized: bool,
    above_rev: u64,
) -> Result<(bool, u64), Ending> {
    let mut rev = 0u64;
    let changed = session_workspace::change(shared, |_, state| {
        if state.float(Some(owner), pane_id).is_some_and(|(_, held)| held.rev < above_rev) {
            state.drop_float(owner, pane_id, above_rev)?;
        }
        let entry = WindowFloatingEntry {
            pane_id: pane_id.clone(),
            daemon: owner.clone(),
            bounds: state_bounds(bounds),
            minimized,
            z_order: 0,
            rev: 0,
        };
        let changed = state.put_float(win, entry, above_rev)?;
        rev = state.float(Some(owner), pane_id).map_or(0, |(_, e)| e.rev);
        Ok(changed)
    })
    .map_err(|error| match error {
        crate::workspace::NotChanged::Refused(why) => state_refusal(&why),
        crate::workspace::NotChanged::HandingOver => refused(Reason::Cannot, session::HANDING_OVER),
        crate::workspace::NotChanged::Off(why) | crate::workspace::NotChanged::Malformed(why) => {
            refused(Reason::Cannot, why)
        }
    })?;
    Ok((changed, rev))
}

fn stale_region_tab(state: &WorkspaceState, owner: &DaemonId, pane_id: &PaneId) -> Option<TabId> {
    state.parts().windows.iter().flat_map(|w| &w.tabs).find_map(|tab| {
        tab.regions
            .iter()
            .any(|region| &region.daemon == owner && region.pane.as_ref() == Some(pane_id))
            .then(|| tab.id.clone())
    })
}

fn ask_window_float(
    shared: &Shared,
    owner: &Owner,
    ask: proto::WindowFloatRequest,
) -> Result<proto::TabPartReply, String> {
    let request = TabPartRequest {
        request: Some(Request::WindowFloat(ask)),
        expected: None,
        create_from_pane: None,
    };
    match &owner.link {
        None => Ok(local_part(shared, request)),
        Some(link) => link
            .tab_part(request, PART_WAIT)
            .ok_or_else(|| format!("{} did not answer the window float request", owner.id)),
    }
}

#[allow(clippy::too_many_arguments, reason = "tab float move takes destination and options")]
fn float_over_tab(
    shared: &Shared,
    state: &WorkspaceState,
    pane_id: &PaneId,
    source: PaneTarget,
    tab: Option<&str>,
    window: Option<&str>,
    bounds: Option<Bounds>,
    minimized: Option<bool>,
    ws_float: Option<&(WindowName, StateBounds, bool, u64)>,
) -> Result<Ending, Ending> {
    let dest_window = match (tab, window, ws_float) {
        (None, None, Some((wf_win, _, _, _))) => Some(wf_win.as_str()),
        _ => window,
    };
    let target = move_destination(state, &source.part.tab, tab, dest_window)?;
    let source_tab = TabId::new(&source.part.tab);
    let existing_tab = tab_float_entry(&source.part, pane_id.as_str());
    let chosen_bounds = bounds.unwrap_or_else(|| {
        ws_float
            .map(|(_, b, _, _)| bounds_from_state(*b))
            .or_else(|| existing_tab.and_then(|(_, e, _)| e.bounds.map(read_bounds)))
            .unwrap_or_else(|| {
                let copies = tab_parts(shared, state, target.as_str()).unwrap_or_default();
                free_place(shared, state, None, Some(&target), &copies)
            })
    });
    let chosen_minimized = minimized.unwrap_or_else(|| {
        ws_float
            .map(|(_, _, m, _)| *m)
            .or_else(|| existing_tab.map(|(_, e, _)| e.minimized))
            .unwrap_or(false)
    });

    if ws_float.is_none() && target == source_tab {
        let mut edits = Vec::new();
        if existing_tab.is_none() {
            edits.push(FloatEdit::Float(chosen_bounds));
            if chosen_minimized {
                edits.push(FloatEdit::Minimized(true));
            }
        } else {
            if let Some(bounds) = bounds {
                edits.push(FloatEdit::Bounds(bounds));
            }
            if let Some(minimized) = minimized {
                edits.push(FloatEdit::Minimized(minimized));
            }
        }
        if edits.is_empty() {
            return Ok(Ending::done().again());
        }
        return apply_tab_float_edits(shared, state, &source, pane_id, &edits);
    }

    place_as_tab_float(
        shared,
        state,
        pane_id,
        source,
        &source_tab,
        &target,
        chosen_bounds,
        chosen_minimized,
        ws_float.map(|(_, _, _, rev)| *rev),
    )
}

#[allow(clippy::too_many_arguments, reason = "cross-tab float move needs source, target, and rev")]
fn place_as_tab_float(
    shared: &Shared,
    state: &WorkspaceState,
    pane_id: &PaneId,
    source: PaneTarget,
    source_tab: &TabId,
    target: &TabId,
    chosen_bounds: Bounds,
    chosen_minimized: bool,
    window_float_rev: Option<u64>,
) -> Result<Ending, Ending> {
    let copies = tab_parts(shared, state, target.as_str())?;
    let (parts_vec, settled) = parts(&copies);
    let change = spanning::Change::Place {
        pane: pane_id.clone(),
        daemon: source.owner.id.clone(),
        at: Spot::Floating(chosen_bounds),
        join_zoom: false,
    };
    let mut layout = spanning::rearrange(&parts_vec, &settled, &change)
        .map_err(|why| refused(Reason::Cannot, why))?;
    if chosen_minimized {
        for write in &mut layout.writes {
            if let Some(entry) = write.layout.floating.iter_mut().find(|e| &e.pane == pane_id) {
                entry.minimized = true;
            }
        }
    }
    let Some(write) = layout.writes.iter().find(|write| write.daemon == source.owner.id) else {
        return Ok(Ending::done().again());
    };
    let into = move_tree(target, &copies, write);
    let moving = pane_request::Move {
        pane: pane_id.to_string(),
        placement: Some(proto::Placement { r#where: Some(placement::Where::InTree(into)) }),
    };
    let source_copies = if window_float_rev.is_none()
        && source_tab != target
        && state.tab(source_tab).is_some_and(|tab| tab.regions.len() > 1)
    {
        tab_parts(shared, state, source_tab.as_str())?
    } else {
        Vec::new()
    };
    let replacement = pane_after_move(&source.part, pane_id);
    source.owner.ask(shared, Request::Move(moving), Some(source.part))?;
    let after_move = |ending: Ending| {
        uncertain(format!(
            "pane {pane_id} moved on {}, then tab {target} could not be updated: {}",
            source.owner.id,
            explanation(&ending)
        ))
    };
    write_parts(shared, &copies, |copy| {
        if copy.owner.id == source.owner.id {
            return None;
        }
        layout
            .writes
            .iter()
            .find(|write| write.daemon == copy.owner.id)
            .map(|write| tree(target.as_str(), write))
    })
    .map_err(after_move)?;
    if !source_copies.is_empty() {
        repair_departure(shared, source_copies, source_tab, pane_id, &source.owner.id)
            .map_err(after_move)?;
    }
    update(shared, |_, state| {
        let mut changed = false;
        if let Some(rev) = window_float_rev {
            changed |= drop_float_if_present(state, &source.owner.id, pane_id, rev)?;
        }
        changed |= state.record_move(source_tab, target, &source.owner.id, pane_id, replacement)?;
        Ok(changed)
    })
    .map_err(after_move)?;
    Ok(Ending::done())
}

#[allow(clippy::too_many_arguments, reason = "unfloat handles both window and tab floats")]
fn unfloat_pane(
    shared: &Shared,
    state: &WorkspaceState,
    pane_id: &PaneId,
    source: PaneTarget,
    tab: Option<&str>,
    window: Option<&str>,
    split: Option<&str>,
    ws_float: Option<(WindowName, StateBounds, bool, u64)>,
) -> Result<Ending, Ending> {
    let has_dest = tab.is_some() || window.is_some() || split.is_some();
    if let Some((wf_win, _, _, rev)) = ws_float {
        if has_dest {
            let dest_window = window.or_else(|| tab.is_none().then_some(wf_win.as_str()));
            let owner = source.owner.id.clone();
            move_pane(shared, state, pane_id.as_str(), source, (tab, dest_window, split), None)?;
            update(shared, |_, state| drop_float_if_present(state, &owner, pane_id, rev)).map_err(
                |ending| {
                    uncertain(format!(
                        "pane {pane_id} tiled, then its window float entry could not be dropped: \
                         {}",
                        explanation(&ending)
                    ))
                },
            )?;
            return Ok(Ending::done());
        }
        return release_window_float_to_tile(shared, pane_id, source, &wf_win, rev);
    }

    if has_dest {
        return move_pane(shared, state, pane_id.as_str(), source, (tab, window, split), None);
    }
    if !is_tab_float(&source.part, pane_id.as_str()) {
        return Ok(Ending::done().again());
    }
    apply_tab_float_edits(shared, state, &source, pane_id, &[FloatEdit::Tile])
}

fn release_window_float_to_tile(
    shared: &Shared,
    pane_id: &PaneId,
    source: PaneTarget,
    wf_win: &WindowName,
    rev: u64,
) -> Result<Ending, Ending> {
    let release_rev = source.window_float_rev.max(rev);
    let ask = proto::WindowFloatRequest {
        ask: Some(FloatAsk::Release(window_float_request::Release {
            pane: pane_id.to_string(),
            rev: release_rev,
            then: Then::ShowBack.into(),
        })),
    };
    let reply = ask_window_float(shared, &source.owner, ask)
        .map_err(|why| refused(Reason::Unreachable, why))?;
    if !matches!(reply.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo) {
        return Err(refused(Reason::Cannot, reply.reason));
    }
    let landed_reply =
        source.owner.ask(shared, Request::Pane(pane_id.to_string()), None).map_err(|ending| {
            uncertain(format!(
                "pane {pane_id} returned from floating, then its tab could not be read: {}",
                explanation(&ending)
            ))
        })?;
    let landed_part = landed_reply.tab.ok_or_else(|| {
        uncertain(format!("pane {pane_id} returned from floating, then named no tab"))
    })?;
    let landed_tab = TabId::new(&landed_part.tab);
    let saved = SavedTab {
        id: landed_tab.clone(),
        regions: vec![SavedRegion {
            daemon: source.owner.id.clone(),
            pane: Some(pane_id.clone()),
            keyboard: true,
            weight: None,
        }],
    };
    update(shared, |_, state| {
        let dropped = drop_float_if_present(state, &source.owner.id, pane_id, rev)?;
        let placed = if state.holder(&landed_tab).is_none() {
            state.add_tab(wf_win, saved.clone(), false, now_ms())?
        } else {
            state.add_region(&landed_tab, &source.owner.id, pane_id)?
        };
        Ok(dropped || placed)
    })
    .map_err(|ending| {
        uncertain(format!(
            "pane {pane_id} returned to its tab, then workspace could not be updated: {}",
            explanation(&ending)
        ))
    })?;
    if is_tab_float(&landed_part, pane_id.as_str()) {
        let fresh_state =
            shared.workspace.now().map_err(|why| uncertain(format!("workspace read: {why}")))?;
        let landed_target = PaneTarget {
            owner: source.owner,
            part: landed_part,
            quick_terminal: source.quick_terminal,
            window_float_rev: landed_reply.window_float_rev,
        };
        apply_tab_float_edits(shared, &fresh_state, &landed_target, pane_id, &[FloatEdit::Tile])
            .map_err(|ending| {
                uncertain(format!(
                    "pane {pane_id} returned to tab {landed_tab}, then could not be tiled: {}",
                    explanation(&ending)
                ))
            })?;
    }
    Ok(Ending::done())
}

/// Drops a window-float entry if reconcile has not already removed it after the pane moved or
/// released, while still refusing if the pane was re-floated at a newer rev.
fn drop_float_if_present(
    state: &mut WorkspaceState,
    owner: &DaemonId,
    pane_id: &PaneId,
    rev: u64,
) -> Result<bool, Refused> {
    if state.float(Some(owner), pane_id).is_none() {
        return Ok(false);
    }
    state.drop_float(owner, pane_id, rev)
}

fn apply_tab_float_edits(
    shared: &Shared,
    state: &WorkspaceState,
    source: &PaneTarget,
    pane_id: &PaneId,
    edits: &[FloatEdit],
) -> Result<Ending, Ending> {
    let copies = tab_parts(shared, state, &source.part.tab)?;
    if copies.len() == 1 && !copies[0].part.copy.has_foreign() {
        let mut changed = false;
        let mut expected = Some(copies[0].tab.clone());
        for edit in edits {
            let change = match *edit {
                FloatEdit::Float(bounds) => {
                    pane_request::set_floating::Change::Float(wire_bounds(bounds))
                }
                FloatEdit::Tile => {
                    pane_request::set_floating::Change::Tile(pane_request::set_floating::Tile {})
                }
                FloatEdit::Bounds(bounds) => {
                    pane_request::set_floating::Change::Bounds(wire_bounds(bounds))
                }
                FloatEdit::Minimized(minimized) => {
                    pane_request::set_floating::Change::Minimized(minimized)
                }
                FloatEdit::StackPosition(pos) => pane_request::set_floating::Change::StackPosition(
                    match pos {
                        StackPosition::Front => proto::StackPosition::Front,
                        StackPosition::Back => proto::StackPosition::Back,
                    }
                    .into(),
                ),
            };
            let reply = copies[0].owner.ask(
                shared,
                Request::SetFloating(pane_request::SetFloating {
                    pane: pane_id.to_string(),
                    tab: Some(source.part.tab.clone()),
                    change: Some(change),
                }),
                expected.take(),
            )?;
            changed |= reply.outcome() == proto::Outcome::Done;
        }
        return Ok(if changed { Ending::done() } else { Ending::done().again() });
    }
    let mut current_copies = copies;
    let mut any_changed = false;
    for edit in edits {
        let (parts_vec, settled) = parts(&current_copies);
        let merged = spanning::rearrange(
            &parts_vec,
            &settled,
            &spanning::Change::Floating { pane: pane_id.clone(), change: *edit },
        )
        .map_err(|why| refused(Reason::Cannot, why))?;
        let ending = write_parts(shared, &current_copies, |copy| {
            merged
                .writes
                .iter()
                .find(|write| write.daemon == copy.owner.id)
                .map(|write| tree(&source.part.tab, write))
        })?;
        any_changed |= !ending.already;
        if edits.len() > 1 {
            current_copies = tab_parts(shared, state, &source.part.tab)?;
        }
    }
    Ok(if any_changed { Ending::done() } else { Ending::done().again() })
}

pub(super) fn new_pane(
    shared: &Shared,
    state: &WorkspaceState,
    from: Option<&str>,
    work: &NewPaneWork,
) -> Result<Ending, Ending> {
    validate_new_pane(work)?;
    let owner = match (work.machine.as_deref().filter(|m| !m.is_empty()), from) {
        (Some(machine), _) => Owner::named(shared, state, machine)?,
        (None, Some(from)) => Owner::named(shared, state, from)?,
        (None, None) => Owner::local(shared, state),
    };
    let placement = &work.placement;
    let scope = parse_scope(placement.scope.as_deref())?;
    if placement.floating == Some(true) && scope == Some(FloatScope::Window) {
        return new_window_float(shared, state, &owner, work);
    }
    if placement.floating == Some(true) {
        return new_tab_float(shared, state, &owner, work);
    }
    new_tiled_pane(shared, state, &owner, work)
}

/// The pane that a pane of a named type takes its directory from when nobody named one: the one its
/// placement names, if `owner` holds it.
fn directory_source(shared: &Shared, owner: &Owner, work: &NewPaneWork) -> Option<String> {
    if work.typed.name.is_none() || work.directory.is_some() {
        return None;
    }
    let pane = work.placement.tab.as_ref()?;
    let held = if owner.link.is_none() {
        shared.lock().runs(pane)
    } else {
        let holding = shared.api.linked.holding(pane);
        holding.is_some_and(|reaching| reaching.peer.name == owner.id.as_str())
    };
    held.then(|| pane.clone())
}

/// Makes the pane `work` describes on `owner` and returns its callsign. `expected` is the tab as
/// the placement was worked out from.
fn create(
    shared: &Shared,
    owner: &Owner,
    work: &NewPaneWork,
    pane: &PaneId,
    placement: proto::Placement,
    expected: Option<proto::Tab>,
) -> Result<String, Ending> {
    if let Some(target) = &work.conversation {
        return super::conversation::create(
            shared,
            pane.as_str(),
            placement,
            target.clone(),
            expected.as_ref(),
        );
    }
    let create = pane_request::Create {
        pane: pane.to_string(),
        placement: Some(placement),
        command: work.run.clone(),
        directory: work.directory.clone(),
        name: work.name.clone(),
        quiet: work.quiet.unwrap_or(false),
        show_in_sidebar: work.show_in_sidebar,
        env: work.env.clone().into_iter().collect(),
        r#type: work.typed.name.clone(),
        args_json: work.typed.args_json(),
        ..Default::default()
    };
    let made = owner.send(
        shared,
        TabPartRequest {
            request: Some(Request::Create(Box::new(create))),
            expected,
            create_from_pane: directory_source(shared, owner, work),
        },
        true,
    )?;
    Ok(made.created.map_or_else(String::new, |created| created.callsign))
}

fn new_window_float(
    shared: &Shared,
    state: &WorkspaceState,
    owner: &Owner,
    work: &NewPaneWork,
) -> Result<Ending, Ending> {
    let win = place_for_new(shared, state, &work.placement)?.window;
    if !state.window(&win).is_some_and(|record| record.open) {
        return Err(state_refusal(&Refused::WindowClosed(win)));
    }
    let bounds = work
        .placement
        .rect
        .map(|rect| validate_bounds("new", rect))
        .transpose()?
        .unwrap_or_else(|| free_place(shared, state, Some(&win), None, &[]));
    let minimized = work.placement.minimized.unwrap_or(false);
    let identity = shared
        .lock()
        .workspace()
        .map(|ws| ws.daemon_identity.clone())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refused(Reason::Cannot, "the workstation daemon has no identity"))?;

    let mut mint = Minter::new(Mint::Drawn);
    let (tab, pane) = (mint.tab(), work.named_or_drawn());
    let at = proto::Placement { r#where: Some(making::new_tab(tab.to_string(), true)) };
    let callsign = create(shared, owner, work, &pane, at, None)?;

    let mut rev = 0u64;
    session_workspace::change(shared, |_, state| {
        let entry = WindowFloatingEntry {
            pane_id: pane.clone(),
            daemon: owner.id.clone(),
            bounds: state_bounds(bounds),
            minimized,
            z_order: 0,
            rev: 0,
        };
        let changed = state.put_float(&win, entry, 0)?;
        rev = state.float(Some(&owner.id), &pane).map_or(0, |(_, e)| e.rev);
        Ok(changed)
    })
    .map_err(|error| {
        uncertain(format!("created pane {pane}, then could not record its window float: {error:?}"))
    })?;

    let ask = proto::WindowFloatRequest {
        ask: Some(FloatAsk::Float(window_float_request::Float {
            pane: pane.to_string(),
            workstation_daemon: identity,
            window_id: win.to_string(),
            rev,
        })),
    };
    match ask_window_float(shared, owner, ask) {
        Ok(reply)
            if matches!(reply.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo) =>
        {
            Ok(Ending::done().with(Detail::Made { pane: pane.to_string(), callsign }))
        }
        Ok(reply) => Err(uncertain(format!(
            "created pane {pane}, then {} refused to float it: {}",
            owner.id, reply.reason
        ))),
        Err(why) => Err(uncertain(format!(
            "created pane {pane}, then could not finish floating it over {win}: {why}"
        ))),
    }
}

/// Where a new pane goes: over `window`, or in `tab`, which is the one `window` shows when none
/// was named.
struct NewPlace {
    window: WindowName,
    tab: Option<TabId>,
}

/// A placement's `tab` is a tab's id, or a pane's id for wherever that pane is now.
fn place_for_new(
    shared: &Shared,
    state: &WorkspaceState,
    placement: &NewPlacement,
) -> Result<NewPlace, Ending> {
    let asked =
        placement.window.as_deref().map(|window| window_id(state, Some(window))).transpose()?;
    let shown = |window: WindowName| {
        let tab = state.window(&window).and_then(|record| record.active_tab.clone());
        NewPlace { window, tab }
    };
    let Some(named) = placement.tab.as_deref() else {
        return Ok(shown(asked.map_or_else(|| window_id(state, None), Ok)?));
    };
    let tab = TabId::new(named);
    let place = match state.holder(&tab) {
        Some(window) => NewPlace { window: window.clone(), tab: Some(tab) },
        None => match place_of_pane(shared, state, named)? {
            PanePlace::Over(window) => shown(window),
            PanePlace::In { window, tab } => NewPlace { window, tab: Some(tab) },
        },
    };
    if let Some(asked) = asked.filter(|asked| *asked != place.window) {
        return Err(refused(Reason::NoTab, format!("window {asked} does not hold tab {named}")));
    }
    Ok(place)
}

enum PanePlace {
    Over(WindowName),
    In { window: WindowName, tab: TabId },
}

fn place_of_pane(shared: &Shared, state: &WorkspaceState, id: &str) -> Result<PanePlace, Ending> {
    let pane = pane_target(shared, state, id).map_err(|ending| {
        if ending.reason == Some(Reason::NoPane) {
            refused(Reason::NoTab, format!("no tab or pane is called {id}"))
        } else {
            ending
        }
    })?;
    if pane.quick_terminal {
        return Err(refused(Reason::Cannot, "the quick terminal has its own panel"));
    }
    if let Some((window, _)) = state
        .float(Some(&pane.owner.id), &PaneId::new(id))
        .filter(|(_, entry)| entry.rev >= pane.window_float_rev)
    {
        return Ok(PanePlace::Over(window.window_id.clone()));
    }
    if pane.part.hidden {
        return Err(refused(
            Reason::Cannot,
            format!(
                "pane {id} is hidden, so no window has a place beside it for a new pane. Name a \
                 window, or bring the pane back with `zeno pane show {id}`"
            ),
        ));
    }
    let tab = TabId::new(&pane.part.tab);
    let window = state
        .holder(&tab)
        .cloned()
        .ok_or_else(|| state_refusal(&Refused::NoSuchTab(tab.clone())))?;
    Ok(PanePlace::In { window, tab })
}

fn target_tab_for_new(
    shared: &Shared,
    state: &WorkspaceState,
    placement: &NewPlacement,
) -> Result<TabId, Ending> {
    let NewPlace { window, tab } = place_for_new(shared, state, placement)?;
    tab.ok_or_else(|| refused(Reason::NoTab, format!("window {window} shows no tab")))
}

/// The pane a new pane placed with `split` goes beside. A float is never split, so it is in the tab
/// even when a float has the keyboard or is the pane named.
pub(super) fn pane_to_split(
    shared: &Shared,
    state: &WorkspaceState,
    placement: &NewPlacement,
) -> Result<PaneId, Ending> {
    selected_to_split(state, &target_tab_for_new(shared, state, placement)?)
}

fn selected_to_split(state: &WorkspaceState, tab: &TabId) -> Result<PaneId, Ending> {
    state
        .tab(tab)
        .and_then(selected_pane)
        .cloned()
        .ok_or_else(|| refused(Reason::NoPane, format!("tab {tab} has no selected pane to split")))
}

fn new_tab_float(
    shared: &Shared,
    state: &WorkspaceState,
    owner: &Owner,
    work: &NewPaneWork,
) -> Result<Ending, Ending> {
    let target = target_tab_for_new(shared, state, &work.placement)?;
    let copies = tab_parts(shared, state, target.as_str())?;
    let bounds = work
        .placement
        .rect
        .map(|rect| validate_bounds("new", rect))
        .transpose()?
        .unwrap_or_else(|| free_place(shared, state, None, Some(&target), &copies));
    let minimized = work.placement.minimized.unwrap_or(false);
    let pane = work.named_or_drawn();
    create_in_spanning_tab(
        shared,
        &target,
        &copies,
        owner,
        work,
        &pane,
        Spot::Floating(bounds),
        minimized,
    )
}

fn new_tiled_pane(
    shared: &Shared,
    state: &WorkspaceState,
    owner: &Owner,
    work: &NewPaneWork,
) -> Result<Ending, Ending> {
    let placement = &work.placement;
    let beside = placement.beside.as_deref().map(PaneId::new);
    let target = match &beside {
        Some(beside) => {
            let named = pane_target(shared, state, beside.as_str())?;
            TabId::new(tiled_tab(state, beside, &named)?)
        }
        None => target_tab_for_new(shared, state, placement)?,
    };
    let copies = tab_parts(shared, state, target.as_str())?;
    let (parts_vec, _) = parts(&copies);
    let at = match placement.split.as_deref().and_then(Side::parse) {
        Some(side) => {
            let anchor = match beside {
                Some(beside) => beside,
                None => selected_to_split(state, &target)?,
            };
            if !spanning::held(&parts_vec, &anchor) {
                return Err(refused(
                    Reason::NoPane,
                    format!("tab {target} no longer holds pane {anchor}"),
                ));
            }
            let ratio = placement.ratio_percent.map(|percent| f32::from(percent) / 100.0);
            Spot::Beside { pane: anchor, side, ratio }
        }
        None if copies.len() == 1
            && copies[0].owner.id == owner.id
            && !copies[0].part.copy.has_foreign() =>
        {
            let last = convert::tab(copies[0].tab.clone()).and_then(|tab| {
                tab.root.and_then(|root| root.panes().last().map(|pane| (*pane).clone()))
            });
            match last {
                Some(last) => Spot::Beside { pane: last, side: Side::Right, ratio: None },
                None => Spot::Column,
            }
        }
        None => Spot::Column,
    };
    let pane = work.named_or_drawn();
    create_in_spanning_tab(shared, &target, &copies, owner, work, &pane, at, false)
}

#[allow(clippy::too_many_arguments, reason = "creates pane into a spanning tab layout")]
fn create_in_spanning_tab(
    shared: &Shared,
    target: &TabId,
    copies: &[Copy],
    owner: &Owner,
    work: &NewPaneWork,
    pane: &PaneId,
    at: Spot,
    minimized: bool,
) -> Result<Ending, Ending> {
    let (parts_vec, settled) = parts(copies);
    let change = spanning::Change::Place {
        pane: pane.clone(),
        daemon: owner.id.clone(),
        at,
        join_zoom: false,
    };
    let mut layout = spanning::rearrange(&parts_vec, &settled, &change)
        .map_err(|why| refused(Reason::Cannot, why))?;
    if minimized {
        for write in &mut layout.writes {
            if let Some(entry) = write.layout.floating.iter_mut().find(|e| &e.pane == pane) {
                entry.minimized = true;
            }
        }
    }
    let write =
        layout.writes.iter().find(|write| write.daemon == owner.id).ok_or_else(|| {
            refused(Reason::Cannot, format!("could not place pane in tab {target}"))
        })?;
    let into = move_tree(target, copies, write);
    let at = proto::Placement { r#where: Some(placement::Where::InTree(into)) };
    let expected =
        copies.iter().find(|copy| copy.owner.id == owner.id).map(|copy| copy.tab.clone());
    let callsign = create(shared, owner, work, pane, at, expected)?;
    let made = Detail::Made { pane: pane.to_string(), callsign };
    let after_create = |ending: Ending| {
        log::warn(
            "verb.pane_new.tab_not_updated",
            fields! {
                "pane" => pane.to_string(),
                "tab" => target.to_string(),
                "machine" => owner.id.to_string(),
                "why" => explanation(&ending),
                "impact" => "the pane is running, and a window may not draw it in its tab. The \
                             request ends unknown and names the pane",
                "check" => "whether every machine holding the tab is still linked, and whether \
                            the tab was closed or rearranged as the pane was made",
            },
        );
        Ending::unknown(Reason::Interrupted).with(made.clone())
    };
    for copy in copies.iter().filter(|copy| copy.owner.id != owner.id) {
        if let Some(write) = layout.writes.iter().find(|write| write.daemon == copy.owner.id) {
            place_in_copy(shared, copy, target, pane, write).map_err(after_create)?;
        }
    }
    update(shared, |_, state| state.add_region(target, &owner.id, pane)).map_err(after_create)?;
    Ok(Ending::done().with(made))
}

/// Writes `write`, which places the new `pane`, to another machine's copy of its tab. A window
/// that saw the pane appear may have written it there first, or changed something else about the
/// tab, so a refused write is judged again by the copy as it is now.
fn place_in_copy(
    shared: &Shared,
    copy: &Copy,
    target: &TabId,
    pane: &PaneId,
    write: &spanning::Write,
) -> Result<(), Ending> {
    let write_against = |expected: &proto::Tab| {
        let write = proto::TabRequest { request: Some(tree(target.as_str(), write)) };
        copy.owner.ask(shared, Request::TabWrite(write), Some(expected.clone())).map(drop)
    };
    let Err(refusal) = write_against(&copy.tab) else { return Ok(()) };
    if refusal.outcome != Outcome::Refused {
        return Err(refusal);
    }
    let now = read_part(shared, copy.owner.clone(), target.as_str(), None)?;
    if spanning::foreign_panes(&now.part.copy).any(|(held, _)| held == pane) {
        return Ok(());
    }
    write_against(&now.tab)
}
