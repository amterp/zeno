//! Every window of an install as the workstation's daemon keeps it, and what differs between
//! two accounts of it.
//!
//! The daemon's workspace and the windows' own compositions describe the same thing, and each
//! side changes: a person navigates here, a plugin or another program changes the daemon's.
//! [`changes`] says what turns one account into the other as a list of narrow steps, each
//! naming the one thing it alters. Read one way the steps are the requests that bring the
//! daemon up to date; read the other they are what to do to the windows.
//!
//! Pure: no daemon, no clock, no file.

use std::collections::{BTreeMap, BTreeSet};

use super::holding::WindowName;
use super::presentation::{FontSizes, Frame, Presentation};
use super::record::{Daemon, DaemonId, PaneKey};
use super::saved::{Saved, SavedTab};
use crate::floating::{Bounds, StackPosition};
use crate::mirror::backend::{PaneId, TabId};

/// A pane floating over whichever tab its window shows, as the workstation's daemon keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowFloat {
    pub pane: PaneKey,
    /// Fractions of the window's content area.
    pub bounds: Bounds,
    pub minimized: bool,
    /// The daemon's count of the decisions that put the pane here, which a move, a resize and a
    /// restack leave alone. On a float the daemon has not been told of yet, the pane's own
    /// count as it was read, which the daemon's will be above.
    pub rev: u64,
}

/// A screen a shell reported, in logical points measured from the primary screen's top left.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub id: String,
    pub name: String,
    pub frame: Frame,
    /// The frame less the menu bar, the Dock and their kind.
    pub visible_frame: Frame,
    /// Pixels per logical point.
    pub scale: f64,
    pub primary: bool,
}

/// One window: the tabs it holds in walk order, which it shows, and its chrome.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceWindow {
    pub name: WindowName,
    pub tabs: Vec<SavedTab>,
    pub showing: Option<TabId>,
    /// Its frame is in logical points from the primary screen's top left.
    pub presentation: Presentation,
    pub display_id: Option<String>,
    pub open: bool,
    /// The panes floating over the window, from the back of its stack to the front.
    pub floating: Vec<WindowFloat>,
    /// The window-scoped floating pane holding the keyboard, when one does.
    pub focused_float: Option<PaneKey>,
}

impl WorkspaceWindow {
    /// A window as its saved arrangement describes it, sitting where `frame` says.
    ///
    /// The arrangement's own frame is in the platform's coordinates and is not used: the
    /// workspace's is measured from the top left, and only a shell can convert.
    #[must_use]
    pub fn of(
        name: WindowName,
        saved: &Saved,
        frame: Option<Frame>,
        display_id: Option<String>,
        open: bool,
    ) -> WorkspaceWindow {
        WorkspaceWindow {
            name,
            tabs: saved.tabs.clone(),
            showing: saved.showing.clone().or_else(|| saved.tabs.first().map(|tab| tab.id.clone())),
            presentation: Presentation { frame, ..saved.presentation.clone() },
            display_id,
            open,
            floating: Vec::new(),
            focused_float: None,
        }
    }

    #[must_use]
    pub fn float(&self, pane: &PaneKey) -> Option<&WindowFloat> {
        self.floating.iter().find(|float| &float.pane == pane)
    }

    fn holds(&self, tab: &TabId) -> bool {
        self.tabs.iter().any(|held| &held.id == tab)
    }
}

/// What the windows of an install share.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkspaceShared {
    pub daemons: Vec<Daemon>,
    pub font_sizes: FontSizes,
    pub removed: Vec<(TabId, PaneId)>,
    pub departed_parts: Vec<(TabId, DaemonId)>,
}

/// The workspace as a daemon last said it was.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Workspace {
    /// Rises by one with each change the daemon makes.
    pub rev: u64,
    /// The identity of the daemon keeping this workspace, which a pane floating over one of
    /// its windows names. Empty from a daemon that does not say.
    pub daemon_identity: String,
    pub windows: Vec<WorkspaceWindow>,
    pub focused_window: Option<WindowName>,
    pub shared: WorkspaceShared,
    pub displays: Vec<Display>,
}

impl Workspace {
    #[must_use]
    pub fn window(&self, name: &WindowName) -> Option<&WorkspaceWindow> {
        self.windows.iter().find(|window| &window.name == name)
    }
}

/// One step from one account of the windows to another.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspaceChange {
    /// A window the first account lacks, with no tabs yet: the steps after give it them.
    AddWindow(WorkspaceWindow),
    /// A window only the first account has. Its tabs were moved or dropped by earlier steps.
    ForgetWindow(WindowName),
    /// Tabs no window holds any more.
    DropTabs(Vec<TabId>),
    /// Tabs no window held, joining a window after the tabs it has.
    ClaimTabs {
        window: WindowName,
        tabs: Vec<SavedTab>,
    },
    /// A tab some window holds, put into `window` before the tab `before` names, or last.
    MoveTab {
        tab: TabId,
        window: WindowName,
        before: Option<TabId>,
    },
    /// What a held tab says of itself: its regions, their panes and which has the keyboard.
    PutTab(SavedTab),
    ShowTab {
        window: WindowName,
        tab: TabId,
    },
    SetFrame {
        window: WindowName,
        frame: Option<Frame>,
        full_screen: bool,
        display_id: Option<String>,
    },
    /// The sidebar and the folds. The frame it carries is not part of the step.
    SetPresentation {
        window: WindowName,
        presentation: Presentation,
    },
    SetOpen {
        window: WindowName,
        open: bool,
    },
    /// A pane floating over `window` in front of the window's others: one that floated over
    /// no window, over another, or here by an older decision.
    PutFloat {
        window: WindowName,
        float: WindowFloat,
    },
    SetFloat {
        pane: PaneKey,
        change: FloatChange,
    },
    /// A pane that floats over no window any more. `rev` is the place's, so that a daemon
    /// holding a newer place for the pane keeps it.
    DropFloat {
        pane: PaneKey,
        rev: u64,
    },
    /// Which window-scoped floating pane holds the keyboard in `window`, or none.
    SetFocusedFloat {
        window: WindowName,
        pane: Option<PaneKey>,
    },
}

/// One thing about a floating pane's place that leaves it floating where it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FloatChange {
    Bounds(Bounds),
    Minimized(bool),
    Stack(StackPosition),
}

/// The steps that turn `from` into `to`, in an order that can be carried out one at a time
/// with every step finding what it names.
#[must_use]
pub fn changes(from: &[WorkspaceWindow], to: &[WorkspaceWindow]) -> Vec<WorkspaceChange> {
    let mut steps = Vec::new();
    let known: BTreeSet<&WindowName> = from.iter().map(|window| &window.name).collect();
    let held_before: BTreeMap<&TabId, &SavedTab> =
        from.iter().flat_map(|window| &window.tabs).map(|tab| (&tab.id, tab)).collect();
    let held_after: BTreeSet<&TabId> =
        to.iter().flat_map(|window| &window.tabs).map(|tab| &tab.id).collect();

    for window in to {
        if !known.contains(&window.name) {
            let added = WorkspaceWindow {
                tabs: Vec::new(),
                showing: None,
                floating: Vec::new(),
                focused_float: None,
                ..window.clone()
            };
            steps.push(WorkspaceChange::AddWindow(added));
        }
    }
    let dropped: Vec<TabId> = from
        .iter()
        .flat_map(|window| &window.tabs)
        .filter(|tab| !held_after.contains(&tab.id))
        .map(|tab| tab.id.clone())
        .collect();
    if !dropped.is_empty() {
        steps.push(WorkspaceChange::DropTabs(dropped));
    }
    // Which tabs each window holds is settled for every window before any window is shown one:
    // a tab taken from a window changes what that window shows.
    let mut reached = from.to_vec();
    for step in &steps {
        carry_out(&mut reached, step);
    }
    for window in to {
        let placed = place_tabs(&reached, window, &held_before);
        for step in &placed {
            carry_out(&mut reached, step);
        }
        steps.extend(placed);
    }

    for window in to {
        for tab in &window.tabs {
            if held_before.get(&tab.id).is_some_and(|held| *held != tab) {
                steps.push(WorkspaceChange::PutTab(tab.clone()));
            }
        }
        let Some(before) = reached.iter().find(|reached| reached.name == window.name) else {
            continue;
        };
        if let Some(tab) = &window.showing
            && before.showing.as_ref() != Some(tab)
        {
            steps.push(WorkspaceChange::ShowTab { window: window.name.clone(), tab: tab.clone() });
        }
        chrome(before, window, &mut steps);
    }
    let mut stood = from.to_vec();
    for step in &steps {
        carry_out(&mut stood, step);
    }
    floats(&mut stood, to, &mut steps);
    for window in to {
        let before = stood.iter().find(|held| held.name == window.name);
        if before.is_some_and(|before| before.focused_float != window.focused_float) {
            steps.push(WorkspaceChange::SetFocusedFloat {
                window: window.name.clone(),
                pane: window.focused_float.clone(),
            });
        }
    }

    for window in from {
        if !to.iter().any(|kept| kept.name == window.name) {
            steps.push(WorkspaceChange::ForgetWindow(window.name.clone()));
        }
    }
    steps
}

/// Carries one step out on an account of the windows, by the rules the daemon keeps: a tab
/// that leaves a window showing it hands over to the tab that took its place, and a tab moved
/// within its window leaves the window showing what it did. A step naming a window or a tab
/// that is not there does nothing.
pub fn carry_out(windows: &mut Vec<WorkspaceWindow>, step: &WorkspaceChange) {
    fn release(windows: &mut [WorkspaceWindow], tab: &TabId) -> Option<(SavedTab, WindowName)> {
        for window in windows.iter_mut() {
            if let Some(at) = window.tabs.iter().position(|held| &held.id == tab) {
                let released = window.tabs.remove(at);
                if window.showing.as_ref() == Some(tab) {
                    let neighbor = window.tabs.get(at).or_else(|| window.tabs.last());
                    window.showing = neighbor.map(|held| held.id.clone());
                }
                return Some((released, window.name.clone()));
            }
        }
        None
    }
    let at = |windows: &[WorkspaceWindow], name: &WindowName| {
        windows.iter().position(|window| &window.name == name)
    };
    match step {
        WorkspaceChange::AddWindow(added) => {
            if at(windows, &added.name).is_none() {
                windows.push(added.clone());
            }
        }
        WorkspaceChange::ForgetWindow(name) => windows.retain(|window| &window.name != name),
        WorkspaceChange::DropTabs(tabs) => {
            for tab in tabs {
                release(windows, tab);
            }
        }
        WorkspaceChange::ClaimTabs { window, tabs } => {
            let held: BTreeSet<TabId> =
                windows.iter().flat_map(|window| &window.tabs).map(|tab| tab.id.clone()).collect();
            if let Some(at) = at(windows, window) {
                let unheld = tabs.iter().filter(|tab| !held.contains(&tab.id)).cloned();
                windows[at].tabs.extend(unheld);
            }
        }
        WorkspaceChange::MoveTab { tab, window, before } => {
            let Some(to) = at(windows, window) else { return };
            let within = windows[to].holds(tab);
            if within && before.as_ref() == Some(tab) {
                return;
            }
            let shown = within.then(|| windows[to].showing.clone());
            let Some((moved, _)) = release(windows, tab) else { return };
            if let Some(shown) = shown {
                windows[to].showing = shown;
            }
            let index = before
                .as_ref()
                .and_then(|before| windows[to].tabs.iter().position(|held| &held.id == before))
                .unwrap_or(windows[to].tabs.len());
            windows[to].tabs.insert(index, moved);
        }
        WorkspaceChange::PutTab(put) => {
            let held = windows
                .iter_mut()
                .flat_map(|window| window.tabs.iter_mut())
                .find(|held| held.id == put.id);
            if let Some(held) = held {
                *held = put.clone();
            }
        }
        WorkspaceChange::ShowTab { window, tab } => {
            if let Some(at) = at(windows, window)
                && windows[at].holds(tab)
            {
                windows[at].showing = Some(tab.clone());
                windows[at].focused_float = None;
            }
        }
        WorkspaceChange::SetFrame { window, frame, full_screen, display_id } => {
            if let Some(at) = at(windows, window) {
                windows[at].presentation.frame = *frame;
                windows[at].presentation.full_screen = *full_screen;
                windows[at].display_id.clone_from(display_id);
            }
        }
        WorkspaceChange::SetPresentation { window, presentation } => {
            if let Some(at) = at(windows, window) {
                let Presentation { frame, full_screen, .. } = windows[at].presentation;
                windows[at].presentation =
                    Presentation { frame, full_screen, ..presentation.clone() };
            }
        }
        WorkspaceChange::SetOpen { window, open } => {
            if let Some(at) = at(windows, window) {
                windows[at].open = *open;
                if !open {
                    windows[at].floating.clear();
                    windows[at].focused_float = None;
                }
            }
        }
        WorkspaceChange::PutFloat { window, float } => put_float(windows, window, float),
        WorkspaceChange::SetFloat { pane, change } => set_float(windows, pane, *change),
        WorkspaceChange::DropFloat { pane, rev } => {
            for window in windows.iter_mut() {
                window.floating.retain(|held| &held.pane != pane || held.rev > *rev);
                if window.focused_float.as_ref() == Some(pane) && window.float(pane).is_none() {
                    window.focused_float = None;
                }
            }
        }
        WorkspaceChange::SetFocusedFloat { window, pane } => {
            if let Some(at) = at(windows, window) {
                windows[at].focused_float.clone_from(pane);
            }
        }
    }
}

fn put_float(windows: &mut [WorkspaceWindow], window: &WindowName, float: &WindowFloat) {
    let Some(at) = windows.iter().position(|held| &held.name == window) else { return };
    for held in windows.iter_mut() {
        held.floating.retain(|existing| existing.pane != float.pane);
        if held.focused_float.as_ref() == Some(&float.pane)
            && (&held.name != window || float.minimized)
        {
            held.focused_float = None;
        }
    }
    windows[at].floating.push(float.clone());
}

fn set_float(windows: &mut [WorkspaceWindow], pane: &PaneKey, change: FloatChange) {
    let Some(window) = windows.iter_mut().find(|window| window.float(pane).is_some()) else {
        return;
    };
    let Some(at) = window.floating.iter().position(|held| &held.pane == pane) else { return };
    match change {
        FloatChange::Bounds(bounds) => window.floating[at].bounds = bounds,
        FloatChange::Minimized(minimized) => {
            window.floating[at].minimized = minimized;
            if minimized && window.focused_float.as_ref() == Some(pane) {
                window.focused_float = None;
            }
        }
        FloatChange::Stack(position) => {
            let float = window.floating.remove(at);
            let index = position.index(window.floating.len() + 1);
            window.floating.insert(index, float);
        }
    }
}

/// The steps that leave every window of `to` with its floating panes, given the windows as
/// they stand once `to`'s tabs and chrome are in place.
fn floats(
    reached: &mut Vec<WorkspaceWindow>,
    to: &[WorkspaceWindow],
    steps: &mut Vec<WorkspaceChange>,
) {
    let mut take = |step: WorkspaceChange, reached: &mut Vec<WorkspaceWindow>| {
        carry_out(reached, &step);
        steps.push(step);
    };
    let kept: BTreeSet<&PaneKey> =
        to.iter().flat_map(|window| &window.floating).map(|float| &float.pane).collect();
    let dropped: Vec<WindowFloat> = reached
        .iter()
        .flat_map(|window| &window.floating)
        .filter(|float| !kept.contains(&float.pane))
        .cloned()
        .collect();
    for float in dropped {
        take(WorkspaceChange::DropFloat { pane: float.pane, rev: float.rev }, reached);
    }
    for window in to {
        let held = |reached: &[WorkspaceWindow]| {
            reached
                .iter()
                .find(|reached| reached.name == window.name)
                .map(|reached| reached.floating.clone())
                .unwrap_or_default()
        };
        for float in &window.floating {
            let before = held(reached).into_iter().find(|held| held.pane == float.pane);
            let Some(before) = before.filter(|before| before.rev == float.rev) else {
                let step =
                    WorkspaceChange::PutFloat { window: window.name.clone(), float: float.clone() };
                take(step, reached);
                continue;
            };
            let mut set = |change| {
                take(WorkspaceChange::SetFloat { pane: float.pane.clone(), change }, reached);
            };
            if before.bounds != float.bounds {
                set(FloatChange::Bounds(float.bounds));
            }
            if before.minimized != float.minimized {
                set(FloatChange::Minimized(float.minimized));
            }
        }
        // A pane brought to the front goes behind none, so the panes left alone are those at
        // the back of `to` that already stand in its order.
        let order: Vec<PaneKey> = held(reached).into_iter().map(|held| held.pane).collect();
        let place = |pane: &PaneKey| order.iter().position(|held| held == pane);
        let mut settled = 0;
        while settled < window.floating.len()
            && (settled == 0
                || place(&window.floating[settled - 1].pane)
                    < place(&window.floating[settled].pane))
        {
            settled += 1;
        }
        for float in &window.floating[settled..] {
            let change = FloatChange::Stack(StackPosition::Front);
            take(WorkspaceChange::SetFloat { pane: float.pane.clone(), change }, reached);
        }
    }
}

/// Claims and moves that leave `to`'s window holding its tabs in its order, given the
/// windows as they stand.
fn place_tabs(
    reached: &[WorkspaceWindow],
    to: &WorkspaceWindow,
    held_before: &BTreeMap<&TabId, &SavedTab>,
) -> Vec<WorkspaceChange> {
    let mut steps = Vec::new();
    let claimed: Vec<SavedTab> =
        to.tabs.iter().filter(|tab| !held_before.contains_key(&tab.id)).cloned().collect();
    // The order the window holds them in once the claimed tabs have joined at the end.
    let mut order: Vec<&TabId> = reached
        .iter()
        .find(|window| window.name == to.name)
        .into_iter()
        .flat_map(|window| &window.tabs)
        .map(|tab| &tab.id)
        .filter(|tab| to.holds(tab))
        .collect();
    order.extend(claimed.iter().map(|tab| &tab.id));
    if !claimed.is_empty() {
        steps.push(WorkspaceChange::ClaimTabs { window: to.name.clone(), tabs: claimed.clone() });
    }

    // Keep the longest subsequence already in relative order so a single drag (up or down) emits
    // one MoveTab naming the dragged tab rather than moving every tab it passed.
    let kept = longest_in_order(&order, &to.tabs);

    // From the last tab back, so that the tab each one goes before is already in its place.
    for (index, tab) in to.tabs.iter().enumerate().rev() {
        if kept.contains(&tab.id) {
            continue;
        }
        let next = to.tabs.get(index + 1).map(|tab| &tab.id);
        let at = order.iter().position(|held| *held == &tab.id);
        if let Some(at) = at {
            order.remove(at);
        }
        let goes = next.and_then(|next| order.iter().position(|held| *held == next));
        order.insert(goes.unwrap_or(order.len()), &tab.id);
        steps.push(WorkspaceChange::MoveTab {
            tab: tab.id.clone(),
            window: to.name.clone(),
            before: next.cloned(),
        });
    }
    steps
}

/// Tabs in `target` that already appear in `order` in strictly increasing order, choosing a
/// longest such subsequence.
fn longest_in_order(order: &[&TabId], target: &[SavedTab]) -> BTreeSet<TabId> {
    let items: Vec<(usize, &TabId)> = target
        .iter()
        .filter_map(|tab| order.iter().position(|held| *held == &tab.id).map(|pos| (pos, &tab.id)))
        .collect();
    if items.is_empty() {
        return BTreeSet::new();
    }
    let mut len = vec![1usize; items.len()];
    let mut prev = vec![None; items.len()];
    let mut best = 0usize;
    for i in 0..items.len() {
        for j in 0..i {
            if items[j].0 < items[i].0 && len[j] + 1 > len[i] {
                len[i] = len[j] + 1;
                prev[i] = Some(j);
            }
        }
        if len[i] > len[best] {
            best = i;
        }
    }
    let mut kept = BTreeSet::new();
    let mut cursor = Some(best);
    while let Some(index) = cursor {
        kept.insert(items[index].1.clone());
        cursor = prev[index];
    }
    kept
}

fn chrome(before: &WorkspaceWindow, to: &WorkspaceWindow, steps: &mut Vec<WorkspaceChange>) {
    let sits = |window: &WorkspaceWindow| {
        (window.presentation.frame, window.presentation.full_screen, window.display_id.clone())
    };
    if sits(before) != sits(to) {
        steps.push(WorkspaceChange::SetFrame {
            window: to.name.clone(),
            frame: to.presentation.frame,
            full_screen: to.presentation.full_screen,
            display_id: to.display_id.clone(),
        });
    }
    let without_frame = |window: &WorkspaceWindow| Presentation {
        frame: None,
        full_screen: false,
        ..window.presentation.clone()
    };
    if without_frame(before) != without_frame(to) {
        steps.push(WorkspaceChange::SetPresentation {
            window: to.name.clone(),
            presentation: to.presentation.clone(),
        });
    }
    if before.open != to.open {
        steps.push(WorkspaceChange::SetOpen { window: to.name.clone(), open: to.open });
    }
}

/// Where a window should sit given the screens there are now: where it was recorded if a
/// person could still reach its title bar there, and otherwise on the screen it has most in
/// common with ([`Frame::fitted_from_top_left`]). The record is not changed by this, so a
/// window put back on a screen that returns sits where it did.
#[must_use]
pub fn placement(recorded: Frame, displays: &[Display]) -> Frame {
    let mut visible: Vec<&Display> = displays.iter().collect();
    // The primary screen first: it takes a window that is on no screen at all.
    visible.sort_by_key(|display| !display.primary);
    let screens: Vec<Frame> = visible.iter().map(|display| display.visible_frame).collect();
    recorded.fitted_from_top_left(&screens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composition::SavedRegion;

    fn tab(id: &str) -> SavedTab {
        SavedTab {
            id: TabId::new(id),
            regions: vec![SavedRegion {
                daemon: DaemonId::new("local"),
                weight: None,
                pane: Some(PaneId::new(format!("pane-of-{id}"))),
                keyboard: true,
            }],
        }
    }

    fn window(name: &str, tabs: &[&str]) -> WorkspaceWindow {
        WorkspaceWindow {
            name: WindowName::new(name),
            tabs: tabs.iter().map(|id| tab(id)).collect(),
            showing: tabs.first().map(|id| TabId::new(*id)),
            presentation: Presentation::default(),
            display_id: None,
            open: true,
            floating: Vec::new(),
            focused_float: None,
        }
    }

    fn float(pane: &str, rev: u64) -> WindowFloat {
        WindowFloat {
            pane: PaneKey::new(&DaemonId::new("local"), &PaneId::new(pane)),
            bounds: Bounds::CENTERED,
            minimized: false,
            rev,
        }
    }

    fn carried_out(from: &[WorkspaceWindow], steps: &[WorkspaceChange]) -> Vec<WorkspaceWindow> {
        let mut windows = from.to_vec();
        for step in steps {
            carry_out(&mut windows, step);
        }
        windows
    }

    fn arrives(from: &[WorkspaceWindow], to: &[WorkspaceWindow]) -> Vec<WorkspaceChange> {
        let steps = changes(from, to);
        let mut reached = carried_out(from, &steps);
        let mut wanted = to.to_vec();
        reached.sort_by(|a, b| a.name.cmp(&b.name));
        wanted.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(reached, wanted, "the steps {steps:?} do not arrive");
        steps
    }

    #[test]
    fn two_accounts_that_agree_need_no_step() {
        let windows = [window("window-1", &["a", "b"]), window("window-2", &["c"])];

        assert_eq!(arrives(&windows, &windows), []);
    }

    #[test]
    fn a_tab_switch_is_one_step_that_names_the_window_and_the_tab() {
        let from = [window("window-1", &["a", "b"])];
        let mut to = from.clone();
        to[0].showing = Some(TabId::new("b"));

        assert_eq!(
            arrives(&from, &to),
            [WorkspaceChange::ShowTab {
                window: WindowName::new("window-1"),
                tab: TabId::new("b")
            }]
        );
    }

    #[test]
    fn a_keyboard_moved_within_a_tab_puts_that_tab_alone() {
        let from = [window("window-1", &["a", "b"])];
        let mut to = from.clone();
        to[0].tabs[1].regions[0].pane = Some(PaneId::new("another-pane"));

        assert_eq!(arrives(&from, &to), [WorkspaceChange::PutTab(to[0].tabs[1].clone())]);
    }

    #[test]
    fn a_new_tab_is_claimed_and_put_where_it_belongs() {
        let from = [window("window-1", &["a", "b"])];
        let to = [window("window-1", &["a", "new", "b"])];

        let steps = arrives(&from, &to);

        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(matches!(&steps[0], WorkspaceChange::ClaimTabs { tabs, .. } if tabs.len() == 1));
        assert!(matches!(&steps[1], WorkspaceChange::MoveTab { .. }), "{steps:?}");
    }

    #[test]
    fn a_tab_claimed_at_the_end_needs_no_move() {
        let from = [window("window-1", &["a"])];
        let to = [window("window-1", &["a", "new"])];

        let steps = arrives(&from, &to);

        assert!(matches!(steps.as_slice(), [WorkspaceChange::ClaimTabs { .. }]), "{steps:?}");
    }

    #[test]
    fn a_tab_given_to_another_window_is_moved_and_not_dropped() {
        let from = [window("window-1", &["a", "b"]), window("window-2", &["c"])];
        let mut to = [window("window-1", &["a"]), window("window-2", &["b", "c"])];
        to[1].showing = Some(TabId::new("c"));

        assert_eq!(
            arrives(&from, &to),
            [WorkspaceChange::MoveTab {
                tab: TabId::new("b"),
                window: WindowName::new("window-2"),
                before: Some(TabId::new("c")),
            }]
        );
    }

    #[test]
    fn a_tab_that_is_gone_is_dropped_and_its_window_shows_another() {
        let from = [window("window-1", &["a", "b"])];
        let to = [window("window-1", &["b"])];

        assert_eq!(arrives(&from, &to), [WorkspaceChange::DropTabs(vec![TabId::new("a")])]);
    }

    #[test]
    fn any_reordering_arrives() {
        let from = [window("window-1", &["a", "b", "c", "d", "e"])];
        for order in
            [["e", "d", "c", "b", "a"], ["b", "a", "c", "e", "d"], ["c", "a", "b", "d", "e"]]
        {
            let mut to = [window("window-1", &order)];
            to[0].showing = Some(TabId::new("a"));

            let steps = arrives(&from, &to);

            assert!(steps.iter().all(|step| matches!(step, WorkspaceChange::MoveTab { .. })));
        }
    }

    #[test]
    fn a_single_tab_drag_up_or_down_is_one_move() {
        let from = [window("window-1", &["a", "b", "c", "d", "e"])];
        let mut dragged_up = [window("window-1", &["e", "a", "b", "c", "d"])];
        dragged_up[0].showing = Some(TabId::new("a"));
        assert_eq!(
            arrives(&from, &dragged_up),
            [WorkspaceChange::MoveTab {
                tab: TabId::new("e"),
                window: WindowName::new("window-1"),
                before: Some(TabId::new("a")),
            }]
        );

        let mut dragged_down = [window("window-1", &["a", "c", "d", "b", "e"])];
        dragged_down[0].showing = Some(TabId::new("a"));
        assert_eq!(
            arrives(&from, &dragged_down),
            [WorkspaceChange::MoveTab {
                tab: TabId::new("b"),
                window: WindowName::new("window-1"),
                before: Some(TabId::new("e")),
            }]
        );
    }

    #[test]
    fn a_window_opened_and_one_forgotten_trade_their_tabs_in_order() {
        let from = [window("window-1", &["a", "b"])];
        let to = [window("window-2", &["b", "a", "new"])];

        let steps = arrives(&from, &to);

        assert!(
            matches!(steps.first(), Some(WorkspaceChange::AddWindow(added)) if added.tabs.is_empty())
        );
        assert_eq!(steps.last(), Some(&WorkspaceChange::ForgetWindow(WindowName::new("window-1"))));
    }

    #[test]
    fn a_frame_a_sidebar_and_a_close_are_steps_of_their_own() {
        let from = [window("window-1", &["a"])];
        let mut to = from.clone();
        to[0].presentation.frame = Some(Frame { x: 1.0, y: 2.0, width: 300.0, height: 200.0 });
        to[0].display_id = Some("display-1".to_string());

        let moved = arrives(&from, &to);
        assert!(matches!(moved.as_slice(), [WorkspaceChange::SetFrame { .. }]), "{moved:?}");

        let mut folded = to.clone();
        folded[0].presentation.sidebar = !folded[0].presentation.sidebar;
        let steps = arrives(&to, &folded);
        assert!(matches!(steps.as_slice(), [WorkspaceChange::SetPresentation { .. }]), "{steps:?}");

        let mut closed = folded.clone();
        closed[0].open = false;
        assert_eq!(
            arrives(&folded, &closed),
            [WorkspaceChange::SetOpen { window: WindowName::new("window-1"), open: false }]
        );
    }

    #[test]
    fn a_pane_newly_floating_is_put_and_one_that_stopped_is_dropped_at_its_rev() {
        let mut from = [window("window-1", &["a"])];
        from[0].floating = vec![float("gone", 4)];
        let mut to = from.clone();
        to[0].floating = vec![float("new", 2)];

        assert_eq!(
            arrives(&from, &to),
            [
                WorkspaceChange::DropFloat { pane: float("gone", 4).pane, rev: 4 },
                WorkspaceChange::PutFloat {
                    window: WindowName::new("window-1"),
                    float: float("new", 2)
                },
            ]
        );
    }

    #[test]
    fn a_float_moved_to_another_window_or_placed_anew_is_put_and_not_dropped() {
        let mut from = [window("window-1", &["a"]), window("window-2", &["b"])];
        from[0].floating = vec![float("moves", 1), float("placed-again", 1)];
        let mut to = from.clone();
        to[0].floating = vec![float("placed-again", 3)];
        to[1].floating = vec![float("moves", 1)];

        let steps = arrives(&from, &to);

        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(steps.iter().all(|step| matches!(step, WorkspaceChange::PutFloat { .. })));
    }

    #[test]
    fn a_move_a_minimize_and_a_restack_are_each_one_step_naming_the_pane() {
        let mut from = [window("window-1", &["a"])];
        from[0].floating = vec![float("back", 1), float("middle", 1), float("front", 1)];
        let mut to = from.clone();
        to[0].floating[2].bounds.x_fraction = 0.3;
        to[0].floating[1].minimized = true;
        let pane = |at: usize| from[0].floating[at].pane.clone();

        assert_eq!(
            arrives(&from, &to),
            [
                WorkspaceChange::SetFloat { pane: pane(1), change: FloatChange::Minimized(true) },
                WorkspaceChange::SetFloat {
                    pane: pane(2),
                    change: FloatChange::Bounds(to[0].floating[2].bounds)
                },
            ]
        );

        let mut raised = from.clone();
        let back = raised[0].floating.remove(0);
        raised[0].floating.push(back);
        assert_eq!(
            arrives(&from, &raised),
            [WorkspaceChange::SetFloat {
                pane: pane(0),
                change: FloatChange::Stack(StackPosition::Front)
            }]
        );

        let mut reversed = from.clone();
        reversed[0].floating.reverse();
        assert_eq!(arrives(&from, &reversed).len(), 2, "the pane at the back stays");
    }

    #[test]
    fn a_window_that_closes_loses_its_floats_without_a_step_for_each() {
        let mut from = [window("window-1", &["a"])];
        from[0].floating = vec![float("over", 1)];
        let mut to = from.clone();
        to[0].open = false;
        to[0].floating.clear();

        assert_eq!(
            arrives(&from, &to),
            [WorkspaceChange::SetOpen { window: WindowName::new("window-1"), open: false }]
        );
    }

    #[test]
    fn focusing_and_minimizing_a_window_float_tracks_focused_float() {
        let mut from = [window("window-1", &["a"])];
        from[0].floating = vec![float("over", 1)];
        let key = from[0].floating[0].pane.clone();

        let mut focused = from.clone();
        focused[0].focused_float = Some(key.clone());
        assert_eq!(
            arrives(&from, &focused),
            [WorkspaceChange::SetFocusedFloat {
                window: WindowName::new("window-1"),
                pane: Some(key.clone()),
            }]
        );

        let mut minimized = focused.clone();
        minimized[0].floating[0].minimized = true;
        minimized[0].focused_float = None;
        assert_eq!(
            arrives(&focused, &minimized),
            [WorkspaceChange::SetFloat { pane: key, change: FloatChange::Minimized(true) }]
        );
    }

    fn display(id: &str, x: f64, primary: bool) -> Display {
        let frame = Frame { x, y: 0.0, width: 1600.0, height: 1000.0 };
        Display {
            id: id.to_string(),
            name: id.to_string(),
            frame,
            visible_frame: Frame { y: 30.0, height: 970.0, ..frame },
            scale: 2.0,
            primary,
        }
    }

    #[test]
    fn a_window_on_a_screen_that_left_is_placed_on_one_that_stayed_and_goes_back() {
        let laptop = display("laptop", 0.0, true);
        let beside = display("beside", 1600.0, false);
        let recorded = Frame { x: 1800.0, y: 100.0, width: 900.0, height: 600.0 };

        assert_eq!(placement(recorded, &[laptop.clone(), beside.clone()]), recorded);

        let alone = placement(recorded, std::slice::from_ref(&laptop));
        assert_eq!(alone, Frame { x: 350.0, y: 215.0, width: 900.0, height: 600.0 });

        assert_eq!(placement(recorded, &[laptop, beside]), recorded);
    }

    #[test]
    fn a_window_whose_title_bar_is_above_every_screen_is_brought_down() {
        let laptop = display("laptop", 0.0, true);
        // All but its bottom edge is above the screen: the bar, at the low edge of y, is not on it.
        let recorded = Frame { x: 100.0, y: -500.0, width: 900.0, height: 600.0 };

        assert_ne!(placement(recorded, std::slice::from_ref(&laptop)), recorded);

        // The mirror image, hanging off the bottom, keeps its bar on the screen and stays.
        let hanging = Frame { x: 100.0, y: 800.0, width: 900.0, height: 600.0 };
        assert_eq!(placement(hanging, &[laptop]), hanging);
    }

    #[test]
    fn a_window_on_no_screen_at_all_goes_to_the_primary_one() {
        let secondary = display("beside", 1600.0, false);
        let primary = display("laptop", 0.0, true);
        let lost = Frame { x: 9000.0, y: 9000.0, width: 900.0, height: 600.0 };

        let placed = placement(lost, &[secondary, primary]);

        assert_eq!(placed, Frame { x: 350.0, y: 215.0, width: 900.0, height: 600.0 });
    }

    #[test]
    fn with_no_screens_reported_a_window_stays_where_it_was_recorded() {
        let recorded = Frame { x: 9000.0, y: 9000.0, width: 900.0, height: 600.0 };

        assert_eq!(placement(recorded, &[]), recorded);
    }
}
