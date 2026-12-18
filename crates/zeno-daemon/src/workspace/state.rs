//! What a workstation's windows hold, and the rules every change keeps.
//!
//! The same records `zeno_core::composition` keeps for one window (`Saved`) and for which
//! window holds a tab (`Holders`), as one value for every window of an install. A tab's own
//! arrangement stays with the daemons that hold its panes; this is which window shows it, in
//! what order, and the window's own chrome.
//!
//! Pure: no clock, no socket, no file. The time is the caller's to give.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use zeno_core::composition::{
    Daemon, DaemonId, Endpoint, FontSizeChange, FontSizes, Frame, PaneKey, Presentation, SavedTab,
    WindowName,
};
use zeno_core::floating::StackPosition;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_lua::workspace::FontSize;

/// What a daemon calls itself until the windows say what they call it.
const UNNAMED: &str = "local";

/// Where a window-scoped floating pane sits, as fractions of its window's content area with a
/// top-left origin.
#[derive(Debug, Clone, Copy, PartialEq)]
#[expect(clippy::struct_field_names, reason = "each name carries its unit")]
pub(crate) struct FloatingBounds {
    pub(crate) x_fraction: f32,
    pub(crate) y_fraction: f32,
    pub(crate) width_fraction: f32,
    pub(crate) height_fraction: f32,
}

/// A pane floating over whichever tab its window shows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WindowFloatingEntry {
    pub(crate) pane_id: PaneId,
    /// The machine the pane runs on.
    pub(crate) daemon: DaemonId,
    pub(crate) bounds: FloatingBounds,
    pub(crate) minimized: bool,
    /// Its place in the window's list, which is kept back to front.
    pub(crate) z_order: u32,
    /// The pane's rev when it was given a place here (`zeno_core::window_float`). Moving or
    /// resizing it leaves the number alone.
    pub(crate) rev: u64,
}

/// One change to a float that is already placed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum FloatChange {
    Bounds(FloatingBounds),
    Minimized(bool),
    Stack(StackPosition),
}

impl FloatingBounds {
    fn inside_the_window(self) -> bool {
        let FloatingBounds { x_fraction, y_fraction, width_fraction, height_fraction } = self;
        zeno_core::floating::Bounds { x_fraction, y_fraction, width_fraction, height_fraction }
            .is_inside_tab()
    }
}

/// One window, open or not.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WindowRecord {
    pub(crate) window_id: WindowName,
    pub(crate) title: Option<String>,
    /// The tabs it holds, in the order they are walked.
    pub(crate) tabs: Vec<SavedTab>,
    pub(crate) active_tab: Option<TabId>,
    pub(crate) presentation: Presentation,
    pub(crate) display_id: Option<String>,
    /// When it last came to the front, in milliseconds since the epoch. Decides which window a
    /// tab nobody holds joins.
    pub(crate) last_focused_at_ms: i64,
    pub(crate) floating: Vec<WindowFloatingEntry>,
    /// Whether it was open when a shell last said. A closed window keeps its tabs.
    pub(crate) open: bool,
    /// The window-scoped floating pane holding the keyboard in this window, when one does.
    pub(crate) focused_float: Option<PaneId>,
}

impl WindowRecord {
    pub(crate) fn new(window_id: WindowName) -> WindowRecord {
        WindowRecord {
            window_id,
            title: None,
            tabs: Vec::new(),
            active_tab: None,
            presentation: Presentation::default(),
            display_id: None,
            last_focused_at_ms: 0,
            floating: Vec::new(),
            open: true,
            focused_float: None,
        }
    }

    fn holds(&self, tab: &TabId) -> bool {
        self.tabs.iter().any(|held| &held.id == tab)
    }

    /// Takes a tab out, and shows the one that moved into its place if it was the one showing.
    fn release(&mut self, tab: &TabId) -> Option<SavedTab> {
        let index = self.tabs.iter().position(|held| &held.id == tab)?;
        let released = self.tabs.remove(index);
        if self.active_tab.as_ref() == Some(tab) {
            let neighbor = self.tabs.get(index).or_else(|| self.tabs.last());
            self.active_tab = neighbor.map(|held| held.id.clone());
        }
        Some(released)
    }

    fn check(&self) -> Result<(), Refused> {
        let Presentation { sidebar_width, frame, .. } = &self.presentation;
        if !sidebar_width.is_finite() || frame.is_some_and(|frame| !is_finite(frame)) {
            return Err(Refused::NumberNotFinite(format!(
                "window {}'s frame or sidebar width",
                self.window_id
            )));
        }
        let mut seen = BTreeSet::new();
        for tab in &self.tabs {
            check_tab(tab)?;
            if !seen.insert(&tab.id) {
                return Err(Refused::TabListedTwice(tab.id.clone()));
            }
        }
        if let Some(active) = &self.active_tab
            && !self.holds(active)
        {
            return Err(Refused::ActiveTabNotHeld {
                window: self.window_id.clone(),
                tab: active.clone(),
            });
        }
        let mut floats = BTreeSet::new();
        for entry in &self.floating {
            if !floats.insert((&entry.daemon, &entry.pane_id)) {
                return Err(Refused::FloatListedTwice(entry.pane_id.clone()));
            }
            let FloatingBounds { x_fraction, y_fraction, width_fraction, height_fraction } =
                entry.bounds;
            if ![x_fraction, y_fraction, width_fraction, height_fraction]
                .iter()
                .all(|fraction| fraction.is_finite())
            {
                return Err(Refused::BoundsNotNumbers(entry.pane_id.clone()));
            }
        }
        if let Some(focused) = &self.focused_float
            && !self.floating.iter().any(|entry| &entry.pane_id == focused && !entry.minimized)
        {
            return Err(Refused::NoSuchFloat(focused.clone()));
        }
        Ok(())
    }
}

fn is_finite(frame: Frame) -> bool {
    [frame.x, frame.y, frame.width, frame.height].iter().all(|number| number.is_finite())
}

fn check_tab(tab: &SavedTab) -> Result<(), Refused> {
    if tab.regions.iter().any(|region| region.weight.is_some_and(|weight| !weight.is_finite())) {
        return Err(Refused::NumberNotFinite(format!("a region's weight in tab {}", tab.id)));
    }
    if tab.regions.iter().filter(|region| region.keyboard).count() > 1 {
        return Err(Refused::TwoKeyboardRegions(tab.id.clone()));
    }
    Ok(())
}

/// A screen the attached shell reported. An observation, so it is never written down.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DisplayInfo {
    pub(crate) display_id: String,
    pub(crate) name: String,
    pub(crate) frame: Frame,
    /// The frame less the menu bar, the Dock and their kind.
    pub(crate) visible_frame: Frame,
    /// Pixels per logical point.
    pub(crate) scale: f64,
    pub(crate) primary: bool,
}

/// Why a change was not made. The state is as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refused {
    NoSuchWindow(WindowName),
    NoWindows,
    LastOpenWindow(WindowName),
    UnsupportedPositioning,
    WindowListedTwice(WindowName),
    NoSuchTab(TabId),
    TabListedTwice(TabId),
    TabInTwoWindows(TabId),
    ActiveTabNotHeld {
        window: WindowName,
        tab: TabId,
    },
    FocusedWindowNotThere(WindowName),
    TwoKeyboardRegions(TabId),
    FloatListedTwice(PaneId),
    BoundsNotNumbers(PaneId),
    BoundsOutsideWindow(PaneId),
    NoSuchFloat(PaneId),
    WindowClosed(WindowName),
    /// The entry was written after the one the request was made against.
    FloatIsNewer {
        pane: PaneId,
        rev: u64,
    },
    /// Names what holds a number that is infinite or not a number at all.
    NumberNotFinite(String),
    BeforeNotInWindow {
        window: WindowName,
        tab: TabId,
    },
    InvalidPlacement(String),
    NoSuchPane(PaneId),
    DaemonListedTwice(DaemonId),
    DisplayListedTwice(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoSuchWindow(window) => write!(f, "no window is called {window}"),
            Refused::NoWindows => write!(f, "there is no window to take the tabs"),
            Refused::LastOpenWindow(window) => write!(
                f,
                "{window} is the only window open. Closing it quits Zeno. Use cmd+q to quit."
            ),
            Refused::UnsupportedPositioning => write!(f, "this platform does not position windows"),
            Refused::WindowListedTwice(window) => write!(f, "window {window} is listed twice"),
            Refused::NoSuchTab(tab) => write!(f, "no window holds tab {tab}"),
            Refused::TabListedTwice(tab) => write!(f, "tab {tab} is listed twice in one window"),
            Refused::TabInTwoWindows(tab) => write!(f, "tab {tab} is in two windows"),
            Refused::ActiveTabNotHeld { window, tab } => {
                write!(f, "window {window} shows tab {tab}, which it does not hold")
            }
            Refused::FocusedWindowNotThere(window) => {
                write!(f, "the focused window {window} is not one of the windows")
            }
            Refused::TwoKeyboardRegions(tab) => {
                write!(f, "tab {tab} has the keyboard in two regions")
            }
            Refused::FloatListedTwice(pane) => {
                write!(f, "pane {pane} floats twice in one window")
            }
            Refused::BoundsNotNumbers(pane) => {
                write!(f, "the bounds of floating pane {pane} are not numbers")
            }
            Refused::BoundsOutsideWindow(pane) => {
                write!(f, "the bounds of floating pane {pane} must fit inside the window")
            }
            Refused::NoSuchFloat(pane) => write!(f, "pane {pane} floats over no window"),
            Refused::WindowClosed(window) => {
                write!(f, "window {window} is closed, so no pane floats over it")
            }
            Refused::FloatIsNewer { pane, rev } => {
                write!(f, "pane {pane} was given its place at revision {rev}, after this request")
            }
            Refused::NumberNotFinite(what) => {
                write!(f, "{what} holds a number that is not finite")
            }
            Refused::BeforeNotInWindow { window, tab } => {
                write!(f, "window {window} does not hold tab {tab} to put another before")
            }
            Refused::InvalidPlacement(why) => f.write_str(why),
            Refused::NoSuchPane(pane) => {
                write!(f, "pane {pane} has no current workspace placement")
            }
            Refused::DaemonListedTwice(daemon) => write!(f, "daemon {daemon} is listed twice"),
            Refused::DisplayListedTwice(display) => {
                write!(f, "display {display} is listed twice")
            }
        }
    }
}

/// A state's fields, for building one from a file or from another daemon. Unchecked until
/// [`WorkspaceState::from_parts`] has read it.
#[derive(Debug, Clone, Default, PartialEq)]
#[expect(clippy::struct_field_names, reason = "`departed_parts` is the name the file gives it")]
pub(crate) struct Parts {
    pub(crate) workspace_rev: u64,
    pub(crate) daemons: Vec<Daemon>,
    pub(crate) windows: Vec<WindowRecord>,
    pub(crate) focused_window: Option<WindowName>,
    pub(crate) font_sizes: FontSizes,
    pub(crate) removed: Vec<(TabId, PaneId)>,
    pub(crate) departed_parts: Vec<(TabId, DaemonId)>,
    pub(crate) displays: Vec<DisplayInfo>,
}

impl Parts {
    /// Moves what is recorded for the daemon called `was` to `now`, keeping one record of a pane
    /// or tab both have: of two floats the newer, and of two regions the one under `now`, on
    /// the pane whichever of them has the keyboard is on.
    fn rename_daemon(&mut self, was: &DaemonId, now: &DaemonId) {
        self.font_sizes.rename_daemon(was, now);
        for tab in self.windows.iter_mut().flat_map(|record| &mut record.tabs) {
            let Some(old) = tab.regions.iter().position(|region| &region.daemon == was) else {
                continue;
            };
            if tab.regions.iter().any(|region| &region.daemon == now) {
                let old = tab.regions.remove(old);
                let kept = tab.regions.iter_mut().find(|region| &region.daemon == now);
                if let Some(kept) = kept.filter(|_| old.keyboard) {
                    kept.keyboard = true;
                    kept.pane = old.pane.or(kept.pane.take());
                }
            } else {
                tab.regions[old].daemon = now.clone();
            }
        }

        let revs = |daemon: &DaemonId| -> BTreeMap<PaneId, u64> {
            let entries = self.windows.iter().flat_map(|record| &record.floating);
            entries
                .filter(|entry| &entry.daemon == daemon)
                .map(|entry| (entry.pane_id.clone(), entry.rev))
                .collect()
        };
        let (under_was, under_now) = (revs(was), revs(now));
        for record in &mut self.windows {
            record.floating.retain(|entry| {
                let pane = &entry.pane_id;
                if &entry.daemon == was {
                    under_now.get(pane).is_none_or(|rev| entry.rev > *rev)
                } else {
                    &entry.daemon != now || under_was.get(pane).is_none_or(|rev| entry.rev >= *rev)
                }
            });
            for entry in record.floating.iter_mut().filter(|entry| &entry.daemon == was) {
                entry.daemon = now.clone();
            }
            let floating = &record.floating;
            let takes_keys = |pane: &PaneId| {
                floating.iter().any(|entry| &entry.pane_id == pane && !entry.minimized)
            };
            if !record.focused_float.as_ref().is_none_or(takes_keys) {
                record.focused_float = None;
            }
        }
    }
}

/// What every window of one install holds.
///
/// Its fields are private so that only the changes below reach them: each one either leaves
/// the rules of [`WorkspaceState::check`] holding or refuses and changes nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct WorkspaceState {
    parts: Parts,
}

impl WorkspaceState {
    pub(crate) fn from_parts(parts: Parts) -> Result<WorkspaceState, Refused> {
        let state = WorkspaceState { parts };
        state.check()?;
        Ok(state)
    }

    pub(crate) fn parts(&self) -> &Parts {
        &self.parts
    }

    /// Counts the changes made. Two states of one daemon with the same number are the same
    /// state.
    pub(crate) fn workspace_rev(&self) -> u64 {
        self.parts.workspace_rev
    }

    pub(crate) fn window(&self, window: &WindowName) -> Option<&WindowRecord> {
        self.parts.windows.iter().find(|record| &record.window_id == window)
    }

    /// The window holding a tab, if one does.
    pub(crate) fn holder(&self, tab: &TabId) -> Option<&WindowName> {
        self.parts.windows.iter().find(|record| record.holds(tab)).map(|record| &record.window_id)
    }

    pub(crate) fn tab(&self, tab: &TabId) -> Option<&SavedTab> {
        self.parts.windows.iter().flat_map(|window| &window.tabs).find(|held| &held.id == tab)
    }

    /// The window that came to the front most recently: the one a tab nobody holds joins.
    pub(crate) fn front_window(&self) -> Option<&WindowName> {
        self.parts
            .windows
            .iter()
            .max_by_key(|record| (record.last_focused_at_ms, &record.window_id))
            .map(|record| &record.window_id)
    }

    fn check(&self) -> Result<(), Refused> {
        let parts = &self.parts;
        let mut windows = BTreeSet::new();
        let mut tabs = BTreeSet::new();
        let mut floats = BTreeSet::new();
        for record in &parts.windows {
            if !windows.insert(&record.window_id) {
                return Err(Refused::WindowListedTwice(record.window_id.clone()));
            }
            record.check()?;
            for entry in &record.floating {
                if !floats.insert((&entry.daemon, &entry.pane_id)) {
                    return Err(Refused::FloatListedTwice(entry.pane_id.clone()));
                }
            }
            for tab in &record.tabs {
                if !tabs.insert(&tab.id) {
                    return Err(Refused::TabInTwoWindows(tab.id.clone()));
                }
            }
        }
        if let Some(focused) = &parts.focused_window
            && !windows.contains(focused)
        {
            return Err(Refused::FocusedWindowNotThere(focused.clone()));
        }
        check_daemons(&parts.daemons)?;
        check_displays(&parts.displays)
    }

    /// Makes one change whole or not at all, and says whether anything is different.
    fn change(
        &mut self,
        make: impl FnOnce(&mut Parts) -> Result<(), Refused>,
    ) -> Result<bool, Refused> {
        let before = self.parts.clone();
        if let Err(refused) = make(&mut self.parts).and_then(|()| self.check()) {
            self.parts = before;
            return Err(refused);
        }
        for record in &mut self.parts.windows {
            for (place, entry) in (0..).zip(&mut record.floating) {
                entry.z_order = place;
            }
        }
        let changed = self.parts != before;
        if changed {
            self.parts.workspace_rev += 1;
        }
        Ok(changed)
    }

    /// Adds a window, or replaces the one of its name. Every tab it lists leaves whichever
    /// other window held it. A window already here keeps its floating panes, whatever the
    /// record lists: only the float changes below move those, so that a client which does not
    /// carry them cannot drop them.
    pub(crate) fn put_window(&mut self, mut record: WindowRecord) -> Result<bool, Refused> {
        self.change(|parts| {
            record.check()?;
            record.floating.sort_by_key(|entry| entry.z_order);
            if let Some(held) = parts.windows.iter().find(|held| held.window_id == record.window_id)
            {
                record.floating.clone_from(&held.floating);
                record.focused_float.clone_from(&held.focused_float);
            }
            if !record.open {
                record.floating.clear();
                record.focused_float = None;
            }
            for other in &mut parts.windows {
                if other.window_id != record.window_id {
                    for tab in &record.tabs {
                        other.release(&tab.id);
                    }
                }
            }
            match parts.windows.iter_mut().find(|held| held.window_id == record.window_id) {
                Some(held) => *held = record,
                None => parts.windows.push(record),
            }
            Ok(())
        })
    }

    pub(crate) fn open_new_window(
        &mut self,
        existing: Option<&TabId>,
        created: Option<SavedTab>,
        at_ms: i64,
    ) -> Result<WindowName, Refused> {
        let name = (1..=self.parts.windows.len() + 1)
            .map(|n| WindowName::new(format!("window-{n}")))
            .find(|name| self.window(name).is_none())
            .expect("the workspace has finitely many windows");
        self.change(|parts| {
            let tab = if let Some(tab) = existing {
                let holder = parts
                    .windows
                    .iter_mut()
                    .find(|window| window.holds(tab))
                    .ok_or_else(|| Refused::NoSuchTab(tab.clone()))?;
                if holder.open && holder.tabs.len() == 1 {
                    return Err(Refused::InvalidPlacement(format!(
                        "{tab} is the only tab {} holds. Taking it would leave the window empty.",
                        holder.window_id
                    )));
                }
                holder.release(tab).ok_or_else(|| Refused::NoSuchTab(tab.clone()))?
            } else {
                let tab = created.ok_or(Refused::NoWindows)?;
                for window in &mut parts.windows {
                    window.release(&tab.id);
                }
                tab
            };
            let mut window = WindowRecord::new(name.clone());
            window.active_tab = Some(tab.id.clone());
            window.tabs.push(tab);
            window.last_focused_at_ms = at_ms;
            parts.windows.push(window);
            parts.focused_window = Some(name.clone());
            Ok(())
        })?;
        Ok(name)
    }

    pub(crate) fn can_close(&self, window: &WindowName) -> Result<bool, Refused> {
        let open = self.window(window).ok_or_else(|| Refused::NoSuchWindow(window.clone()))?.open;
        if open && self.parts.windows.iter().filter(|record| record.open).count() == 1 {
            return Err(Refused::LastOpenWindow(window.clone()));
        }
        Ok(open)
    }

    pub(crate) fn close_window(&mut self, window: &WindowName) -> Result<bool, Refused> {
        self.can_close(window)?;
        self.set_open(window, false)
    }

    pub(crate) fn raise_window(
        &mut self,
        window: &WindowName,
        at_ms: i64,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let already = parts.focused_window.as_ref() == Some(window);
            let record = Self::window_mut(parts, window)?;
            if record.open && already {
                return Ok(());
            }
            record.open = true;
            record.last_focused_at_ms = at_ms;
            parts.focused_window = Some(window.clone());
            Ok(())
        })
    }

    pub(crate) fn move_window_frame(
        &mut self,
        window: &WindowName,
        frame: Frame,
        display_id: Option<String>,
        positioning_supported: bool,
    ) -> Result<bool, Refused> {
        if !positioning_supported {
            return Err(Refused::UnsupportedPositioning);
        }
        if !is_finite(frame) || frame.width <= 0.0 || frame.height <= 0.0 {
            return Err(Refused::InvalidPlacement(
                "a window frame needs finite coordinates and positive width and height".into(),
            ));
        }
        let full_screen = self
            .window(window)
            .ok_or_else(|| Refused::NoSuchWindow(window.clone()))?
            .presentation
            .full_screen;
        self.set_frame(window, Some(frame), full_screen, display_id)
    }

    /// Forgets a window. Its tabs are held by nobody until a window claims them.
    pub(crate) fn remove_window(&mut self, window: &WindowName) -> Result<bool, Refused> {
        self.change(|parts| {
            let index = parts
                .windows
                .iter()
                .position(|record| &record.window_id == window)
                .ok_or_else(|| Refused::NoSuchWindow(window.clone()))?;
            parts.windows.remove(index);
            if parts.focused_window.as_ref() == Some(window) {
                parts.focused_window = None;
            }
            Ok(())
        })
    }

    /// Moves a tab some window holds into `window`, before the tab `before` names or last.
    pub(crate) fn move_tab(
        &mut self,
        tab: &TabId,
        window: &WindowName,
        before: Option<&TabId>,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            if !parts.windows.iter().any(|record| &record.window_id == window) {
                return Err(Refused::NoSuchWindow(window.clone()));
            }
            let source = parts
                .windows
                .iter_mut()
                .find(|record| record.holds(tab))
                .ok_or_else(|| Refused::NoSuchTab(tab.clone()))?;
            let within = &source.window_id == window;
            if within && before == Some(tab) {
                return Ok(());
            }
            // A tab moved within its window has not left it, so the window shows what it did.
            let shown = within.then(|| source.active_tab.clone());
            let moved = source.release(tab).ok_or_else(|| Refused::NoSuchTab(tab.clone()))?;
            let target = parts
                .windows
                .iter_mut()
                .find(|record| &record.window_id == window)
                .ok_or_else(|| Refused::NoSuchWindow(window.clone()))?;
            if let Some(shown) = shown {
                target.active_tab = shown;
            }
            let index = match before {
                Some(before) => {
                    target.tabs.iter().position(|held| &held.id == before).ok_or_else(|| {
                        Refused::BeforeNotInWindow { window: window.clone(), tab: before.clone() }
                    })?
                }
                None => target.tabs.len(),
            };
            target.tabs.insert(index, moved);
            Ok(())
        })
    }

    pub(crate) fn reorder_tab(
        &mut self,
        tab: &TabId,
        window: Option<&WindowName>,
        before: Option<&TabId>,
        after: Option<&TabId>,
        index: Option<u32>,
    ) -> Result<bool, Refused> {
        if [before.is_some(), after.is_some(), index.is_some()]
            .into_iter()
            .filter(|&given| given)
            .count()
            > 1
        {
            return Err(Refused::InvalidPlacement(
                "give one of before, after, or index".to_string(),
            ));
        }
        let holder = self.holder(tab).ok_or_else(|| Refused::NoSuchTab(tab.clone()))?;
        let window = window.unwrap_or(holder).clone();
        let record = self.window(&window).ok_or_else(|| Refused::NoSuchWindow(window.clone()))?;
        if after == Some(tab) && holder == &window {
            return Ok(false);
        }
        let remaining: Vec<_> = record.tabs.iter().filter(|held| &held.id != tab).collect();
        let before = if let Some(after) = after {
            let slot = remaining.iter().position(|held| &held.id == after).ok_or_else(|| {
                Refused::InvalidPlacement(format!("window {window} does not hold tab {after}"))
            })?;
            remaining.get(slot + 1).map(|held| &held.id)
        } else if let Some(index) = index {
            let slot = index.saturating_sub(1) as usize;
            if index == 0 || slot > remaining.len() {
                return Err(Refused::InvalidPlacement(format!(
                    "index {index} is outside the final tab order in {window}"
                )));
            }
            remaining.get(slot).map(|held| &held.id)
        } else {
            before
        };
        let before = before.cloned();
        self.move_tab(tab, &window, before.as_ref())
    }

    pub(crate) fn focus_tab(
        &mut self,
        tab: &TabId,
        pane: Option<(&DaemonId, &PaneId)>,
        at_ms: i64,
    ) -> Result<bool, Refused> {
        let window = self.holder(tab).cloned().ok_or_else(|| Refused::NoSuchTab(tab.clone()))?;
        self.change(|parts| {
            let changed_window = parts.focused_window.as_ref() != Some(&window);
            let record = Self::window_mut(parts, &window)?;
            let held = record
                .tabs
                .iter_mut()
                .find(|held| &held.id == tab)
                .ok_or_else(|| Refused::NoSuchTab(tab.clone()))?;
            if let Some((daemon, pane)) = pane {
                let region = held
                    .regions
                    .iter_mut()
                    .find(|region| &region.daemon == daemon)
                    .ok_or_else(|| Refused::NoSuchPane(pane.clone()))?;
                region.pane = Some(pane.clone());
                for region in &mut held.regions {
                    region.keyboard = &region.daemon == daemon;
                }
            }
            record.active_tab = Some(tab.clone());
            record.focused_float = None;
            if changed_window || !record.open {
                record.last_focused_at_ms = at_ms;
            }
            record.open = true;
            parts.focused_window = Some(window);
            Ok(())
        })
    }

    pub(crate) fn add_tab(
        &mut self,
        window: &WindowName,
        tab: SavedTab,
        focus: bool,
        at_ms: i64,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            for record in &mut parts.windows {
                if &record.window_id != window {
                    record.release(&tab.id);
                }
            }
            let record = Self::window_mut(parts, window)?;
            if focus || record.active_tab.is_none() {
                record.active_tab = Some(tab.id.clone());
            }
            if !record.holds(&tab.id) {
                record.tabs.push(tab);
            }
            if focus {
                record.open = true;
                record.focused_float = None;
                record.last_focused_at_ms = at_ms;
                parts.focused_window = Some(window.clone());
            }
            Ok(())
        })
    }

    pub(crate) fn add_region(
        &mut self,
        target: &TabId,
        owner: &DaemonId,
        pane: &PaneId,
    ) -> Result<bool, Refused> {
        let destination =
            self.holder(target).cloned().ok_or_else(|| Refused::NoSuchTab(target.clone()))?;
        self.change(|parts| {
            let window = Self::window_mut(parts, &destination)?;
            let tab = window
                .tabs
                .iter_mut()
                .find(|tab| &tab.id == target)
                .ok_or_else(|| Refused::NoSuchTab(target.clone()))?;
            if tab.regions.iter().all(|region| &region.daemon != owner) {
                tab.regions.push(zeno_core::composition::SavedRegion {
                    daemon: owner.clone(),
                    pane: Some(pane.clone()),
                    weight: None,
                    keyboard: tab.regions.is_empty(),
                });
            }
            Ok(())
        })
    }

    pub(crate) fn remove_pane_from_tab(
        &mut self,
        source: &TabId,
        owner: &DaemonId,
        pane: &PaneId,
        source_replacement: Option<PaneId>,
    ) -> Result<bool, Refused> {
        let Some(origin) = self.holder(source).cloned() else { return Ok(false) };
        self.change(|parts| {
            let window = Self::window_mut(parts, &origin)?;
            let Some(tab) = window.tabs.iter_mut().find(|tab| &tab.id == source) else {
                return Ok(());
            };
            if let Some(replacement) = source_replacement {
                if let Some(region) = tab.regions.iter_mut().find(|region| &region.daemon == owner)
                    && region.pane.as_ref() == Some(pane)
                {
                    region.pane = Some(replacement);
                }
            } else {
                tab.regions.retain(|region| &region.daemon != owner);
                if !tab.regions.iter().any(|region| region.keyboard)
                    && let Some(first) = tab.regions.first_mut()
                {
                    first.keyboard = true;
                }
                if tab.regions.is_empty() {
                    window.release(source);
                }
            }
            Ok(())
        })
    }

    pub(crate) fn record_move(
        &mut self,
        source: &TabId,
        target: &TabId,
        owner: &DaemonId,
        pane: &PaneId,
        source_replacement: Option<PaneId>,
    ) -> Result<bool, Refused> {
        if source == target {
            return Ok(false);
        }
        let destination =
            self.holder(target).cloned().ok_or_else(|| Refused::NoSuchTab(target.clone()))?;
        let origin = self.holder(source).cloned();
        self.change(|parts| {
            let window = Self::window_mut(parts, &destination)?;
            let tab = window
                .tabs
                .iter_mut()
                .find(|tab| &tab.id == target)
                .ok_or_else(|| Refused::NoSuchTab(target.clone()))?;
            if tab.regions.iter().all(|region| &region.daemon != owner) {
                tab.regions.push(zeno_core::composition::SavedRegion {
                    daemon: owner.clone(),
                    pane: Some(pane.clone()),
                    weight: None,
                    keyboard: tab.regions.is_empty(),
                });
            }
            let Some(origin) = &origin else { return Ok(()) };
            let window = Self::window_mut(parts, origin)?;
            let Some(tab) = window.tabs.iter_mut().find(|tab| &tab.id == source) else {
                return Ok(());
            };
            if let Some(replacement) = source_replacement {
                if let Some(region) = tab.regions.iter_mut().find(|region| &region.daemon == owner)
                    && region.pane.as_ref() == Some(pane)
                {
                    region.pane = Some(replacement);
                }
            } else {
                tab.regions.retain(|region| &region.daemon != owner);
                if !tab.regions.iter().any(|region| region.keyboard)
                    && let Some(first) = tab.regions.first_mut()
                {
                    first.keyboard = true;
                }
                if tab.regions.is_empty() {
                    window.release(source);
                }
            }
            Ok(())
        })
    }

    /// Says a window came to the front at `at_ms`, milliseconds since the epoch.
    pub(crate) fn focus_window(
        &mut self,
        window: &WindowName,
        at_ms: i64,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let record = parts
                .windows
                .iter_mut()
                .find(|record| &record.window_id == window)
                .ok_or_else(|| Refused::NoSuchWindow(window.clone()))?;
            record.last_focused_at_ms = at_ms;
            parts.focused_window = Some(window.clone());
            Ok(())
        })
    }

    fn window_mut<'a>(
        parts: &'a mut Parts,
        window: &WindowName,
    ) -> Result<&'a mut WindowRecord, Refused> {
        parts
            .windows
            .iter_mut()
            .find(|record| &record.window_id == window)
            .ok_or_else(|| Refused::NoSuchWindow(window.clone()))
    }

    /// Has a window show one of the tabs it holds.
    pub(crate) fn show_tab(&mut self, window: &WindowName, tab: &TabId) -> Result<bool, Refused> {
        self.change(|parts| {
            let record = Self::window_mut(parts, window)?;
            if !record.holds(tab) {
                return Err(Refused::NoSuchTab(tab.clone()));
            }
            record.active_tab = Some(tab.clone());
            record.focused_float = None;
            Ok(())
        })
    }

    /// Replaces what one held tab says of itself, where it is.
    pub(crate) fn put_tab(&mut self, tab: SavedTab) -> Result<bool, Refused> {
        self.change(|parts| {
            let held = parts
                .windows
                .iter_mut()
                .flat_map(|record| record.tabs.iter_mut())
                .find(|held| held.id == tab.id)
                .ok_or_else(|| Refused::NoSuchTab(tab.id.clone()))?;
            *held = tab;
            Ok(())
        })
    }

    /// Takes tabs that are gone out of whichever windows hold them.
    pub(crate) fn drop_tabs(&mut self, tabs: &[TabId]) -> Result<bool, Refused> {
        self.change(|parts| {
            for record in &mut parts.windows {
                for tab in tabs {
                    record.release(tab);
                }
            }
            Ok(())
        })
    }

    /// Says where a window sits and on which screen.
    pub(crate) fn set_frame(
        &mut self,
        window: &WindowName,
        frame: Option<Frame>,
        full_screen: bool,
        display_id: Option<String>,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let record = Self::window_mut(parts, window)?;
            record.presentation.frame = frame;
            record.presentation.full_screen = full_screen;
            record.display_id = display_id;
            Ok(())
        })
    }

    /// Replaces a window's sidebar and folds, keeping where it sits.
    pub(crate) fn set_presentation(
        &mut self,
        window: &WindowName,
        presentation: Presentation,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let record = Self::window_mut(parts, window)?;
            let Presentation { frame, full_screen, .. } = record.presentation;
            record.presentation = Presentation { frame, full_screen, ..presentation };
            Ok(())
        })
    }

    /// Shows or hides a window's sidebar, and sets its width in points when `width_points` says
    /// one, held to the widths a sidebar may have.
    pub(crate) fn set_sidebar(
        &mut self,
        window: &WindowName,
        shown: bool,
        width_points: Option<f64>,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let record = Self::window_mut(parts, window)?;
            let mut presentation = record.presentation.clone().with_sidebar(shown);
            if let Some(width) = width_points {
                presentation = presentation.with_sidebar_width(width);
            }
            record.presentation = presentation;
            Ok(())
        })
    }

    /// Says whether a window is open. A window that closes lets go of its floating panes,
    /// which their daemons then hide.
    pub(crate) fn set_open(&mut self, window: &WindowName, open: bool) -> Result<bool, Refused> {
        self.change(|parts| {
            let record = Self::window_mut(parts, window)?;
            record.open = open;
            if !open {
                record.floating.clear();
                record.focused_float = None;
                if parts.focused_window.as_ref() == Some(window) {
                    parts.focused_window = None;
                }
            }
            Ok(())
        })
    }

    /// The entry for a pane, and the window it is in.
    pub(crate) fn float(
        &self,
        daemon: Option<&DaemonId>,
        pane: &PaneId,
    ) -> Option<(&WindowRecord, &WindowFloatingEntry)> {
        self.parts.windows.iter().find_map(|record| {
            let entry = record.floating.iter().find(|entry| {
                &entry.pane_id == pane && daemon.is_none_or(|daemon| &entry.daemon == daemon)
            })?;
            Some((record, entry))
        })
    }

    /// Every entry, with the window it is in.
    pub(crate) fn floats(&self) -> impl Iterator<Item = (&WindowRecord, &WindowFloatingEntry)> {
        self.parts
            .windows
            .iter()
            .flat_map(|record| record.floating.iter().map(move |entry| (record, entry)))
    }

    /// Gives a pane a place floating over a window, in front of the window's other floats.
    /// One already floating over that window keeps its rev and its place in the stack, and
    /// takes the bounds. One floating over another window leaves it. Otherwise the entry's rev
    /// is one above `above_rev`, the pane's own rev as the asker read it, and above any this
    /// state held for the pane.
    pub(crate) fn put_float(
        &mut self,
        window: &WindowName,
        mut entry: WindowFloatingEntry,
        above_rev: u64,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            if !entry.bounds.inside_the_window() {
                return Err(Refused::BoundsOutsideWindow(entry.pane_id.clone()));
            }
            if !Self::window_mut(parts, window)?.open {
                return Err(Refused::WindowClosed(window.clone()));
            }
            let mut held_rev = 0;
            for record in &mut parts.windows {
                let Some(index) = record
                    .floating
                    .iter()
                    .position(|held| held.daemon == entry.daemon && held.pane_id == entry.pane_id)
                else {
                    continue;
                };
                if &record.window_id == window {
                    let held = &mut record.floating[index];
                    held.bounds = entry.bounds;
                    held.minimized = entry.minimized;
                    if entry.minimized && record.focused_float.as_ref() == Some(&entry.pane_id) {
                        record.focused_float = None;
                    }
                    return Ok(());
                }
                if record.focused_float.as_ref() == Some(&entry.pane_id) {
                    record.focused_float = None;
                }
                held_rev = record.floating.remove(index).rev;
            }
            entry.rev = above_rev.max(held_rev) + 1;
            Self::window_mut(parts, window)?.floating.push(entry);
            Ok(())
        })
    }

    /// Moves, resizes, minimizes or restacks a float.
    pub(crate) fn set_float(
        &mut self,
        daemon: &DaemonId,
        pane: &PaneId,
        change: FloatChange,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let (record, index) = Self::float_mut(parts, daemon, pane)?;
            match change {
                FloatChange::Bounds(bounds) => {
                    if !bounds.inside_the_window() {
                        return Err(Refused::BoundsOutsideWindow(pane.clone()));
                    }
                    record.floating[index].bounds = bounds;
                }
                FloatChange::Minimized(minimized) => {
                    record.floating[index].minimized = minimized;
                    if minimized && record.focused_float.as_ref() == Some(pane) {
                        record.focused_float = None;
                    }
                }
                FloatChange::Stack(position) => {
                    let entry = record.floating.remove(index);
                    let at = position.index(record.floating.len() + 1);
                    record.floating.insert(at, entry);
                }
            }
            Ok(())
        })
    }

    /// Takes a pane's place away. Refused for an entry written after `rev`, the one the asker
    /// read: the pane was floated again since.
    pub(crate) fn drop_float(
        &mut self,
        daemon: &DaemonId,
        pane: &PaneId,
        rev: u64,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let (record, index) = Self::float_mut(parts, daemon, pane)?;
            if record.floating[index].rev > rev {
                return Err(Refused::FloatIsNewer {
                    pane: pane.clone(),
                    rev: record.floating[index].rev,
                });
            }
            record.floating.remove(index);
            if record.focused_float.as_ref() == Some(pane) {
                record.focused_float = None;
            }
            Ok(())
        })
    }

    /// Sets which window-scoped float holds the keyboard in `window`, or clears it.
    pub(crate) fn set_focused_float(
        &mut self,
        window: &WindowName,
        pane: Option<&PaneId>,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let record = Self::window_mut(parts, window)?;
            if let Some(pane) = pane
                && !record.floating.iter().any(|entry| &entry.pane_id == pane && !entry.minimized)
            {
                return Err(Refused::NoSuchFloat(pane.clone()));
            }
            record.focused_float = pane.cloned();
            Ok(())
        })
    }

    /// Brings a window-scoped float to the front, unminimized, and puts the keyboard on it.
    pub(crate) fn focus_float(
        &mut self,
        daemon: &DaemonId,
        pane: &PaneId,
        at_ms: i64,
    ) -> Result<bool, Refused> {
        self.change(|parts| {
            let focused_window = parts.focused_window.clone();
            let (record, index) = Self::float_mut(parts, daemon, pane)?;
            let window = record.window_id.clone();
            let mut entry = record.floating.remove(index);
            entry.minimized = false;
            record.floating.push(entry);
            record.focused_float = Some(pane.clone());
            let changed_window = focused_window.as_ref() != Some(&window);
            if changed_window || !record.open {
                record.last_focused_at_ms = at_ms;
            }
            record.open = true;
            parts.focused_window = Some(window);
            Ok(())
        })
    }

    fn float_mut<'a>(
        parts: &'a mut Parts,
        daemon: &DaemonId,
        pane: &PaneId,
    ) -> Result<(&'a mut WindowRecord, usize), Refused> {
        parts
            .windows
            .iter_mut()
            .find_map(|record| {
                let index = record
                    .floating
                    .iter()
                    .position(|entry| &entry.daemon == daemon && &entry.pane_id == pane)?;
                Some((record, index))
            })
            .ok_or_else(|| Refused::NoSuchFloat(pane.clone()))
    }

    /// What the windows call the daemon serving `socket`, or [`UNNAMED`] until they have said.
    pub(crate) fn own_name(&self, socket: &str) -> DaemonId {
        listed_at(&self.parts.daemons, socket).cloned().unwrap_or_else(|| DaemonId::new(UNNAMED))
    }

    /// Whether the windows name this socket for `daemon`. An unspecified endpoint proves nothing.
    pub(crate) fn daemon_matches_socket(&self, daemon: &DaemonId, socket: &str) -> Option<bool> {
        match &self.parts.daemons.iter().find(|listed| &listed.id == daemon)?.endpoint {
            Endpoint::Local { socket_path } => {
                socket_path.as_deref().map(|path| same_socket(path, socket))
            }
            Endpoint::Ssh { .. } => Some(false),
        }
    }

    /// Moves what the daemon serving `socket` recorded as [`UNNAMED`] to the name the windows
    /// have given it: for a change that read its name before they did.
    pub(crate) fn correct_own_name(&mut self, socket: &str) -> Result<bool, Refused> {
        let unnamed = DaemonId::new(UNNAMED);
        let now = self.own_name(socket);
        if now == unnamed || self.parts.daemons.iter().any(|daemon| daemon.id == unnamed) {
            return Ok(false);
        }
        self.change(|parts| {
            parts.rename_daemon(&unnamed, &now);
            Ok(())
        })
    }

    /// Replaces what the windows share: the attached daemons, each pane's text size, and the
    /// panes and tab parts waiting on a machine that was unreachable.
    ///
    /// The windows look a pane up by its daemon's name. Move its placement when the workstation
    /// or an SSH endpoint gets a new name.
    pub(crate) fn put_shared(
        &mut self,
        socket: &str,
        daemons: Vec<Daemon>,
        font_sizes: FontSizes,
        removed: Vec<(TabId, PaneId)>,
        departed_parts: Vec<(TabId, DaemonId)>,
    ) -> Result<bool, Refused> {
        let was = self.own_name(socket);
        self.change(|parts| {
            if let Some(now) = listed_at(&daemons, socket)
                && daemons.iter().all(|daemon| daemon.id != was)
            {
                parts.rename_daemon(&was, now);
            }
            for (was, now) in renamed_ssh_daemons(&parts.daemons, &daemons) {
                parts.rename_daemon(&was, now);
            }
            parts.daemons = daemons;
            parts.font_sizes = font_sizes;
            parts.removed = removed;
            parts.departed_parts = departed_parts;
            Ok(())
        })
    }

    /// Sizes one pane's text.
    pub(crate) fn size_pane(&mut self, pane: &PaneKey, size: &FontSize) -> Result<bool, Refused> {
        self.change(|parts| {
            match size {
                FontSize::OffsetPoints(offset) => {
                    parts.font_sizes.set(pane, *offset);
                }
                FontSize::Step(step) => {
                    if let Some(change) = FontSizeChange::parse(step) {
                        parts.font_sizes.adjust(pane, change);
                    }
                }
            }
            Ok(())
        })
    }

    /// Replaces the screens the shell last reported.
    pub(crate) fn set_displays(&mut self, displays: Vec<DisplayInfo>) -> Result<bool, Refused> {
        self.change(|parts| {
            parts.displays = displays;
            Ok(())
        })
    }

    /// Gives a window each of `tabs` that no window holds, after the tabs it has: `window`, or
    /// the one most recently in front when none is named. A tab some window already holds stays
    /// where it is.
    pub(crate) fn claim_unheld(
        &mut self,
        tabs: Vec<SavedTab>,
        window: Option<&WindowName>,
    ) -> Result<bool, Refused> {
        let window = &window.or(self.front_window()).ok_or(Refused::NoWindows)?.clone();
        self.change(|parts| {
            let held: BTreeSet<TabId> = parts
                .windows
                .iter()
                .flat_map(|record| record.tabs.iter().map(|tab| tab.id.clone()))
                .collect();
            let target = parts
                .windows
                .iter_mut()
                .find(|record| &record.window_id == window)
                .ok_or_else(|| Refused::NoSuchWindow(window.clone()))?;
            let mut claimed = BTreeSet::new();
            for tab in tabs {
                if !held.contains(&tab.id) && claimed.insert(tab.id.clone()) {
                    target.tabs.push(tab);
                }
            }
            Ok(())
        })
    }
}

fn renamed_ssh_daemons<'a>(
    before: &[Daemon],
    after: &'a [Daemon],
) -> Vec<(DaemonId, &'a DaemonId)> {
    before
        .iter()
        .filter(|was| matches!(was.endpoint, Endpoint::Ssh { .. }))
        .filter(|was| after.iter().all(|daemon| daemon.id != was.id))
        .filter_map(|was| {
            let mut matching = after.iter().filter(|now| now.endpoint == was.endpoint);
            let now = matching.next()?;
            if matching.next().is_some()
                || before.iter().any(|daemon| {
                    daemon.id == now.id || (daemon.id != was.id && daemon.endpoint == was.endpoint)
                })
            {
                return None;
            }
            Some((was.id.clone(), &now.id))
        })
        .collect()
}

/// The entry of `daemons` that is the one serving `socket`: the exact path, an alias for it,
/// a socket left to Zeno, or any on this machine, in that order.
fn listed_at<'a>(daemons: &'a [Daemon], socket: &str) -> Option<&'a DaemonId> {
    let local = || {
        daemons.iter().filter_map(|daemon| match &daemon.endpoint {
            Endpoint::Local { socket_path } => Some((&daemon.id, socket_path.as_deref())),
            Endpoint::Ssh { .. } => None,
        })
    };
    local()
        .find(|(_, path)| *path == Some(socket))
        .or_else(|| local().find(|(_, path)| path.is_some_and(|path| same_socket(path, socket))))
        .or_else(|| local().find(|(_, path)| path.is_none()))
        .or_else(|| local().next())
        .map(|(id, _)| id)
}

pub(crate) fn same_socket(first: &str, second: &str) -> bool {
    first == second
        || std::fs::canonicalize(first)
            .is_ok_and(|first| std::fs::canonicalize(second).is_ok_and(|second| first == second))
}

fn check_daemons(daemons: &[Daemon]) -> Result<(), Refused> {
    let mut seen = BTreeSet::new();
    match daemons.iter().find(|daemon| !seen.insert(&daemon.id)) {
        Some(twice) => Err(Refused::DaemonListedTwice(twice.id.clone())),
        None => Ok(()),
    }
}

fn check_displays(displays: &[DisplayInfo]) -> Result<(), Refused> {
    let finite = |display: &&DisplayInfo| {
        is_finite(display.frame) && is_finite(display.visible_frame) && display.scale.is_finite()
    };
    if let Some(display) = displays.iter().find(|display| !finite(display)) {
        return Err(Refused::NumberNotFinite(format!("display {}", display.display_id)));
    }
    let mut seen = BTreeSet::new();
    match displays.iter().find(|display| !seen.insert(&display.display_id)) {
        Some(twice) => Err(Refused::DisplayListedTwice(twice.display_id.clone())),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use zeno_core::composition::SavedRegion;

    use super::*;

    const SOCKET: &str = "/run/zeno.sock";

    fn daemon_at(id: &str, socket_path: Option<&str>) -> Daemon {
        Daemon {
            id: DaemonId::new(id),
            endpoint: Endpoint::Local { socket_path: socket_path.map(str::to_string) },
        }
    }

    fn name_daemons(state: &mut WorkspaceState, daemons: Vec<Daemon>) {
        state.put_shared(SOCKET, daemons, FontSizes::default(), vec![], vec![]).expect("put");
    }

    fn ssh_daemon(id: &str, host: &str) -> Daemon {
        Daemon {
            id: DaemonId::new(id),
            endpoint: Endpoint::Ssh {
                host: host.to_string(),
                options: vec!["-oBatchMode=yes".to_string()],
                socket_path: Some("/run/work.sock".to_string()),
            },
        }
    }

    fn machines_of(state: &WorkspaceState, name: &str) -> (Vec<String>, Vec<String>) {
        let window = state.window(&WindowName::new(name)).expect("the window");
        (
            window
                .tabs
                .iter()
                .flat_map(|tab| tab.regions.iter().map(|region| region.daemon.to_string()))
                .collect(),
            window.floating.iter().map(|entry| entry.daemon.to_string()).collect(),
        )
    }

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

    fn window(name: &str, tabs: &[&str]) -> WindowRecord {
        WindowRecord {
            tabs: tabs.iter().map(|id| tab(id)).collect(),
            active_tab: tabs.first().map(|id| TabId::new(*id)),
            ..WindowRecord::new(WindowName::new(name))
        }
    }

    fn tabs_of(state: &WorkspaceState, name: &str) -> Vec<String> {
        state
            .window(&WindowName::new(name))
            .expect("the window")
            .tabs
            .iter()
            .map(|tab| tab.id.to_string())
            .collect()
    }

    fn two_windows() -> WorkspaceState {
        let mut state = WorkspaceState::default();
        state.put_window(window("window-1", &["a", "b", "c"])).expect("window-1");
        state.put_window(window("window-2", &["d"])).expect("window-2");
        state
    }

    fn floating(pane: &str) -> WindowFloatingEntry {
        WindowFloatingEntry {
            pane_id: PaneId::new(pane),
            daemon: DaemonId::new("local"),
            bounds: FloatingBounds {
                x_fraction: 0.1,
                y_fraction: 0.1,
                width_fraction: 0.5,
                height_fraction: 0.5,
            },
            minimized: false,
            z_order: 0,
            rev: 1,
        }
    }

    fn floats_of(state: &WorkspaceState, name: &str) -> Vec<(String, u32, u64)> {
        let window = state.window(&WindowName::new(name)).expect("the window");
        window
            .floating
            .iter()
            .map(|entry| (entry.pane_id.to_string(), entry.z_order, entry.rev))
            .collect()
    }

    #[test]
    fn a_float_is_in_one_window_and_each_new_place_is_a_later_decision() {
        let mut state = two_windows();
        let (one, two) = (WindowName::new("window-1"), WindowName::new("window-2"));

        assert_eq!(state.put_float(&one, floating("p1"), 4), Ok(true));
        assert_eq!(state.put_float(&one, floating("p2"), 0), Ok(true));
        assert_eq!(floats_of(&state, "window-1"), [("p1".into(), 0, 5), ("p2".into(), 1, 1)]);
        // In the same window it only takes the bounds, which here are the ones it has.
        assert_eq!(state.put_float(&one, floating("p1"), 9), Ok(false));

        assert_eq!(state.put_float(&two, floating("p1"), 0), Ok(true));
        assert_eq!(floats_of(&state, "window-1"), [("p2".into(), 0, 1)]);
        assert_eq!(floats_of(&state, "window-2"), [("p1".into(), 0, 6)]);
    }

    #[test]
    fn focusing_a_minimized_window_float_restores_raises_and_focuses_it() {
        let mut state = two_windows();
        let one = WindowName::new("window-1");
        let local = DaemonId::new("local");
        let mut back = floating("p1");
        back.minimized = true;
        state.put_float(&one, back, 0).expect("p1");
        state.put_float(&one, floating("p2"), 0).expect("p2");

        assert_eq!(state.focus_float(&local, &PaneId::new("p1"), 500), Ok(true));
        let win = state.window(&one).expect("window-1");
        assert_eq!(win.focused_float, Some(PaneId::new("p1")));
        assert_eq!(state.parts().focused_window.as_ref(), Some(&one));
        assert_eq!(floats_of(&state, "window-1"), [("p2".into(), 0, 1), ("p1".into(), 1, 1)]);
        assert!(!win.floating[1].minimized);

        assert_eq!(
            state.set_float(&local, &PaneId::new("p1"), FloatChange::Minimized(true)),
            Ok(true)
        );
        assert_eq!(state.window(&one).expect("window-1").focused_float, None);
    }

    #[test]
    fn a_window_put_again_keeps_its_floats_and_a_closed_one_lets_them_go() {
        let mut state = two_windows();
        let one = WindowName::new("window-1");
        state.put_float(&one, floating("p1"), 0).expect("float");

        state.put_window(window("window-1", &["a"])).expect("put");
        assert_eq!(floats_of(&state, "window-1"), [("p1".into(), 0, 1)]);

        assert_eq!(state.set_open(&one, false), Ok(true));
        assert!(floats_of(&state, "window-1").is_empty());
        assert_eq!(
            state.put_float(&one, floating("p1"), 0),
            Err(Refused::WindowClosed(one.clone()))
        );
    }

    #[test]
    fn a_place_is_dropped_only_by_a_request_as_new_as_it() {
        let mut state = two_windows();
        let one = WindowName::new("window-1");
        let (local, pane) = (DaemonId::new("local"), PaneId::new("p1"));
        state.put_float(&one, floating("p1"), 2).expect("float");

        assert_eq!(
            state.drop_float(&local, &pane, 2),
            Err(Refused::FloatIsNewer { pane: pane.clone(), rev: 3 })
        );
        assert_eq!(state.drop_float(&local, &pane, 3), Ok(true));
        assert_eq!(state.drop_float(&local, &pane, 3), Err(Refused::NoSuchFloat(pane)));
    }

    #[test]
    fn a_tab_put_into_a_second_window_leaves_the_first() {
        let mut state = two_windows();

        state.put_window(window("window-2", &["d", "b"])).expect("put");

        assert_eq!(tabs_of(&state, "window-1"), ["a", "c"]);
        assert_eq!(tabs_of(&state, "window-2"), ["d", "b"]);
        assert_eq!(state.holder(&TabId::new("b")), Some(&WindowName::new("window-2")));
    }

    #[test]
    fn a_window_whose_showing_tab_left_shows_the_one_that_took_its_place() {
        let mut state = two_windows();

        state.move_tab(&TabId::new("a"), &WindowName::new("window-2"), None).expect("move a");
        let first = state.window(&WindowName::new("window-1")).expect("window-1");
        assert_eq!(first.active_tab, Some(TabId::new("b")));

        state.put_window(window("window-3", &["d"])).expect("window-3 takes d");
        state.move_tab(&TabId::new("a"), &WindowName::new("window-1"), None).expect("a back");
        let second = state.window(&WindowName::new("window-2")).expect("window-2");
        assert_eq!(second.active_tab, None);
        assert!(second.tabs.is_empty());
    }

    #[test]
    fn a_tab_showing_last_in_its_window_hands_over_to_the_one_before_it() {
        let mut state = WorkspaceState::default();
        let mut record = window("window-1", &["a", "b"]);
        record.active_tab = Some(TabId::new("b"));
        state.put_window(record).expect("window-1");
        state.put_window(window("window-2", &[])).expect("window-2");

        state.move_tab(&TabId::new("b"), &WindowName::new("window-2"), None).expect("move");

        let first = state.window(&WindowName::new("window-1")).expect("window-1");
        assert_eq!(first.active_tab, Some(TabId::new("a")));
    }

    #[test]
    fn a_tab_moves_before_the_tab_named_and_within_its_own_window() {
        let mut state = two_windows();

        state
            .move_tab(&TabId::new("c"), &WindowName::new("window-1"), Some(&TabId::new("a")))
            .expect("reorder");
        assert_eq!(tabs_of(&state, "window-1"), ["c", "a", "b"]);

        state
            .move_tab(&TabId::new("b"), &WindowName::new("window-2"), Some(&TabId::new("d")))
            .expect("across");
        assert_eq!(tabs_of(&state, "window-2"), ["b", "d"]);
    }

    #[test]
    fn a_tab_moved_within_its_window_leaves_the_window_showing_what_it_did() {
        let mut state = two_windows();
        let window = WindowName::new("window-1");
        let (a, b) = (TabId::new("a"), TabId::new("b"));
        let showing = state.window(&window).expect("window-1").active_tab.clone();
        assert_eq!(showing, Some(a.clone()), "the fixture shows a");

        assert_eq!(state.move_tab(&a, &window, None), Ok(true));
        assert_eq!(*tabs_of(&state, "window-1").last().expect("tabs"), "a");
        assert_eq!(state.window(&window).expect("window-1").active_tab, showing);

        let rev = state.workspace_rev();
        assert_eq!(state.move_tab(&a, &window, None), Ok(false), "already last");
        assert_eq!(state.move_tab(&b, &window, Some(&b)), Ok(false), "before itself");
        assert_eq!(state.workspace_rev(), rev);
        assert_eq!(state.window(&window).expect("window-1").active_tab, showing);
    }

    #[test]
    fn a_number_that_is_not_finite_is_refused_wherever_it_is() {
        let mut state = two_windows();
        let before = state.clone();
        let window = WindowName::new("window-1");

        let mut wide = state.window(&window).expect("window-1").clone();
        wide.presentation.sidebar_width = f64::NAN;
        assert!(matches!(state.put_window(wide), Err(Refused::NumberNotFinite(_))));

        let mut framed = state.window(&window).expect("window-1").clone();
        framed.presentation.frame =
            Some(Frame { x: 0.0, y: 0.0, width: f64::INFINITY, height: 10.0 });
        assert!(matches!(state.put_window(framed), Err(Refused::NumberNotFinite(_))));

        let mut weighted = state.window(&window).expect("window-1").clone();
        weighted.tabs[0].regions.push(SavedRegion {
            daemon: DaemonId::new("local"),
            weight: Some(f32::NAN),
            pane: None,
            keyboard: false,
        });
        assert!(matches!(state.put_window(weighted), Err(Refused::NumberNotFinite(_))));

        assert_eq!(state, before);
    }

    #[test]
    fn a_refused_change_leaves_the_state_and_its_rev_as_they_were() {
        let mut state = two_windows();
        let before = state.clone();
        let nowhere = WindowName::new("window-9");

        assert_eq!(
            state.move_tab(&TabId::new("a"), &nowhere, None),
            Err(Refused::NoSuchWindow(nowhere.clone()))
        );
        assert_eq!(
            state.move_tab(&TabId::new("z"), &WindowName::new("window-1"), None),
            Err(Refused::NoSuchTab(TabId::new("z")))
        );
        assert_eq!(
            state.move_tab(&TabId::new("a"), &WindowName::new("window-2"), Some(&TabId::new("b"))),
            Err(Refused::BeforeNotInWindow {
                window: WindowName::new("window-2"),
                tab: TabId::new("b")
            })
        );
        assert_eq!(state.focus_window(&nowhere, 5), Err(Refused::NoSuchWindow(nowhere.clone())));
        assert_eq!(state.remove_window(&nowhere), Err(Refused::NoSuchWindow(nowhere.clone())));
        assert_eq!(
            state.claim_unheld(vec![tab("x")], Some(&nowhere)),
            Err(Refused::NoSuchWindow(nowhere))
        );
        assert_eq!(state, before);
    }

    #[test]
    fn a_window_record_that_breaks_a_rule_is_refused() {
        let mut state = two_windows();
        let before = state.clone();

        let mut foreign = window("window-2", &["d"]);
        foreign.active_tab = Some(TabId::new("a"));
        assert_eq!(
            state.put_window(foreign),
            Err(Refused::ActiveTabNotHeld {
                window: WindowName::new("window-2"),
                tab: TabId::new("a")
            })
        );

        assert_eq!(
            state.put_window(window("window-2", &["d", "d"])),
            Err(Refused::TabListedTwice(TabId::new("d")))
        );

        let mut keyboards = window("window-2", &["d"]);
        let region = keyboards.tabs[0].regions[0].clone();
        keyboards.tabs[0].regions.push(SavedRegion { daemon: DaemonId::new("devenv"), ..region });
        assert_eq!(state.put_window(keyboards), Err(Refused::TwoKeyboardRegions(TabId::new("d"))));

        let mut floats = window("window-2", &["d"]);
        floats.floating = vec![floating("p1"), floating("p1")];
        assert_eq!(state.put_window(floats), Err(Refused::FloatListedTwice(PaneId::new("p1"))));

        let mut unbounded = window("window-2", &["d"]);
        unbounded.floating = vec![floating("p1")];
        unbounded.floating[0].bounds.width_fraction = f32::NAN;
        assert_eq!(state.put_window(unbounded), Err(Refused::BoundsNotNumbers(PaneId::new("p1"))));

        assert_eq!(state, before);
    }

    #[test]
    fn the_rev_rises_once_for_a_change_and_not_at_all_for_none() {
        let mut state = WorkspaceState::default();
        assert_eq!(state.workspace_rev(), 0);

        assert_eq!(state.put_window(window("window-1", &["a"])), Ok(true));
        assert_eq!(state.workspace_rev(), 1);

        assert_eq!(state.put_window(window("window-1", &["a"])), Ok(false));
        assert_eq!(state.workspace_rev(), 1);

        assert_eq!(state.focus_window(&WindowName::new("window-1"), 40), Ok(true));
        assert_eq!(state.focus_window(&WindowName::new("window-1"), 40), Ok(false));
        assert_eq!(state.workspace_rev(), 2);

        assert_eq!(
            state.claim_unheld(vec![tab("a")], Some(&WindowName::new("window-1"))),
            Ok(false)
        );
        assert_eq!(state.workspace_rev(), 2);
    }

    #[test]
    fn a_window_shows_only_a_tab_it_holds() {
        let mut state = two_windows();
        let (first, second) = (WindowName::new("window-1"), WindowName::new("window-2"));
        let held_by_second = TabId::new(tabs_of(&state, "window-2")[0].clone());
        let held_by_first = TabId::new(tabs_of(&state, "window-1").last().expect("a tab").clone());

        assert_eq!(state.show_tab(&first, &held_by_first), Ok(true));
        assert_eq!(state.window(&first).expect("first").active_tab, Some(held_by_first.clone()));
        assert_eq!(state.show_tab(&first, &held_by_first), Ok(false), "it shows that tab already");
        assert_eq!(
            state.show_tab(&first, &held_by_second),
            Err(Refused::NoSuchTab(held_by_second))
        );
        assert_eq!(
            state.show_tab(&WindowName::new("window-9"), &held_by_first),
            Err(Refused::NoSuchWindow(WindowName::new("window-9")))
        );
        assert!(state.window(&second).is_some());
    }

    #[test]
    fn a_tab_put_again_keeps_its_window_and_its_place() {
        let mut state = two_windows();
        let before = tabs_of(&state, "window-1");
        let mut put = tab(&before[0]);
        put.regions[0].pane = Some(PaneId::new("p-elsewhere"));

        assert_eq!(state.put_tab(put.clone()), Ok(true));

        assert_eq!(tabs_of(&state, "window-1"), before);
        assert_eq!(state.window(&WindowName::new("window-1")).expect("first").tabs[0], put);
        assert_eq!(state.put_tab(put), Ok(false));
        assert_eq!(state.put_tab(tab("t-nobody")), Err(Refused::NoSuchTab(TabId::new("t-nobody"))));
    }

    #[test]
    fn a_dropped_tab_leaves_its_window_and_one_nobody_holds_is_passed_over() {
        let mut state = two_windows();
        let first = WindowName::new("window-1");
        let held = tabs_of(&state, "window-1");
        let shown = state.window(&first).expect("first").active_tab.clone().expect("a shown tab");

        let dropped = state.drop_tabs(&[shown.clone(), TabId::new("t-nobody")]);

        assert_eq!(dropped, Ok(true));
        assert_eq!(tabs_of(&state, "window-1").len(), held.len() - 1);
        let now_shown = state.window(&first).expect("first").active_tab.clone();
        assert!(now_shown != Some(shown.clone()), "the window still shows a tab it dropped");
        assert_eq!(state.drop_tabs(&[shown]), Ok(false));
    }

    #[test]
    fn a_frame_and_a_presentation_change_only_their_own_halves() {
        let mut state = two_windows();
        let first = WindowName::new("window-1");
        let frame = Frame { x: 10.0, y: 20.0, width: 800.0, height: 600.0 };

        assert_eq!(state.set_frame(&first, Some(frame), true, Some("display-2".into())), Ok(true));
        let sidebar_off = Presentation { sidebar: false, ..Presentation::default() };
        assert_eq!(state.set_presentation(&first, sidebar_off), Ok(true));

        let record = state.window(&first).expect("first");
        assert_eq!(record.presentation.frame, Some(frame), "a presentation moved the window");
        assert!(record.presentation.full_screen);
        assert!(!record.presentation.sidebar);
        assert_eq!(record.display_id.as_deref(), Some("display-2"));
        let not_finite = Frame { x: f64::NAN, ..frame };
        assert!(matches!(
            state.set_frame(&first, Some(not_finite), false, None),
            Err(Refused::NumberNotFinite(_))
        ));
        assert_eq!(state.window(&first).expect("first").presentation.frame, Some(frame));
    }

    #[test]
    fn a_closed_window_keeps_its_tabs() {
        let mut state = two_windows();
        let first = WindowName::new("window-1");
        let held = tabs_of(&state, "window-1");

        assert_eq!(state.set_open(&first, false), Ok(true));

        assert!(!state.window(&first).expect("first").open);
        assert_eq!(tabs_of(&state, "window-1"), held);
        assert_eq!(state.set_open(&first, false), Ok(false));
        assert_eq!(state.set_open(&first, true), Ok(true));
    }

    #[test]
    fn focusing_a_window_makes_it_the_front_one() {
        let mut state = two_windows();
        assert_eq!(state.parts().focused_window, None);

        state.focus_window(&WindowName::new("window-1"), 100).expect("focus 1");
        state.focus_window(&WindowName::new("window-2"), 200).expect("focus 2");

        assert_eq!(state.parts().focused_window, Some(WindowName::new("window-2")));
        assert_eq!(state.front_window(), Some(&WindowName::new("window-2")));
        let first = state.window(&WindowName::new("window-1")).expect("window-1");
        assert_eq!(first.last_focused_at_ms, 100);
    }

    #[test]
    fn removing_the_focused_window_leaves_none_focused_and_its_tabs_unheld() {
        let mut state = two_windows();
        state.focus_window(&WindowName::new("window-2"), 7).expect("focus");

        state.remove_window(&WindowName::new("window-2")).expect("remove");

        assert_eq!(state.parts().focused_window, None);
        assert_eq!(state.holder(&TabId::new("d")), None);
        assert_eq!(state.window(&WindowName::new("window-2")), None);
    }

    #[test]
    fn a_window_claims_only_the_tabs_nobody_holds_and_each_once() {
        let mut state = two_windows();

        let changed = state
            .claim_unheld(
                vec![tab("b"), tab("x"), tab("x"), tab("y")],
                Some(&WindowName::new("window-2")),
            )
            .expect("claim");

        assert!(changed);
        assert_eq!(tabs_of(&state, "window-1"), ["a", "b", "c"]);
        assert_eq!(tabs_of(&state, "window-2"), ["d", "x", "y"]);
    }

    #[test]
    fn tabs_claimed_for_no_window_by_name_join_the_one_most_recently_in_front() {
        let mut state = WorkspaceState::default();
        assert_eq!(state.claim_unheld(vec![tab("x")], None), Err(Refused::NoWindows));

        let mut state = two_windows();
        state.focus_window(&WindowName::new("window-2"), 200).expect("focus 2");
        state.focus_window(&WindowName::new("window-1"), 300).expect("focus 1");

        state.claim_unheld(vec![tab("x")], None).expect("claim");

        assert_eq!(tabs_of(&state, "window-1"), ["a", "b", "c", "x"]);
    }

    #[test]
    fn what_the_windows_share_is_replaced_whole() {
        let mut state = two_windows();
        let local =
            Daemon { id: DaemonId::new("local"), endpoint: Endpoint::Local { socket_path: None } };
        let sized = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
        let font_sizes: FontSizes = [(sized.clone(), 3)].into_iter().collect();
        let removed = vec![(TabId::new("a"), PaneId::new("p9"))];
        let departed = vec![(TabId::new("b"), DaemonId::new("devenv"))];

        let changed = state
            .put_shared(SOCKET, vec![local.clone()], font_sizes, removed.clone(), departed.clone())
            .expect("put");

        assert!(changed);
        assert_eq!(state.parts().daemons, std::slice::from_ref(&local));
        assert_eq!(state.parts().font_sizes.offset(&sized), 3);
        assert_eq!(state.parts().removed, removed);
        assert_eq!(state.parts().departed_parts, departed);

        assert_eq!(
            state.put_shared(
                SOCKET,
                vec![local.clone(), local],
                FontSizes::default(),
                vec![],
                vec![]
            ),
            Err(Refused::DaemonListedTwice(DaemonId::new("local")))
        );
        assert_eq!(state.parts().removed, removed);
    }

    #[test]
    fn what_a_daemon_recorded_follows_the_name_the_windows_give_it() {
        let mut state = WorkspaceState::default();
        state.put_window(window("window-1", &["a"])).expect("window-1");
        state.put_float(&WindowName::new("window-1"), floating("p1"), 0).expect("float");
        let pane = PaneId::new("p1");
        state.set_focused_float(&WindowName::new("window-1"), Some(&pane)).expect("focus");

        name_daemons(&mut state, vec![daemon_at("laptop", Some(SOCKET))]);
        assert_eq!(
            machines_of(&state, "window-1"),
            (vec!["laptop".to_string()], vec!["laptop".to_string()])
        );
        let held = state.window(&WindowName::new("window-1")).expect("the window");
        assert_eq!(held.focused_float, Some(pane));

        name_daemons(&mut state, vec![daemon_at("other", Some("/x")), daemon_at("home", None)]);
        assert_eq!(
            machines_of(&state, "window-1"),
            (vec!["home".to_string()], vec!["home".to_string()])
        );
    }

    #[test]
    fn a_renamed_ssh_daemon_keeps_its_float_and_tab_region() {
        let mut state = two_windows();
        let name = WindowName::new("window-1");
        let pane = PaneId::new("p1");
        let local = daemon_at("local", Some(SOCKET));
        let remote = ssh_daemon("devenv", "work.example");
        name_daemons(&mut state, vec![local.clone(), remote.clone()]);
        let mut spanning = tab("a");
        spanning.regions[0].keyboard = false;
        spanning.regions.push(SavedRegion {
            daemon: remote.id.clone(),
            weight: Some(0.25),
            keyboard: true,
            pane: Some(PaneId::new("p2")),
        });
        state.put_tab(spanning.clone()).expect("tab");
        let float = WindowFloatingEntry { daemon: remote.id, ..floating("p1") };
        state.put_float(&name, float.clone(), 0).expect("float");
        state.set_focused_float(&name, Some(&pane)).expect("focus");

        let renamed = ssh_daemon("work", "work.example");
        name_daemons(&mut state, vec![local, renamed.clone()]);

        let record = state.window(&name).expect("window");
        assert_eq!(record.floating, [WindowFloatingEntry { daemon: renamed.id.clone(), ..float }]);
        assert_eq!(record.focused_float, Some(pane));
        spanning.regions[1].daemon = renamed.id;
        assert_eq!(record.tabs[0], spanning);
        assert_eq!(tabs_of(&state, "window-1"), ["a", "b", "c"]);
    }

    #[test]
    fn ssh_placements_stay_when_a_rename_is_uncertain() {
        let old = || ssh_daemon("devenv", "work.example");
        let new = || ssh_daemon("work", "work.example");
        let elsewhere = |id| ssh_daemon(id, "other.example");
        let alias = || ssh_daemon("alias", "work.example");
        let name = WindowName::new("window-1");

        for (before, after) in [
            (vec![old()], vec![elsewhere("work")]),
            (vec![old(), alias()], vec![new()]),
            (vec![old()], vec![new(), alias()]),
            (vec![old(), elsewhere("work")], vec![new()]),
            (vec![old()], vec![old(), new()]),
        ] {
            let mut state = two_windows();
            name_daemons(&mut state, before);
            let float = WindowFloatingEntry { daemon: old().id, ..floating("p1") };
            state.put_float(&name, float.clone(), 0).expect("float");

            name_daemons(&mut state, after);

            assert_eq!(state.window(&name).expect("window").floating, [float]);
        }
    }

    #[test]
    fn a_daemon_the_windows_still_list_or_do_not_name_keeps_its_records() {
        let mut state = WorkspaceState::default();
        state.put_window(window("window-1", &["a"])).expect("window-1");
        state.put_float(&WindowName::new("window-1"), floating("p1"), 0).expect("float");
        let before = machines_of(&state, "window-1");

        name_daemons(&mut state, vec![]);
        assert_eq!(machines_of(&state, "window-1"), before);

        name_daemons(
            &mut state,
            vec![daemon_at("local", Some("/x")), daemon_at("laptop", Some(SOCKET))],
        );
        assert_eq!(machines_of(&state, "window-1"), before);
    }

    #[test]
    fn a_pane_and_tab_recorded_under_both_names_are_kept_once() {
        let region = |daemon: &str, pane: &str, keyboard| SavedRegion {
            daemon: DaemonId::new(daemon),
            weight: None,
            pane: Some(PaneId::new(pane)),
            keyboard,
        };
        let (one, two) = (WindowName::new("window-1"), WindowName::new("window-2"));
        let mut state = WorkspaceState::default();
        let mut spanning = window("window-1", &["a"]);
        spanning.tabs[0].regions = vec![
            region("laptop", "p8", false),
            region("devenv", "p9", false),
            region("local", "p7", true),
        ];
        state.put_window(spanning).expect("window-1");
        state.put_window(window("window-2", &["b"])).expect("window-2");
        let on_laptop =
            |pane| WindowFloatingEntry { daemon: DaemonId::new("laptop"), ..floating(pane) };
        state.put_float(&one, on_laptop("p1"), 0).expect("the older place of p1");
        state.set_focused_float(&one, Some(&PaneId::new("p1"))).expect("focus");
        state.put_float(&two, floating("p1"), 4).expect("the newer place of p1");
        state.put_float(&two, floating("p2"), 0).expect("the older place of p2");
        state.put_float(&one, on_laptop("p2"), 4).expect("the newer place of p2");

        name_daemons(&mut state, vec![daemon_at("laptop", Some(SOCKET))]);

        let held = state.window(&one).expect("window-1");
        assert_eq!(
            held.tabs[0].regions,
            [region("laptop", "p7", true), region("devenv", "p9", false)]
        );
        assert_eq!(held.focused_float, None, "the keyboard is on a float that left");
        assert_eq!(floats_of(&state, "window-1"), [("p2".to_string(), 0, 5)]);
        assert_eq!(floats_of(&state, "window-2"), [("p1".to_string(), 0, 5)]);
        assert_eq!(machines_of(&state, "window-2"), (vec!["laptop".into()], vec!["laptop".into()]));
    }

    #[test]
    fn displays_are_replaced_whole_and_one_listed_twice_is_refused() {
        let mut state = WorkspaceState::default();
        let frame = Frame { x: 0.0, y: 0.0, width: 1728.0, height: 1117.0 };
        let display = DisplayInfo {
            display_id: "1".to_string(),
            name: "Built-in".to_string(),
            frame,
            visible_frame: Frame { y: 38.0, height: 1079.0, ..frame },
            scale: 2.0,
            primary: true,
        };

        assert_eq!(state.set_displays(vec![display.clone()]), Ok(true));
        assert_eq!(state.parts().displays, std::slice::from_ref(&display));
        assert_eq!(
            state.set_displays(vec![display.clone(), display]),
            Err(Refused::DisplayListedTwice("1".to_string()))
        );
    }

    #[test]
    fn parts_that_break_a_rule_do_not_make_a_state() {
        let both = Parts {
            windows: vec![window("window-1", &["a"]), window("window-2", &["a"])],
            ..Parts::default()
        };
        assert_eq!(
            WorkspaceState::from_parts(both),
            Err(Refused::TabInTwoWindows(TabId::new("a")))
        );

        let twice = Parts {
            windows: vec![window("window-1", &["a"]), window("window-1", &["b"])],
            ..Parts::default()
        };
        assert_eq!(
            WorkspaceState::from_parts(twice),
            Err(Refused::WindowListedTwice(WindowName::new("window-1")))
        );

        let focused = Parts {
            windows: vec![window("window-1", &["a"])],
            focused_window: Some(WindowName::new("window-2")),
            ..Parts::default()
        };
        assert_eq!(
            WorkspaceState::from_parts(focused),
            Err(Refused::FocusedWindowNotThere(WindowName::new("window-2")))
        );

        let sound = Parts {
            workspace_rev: 9,
            windows: vec![window("window-1", &["a"])],
            focused_window: Some(WindowName::new("window-1")),
            ..Parts::default()
        };
        let state = WorkspaceState::from_parts(sound).expect("a sound state");
        assert_eq!(state.workspace_rev(), 9);
    }
}
