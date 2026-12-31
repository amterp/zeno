//! Per-window state, lifecycle, and the collection of windows this process holds.

use std::collections::{BTreeMap, BTreeSet};

use zeno_core::attention::GroupKey;
use zeno_core::composition::workspace::WindowFloat;
use zeno_core::composition::{
    Composition, Daemon, DaemonId, PaneKey, Presentation, Saved, WindowName,
};
use zeno_core::diagnostics::poison;
use zeno_core::focus_history::FocusHistory;
use zeno_core::mirror::backend::{PaneId, TabId};

use super::{
    Backend, RosterChanged, SESSION, ViewChanged, arrangements::Arrangement, conversation,
    workspace_sync,
};

/// A conversation that was in a tab of its own, and what the keyboard goes back to.
#[derive(Debug)]
pub(super) struct LeavingConversation {
    pub(super) pane: PaneKey,
    pub(super) tab: TabId,
    /// The history as it was before the window fell to another tab.
    pub(super) history: FocusHistory,
    /// Where the keyboard fell to, which it is still on unless somebody has moved it.
    pub(super) fell_to: Option<PaneKey>,
}

/// Where a closed pane's tab stood among this window's tabs, so reopening it into a fresh tab
/// puts it back in place rather than at the end.
#[derive(Debug, Clone)]
pub(super) struct ClosedTabPlace {
    /// Tabs that stood after the closed tab, nearest first.
    pub(super) before: Vec<TabId>,
    /// Tabs that stood before the closed tab, nearest first.
    pub(super) after: Vec<TabId>,
}

impl ClosedTabPlace {
    /// Where `tab` stands among `tabs`, a window's in order.
    pub(super) fn among(tabs: &[TabId], tab: &TabId) -> Option<Self> {
        let at = tabs.iter().position(|id| id == tab)?;
        let before = tabs[at + 1..].to_vec();
        let after = tabs[..at].iter().rev().cloned().collect();
        Some(Self { before, after })
    }

    pub(super) fn replace(&mut self, old: &TabId, fresh: &TabId) {
        for id in self.before.iter_mut().chain(self.after.iter_mut()) {
            if id == old {
                *id = fresh.clone();
            }
        }
    }
}

/// One window's own state: what it holds and shows, beside the daemons every window shares.
#[derive(Debug)]
pub(crate) struct Window {
    /// What the record of which window holds each tab calls it, after its arrangement:
    /// `window-2`.
    pub(super) name: WindowName,

    pub(super) composition: Composition,

    /// Machines this window has asked for a first tab, once each.
    ///
    /// A window with nothing to show asks a machine for a tab, and a rule with no record of
    /// having asked would ask again on every event any machine sent until the tab arrived.
    ///
    /// **Never emptied.** A machine is asked at most once for the life of this window, which is
    /// what makes closing a machine's last pane leave it empty instead of getting a fresh shell
    /// a moment later (kan a_2I6h18OU6). A daemon that refuses is left in here for the sharper
    /// version of the same reason: a rule that retried a refusal would retry it forever.
    pub(super) tabs_asked_of: BTreeSet<DaemonId>,

    /// The closed panes a daemon remembers that this window showed as they closed, for a bare
    /// reopen here to bring back its own rather than another window's.
    pub(super) closed_here: BTreeSet<PaneId>,

    /// Where each closed pane's tab stood in this window's tab order when it closed.
    pub(super) closed_tab_places: BTreeMap<PaneId, ClosedTabPlace>,

    /// Where each tab this window dropped stood, noted as it goes: a pane in it can be reopened
    /// before the window comes to the news of that pane's close.
    pub(super) removed_tab_places: BTreeMap<TabId, ClosedTabPlace>,

    /// Set while a pane this window shows is being hidden, and when hiding its last tab, here or
    /// at the daemon, emptied it. If the window then shows nothing, the window asks for a tab even of a machine in `tabs_asked_of`.
    /// Hiding a pane is putting it away rather than being finished with the machine, which is
    /// the case that set is about.
    pub(super) hiding: bool,

    /// The arrangement this window opened from, kept while `awaiting` is not empty.
    pub(super) left: Option<Saved>,

    /// The daemons whose part of `left` is waiting for them to answer: configured, still
    /// attaching when the window opened, and holding something `left` names. Their part is put
    /// back when they arrive (`restore_late`) and written back meanwhile (`save`).
    pub(super) awaiting: BTreeSet<DaemonId>,

    /// The machines this window followed when it was last open that its config no longer names:
    /// taken out of the config, so their panes leave every tab this window holds (MIP-8,
    /// section 7; Fencil: spanning-tab-departed-machine). Each that is not followed again counts in
    /// every merge as a machine that has
    /// said it holds nothing ([`Window::count_departed`]), and is saved with the arrangement so
    /// that a tab none of whose machines answered this launch is written without it on a later
    /// one.
    pub(super) departed: BTreeMap<DaemonId, Daemon>,

    /// Panes taken out with Remove from Tab, saved until their machine answers.
    pub(super) removed: BTreeSet<(TabId, PaneId)>,

    /// Tab parts from machines taken out of the config, saved until their machine answers.
    pub(super) departed_parts: BTreeSet<(TabId, DaemonId)>,

    /// The window's own chrome, which spans the daemons for the same reason attention does.
    pub(super) presentation: Presentation,

    /// Where the workstation's daemon is told this window sits (`workspace_sync`).
    pub(super) placed: workspace_sync::Placed,

    /// The tab a numbered chord has just named.
    ///
    /// The whole of the numbered chords' state, and it is here because on macOS a chord is
    /// a menu item and a menu item's only way to say anything is to dispatch a request - so
    /// this side is the only side that sees both presses. A flag in the shell would be
    /// unreachable from a test, the corpus and the CLI alike.
    ///
    /// Advisory rather than authoritative: [`Session::numbering`] derives what is numbered
    /// from this *and* the roster every time, so a tab that closed while it was armed reads
    /// as disarmed rather than wedging the chords.
    pub(super) armed: Option<TabId>,

    /// The panes this window's keyboard has been on, for the mouse's back and forward buttons.
    ///
    /// A window's own, because back means the pane somebody was in before in the window they are
    /// looking at: one history for every window would walk into whichever window was used last.
    /// Spans the daemons, because a step back from a devenv pane can land on a laptop one.
    pub(super) focus_history: FocusHistory,
    pub(super) last_keyboard: Option<PaneKey>,
    /// A conversation whose own tab closed under the keyboard, until its daemon says whether the
    /// pane closed too or only moved.
    pub(super) leaving: Option<LeavingConversation>,

    /// The panes floating over this window whichever tab it shows, from the back of its stack
    /// to the front: the copy a person moves and resizes, which the workstation's daemon is
    /// sent after (`window_floats`).
    pub(super) floating: Vec<WindowFloat>,
    /// The one of them the keyboard is on, in place of the pane it is on in the tab showing.
    /// It stays there through a tab switch, as the pane does.
    pub(super) float_keyboard: Option<PaneKey>,

    /// The panes whose helpers this window's agent list lists under their rows, a line apiece.
    ///
    /// Beside the presentation rather than in it, because it is not saved: a relaunch shows
    /// every pane's helpers as pills again, as it always has.
    pub(super) helpers_open: BTreeSet<PaneKey>,

    /// The last view and roster the shell was sent, so one it already has is not sent again.
    ///
    /// Each costs the shell main-thread work - a forced layout per region, two sidebar diffs,
    /// every badge redrawn - and many republishes change nothing: focusing the pane that
    /// already has the keyboard, a daemon echoing an arrangement the window already holds.
    pub(super) sent: Sent,

    pub(super) arrangement: Option<Arrangement>,

    /// Where this window is between being taken on and being closed.
    pub(super) lifecycle: Lifecycle,

    /// What this launch was asked to go to, if anything: a closed window reopened onto one of its
    /// tabs, because somebody went to it from another window.
    ///
    /// After everything else in `open`, so the tab is one this window has restored. A name that is
    /// no longer there is logged rather than refused: the window has opened, and wherever it was
    /// left is a fine place for it to be.
    pub(super) show: Option<String>,

    /// The machine this window's first tab is asked of when it has none, in place of the first
    /// one on this machine: `zeno window new --daemon`.
    pub(super) first_tab_on: Option<DaemonId>,

    /// A tab this window opens onto, taken from whichever window holds it: `zeno window new
    /// --tab`. Brought in as it opens, before it would ask a machine for a tab of its own.
    pub(super) brings: Option<TabId>,

    /// True when Zeno opened the roster itself to show an error, having found it closed.
    /// Kept so that clearing the last error can put it back the way somebody left it -
    /// borrowing the roster is defensible, keeping it is not.
    pub(super) opened_sidebar: bool,

    /// The errors outstanding while this window's roster was last on screen, or that it was
    /// opened for. Somebody who put the roster away with these standing has seen them, so they
    /// do not open it again, however often their sentences change; an error not among them does.
    /// One that clears leaves the set, so the same error coming back later is news again.
    pub(super) shown_errors: BTreeSet<String>,

    /// How many bridges each of this window's panes had been given, in any window, when the
    /// pane came into this one.
    ///
    /// A view's `bridge_restarts` says how many times *this window* has replaced a pane's
    /// bridge, which is what decides whether its next one takes the terminal over. The count of
    /// replacements is the session's, since one policy replaces every window's bridges, so a
    /// window reports it less what the pane had when it arrived: a tab moved here from the
    /// window beside it starts at zero rather than with that window's history.
    pub(super) bridge_baselines: BTreeMap<PaneKey, u32>,

    pub(super) conversations: BTreeMap<GroupKey, conversation::Showing>,
}

/// Where a window is between being taken on and being closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lifecycle {
    /// Taken on, and not yet worked out what it is showing: every window between being taken on
    /// and [`open`], including a closed one on its way back.
    ///
    /// A window with nothing on screen means two different things either side of this, and the
    /// readers turn on the difference. Before it opens, the composition is empty because nobody
    /// has decided yet and [`open`] is about to; after, empty is an answer.
    ///
    /// Nothing writes the arrangement while a window is here. A composition nobody has opened yet
    /// is empty, and an empty one saved over the file is a window that comes back with no tabs at
    /// all - the exact loss the file exists to prevent. It is not hypothetical: the shell reports
    /// its frame as soon as the window has one, which is before it asks the core to open anything,
    /// so without this a launch would blank the arrangement it was about to restore.
    ///
    /// Nothing opens a region here either. The daemons are followed on one request and the window
    /// is opened on another, and the app builds a renderer, a menu and a window in between, so a
    /// daemon's first bootstrap lands in that gap - and the standing rule that a daemon with
    /// nothing on screen gets a region would answer it there, before the saved arrangement has
    /// been read. The restore then added its own region onto the same tab, which is a pane drawn
    /// twice and a bridge that cannot attach.
    ///
    /// It also keeps `--renderer-check` from overwriting somebody's arrangement with the empty
    /// window it deliberately opens.
    Unopened,
    /// Open, and drawn by the shell.
    Open,
    /// Open, and the shell has been asked to close it (`ShutWindow`) and has not yet said it
    /// closed or that it could not.
    ///
    /// Still drawn and still saved, but counted as closed by [`ask_to_close_window`], so two
    /// closes asked at once cannot both leave one window and together close the last.
    Closing,
    /// Somebody closed it, and it has not been opened again since.
    ///
    /// A closed window holds its tabs in the record only, as a closed window in another process
    /// does, so nothing here may give it a tab or a region: it would be bound sockets and a
    /// composition for a window nobody can see.
    Closed,
}

/// Whether any window is open here to run an action in.
pub(crate) fn has_open_window() -> bool {
    poison::lock(&SESSION, "session").windows.values().any(Window::is_open)
}

impl Window {
    /// Whether the shell is drawing this window, including one it has been asked to close.
    pub(super) fn is_open(&self) -> bool {
        matches!(self.lifecycle, Lifecycle::Open | Lifecycle::Closing)
    }

    pub(super) fn is_closed(&self) -> bool {
        self.lifecycle == Lifecycle::Closed
    }
}

impl Window {
    /// Counts each machine taken out of the config, and not followed again since, as having
    /// said it holds nothing, unless the merge already has its word.
    pub(super) fn count_departed(
        &self,
        settled: &mut BTreeMap<DaemonId, bool>,
        followed: &BTreeMap<DaemonId, Backend>,
    ) {
        for machine in self.departed.keys().filter(|machine| !followed.contains_key(*machine)) {
            settled.entry(machine.clone()).or_insert(true);
        }
    }
}

impl Default for Window {
    /// The window of a session nobody has started, named as the holders record names a window
    /// that remembers nothing, so the two agree before startup says otherwise.
    fn default() -> Window {
        Window {
            name: crate::holding::first_unnamed(),
            composition: Composition::default(),
            tabs_asked_of: BTreeSet::new(),
            closed_here: BTreeSet::new(),
            closed_tab_places: BTreeMap::new(),
            removed_tab_places: BTreeMap::new(),
            hiding: false,
            left: None,
            awaiting: BTreeSet::new(),
            departed: BTreeMap::new(),
            removed: BTreeSet::new(),
            departed_parts: BTreeSet::new(),
            presentation: Presentation::default(),
            placed: workspace_sync::Placed::default(),
            armed: None,
            focus_history: FocusHistory::new(),
            last_keyboard: None,
            leaving: None,
            floating: Vec::new(),
            float_keyboard: None,
            helpers_open: BTreeSet::new(),
            sent: Sent::default(),
            arrangement: None,
            lifecycle: Lifecycle::Unopened,
            show: None,
            first_tab_on: None,
            brings: None,
            opened_sidebar: false,
            shown_errors: BTreeSet::new(),
            bridge_baselines: BTreeMap::new(),
            conversations: BTreeMap::new(),
        }
    }
}

impl Window {
    pub(super) fn window_float(&self, pane: &PaneKey) -> Option<&WindowFloat> {
        self.floating.iter().find(|float| &float.pane == pane)
    }

    /// Where a tab stands in this window, or stood when it was dropped.
    pub(super) fn tab_place(&self, tab: &TabId) -> Option<ClosedTabPlace> {
        let tabs: Vec<TabId> = self.composition.tabs().map(|held| held.id.clone()).collect();
        let place = ClosedTabPlace::among(&tabs, tab);
        place.or_else(|| self.removed_tab_places.get(tab).cloned())
    }

    /// The pane this window's keyboard feeds, floating or in its tab.
    pub(super) fn keyboard(&self) -> Option<PaneKey> {
        if let Some(float) = self.float_with_keyboard() {
            return Some(float.clone());
        }
        let region = self.composition.focused_region()?;
        Some(PaneKey::new(&region.daemon, region.pane.as_ref()?))
    }

    /// The floating pane the keyboard is on, while it is one a person can see.
    pub(super) fn float_with_keyboard(&self) -> Option<&PaneKey> {
        let pane = self.float_keyboard.as_ref()?;
        self.window_float(pane).is_some_and(|float| !float.minimized).then_some(pane)
    }

    /// What a window is once somebody has closed it: its name and its arrangement, attached to
    /// the machines it was, and nothing else.
    ///
    /// Everything it was showing is dropped rather than kept for a reopen, because a reopen
    /// restores from the arrangement and the record - the same path a closed window in another
    /// process comes back by. The machines stay, because restoring a tab onto one needs it.
    pub(super) fn closed(&self) -> Window {
        let mut closed = Window {
            name: self.name.clone(),
            arrangement: self.arrangement.clone(),
            lifecycle: Lifecycle::Closed,
            ..Window::default()
        };
        for daemon in self.composition.daemons().cloned() {
            closed.composition.attach_daemon(daemon);
        }
        closed
    }
}

/// Which of this process's windows, for as long as it runs.
///
/// A number rather than the window's name, because a request is resolved to one on the path every
/// keystroke takes, and a name would be a string compared and cloned there.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WindowId(u32);

/// This process's windows.
///
/// Never empty, and a window is never taken out: one that closes keeps its tabs (MIP-2, Fencil:
/// tab-belongs-to-one-window), so it
/// stays here to be reopened. That is what lets a [`WindowId`] index this without a lookup that
/// can fail between one lock and the next.
#[derive(Debug)]
pub(super) struct Windows(BTreeMap<WindowId, Window>);

impl Default for Windows {
    /// The one window a process starts with, before anybody has opened another.
    fn default() -> Windows {
        Windows(BTreeMap::from([(WindowId::default(), Window::default())]))
    }
}

impl Windows {
    /// Takes another window on, and answers its id.
    pub(super) fn add(&mut self, window: Window) -> WindowId {
        let id = WindowId(self.0.keys().next_back().map_or(0, |last| last.0 + 1));
        self.0.insert(id, window);
        id
    }

    pub(super) fn ids(&self) -> Vec<WindowId> {
        self.0.keys().copied().collect()
    }

    /// The windows that are open, which are the ones a shell is drawing.
    pub(super) fn opened(&self) -> Vec<WindowId> {
        self.iter().filter(|(_, window)| window.is_open()).map(|(id, _)| id).collect()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (WindowId, &Window)> {
        self.0.iter().map(|(id, window)| (*id, window))
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &Window> {
        self.0.values()
    }

    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut Window> {
        self.0.values_mut()
    }

    /// The window a name means, if it is one of these.
    pub(super) fn named(&self, name: &str) -> Option<WindowId> {
        self.iter().find(|(_, window)| window.name.as_str() == name).map(|(id, _)| id)
    }
}

impl std::ops::Index<WindowId> for Windows {
    type Output = Window;

    fn index(&self, id: WindowId) -> &Window {
        self.0.get(&id).unwrap_or_else(|| unknown_window(id))
    }
}

impl std::ops::IndexMut<WindowId> for Windows {
    fn index_mut(&mut self, id: WindowId) -> &mut Window {
        self.0.get_mut(&id).unwrap_or_else(|| unknown_window(id))
    }
}

/// An id no window here was given, which nothing outside this file can make.
fn unknown_window(id: WindowId) -> ! {
    panic!(
        "no window has the id {}: ids are handed out here and windows are never taken out, \
         so this is a bug in the core",
        id.0
    )
}

#[derive(Debug, Default)]
pub(super) struct Sent {
    view: Option<ViewChanged>,
    roster: Option<RosterChanged>,
    pub(super) asking: Option<Vec<crate::proto::AskingEntry>>,
}

impl Sent {
    /// Remembers `view`, and says whether the shell has yet to see it.
    pub(super) fn view(&mut self, view: &ViewChanged) -> bool {
        if self.view.as_ref() == Some(view) {
            return false;
        }
        self.view = Some(view.clone());
        true
    }

    pub(super) fn roster(&mut self, roster: &RosterChanged) -> bool {
        if self.roster.as_ref() == Some(roster) {
            return false;
        }
        self.roster = Some(roster.clone());
        true
    }
}
