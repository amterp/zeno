//! `workspace.batch`: several workspace changes carried out as one try.
//!
//! Every change is checked before any takes effect, so a batch that names a missing window or a
//! pane that is not tiled changes nothing. The changes then run in the order given. A run of
//! changes to the workspace's own state - frames, sidebars, focus and tab order - is written in
//! one commit, which the app hears as one workspace and lays out once. A change to a tab's
//! layout (zoom, a name, a color, a pane's place) is written to the tab part of the machine that
//! holds it, as the single verb would.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use zeno_core::composition::{Frame, WindowName};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_lua::host::Guards;
use zeno_lua::workspace::Change;
use zeno_verbs::{Detail, Ending, Reason};

use super::{
    PaneTarget, Refused, Shared, WorkspaceState, check_guards, float, guard_pane, layout, now_ms,
    pane_target, refused, state_refusal, update,
};

/// The most changes one batch carries. The Lua call refuses a longer list before it is sent;
/// this holds the line for a batch that arrives over a link or the API.
const MOST_CHANGES: usize = 64;

pub(super) fn validate(changes: &[Change]) -> Result<(), Ending> {
    if changes.is_empty() {
        return Err(refused(Reason::Invalid, "a batch needs at least one change"));
    }
    if changes.len() > MOST_CHANGES {
        return Err(refused(
            Reason::Invalid,
            format!(
                "a batch holds at most {MOST_CHANGES} changes, and this one has {}",
                changes.len()
            ),
        ));
    }
    for (index, change) in changes.iter().enumerate() {
        if !batchable(change) {
            return Err(numbered(
                index,
                change,
                refused(Reason::Invalid, format!("{} cannot be batched", change.verb())),
            ));
        }
        super::validate(change).map_err(|ending| numbered(index, change, ending))?;
    }
    Ok(())
}

/// Making and closing windows, tabs and conversation panes stay single verbs: each makes or ends
/// something a later change would have to name before it exists, and a batch of batches says
/// nothing one batch cannot. A `pane.move` into a tab of its own makes one too.
fn batchable(change: &Change) -> bool {
    !matches!(
        change,
        Change::WindowNew { .. }
            | Change::WindowClose { .. }
            | Change::WindowForget { .. }
            | Change::TabNew { .. }
            | Change::TabClose { .. }
            | Change::PaneMove { new_tab: true, .. }
            | Change::MsgOpen { .. }
            | Change::MsgClose { .. }
            | Change::Batch { .. }
    )
}

/// Whether the change is to the workspace's own state alone, so that it can share a commit.
fn changes_state_alone(change: &Change) -> bool {
    matches!(
        change,
        Change::WindowFocus { .. }
            | Change::WindowSetFrame { .. }
            | Change::WindowSetSidebar { .. }
            | Change::TabFocus { .. }
            | Change::TabReorder { .. }
    )
}

pub(super) fn perform(
    shared: &Shared,
    state: &WorkspaceState,
    changes: &[Change],
    guards: &Guards,
    deadline: Instant,
) -> Result<Ending, Ending> {
    let first = changes.first().expect("a validated batch has a change");
    // The pane a guard was checked against when the first change names none, which each commit
    // finds again under the workspace's lock: a window that moved on meanwhile is refused.
    let mut guarded = None;
    if !guards.expect.is_empty() || !guards.unless.is_empty() {
        let id = first.pane().map(str::to_owned).or_else(|| guard_pane(state, first, None));
        let id = id.ok_or_else(|| {
            refused(Reason::Invalid, "the batch's first change has no pane to guard")
        })?;
        check_guards(shared, &id, guards)?;
        if first.pane().is_none() {
            guarded = Some(id);
        }
    }
    check(shared, state, changes)?;
    if crate::clock::machine_now() >= deadline {
        return Err(Ending::gave_up(Reason::Late));
    }

    let mut committing = Committing { first, guarded: guarded.as_deref() };
    let mut altered = false;
    let mut run: Vec<(usize, &Change)> = Vec::new();
    // A change that fails after an earlier one took effect ends the batch as having acted, so
    // the operation is not tried again over what it already changed.
    let after = |altered: bool, ending: Ending| if altered { partly(&ending) } else { ending };
    for (index, change) in changes.iter().enumerate() {
        if changes_state_alone(change) {
            run.push((index, change));
            continue;
        }
        altered |= committing.commit(shared, &run).map_err(|ending| after(altered, ending))?;
        run.clear();
        let ending = layout_change(shared, change)
            .map_err(|ending| after(altered, numbered(index, change, ending)))?;
        altered |= !ending.already;
        if matches!(change, Change::TabHide { .. }) {
            // Hiding a tab moves the keyboard off it, so the guarded pane may be gone by the
            // batch's own doing.
            committing.guarded = None;
        }
    }
    altered |= committing.commit(shared, &run).map_err(|ending| after(altered, ending))?;
    Ok(if altered { Ending::done() } else { Ending::done().again() })
}

/// An ending for a change that failed once earlier changes of its batch had taken effect.
fn partly(ending: &Ending) -> Ending {
    let why = layout::explanation(ending).to_string();
    Ending::unknown(Reason::Interrupted)
        .with(Detail::Explanation { message: format!("{why}; the changes before it took effect") })
}

/// Checks every change against the workspace as it stands, and has none of them take effect.
/// The changes to the workspace's own state are rehearsed in order on a copy of it, so one that
/// an earlier change in the batch makes possible is judged after that change. A `pane.move`
/// changes layouts this check does not rehearse, so a zoom, a resize or a floating pane's bounds
/// after one is judged as its change runs.
fn check(shared: &Shared, state: &WorkspaceState, changes: &[Change]) -> Result<(), Ending> {
    let mut rehearsal = state.clone();
    let mut moved = false;
    let mut zoomed = BTreeSet::new();
    let mut hidden = Hidden::default();
    for (index, change) in changes.iter().enumerate() {
        let failed = |ending| numbered(index, change, ending);
        hidden.allows(change).map_err(failed)?;
        if changes_state_alone(change) {
            apply(&mut rehearsal, change).map_err(|why| failed(state_refusal(&why)))?;
            continue;
        }
        match change {
            Change::TabRename { tab, .. } => known_tab(state, tab).map_err(failed)?,
            Change::TabColor { tab, color } => {
                known_tab(state, tab).map_err(failed)?;
                if let Some(color) = color {
                    zeno_core::color::parse_color_request(color)
                        .map_err(|why| failed(refused(Reason::Invalid, why)))?;
                }
            }
            Change::TabHide { tab } => {
                let copies = layout::every_part(shared, state, tab).map_err(failed)?;
                hidden.hide(tab, copies.iter().flat_map(|copy| &copy.part.holds));
                rehearsal
                    .drop_tabs(&[TabId::new(tab)])
                    .map_err(|why| failed(state_refusal(&why)))?;
            }
            Change::TabZoom { tab, panes } => {
                if moved {
                    known_tab(state, tab).map_err(failed)?;
                } else {
                    layout::zoomable(shared, state, tab, panes).map_err(failed)?;
                }
                zoomed.insert(tab.as_str());
            }
            Change::TabUnzoom { tab } => {
                if moved {
                    known_tab(state, tab).map_err(failed)?;
                } else {
                    layout::zoomable(shared, state, tab, &[]).map_err(failed)?;
                }
                zoomed.insert(tab.as_str());
            }
            Change::PaneSetRect { pane, .. } => {
                let target = pane_target(shared, state, pane).map_err(failed)?;
                if !moved {
                    floating(state, pane, &target).map_err(failed)?;
                }
            }
            Change::PaneFocus { pane }
            | Change::PaneMove { pane, .. }
            | Change::PaneSetFontSize { pane, .. } => {
                let target = pane_target(shared, state, pane).map_err(failed)?;
                let over = window_floated_over(state, pane, &target)
                    .filter(|_| !hidden.moved.contains_key(pane));
                if let Change::PaneMove { onto, .. } = change {
                    let onto_tab = if let Some(onto) = onto {
                        let anchor = pane_target(shared, state, onto).map_err(failed)?;
                        if !moved {
                            layout::tiled_tab(state, &PaneId::new(onto), &anchor)
                                .map_err(failed)?;
                        }
                        match hidden.moved.get(onto) {
                            Some(moved_tab) => Some(moved_tab.clone()),
                            None => Some(Some(anchor.part.tab.clone())),
                        }
                    } else {
                        None
                    };
                    moved = true;
                    if let Some(tab) = onto_tab {
                        hidden.moved.insert(pane.clone(), tab);
                    } else {
                        match destination(&rehearsal, change, over) {
                            Destination::Tab(tab) => hidden.moved.insert(pane.clone(), Some(tab)),
                            Destination::OverWindow => hidden.moved.insert(pane.clone(), None),
                            Destination::Stays => None,
                        };
                    }
                } else if matches!(change, Change::PaneFocus { .. }) && over.is_none() {
                    // A later move that names only this window goes to the tab it then shows.
                    let tab = match hidden.moved.get(pane) {
                        Some(to) => to.clone(),
                        None => Some(target.part.tab.clone()),
                    };
                    if let Some(tab) = tab {
                        let _ = rehearsal.focus_tab(&TabId::new(tab), None, now_ms());
                    }
                }
            }
            Change::PaneResize { pane, .. } => {
                let target = pane_target(shared, state, pane).map_err(failed)?;
                // A zoom decides which of its tab's dividers are on screen for a resize to move.
                if !moved && !zoomed.contains(target.part.tab.as_str()) {
                    layout::resizable(shared, state, change, &target).map_err(failed)?;
                }
            }
            _ => unreachable!("validation lets only batchable changes through"),
        }
    }
    Ok(())
}

/// The window `pane` floats over, if it does.
fn window_floated_over(
    state: &WorkspaceState,
    pane: &str,
    target: &PaneTarget,
) -> Option<WindowName> {
    let (window, float) = state.float(Some(&target.owner.id), &PaneId::new(pane))?;
    (float.rev >= target.window_float_rev).then(|| window.window_id.clone())
}

/// Where a `pane.move` leaves its pane.
enum Destination {
    Tab(String),
    OverWindow,
    Stays,
}

/// Where `change`, a `pane.move`, leaves its pane. `over` is the window it floats over before.
fn destination(state: &WorkspaceState, change: &Change, over: Option<WindowName>) -> Destination {
    let Change::PaneMove { tab, window, split, floating, scope, rect, minimized, .. } = change
    else {
        return Destination::Stays;
    };
    let edits_float = floating.is_none() && (rect.is_some() || minimized.is_some());
    if (*floating == Some(true) && scope.as_deref() == Some("window"))
        || (edits_float && over.is_some())
    {
        return Destination::OverWindow;
    }
    if let Some(tab) = tab {
        return Destination::Tab(tab.clone());
    }
    let leaves_window = split.is_some() || *floating == Some(true);
    window
        .as_deref()
        .map(WindowName::new)
        .or(over.filter(|_| leaves_window))
        .and_then(|window| state.window(&window)?.active_tab.as_ref())
        .map_or(Destination::Stays, |tab| Destination::Tab(tab.to_string()))
}

/// The tabs earlier changes of a batch hide, and the panes in them, which no later change of the
/// batch can act on.
#[derive(Default)]
struct Hidden {
    tabs: BTreeSet<String>,
    panes: BTreeSet<String>,
    /// The panes earlier changes move, each with the tab it goes to. None is over a window.
    moved: BTreeMap<String, Option<String>>,
}

impl Hidden {
    /// Hides `tab`, which held `panes` before the batch, with the panes it holds by now.
    fn hide<P: ToString>(&mut self, tab: &str, panes: impl Iterator<Item = P>) {
        let stayed = panes.map(|pane| pane.to_string()).filter(|id| !self.moved.contains_key(id));
        let arrived = self.moved.iter().filter(|(_, to)| to.as_deref() == Some(tab));
        let holds: Vec<String> = stayed.chain(arrived.map(|(pane, _)| pane.clone())).collect();
        self.panes.extend(holds);
        self.tabs.insert(tab.to_string());
    }

    fn allows(&self, change: &Change) -> Result<(), Ending> {
        let (tabs, panes): (Vec<&String>, &[String]) = match change {
            Change::TabReorder { tab, before, after, .. } => {
                (std::iter::once(tab).chain(before).chain(after).collect(), &[])
            }
            Change::TabZoom { tab, panes } => (vec![tab], panes),
            Change::TabFocus { tab }
            | Change::TabRename { tab, .. }
            | Change::TabColor { tab, .. }
            | Change::TabHide { tab }
            | Change::TabUnzoom { tab } => (vec![tab], &[]),
            Change::PaneMove { pane, tab, onto, .. } => {
                let mut check_panes = vec![pane];
                if let Some(onto) = onto {
                    check_panes.push(onto);
                }
                for p in check_panes {
                    if self.panes.contains(p.as_str()) {
                        return Err(refused(
                            Reason::Invalid,
                            format!("pane {p} is in a tab an earlier change of the batch hid"),
                        ));
                    }
                }
                (tab.iter().collect(), &[])
            }
            Change::PaneFocus { pane }
            | Change::PaneSetRect { pane, .. }
            | Change::PaneResize { pane, .. }
            | Change::PaneSetFontSize { pane, .. } => (Vec::new(), std::slice::from_ref(pane)),
            _ => return Ok(()),
        };
        if let Some(tab) = tabs.into_iter().find(|tab| self.tabs.contains(*tab)) {
            let why = format!("an earlier change of the batch hides tab {tab}");
            return Err(refused(Reason::NoTab, why));
        }
        if let Some(pane) = panes.iter().find(|pane| self.panes.contains(*pane)) {
            let why = format!("an earlier change of the batch hides the tab holding pane {pane}");
            return Err(refused(Reason::NoPane, why));
        }
        Ok(())
    }
}

/// Whether `pane.set_rect` would find the pane floating, as it asks when it runs.
fn floating(state: &WorkspaceState, pane: &str, target: &PaneTarget) -> Result<(), Ending> {
    if target.quick_terminal {
        return Err(refused(Reason::Cannot, "the quick terminal has its own panel"));
    }
    let over_a_window = state.float(Some(&target.owner.id), &PaneId::new(pane)).is_some();
    if over_a_window || float::is_tab_float(&target.part, pane) {
        Ok(())
    } else {
        Err(refused(Reason::Invalid, format!("pane {pane} is not floating")))
    }
}

fn known_tab(state: &WorkspaceState, tab: &str) -> Result<(), Ending> {
    state
        .tab(&TabId::new(tab))
        .map(|_| ())
        .ok_or_else(|| refused(Reason::NoTab, format!("no window holds tab {tab}")))
}

struct Committing<'a> {
    first: &'a Change,
    guarded: Option<&'a str>,
}

impl Committing<'_> {
    /// Writes a run of changes to the workspace's own state in one commit, or none of them.
    fn commit(&self, shared: &Shared, run: &[(usize, &Change)]) -> Result<bool, Ending> {
        if run.is_empty() {
            return Ok(false);
        }
        let mut failed = None;
        let ending = update(shared, |_, state| {
            if let Some(pane) = self.guarded
                && guard_pane(state, self.first, None).as_deref() != Some(pane)
            {
                return Err(Refused::InvalidPlacement(
                    "the guarded pane changed during the request".into(),
                ));
            }
            let before = state.clone();
            let mut changed = false;
            for &(index, change) in run {
                match apply(state, change) {
                    Ok(this) => changed |= this,
                    Err(why) => {
                        *state = before;
                        failed = Some((index, change));
                        return Err(why);
                    }
                }
            }
            Ok(changed)
        });
        match ending {
            Ok(ending) => Ok(!ending.already),
            Err(ending) => Err(match failed {
                Some((index, change)) => numbered(index, change, ending),
                None => ending,
            }),
        }
    }
}

fn apply(state: &mut WorkspaceState, change: &Change) -> Result<bool, Refused> {
    match change {
        Change::WindowFocus { window } => state.raise_window(&WindowName::new(window), now_ms()),
        Change::WindowSetFrame { window, frame, display } => state.move_window_frame(
            &WindowName::new(window),
            Frame {
                x: frame.x_points,
                y: frame.y_points,
                width: frame.width_points,
                height: frame.height_points,
            },
            display.clone(),
            cfg!(target_os = "macos"),
        ),
        Change::WindowSetSidebar { window, shown, width_points } => {
            state.set_sidebar(&WindowName::new(window), *shown, *width_points)
        }
        Change::TabFocus { tab } => state.focus_tab(&TabId::new(tab), None, now_ms()),
        Change::TabReorder { tab, window, before, after, index } => state.reorder_tab(
            &TabId::new(tab),
            window.as_deref().map(WindowName::new).as_ref(),
            before.as_deref().map(TabId::new).as_ref(),
            after.as_deref().map(TabId::new).as_ref(),
            *index,
        ),
        _ => unreachable!("only changes to the workspace's own state are applied here"),
    }
}

/// A change to a tab's layout or a pane's place, as its single verb carries it out. The pane is
/// found again here rather than at the check, since a change before it may have moved it.
fn layout_change(shared: &Shared, change: &Change) -> Result<Ending, Ending> {
    let state = shared.workspace.now().map_err(|why| refused(Reason::Cannot, why))?;
    let pane = change.pane().map(|pane| pane_target(shared, &state, pane)).transpose()?;
    match change {
        Change::PaneFocus { pane: id } => {
            float::focus_pane(shared, &state, id, &pane.expect("pane focus names a pane"))
        }
        _ => layout::perform(shared, &state, change, pane),
    }
}

/// Says which change of the batch an ending is about, so a refusal names the one to fix.
fn numbered(index: usize, change: &Change, mut ending: Ending) -> Ending {
    let what = format!("change {} ({})", index + 1, change.verb());
    match &mut ending.detail {
        Some(Detail::Explanation { message }) => *message = format!("{what}: {message}"),
        None => {
            let why = ending.reason.map_or("no result", Reason::as_str);
            ending.detail = Some(Detail::Explanation { message: format!("{what}: {why}") });
        }
        Some(_) => {}
    }
    ending
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeno_lua::workspace::Frame as LuaFrame;

    fn frame(window: &str) -> Change {
        Change::WindowSetFrame {
            window: window.into(),
            frame: LuaFrame {
                x_points: 0.0,
                y_points: 0.0,
                width_points: 800.0,
                height_points: 600.0,
            },
            display: None,
        }
    }

    #[test]
    fn a_batch_refuses_creating_closing_and_nesting_naming_the_change() {
        for change in [
            Change::WindowNew { tab: None, machine: None },
            Change::WindowClose { window: "window-1".into() },
            Change::TabClose { tab: "t1".into() },
            Change::PaneMove {
                pane: "p1".into(),
                tab: None,
                window: None,
                split: None,
                floating: None,
                scope: None,
                rect: None,
                minimized: None,
                onto: None,
                new_tab: true,
                name: None,
            },
            Change::MsgClose { group: Some("g".into()), pane: None },
            Change::Batch { changes: vec![frame("window-1")] },
        ] {
            let ending = validate(&[frame("window-1"), change]).unwrap_err();
            assert_eq!(ending.reason, Some(Reason::Invalid));
            let Some(Detail::Explanation { message }) = ending.detail else { panic!() };
            assert!(message.starts_with("change 2 ("), "{message}");
            assert!(message.ends_with("cannot be batched"), "{message}");
        }
    }

    #[test]
    fn a_batch_refuses_no_changes_and_too_many() {
        assert!(validate(&[]).is_err());
        let many = vec![frame("window-1"); MOST_CHANGES + 1];
        assert!(validate(&many).is_err());
        assert!(validate(&many[..MOST_CHANGES]).is_ok());
    }

    #[test]
    fn a_change_the_single_verb_would_refuse_is_refused_with_its_number() {
        let sidebar = Change::WindowSetSidebar {
            window: "window-1".into(),
            shown: true,
            width_points: Some(f64::NAN),
        };
        let ending = validate(&[frame("window-1"), frame("window-1"), sidebar]).unwrap_err();
        let Some(Detail::Explanation { message }) = ending.detail else { panic!() };
        assert_eq!(
            message,
            "change 3 (window.set_sidebar): a sidebar width must be a positive number"
        );
    }

    #[test]
    fn a_failing_change_leaves_the_rehearsed_state_and_numbers_itself() {
        let mut state = WorkspaceState::default();
        let tab = zeno_core::composition::SavedTab { id: TabId::new("t1"), regions: Vec::new() };
        let window = state.open_new_window(None, Some(tab), 0).unwrap();
        let sidebar = Change::WindowSetSidebar {
            window: window.to_string(),
            shown: false,
            width_points: Some(1000.0),
        };
        let before = state.clone();
        assert!(apply(&mut state, &sidebar).unwrap());
        let held = &state.window(&window).unwrap().presentation;
        assert!(!held.sidebar);
        assert_eq!(held.sidebar_width.to_bits(), 480.0_f64.to_bits(), "held to the limit");
        let mut state = before.clone();
        let missing = Change::WindowSetSidebar {
            window: "window-9".into(),
            shown: false,
            width_points: None,
        };
        assert!(matches!(apply(&mut state, &missing), Err(Refused::NoSuchWindow(_))));
        assert_eq!(state, before);
    }
}
