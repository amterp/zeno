//! The records themselves: daemons, the window's tabs, and which pane the keyboard feeds.

use std::collections::{BTreeMap, BTreeSet};

use super::saved::{SavedRegion, SavedTab, side_of};
use super::workspace::WorkspaceWindow;
use crate::mirror::Mirror;
use crate::mirror::backend::{PaneId, TabId};

/// Zeno's name for one attached daemon.
///
/// The window's name for a daemon, which the daemon itself never hears: a daemon has no name
/// of its own, and two on one machine differ only by socket path. What a config file will
/// carry and what a log line has to be readable with, so `local` and `devenv` rather than
/// `~/.zeno/daemon/release.sock`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DaemonId(String);

impl DaemonId {
    pub fn new(id: impl Into<String>) -> DaemonId {
        DaemonId(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for DaemonId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for DaemonId {
    fn from(id: &str) -> DaemonId {
        DaemonId(id.to_string())
    }
}

/// How a daemon is reached.
///
/// The wish rather than the resolution. What is written here is what someone asked for -
/// this host, or whatever daemon is on this machine - and never what was found, because a
/// discovered socket path is an observation and observations are meaningless after the
/// thing they observed restarted (`architecture.md`, durability: persist intent, never
/// observation). Where a path was actually found is the runtime's business and lives beside
/// the connection it opened.
///
/// That is why both variants take an optional path. Absent means "this install's own daemon,
/// on its own socket", which is what someone running one daemon means and the only thing they
/// should have to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// A daemon on this machine, reached by its socket.
    Local { socket_path: Option<String> },
    /// A daemon on another machine, reached by ssh.
    ///
    /// `options` are handed to `ssh` verbatim. Connection details belong in the user's own
    /// `~/.ssh/config`, where ProxyJump, IdentityFile and the rest already live and where
    /// every other tool looks - restating any of that here would be a worse copy that is
    /// always missing something. This is the escape hatch for what a host alias cannot
    /// cover, and for a test fixture whose key is in the repo.
    Ssh { host: String, options: Vec<String>, socket_path: Option<String> },
}

/// One daemon Zeno is attached to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub id: DaemonId,
    pub endpoint: Endpoint,
}

/// Names one region for as long as the composition holds it.
///
/// A number rather than the tab it shows, because what a region shows is the part that
/// changes. A region that swaps tabs is still the same region, and a shell told so keeps
/// its window furniture instead of tearing it down and building it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegionId(u64);

impl RegionId {
    /// Names a region by number, for whoever is reading a composition back.
    ///
    /// Public because this record exists to be written down and read again, and a value
    /// only its own module can rebuild is one no file can hold. Naming a region that does
    /// not exist is allowed and does nothing - every operation that takes one already has
    /// to survive a region closing underneath it.
    pub fn new(number: u64) -> RegionId {
        RegionId(number)
    }

    pub fn number(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for RegionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// One pane, named the way anything spanning daemons has to name one.
///
/// Both halves because, when daemons named panes themselves, two of them both handed out
/// `w1:p1`. A pane's name is Zeno's now and unique across machines, but every message across
/// the seam that names a pane still carries both halves; this is the same pair when it needs to
/// be one value - a set, a map key, a log field.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneKey {
    pub daemon: DaemonId,
    pub pane: PaneId,
}

impl PaneKey {
    pub fn new(daemon: &DaemonId, pane: &PaneId) -> PaneKey {
        PaneKey { daemon: daemon.clone(), pane: pane.clone() }
    }
}

impl std::fmt::Display for PaneKey {
    /// `local/p1w3r07bsd`, so a log line or a corpus case can name a pane unambiguously in one
    /// token. Split at the first slash to read one back: a daemon id holds none.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.daemon, self.pane)
    }
}

/// One tab, named the way anything spanning daemons has to name one.
///
/// The same pair as [`PaneKey`], and one a tab needs for more than history: a tab grouped
/// across two machines is one name held by both daemons (MIP-3, section 2), so a tab named
/// alone cannot say which machine's part is meant. What a keystroke asking for the third tab in
/// the window resolves to, and what a sidebar row carries.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabKey {
    pub daemon: DaemonId,
    pub tab: TabId,
}

impl TabKey {
    pub fn new(daemon: &DaemonId, tab: &TabId) -> TabKey {
        TabKey { daemon: daemon.clone(), tab: tab.clone() }
    }
}

impl std::fmt::Display for TabKey {
    /// `local/t1w3r07bsd`, on the same terms as [`PaneKey`].
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.daemon, self.tab)
    }
}

/// The part of a Zeno tab that one machine holds, as it sits on screen.
///
/// A region divides a tab and not the window (MIP-2, Fencil: zeno-units-window-tab-pane). A tab
/// holding panes on one machine has one
/// region, which is every tab until somebody groups two; a tab holding a laptop pane beside a
/// devenv pane has one for each, side by side in this order. What a region shows is that
/// machine's part of the tab, which is one pane tree on that machine's daemon.
///
/// It does not name the tab: the tab owns the list it is in, and a region carrying the answer as
/// well would be one fact written twice.
///
/// `Eq` is absent because of the weight, on the same terms as [`crate::mirror::backend::LayoutNode`]:
/// a share is a float, and a float has no total equality.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    pub id: RegionId,
    pub daemon: DaemonId,

    /// How much of the window's width this region gets, relative to the others.
    ///
    /// A weight rather than a ratio, and a number per region rather than one per boundary,
    /// because regions are a list and not a tree. Owning a tree over them is what would make
    /// Zeno a multiplexer, which is a non-goal - so laying them out has to be something a
    /// list can answer, and dividing the width by the sum of the weights is that.
    ///
    /// Every region starts at one, so equal shares fall out of the arrangement rather than
    /// being a case anybody wrote. A tab on one machine has a single region and its weight
    /// never matters.
    pub weight: f32,
    /// The pane in this region Zeno's keyboard feeds while the region is focused.
    ///
    /// View-local. The daemon keeps no focus of its own, so which pane the keyboard feeds is
    /// this window's alone, and another window showing the same machine cannot move it.
    pub pane: Option<PaneId>,
}

/// One Zeno tab this window holds, and how it is divided when it is on screen.
///
/// A named set of panes a window shows together (MIP-2, Fencil: zeno-units-window-tab-pane).
/// Zeno mints the name the way it mints
/// a pane's, and each machine holding panes in the tab keeps its part under that same name
/// (MIP-3, section 2) - so a tab holding panes on two machines is one name over two daemons'
/// parts, and a tab holding panes on one is the same thing with one member, which is every tab
/// until somebody groups two.
///
/// The regions are held per tab rather than per window because they are the tab's arrangement:
/// how wide each machine's half is, and which pane the keyboard was on. Switching away and back
/// lands where it was left because of it.
#[derive(Debug, Clone, PartialEq)]
pub struct ZenoTab {
    pub id: TabId,
    pub zoom_focus: crate::zoom::ZoomFocus,
    /// In the order they are laid out, one per machine holding panes in this tab.
    regions: Vec<Region>,
    /// Which of them the keyboard is in while this tab is on screen.
    focused: Option<RegionId>,
}

impl ZenoTab {
    pub fn regions(&self) -> impl Iterator<Item = &Region> {
        self.regions.iter()
    }

    /// The machines holding panes in this tab, in the order their regions sit on screen.
    pub fn daemons(&self) -> impl Iterator<Item = &DaemonId> {
        self.regions.iter().map(|region| &region.daemon)
    }

    pub fn focused_region(&self) -> Option<&Region> {
        let focused = self.focused?;
        self.regions.iter().find(|region| region.id == focused)
    }

    /// Keeps the keyboard pointed at a region of this tab that exists.
    ///
    /// Moves to the first surviving region rather than clearing, because a tab with regions in
    /// it and no focus is a tab that ignores the keyboard, and nothing would tell the user why.
    fn settle_focus(&mut self) {
        if self.focused.is_some_and(|id| self.regions.iter().any(|region| region.id == id)) {
            return;
        }
        self.focused = self.regions.first().map(|region| region.id);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TabPlacement {
    Before(TabId),
    After(TabId),
}

/// The tabs a machine stopped describing its part of while it may yet bring that back
/// ([`Mirror::is_complete`]), and where each goes if it has left the window by then. Another
/// machine's part can keep such a tab in the window meanwhile.
#[derive(Debug, Clone, Default, PartialEq)]
struct MissingTabs {
    /// The machines that may bring back a part of each tab. None is empty.
    machines: BTreeMap<TabId, BTreeSet<DaemonId>>,
    /// The window's tabs in order, the missing ones among them.
    order: Vec<TabId>,
}

impl MissingTabs {
    /// Takes `listed` as the order of the tabs in the window, keeping each missing tab beside the
    /// one it was beside.
    fn follow(&mut self, listed: Vec<TabId>) {
        if self.machines.is_empty() {
            self.order.clear();
            return;
        }
        let mut order = listed;
        for tab in self.order.iter().filter(|tab| self.machines.contains_key(tab)) {
            if !order.contains(tab) {
                order.insert(self.place(tab, &order), tab.clone());
            }
        }
        self.order = order;
    }

    /// Where `tab` goes among `listed`: after the nearest tab before it that is there, or else
    /// before the nearest one after it, or else at the end.
    fn place(&self, tab: &TabId, listed: &[TabId]) -> usize {
        let place = |tab: &TabId| listed.iter().position(|held| held == tab);
        let Some(at) = self.order.iter().position(|held| held == tab) else {
            return listed.len();
        };
        let before = self.order[..at].iter().rev().find_map(place).map(|before| before + 1);
        before.or_else(|| self.order[at..].iter().find_map(place)).unwrap_or(listed.len())
    }

    fn forget_machine(&mut self, machine: &DaemonId) {
        self.machines.retain(|_, missing_from| {
            missing_from.remove(machine);
            !missing_from.is_empty()
        });
    }

    fn brought_back(&mut self, tab: &TabId, machine: &DaemonId) {
        if let Some(missing_from) = self.machines.get_mut(tab) {
            missing_from.remove(machine);
            if missing_from.is_empty() {
                self.machines.remove(tab);
            }
        }
    }
}

/// Which daemons are attached, which tabs this window holds, and which of them is on screen.
///
/// **A window holds an ordered list of Zeno tabs and shows one of them** (MIP-2, Fencil:
/// zeno-units-window-tab-pane). Only its own:
/// which window holds a tab is decided elsewhere, and this lists the ones it was told are its.
/// Tabs arrive in the order the daemons describe them and a new one goes on the end, which is
/// where every other tab strip puts one, unless it was held with a place beside another tab
/// ([`Composition::hold_after`]). `cmd+1` to `cmd+9` and `next_tab` walk that list, and a tab on the
/// list that no daemon still holds is not on it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Composition {
    pub zoom_selection: crate::zoom::ZoomSelection,
    daemons: BTreeMap<DaemonId, Daemon>,
    /// In the order they are walked. Not a map: the order is part of the answer, and it is
    /// one of the two things about the arrangement Zeno owns.
    tabs: Vec<ZenoTab>,
    /// The tab on screen, once something has said which.
    ///
    /// `None` means nobody has chosen, not that nothing is on screen: a window that has been
    /// told nothing shows the first tab it holds. See [`Composition::showing`].
    showing: Option<TabId>,
    /// The tab that was on screen when its last machine stopped describing it, while that machine
    /// may yet bring it back ([`Mirror::is_complete`]). It is shown again if it does, unless
    /// something else has been put on screen since.
    awaited: Option<(DaemonId, TabId)>,
    missing: MissingTabs,
    /// The tabs this window holds, whether or not a daemon has described them yet.
    ///
    /// **A window lists only its own tabs** (kan a_2Mhi0EZlv). Every window follows the same
    /// daemons and hears about every tab, so a daemon describing one says nothing about whose it
    /// is - which window holds it is Zeno's own record (`holding`), and this is that record's
    /// answer for this window. Before it existed every window took in every tab, and a window
    /// holding nothing drew the next tab anybody made.
    ///
    /// A tab can be held before any daemon has described it, which is the ordinary order for a
    /// tab this window asked for: the answer naming it arrives before the event describing it,
    /// and the region opens at the reconcile that finally sees it.
    held: BTreeSet<TabId>,
    /// Where a held tab's region is to open, by the tab it goes before or after, until it opens.
    placed: BTreeMap<TabId, TabPlacement>,
    /// Machines' parts of held tabs that are not to be taken into them: parts taken out of their
    /// tab while their machine was unreachable, on their way into a tab of their own
    /// (`crate::spanning::departed`). Each is forgotten once its machine no longer holds it.
    kept_apart: BTreeSet<(DaemonId, TabId)>,
    /// Never reused, so that a region id names one region for the life of a composition.
    /// Reusing them would let a stale intent - a keystroke sent as a region closed - land
    /// in whatever took its place.
    next_region: u64,
}

impl Composition {
    pub fn new() -> Composition {
        Composition::default()
    }

    /// Attaches a daemon, or restates how an already-named one is reached.
    ///
    /// Idempotent by name, because attaching is what happens on every reconnect and on
    /// every window that opens onto a daemon somebody is already watching.
    pub fn attach_daemon(&mut self, daemon: Daemon) {
        self.daemons.insert(daemon.id.clone(), daemon);
    }

    /// Detaches a daemon, and takes its half out of every tab.
    ///
    /// Its regions go because they have nothing left to show and no way back: their panes
    /// live in a process this window can no longer reach. Leaving them would render a
    /// session that is not there, which is the failure a stale mirror is labeled to avoid. A
    /// tab that machine was the whole of goes with them; one that spans two machines stays,
    /// showing the half still reachable, which is what a tab whose devenv has dropped out has
    /// to do rather than refusing to open (`architecture.md`, degradation).
    pub fn detach_daemon(&mut self, id: &DaemonId) {
        if self.daemons.remove(id).is_none() {
            return;
        }
        let was_at = self.showing_at();
        for tab in &mut self.tabs {
            tab.regions.retain(|region| &region.daemon != id);
            tab.settle_focus();
        }
        self.drop_empty_tabs();
        self.settle_showing(was_at);
        if self.awaited.as_ref().is_some_and(|(machine, _)| machine == id) {
            self.awaited = None;
        }
        self.missing.forget_machine(id);
    }

    /// Keeps `daemon`'s part of `tab` out of the tab from now on, for as long as the daemon holds
    /// it. Says whether it was not kept out already.
    pub fn keep_apart(&mut self, daemon: &DaemonId, tab: &TabId) -> bool {
        self.kept_apart.insert((daemon.clone(), tab.clone()))
    }

    /// Lets `daemon`'s part of `tab` into the tab again.
    pub fn let_in(&mut self, daemon: &DaemonId, tab: &TabId) {
        self.kept_apart.remove(&(daemon.clone(), tab.clone()));
    }

    pub fn kept_apart(&self, daemon: &DaemonId, tab: &TabId) -> bool {
        self.kept_apart.contains(&(daemon.clone(), tab.clone()))
    }

    pub fn daemon(&self, id: &DaemonId) -> Option<&Daemon> {
        self.daemons.get(id)
    }

    pub fn daemons(&self) -> impl Iterator<Item = &Daemon> {
        self.daemons.values()
    }

    /// Says that this daemon holds panes in this tab, and names the region showing its half.
    ///
    /// The one way a tab enters a window and the one way it grows a second machine. Opening a
    /// region onto a tab is an explicit act, so the window holds the tab from then on - which is
    /// why only a caller that already knows the tab is this window's should open one. A tab
    /// nothing had heard of goes on the end of the list, or after the tab it was held after; a
    /// tab already there gains a region on
    /// the end for this machine, which is grouping. Both are idempotent: a daemon that
    /// already has a region in this tab gets the one it has.
    ///
    /// `None` when that daemon is not attached. A region naming a daemon nobody is connected
    /// to would render nothing forever, and would do it silently - so the refusal is returned
    /// rather than the region being built and left empty.
    ///
    /// Nothing is brought on screen. Opening a region is not by itself a claim on the window,
    /// and a window that switched tabs every time a daemon published something is a window
    /// that types into the wrong pane.
    pub fn open_region(&mut self, daemon: &DaemonId, tab: TabId) -> Option<RegionId> {
        if !self.daemons.contains_key(daemon)
            || self.kept_apart.contains(&(daemon.clone(), tab.clone()))
        {
            return None;
        }
        if let Some(held) = self.region_of(daemon, &tab) {
            return Some(held);
        }
        self.held.insert(tab.clone());
        let id = RegionId(self.next_region);
        self.next_region += 1;
        let region = Region {
            id,
            daemon: daemon.clone(),
            // Filled by the first reconcile that can see the tab's panes. The caller
            // usually knows which pane it wants and says so; this stays the answer for a
            // region opened onto a tab rather than onto a pane.
            pane: None,
            weight: 1.0,
        };
        let at = self.opening_at(&tab, daemon);
        self.missing.brought_back(&tab, daemon);
        if let Some(held) = self.tabs.iter_mut().find(|held| held.id == tab) {
            held.regions.push(region);
            held.settle_focus();
        } else {
            self.placed.remove(&tab);
            self.tabs.insert(
                at,
                ZenoTab {
                    id: tab,
                    regions: vec![region],
                    focused: Some(id),
                    zoom_focus: crate::zoom::ZoomFocus::default(),
                },
            );
        }
        Some(id)
    }

    /// Where a tab opening now for `daemon` goes in the list: before or after the tab it was held
    /// beside, where it was before that machine went away, or on the end.
    ///
    /// A tab held beside one that is itself still waiting to open goes where that one will, so
    /// several tabs held in sequence keep that order whichever of them opens first.
    fn opening_at(&self, tab: &TabId, daemon: &DaemonId) -> usize {
        let mut next = self.placed.get(tab);
        // Bounded by the hints there are, so that cyclic hints terminate.
        for _ in 0..=self.placed.len() {
            let Some(placement) = next else { break };
            let (anchor, offset) = match placement {
                TabPlacement::Before(anchor) => (anchor, 0),
                TabPlacement::After(anchor) => (anchor, 1),
            };
            if let Some(at) = self.tabs.iter().position(|held| &held.id == anchor) {
                return at + offset;
            }
            next = self.placed.get(anchor);
        }
        let is_back = self.missing.machines.get(tab).is_some_and(|from| from.contains(daemon));
        if is_back && !self.placed.contains_key(tab) {
            return self.missing.place(tab, &self.listed());
        }
        self.tabs.len()
    }

    fn listed(&self) -> Vec<TabId> {
        self.tabs.iter().map(|tab| tab.id.clone()).collect()
    }

    fn drop_empty_tabs(&mut self) {
        self.missing.follow(self.listed());
        self.tabs.retain(|tab| !tab.regions.is_empty());
    }

    /// Closes one machine's half of a tab, and the tab when that was the whole of it.
    pub fn close_region(&mut self, id: RegionId) {
        let was_at = self.showing_at();
        for tab in &mut self.tabs {
            tab.regions.retain(|region| region.id != id);
            tab.settle_focus();
        }
        self.drop_empty_tabs();
        self.settle_showing(was_at);
    }

    pub fn region(&self, id: RegionId) -> Option<&Region> {
        self.tabs.iter().flat_map(ZenoTab::regions).find(|region| region.id == id)
    }

    /// The regions of the tab on screen, in the order they are laid out.
    ///
    /// What a window is drawing. A tab that is not on screen still has regions - they are its
    /// arrangement, remembered for when it comes back - and they are reached through
    /// [`Composition::tabs`].
    pub fn regions(&self) -> impl Iterator<Item = &Region> {
        self.showing_tab().into_iter().flat_map(ZenoTab::regions)
    }

    /// Every tab this window holds, in the order they are walked.
    pub fn tabs(&self) -> impl Iterator<Item = &ZenoTab> {
        self.tabs.iter()
    }

    pub fn tab(&self, id: &TabId) -> Option<&ZenoTab> {
        self.tabs.iter().find(|tab| &tab.id == id)
    }

    pub fn tab_mut(&mut self, id: &TabId) -> Option<&mut ZenoTab> {
        self.tabs.iter_mut().find(|tab| tab.id == *id)
    }

    /// Which tab this window is showing, or nothing when it holds none it may show.
    pub fn showing(&self) -> Option<&TabId> {
        self.showing_tab().map(|tab| &tab.id)
    }

    /// The tab on screen: the one chosen, or the first this window holds.
    ///
    /// A fallback rather than a choice made at the moment a tab appears, because a window that
    /// has chosen nothing and then gains a tab should show it, and one that has chosen should
    /// not switch.
    fn showing_tab(&self) -> Option<&ZenoTab> {
        if let Some(showing) = self.showing.as_ref()
            && let Some(tab) = self.tabs.iter().find(|tab| &tab.id == showing)
        {
            return Some(tab);
        }
        self.tabs.first()
    }

    /// Says this window holds a tab, so the next reconcile that sees it opens a region onto it.
    ///
    /// Nothing is brought on screen, for the reason [`Composition::open_region`] gives.
    pub fn hold(&mut self, tab: TabId) {
        self.held.insert(tab);
    }

    /// Says this window holds a tab whose region is to open just before `before`, rather than on
    /// the end where a tab opening goes.
    pub fn hold_before(&mut self, tab: TabId, before: TabId) {
        self.placed.insert(tab.clone(), TabPlacement::Before(before));
        self.held.insert(tab);
    }

    /// Says this window holds a tab whose region is to open just after `after`, rather than on
    /// the end where a tab opening goes.
    ///
    /// For a tab that belongs beside another, as a parent's helpers belong beside the tab holding
    /// it (MIP-7, Fencil: helpers-shared-hidden-tab). The place is used once, when the tab's first
    /// region opens, and then
    /// forgotten: a tab that closes and opens again later goes on the end like any other. When
    /// `after` is not in the list by then, the tab goes on the end too. Nothing is brought on
    /// screen, for the reason [`Composition::open_region`] gives.
    pub fn hold_after(&mut self, tab: TabId, after: TabId) {
        self.placed.insert(tab.clone(), TabPlacement::After(after));
        self.held.insert(tab);
    }

    /// Moves an already-open tab before `before`, after `after`, or to the end when neither is
    /// given, keeping whichever tab is on screen. Returns whether the order changed.
    pub fn reorder_tab(
        &mut self,
        tab: &TabId,
        before: Option<&TabId>,
        after: Option<&TabId>,
    ) -> bool {
        if before.is_some() && after.is_some() {
            return false;
        }
        if before == Some(tab) || after == Some(tab) {
            return false;
        }
        let Some(from) = self.tabs.iter().position(|held| &held.id == tab) else {
            return false;
        };
        if let Some(anchor) = before.or(after)
            && !self.tabs.iter().any(|held| &held.id == anchor)
        {
            return false;
        }
        let moved = self.tabs.remove(from);
        let to = if let Some(anchor) = before {
            self.tabs.iter().position(|held| &held.id == anchor).unwrap_or(self.tabs.len())
        } else if let Some(anchor) = after {
            self.tabs
                .iter()
                .position(|held| &held.id == anchor)
                .map_or(self.tabs.len(), |at| at + 1)
        } else {
            self.tabs.len()
        };
        self.tabs.insert(to, moved);
        self.missing.follow(self.listed());
        from != to
    }

    /// Says this window no longer holds a tab, and takes it out of the list.
    ///
    /// What happens when a tab moves to another window. Its panes keep running: they belong to a
    /// daemon, and the window taking the tab attaches to them. If it was on screen, the window
    /// lands on whatever took its place, as it does when a tab closes.
    pub fn let_go(&mut self, tab: &TabId) {
        self.held.remove(tab);
        self.placed.remove(tab);
        if self.awaited.as_ref().is_some_and(|(_, awaited)| awaited == tab) {
            self.awaited = None;
        }
        self.missing.machines.remove(tab);
        let was_at = self.showing_at();
        self.tabs.retain(|held| &held.id != tab);
        self.settle_showing(was_at);
    }

    /// Whether this window holds a tab, described yet or not.
    pub fn holds(&self, tab: &TabId) -> bool {
        self.held.contains(tab)
    }

    /// Every tab this window holds, described yet or not.
    pub fn held(&self) -> impl Iterator<Item = &TabId> {
        self.held.iter()
    }

    /// The machine's half of a tab, if this window is holding one.
    ///
    /// An answer rather than a policy: a caller deciding what to do about a tab this daemon has
    /// no half of is the one that knows whether to open one.
    pub fn region_of(&self, daemon: &DaemonId, tab: &TabId) -> Option<RegionId> {
        self.tab(tab)?
            .regions
            .iter()
            .find(|region| &region.daemon == daemon)
            .map(|region| region.id)
    }

    /// Puts a tab on screen, and says whether there was one to put there.
    ///
    /// What ⌘2, `next_tab` and a click on a caption all come down to. The tab keeps whichever
    /// region had the keyboard when it was last on screen, so switching away and back lands
    /// where it was left.
    pub fn show(&mut self, tab: &TabId) -> bool {
        let held = self.tabs.iter().any(|held| &held.id == tab);
        if held {
            self.put_on_screen(tab.clone());
        }
        held
    }

    /// Brings a tab onto the screen, opening this machine's half of it if there is not one.
    ///
    /// The half of attention routing that is not a colour on a pane. A `done` or `blocked`
    /// agent is most often on a pane no window is showing, so being told about it is only
    /// useful if going to it works - and going to it means bringing its tab on screen
    /// (`architecture.md`, attention routing: surfacing the hidden is part of the feature, and
    /// the core owns it).
    ///
    /// `None` only when the daemon is not attached, which is the one case where there is
    /// nothing honest to show.
    pub fn surface(&mut self, daemon: &DaemonId, tab: &TabId) -> Option<RegionId> {
        let region = self.open_region(daemon, tab.clone())?;
        self.show(tab);
        Some(region)
    }

    /// Points the window's keyboard at a pane, and brings the tab holding it on screen.
    ///
    /// A no-op for a region that is gone, rather than an error. A focus intent racing a
    /// region that just closed is ordinary - the intent was in flight while the daemon said
    /// the tab was over - and there is nothing for a caller to do about it.
    ///
    /// The tab comes on screen because that is what pointing the keyboard at a pane means once
    /// a window shows one tab at a time: leaving it behind would put the keyboard in a pane
    /// nobody can see. It is a no-op for the tab already showing, which is almost every call.
    ///
    /// The pane is taken on trust: whether it is really in that region's tab is daemon
    /// truth, and [`Composition::reconcile`] is where daemon truth is applied. Checking here
    /// would need the mirror on a path that is called from a keystroke.
    pub fn focus_pane(&mut self, region: RegionId, pane: PaneId) {
        self.focus_in_tab(region, pane);
        let Some(tab) = self.tab_holding_mut(region) else { return };
        let id = tab.id.clone();
        self.put_on_screen(id);
    }

    fn put_on_screen(&mut self, tab: TabId) {
        self.showing = Some(tab);
        self.awaited = None;
    }

    /// Points a tab's keyboard at a pane, leaving whichever tab is on screen there.
    pub fn focus_in_tab(&mut self, region: RegionId, pane: PaneId) {
        self.set_pane(region, pane);
        if let Some(tab) = self.tab_holding_mut(region) {
            tab.focused = Some(region);
        }
    }

    /// Says which pane a region last fed, without pointing the keyboard there or bringing its
    /// tab on screen: for a region put back while somebody may be typing elsewhere.
    pub fn set_pane(&mut self, region: RegionId, pane: PaneId) {
        let Some(tab) = self.tab_holding_mut(region) else { return };
        if let Some(found) = tab.regions.iter_mut().find(|held| held.id == region) {
            found.pane = Some(pane);
        }
    }

    /// Points the window's keyboard at a region, keeping whichever pane it last fed.
    pub fn focus_region(&mut self, region: RegionId) {
        let Some(tab) = self.tab_holding_mut(region) else { return };
        tab.focused = Some(region);
        let id = tab.id.clone();
        self.put_on_screen(id);
    }

    /// Points a tab's keyboard at one of its regions, leaving whichever tab is on screen there.
    pub fn focus_region_in_tab(&mut self, region: RegionId) {
        if let Some(tab) = self.tab_holding_mut(region) {
            tab.focused = Some(region);
        }
    }

    fn tab_holding_mut(&mut self, region: RegionId) -> Option<&mut ZenoTab> {
        self.tabs.iter_mut().find(|tab| tab.regions.iter().any(|held| held.id == region))
    }

    /// Puts the tabs, and each tab's regions, in the order `order` has them.
    ///
    /// For a daemon that answered after the window opened, whose regions open at the end of
    /// wherever they go (`Saved::keeping` says where they belong). A tab or region `order` does
    /// not name keeps its place relative to the others it does not name, after the ones it does.
    /// Nothing is brought on screen and the keyboard stays where it was.
    pub fn arrange_like(&mut self, order: &super::saved::Saved) {
        let place = |id: &TabId| order.tabs.iter().position(|tab| &tab.id == id);
        self.tabs.sort_by_key(|tab| place(&tab.id).unwrap_or(usize::MAX));
        for tab in &mut self.tabs {
            let Some(wanted) = order.tabs.iter().find(|wanted| wanted.id == tab.id) else {
                continue;
            };
            tab.regions.sort_by_key(|region| side_of(wanted, &region.daemon));
        }
        self.missing.follow(self.listed());
    }

    /// Takes the order and widths `saved` has for the tabs and regions this holds.
    ///
    /// How a window this process is not drawing is laid out from its record, as it would be if it
    /// reopened: each region gets the width of the saved region on its tab and machine, and
    /// [`Composition::arrange_like`] gives the order. A region `saved` does not name keeps the
    /// width it has.
    pub fn lay_out_like(&mut self, saved: &super::saved::Saved) {
        for tab in &mut self.tabs {
            let Some(wanted) = saved.tabs.iter().find(|wanted| wanted.id == tab.id) else {
                continue;
            };
            for region in &mut tab.regions {
                if let Some(weight) = wanted
                    .regions
                    .iter()
                    .find(|saved| saved.daemon == region.daemon)
                    .and_then(|saved| saved.weight)
                    .filter(|weight| weight.is_finite() && *weight > 0.0)
                {
                    region.weight = weight;
                }
            }
        }
        self.arrange_like(saved);
    }

    /// Moves a region to just before or just after another region of the same tab.
    ///
    /// Where a machine joining a tab goes when the split that brought it named a side: to the
    /// left of the region holding the split pane, or to its right, rather than at the tab's end
    /// where opening a region puts it. Widths, the keyboard and the tab on screen stay as they
    /// were. Two regions in different tabs, or one region named twice, change nothing.
    pub fn place_region(&mut self, region: RegionId, beside: RegionId, before: bool) {
        if region == beside {
            return;
        }
        let Some(tab) = self.tab_holding_mut(region) else { return };
        if !tab.regions.iter().any(|held| held.id == beside) {
            return;
        }
        let Some(from) = tab.regions.iter().position(|held| held.id == region) else { return };
        let moved = tab.regions.remove(from);
        let Some(at) = tab.regions.iter().position(|held| held.id == beside) else { return };
        tab.regions.insert(if before { at } else { at + 1 }, moved);
    }

    /// Moves the line between a region and the regions to its right.
    ///
    /// `ratio` is the named region's share of itself and every region after it, which is what the
    /// split on its right is in the tab's tree when its parts are drawn side by side
    /// (`crate::spanning`). Those regions together keep the width they had, each in proportion,
    /// so only that line moves and every line before it stays where it is.
    ///
    /// Named by the region on the left rather than by an index, unlike a pane divider. A
    /// pane divider genuinely has no name - it is a position in a tree that changes under
    /// it - but a region does, and a request that survives its neighbours closing mid-drag is
    /// better than one that silently moves a different line.
    ///
    /// Clamped, and this is the one place a share is. A pane's ratio is passed to the daemon
    /// untouched because the daemon sizes its own rectangles and will refuse what it cannot
    /// do; nothing sits behind this one. A region dragged to nothing would leave no divider
    /// to grab and no way back, so neither side goes below a tenth.
    ///
    /// A line that does not exist - right of the last region of a tab, or of one that closed
    /// while a drag was in flight - does nothing. There is nothing for a caller to do about that
    /// either.
    pub fn set_column(&mut self, left: RegionId, ratio: f32) {
        if !ratio.is_finite() {
            return;
        }
        let Some(tab) = self.tab_holding_mut(left) else { return };
        let Some(index) = tab.regions.iter().position(|region| region.id == left) else { return };
        let after: f32 = tab.regions[index + 1..].iter().map(|region| region.weight).sum();
        let total = tab.regions[index].weight + after;
        if index + 1 == tab.regions.len() || !total.is_finite() || after <= 0.0 {
            return;
        }
        let ratio = ratio.clamp(Composition::MINIMUM_SHARE, 1.0 - Composition::MINIMUM_SHARE);
        tab.regions[index].weight = total * ratio;
        let scale = total * (1.0 - ratio) / after;
        for region in &mut tab.regions[index + 1..] {
            region.weight *= scale;
        }
    }

    /// Puts one region's share back to what it was, without touching its neighbours.
    ///
    /// The restore path, and the reason it is not `set_column`: dragging a divider is about
    /// a line and has to leave the rest of the tab alone, where reopening a saved arrangement
    /// sets every weight in turn and would fight itself if each one redistributed.
    ///
    /// A weight that is not a positive finite number is ignored rather than taken. Zero is a
    /// region rendered at no width, which nobody can see or grab their way out of.
    pub fn set_weight(&mut self, region: RegionId, weight: f32) {
        if !weight.is_finite() || weight <= 0.0 {
            return;
        }
        let Some(tab) = self.tab_holding_mut(region) else { return };
        if let Some(held) = tab.regions.iter_mut().find(|held| held.id == region) {
            held.weight = weight;
        }
    }

    /// The least of a boundary's pair either side may be dragged down to.
    ///
    /// A tenth, which at any window worth using leaves a region wide enough to see and a
    /// divider wide enough to grab. Smaller would be a state a user can reach and not leave.
    pub const MINIMUM_SHARE: f32 = 0.1;

    pub fn focused_region(&self) -> Option<&Region> {
        self.showing_tab()?.focused_region()
    }

    /// The pane this window's keyboard feeds, if there is one.
    ///
    /// The single question the input path asks of composition, and the reason view-local
    /// focus lives here rather than in the shell: every surface that could answer it is
    /// disposable, and the answer has to survive one being torn down.
    pub fn focused_pane(&self) -> Option<&PaneId> {
        self.focused_region()?.pane.as_ref()
    }

    /// Brings composition in line with what one daemon now holds.
    ///
    /// Composition names daemon things - a tab, a pane - and daemon things go away without
    /// asking. A tab closed from another client has nothing left to show; a keyboard pointed
    /// at a pane whose program exited types into nothing. Neither is a state a view can render
    /// its way out of, so both are resolved here - once, in the core - rather than guarded at
    /// every reader.
    ///
    /// **A tab this window holds, and has no region onto for this daemon, is added.** That is
    /// how a tab this window asked for arrives, and how a tab comes to hold a laptop half beside
    /// a devenv half. A tab this window does not hold is left alone however loudly a daemon
    /// describes it (kan a_2Mhi0EZlv). Nothing is owed a column, so a machine whose last pane
    /// closes simply stops contributing tabs (kan a_2I6h18OU6).
    ///
    /// **A hidden tab has no region in any window**, held or not: a region onto a part its
    /// machine says is hidden goes as though the part had closed. Every part of a tab is made
    /// hidden or not alike, and its panes are listed apart ([`crate::roster::Roster::hidden`]).
    ///
    /// One daemon at a time, and only its own regions. Streams from different daemons have
    /// no mutual order, so a pass over every region would resolve one daemon's regions
    /// against another daemon's news (`architecture.md`, cross-daemon order is core order). A
    /// tab spanning two machines is reconciled a half at a time for the same reason: its
    /// devenv region goes when the devenv says the tab is over, and its laptop region stays.
    pub fn reconcile(&mut self, daemon: &DaemonId, mirror: &Mirror) {
        if !self.daemons.contains_key(daemon) {
            return;
        }
        let was_at = self.showing_at();
        self.kept_apart.retain(|(machine, tab)| machine != daemon || mirror.tab(tab).is_some());
        let held: Vec<TabId> = mirror
            .tabs()
            .filter(|tab| !tab.hidden && self.held.contains(&tab.id))
            .map(|tab| tab.id.clone())
            .collect();
        for tab in held {
            self.open_region(daemon, tab);
        }

        for tab in &mut self.tabs {
            let held = mirror.tab(&tab.id).is_some_and(|held| !held.hidden);
            let parts = tab.regions.len();
            tab.regions.retain(|region| &region.daemon != daemon || held);
            if tab.regions.len() < parts && !mirror.is_complete() {
                self.missing.machines.entry(tab.id.clone()).or_default().insert(daemon.clone());
            }
            for region in tab.regions.iter_mut().filter(|region| &region.daemon == daemon) {
                // The pane list decides whether the keyboard's pane is still there, and the
                // tree never does. They are published separately, so a tab mid-split briefly
                // has a tree naming fewer panes than it holds - and a rule that read the tree
                // as evidence would hand the keyboard to another pane and keep it there,
                // because the tree that arrives a moment later makes the wrong answer a valid
                // one. Measured, not guessed: splitting a two-pane tab publishes a one-pane
                // tree in between.
                let holds = region
                    .pane
                    .as_ref()
                    .and_then(|pane| mirror.pane(pane))
                    .is_some_and(|pane| pane.tab == tab.id);
                if holds {
                    continue;
                }
                // For a region with no pane the keyboard was on before to go back to, which the
                // window's focus history has answered by now where it can. The first pane rather
                // than the closed one's neighbor: naming the neighbor needs the order as it stood
                // before the change, and that is a cache of daemon truth, which this layer must
                // not keep.
                region.pane = panes_of(mirror, &tab.id).into_iter().next();
            }
            tab.settle_focus();
        }
        let was_showing = self.showing().cloned();
        if mirror.is_complete() {
            self.missing.forget_machine(daemon);
        }
        self.drop_empty_tabs();
        self.settle_showing(was_at);
        self.settle_awaited(daemon, mirror, was_showing);
    }

    /// Puts back in `record`, this window's account of itself, what the window does not list only
    /// because a machine is starting or stopping ([`Mirror::is_complete`]), as `last`, the account
    /// before it, had it. Without this, a daemon bringing its tabs back would be told to drop them.
    pub fn keep_missing(&self, record: &mut WorkspaceWindow, last: &WorkspaceWindow) {
        for said in &last.tabs {
            let Some(machines) = self.missing.machines.get(&said.id) else { continue };
            let missing: Vec<SavedRegion> =
                said.regions.iter().filter(|it| machines.contains(&it.daemon)).cloned().collect();
            if let Some(tab) = record.tabs.iter_mut().find(|tab| tab.id == said.id) {
                let keyboard = tab.regions.iter().any(|region| region.keyboard);
                for region in missing {
                    if tab.regions.iter().all(|held| held.daemon != region.daemon) {
                        let keyboard = region.keyboard && !keyboard;
                        tab.regions.push(SavedRegion { keyboard, ..region });
                    }
                }
                tab.regions.sort_by_key(|region| side_of(said, &region.daemon));
            } else if !missing.is_empty() {
                let listed: Vec<TabId> = record.tabs.iter().map(|tab| tab.id.clone()).collect();
                let at = self.missing.place(&said.id, &listed);
                record.tabs.insert(at, SavedTab { id: said.id.clone(), regions: missing });
            }
        }
        if let Some((_, awaited)) = &self.awaited
            && record.tabs.iter().any(|tab| &tab.id == awaited)
        {
            record.showing = Some(awaited.clone());
        }
    }

    /// Goes back to the tab that was on screen before its machine went away, once it returns.
    fn settle_awaited(&mut self, daemon: &DaemonId, mirror: &Mirror, was_showing: Option<TabId>) {
        let is_here = |tab: &TabId| self.tabs.iter().any(|held| &held.id == tab);
        if let Some(gone) = was_showing.filter(|tab| !is_here(tab))
            // While one daemon stops, the tabs a window falls back to go missing in turn, and the
            // first is the one somebody chose.
            && self.awaited.as_ref().is_none_or(|(machine, _)| machine != daemon)
            && !mirror.is_complete()
        {
            self.awaited = Some((daemon.clone(), gone));
        }
        let Some((machine, tab)) = &self.awaited else { return };
        if is_here(tab) {
            let tab = tab.clone();
            self.put_on_screen(tab);
        } else if machine == daemon && mirror.is_complete() {
            self.awaited = None;
        }
    }

    /// Keeps the window showing a tab it still holds.
    ///
    /// `was_at` is where the tab on screen sat before anything was taken out, so closing the
    /// tab you are on lands on whatever took its place - the next one along, or the last when
    /// it was the last. That is what every tab strip does, and it needs the place because by
    /// the time this runs the tab is not there to be found.
    ///
    /// Clearing the choice rather than picking is the other half: an unchosen window shows the
    /// first tab it may open onto, which is where a window with nothing left ends up.
    fn settle_showing(&mut self, was_at: Option<usize>) {
        if self.showing.as_ref().is_some_and(|id| self.tabs.iter().any(|tab| &tab.id == id)) {
            return;
        }
        self.showing = was_at
            .and_then(|at| self.tabs.get(at).or_else(|| self.tabs.last()))
            .map(|tab| tab.id.clone());
    }

    /// Where the tab on screen sits, read before anything is taken out of the list.
    fn showing_at(&self) -> Option<usize> {
        let showing = self.showing_tab()?.id.clone();
        self.tabs.iter().position(|tab| tab.id == showing)
    }
}

/// A tab's panes, in the order its tree lays them out.
///
/// Tree order, skipping any pane the mirror does not hold, and the mirror's own order when
/// that leaves nothing, so that "the first pane" always means something.
fn panes_of(mirror: &Mirror, tab: &TabId) -> Vec<PaneId> {
    let ordered: Vec<PaneId> = match mirror.tab(tab) {
        Some(layout) => layout
            .local_members()
            .into_iter()
            .filter(|id| mirror.pane(id).is_some())
            .cloned()
            .collect(),
        None => Vec::new(),
    };
    if ordered.is_empty() {
        return mirror.panes_in_tab(tab).map(|pane| pane.id.clone()).collect();
    }
    ordered
}

#[cfg(test)]
mod tests {
    use crate::color::TabColor;
    use crate::mirror::backend::{CopyLayout, Snapshot, Tab};

    use super::super::{FontSizes, Presentation, Saved, WindowName};
    use super::*;

    fn tab_ids(composition: &Composition) -> Vec<&str> {
        composition.tabs().map(|tab| tab.id.as_str()).collect()
    }

    fn with_tabs(names: &[&str]) -> Composition {
        let mut composition = Composition::new();
        let local = DaemonId::new("local");
        composition.attach_daemon(Daemon {
            id: local.clone(),
            endpoint: Endpoint::Local { socket_path: None },
        });
        for name in names {
            composition.open_region(&local, TabId::new(*name));
        }
        composition
    }

    fn snapshot(names: &[&str]) -> Snapshot {
        let tab = |name: &&str| Tab {
            id: TabId::new(*name),
            label: None,
            generation: 0,
            color: TabColor::default(),
            root: None,
            zoomed: Vec::new(),
            hidden: false,
            copy: CopyLayout::default(),
            copy_zoomed: Vec::new(),
            layout_generation: 0,
            local_float_revision: 0,
        };
        Snapshot { tabs: names.iter().map(tab).collect(), ..Snapshot::default() }
    }

    /// A daemon still bringing its tabs back, holding these so far.
    fn restoring(names: &[&str]) -> Mirror {
        let mut mirror = Mirror::default();
        mirror.bootstrap(Snapshot { restoring: true, ..snapshot(names) });
        mirror
    }

    #[test]
    fn a_window_goes_back_to_its_tab_as_the_daemon_brings_it_back() {
        let local = DaemonId::new("local");
        let mut composition = with_tabs(&["t1", "t2", "t3"]);
        for tab in ["t1", "t2", "t3"] {
            composition.hold(TabId::new(tab));
        }
        composition.show(&TabId::new("t2"));

        composition.reconcile(&local, &restoring(&["t1"]));
        assert_eq!(composition.showing().map(TabId::as_str), Some("t1"));
        composition.reconcile(&local, &restoring(&["t1", "t2"]));
        assert_eq!(composition.showing().map(TabId::as_str), Some("t2"));
    }

    #[test]
    fn a_tab_chosen_while_the_daemon_brings_the_rest_back_stays_on_screen() {
        let local = DaemonId::new("local");
        let mut composition = with_tabs(&["t1", "t2", "t3"]);
        for tab in ["t1", "t2", "t3"] {
            composition.hold(TabId::new(tab));
        }
        composition.show(&TabId::new("t2"));

        composition.reconcile(&local, &restoring(&["t1", "t3"]));
        composition.show(&TabId::new("t1"));
        composition.reconcile(&local, &restoring(&["t1", "t2", "t3"]));
        assert_eq!(composition.showing().map(TabId::as_str), Some("t1"));
    }

    #[test]
    fn a_tab_moved_away_while_the_daemon_brings_it_back_is_not_gone_back_to() {
        let local = DaemonId::new("local");
        let mut composition = with_tabs(&["t1", "t2"]);
        for tab in ["t1", "t2"] {
            composition.hold(TabId::new(tab));
        }
        composition.show(&TabId::new("t2"));

        composition.reconcile(&local, &restoring(&["t1"]));
        composition.let_go(&TabId::new("t2"));
        composition.hold(TabId::new("t2"));
        composition.reconcile(&local, &restoring(&["t1", "t2"]));
        assert_eq!(composition.showing().map(TabId::as_str), Some("t1"));
    }

    #[test]
    fn a_machine_that_never_came_back_does_not_keep_a_window_from_its_tab_on_another() {
        let (local, remote) = (DaemonId::new("local"), DaemonId::new("devenv"));
        let mut composition = with_tabs(&["t1", "t2"]);
        composition.attach_daemon(Daemon {
            id: remote.clone(),
            endpoint: Endpoint::Local { socket_path: None },
        });
        composition.open_region(&remote, TabId::new("t3"));
        for tab in ["t1", "t2", "t3"] {
            composition.hold(TabId::new(tab));
        }
        composition.show(&TabId::new("t3"));

        composition.reconcile(&remote, &restoring(&[]));
        assert_eq!(composition.showing().map(TabId::as_str), Some("t2"));
        composition.reconcile(&local, &restoring(&["t1"]));
        composition.reconcile(&local, &restoring(&["t1", "t2"]));
        assert_eq!(composition.showing().map(TabId::as_str), Some("t2"));
    }

    fn holding(names: &[&str]) -> Composition {
        let mut composition = with_tabs(names);
        for name in names {
            composition.hold(TabId::new(*name));
        }
        composition
    }

    /// A daemon holding these, with nothing more to bring back.
    fn complete(names: &[&str]) -> Mirror {
        let mut mirror = Mirror::default();
        mirror.bootstrap(snapshot(names));
        mirror
    }

    #[test]
    fn tabs_go_back_to_their_places_as_the_daemon_brings_them_back() {
        let local = DaemonId::new("local");
        let mut composition = holding(&["t3", "t1", "t4", "t2"]);
        // A daemon that stops takes its tabs away one at a time.
        for left in [&["t2", "t3", "t4"][..], &["t3", "t4"], &["t4"], &[]] {
            composition.reconcile(&local, &restoring(left));
        }
        for back in [&["t1"][..], &["t1", "t2"], &["t1", "t2", "t3"]] {
            composition.reconcile(&local, &restoring(back));
        }
        assert_eq!(tab_ids(&composition), ["t3", "t1", "t2"]);
        composition.reconcile(&local, &complete(&["t1", "t2", "t3", "t4"]));
        assert_eq!(tab_ids(&composition), ["t3", "t1", "t4", "t2"]);
    }

    #[test]
    fn two_machines_away_at_once_each_bring_their_tabs_back_to_their_places() {
        let (local, remote) = (DaemonId::new("local"), DaemonId::new("devenv"));
        let mut composition = holding(&["t1", "t3"]);
        composition.attach_daemon(Daemon {
            id: remote.clone(),
            endpoint: Endpoint::Local { socket_path: None },
        });
        for (tab, after) in [("t2", "t1"), ("t4", "t3")] {
            composition.hold_after(TabId::new(tab), TabId::new(after));
            composition.open_region(&remote, TabId::new(tab));
        }
        assert_eq!(tab_ids(&composition), ["t1", "t2", "t3", "t4"]);

        composition.reconcile(&local, &restoring(&[]));
        composition.reconcile(&remote, &restoring(&[]));
        composition.reconcile(&local, &complete(&["t1", "t3"]));
        composition.reconcile(&remote, &complete(&["t2", "t4"]));
        assert_eq!(tab_ids(&composition), ["t1", "t2", "t3", "t4"]);
    }

    /// The window's account of itself, as a daemon is told it.
    fn account(composition: &Composition) -> WorkspaceWindow {
        let saved = Saved::of(composition, Presentation::default(), &FontSizes::default());
        WorkspaceWindow::of(WindowName::new("window-1"), &saved, None, None, true)
    }

    #[test]
    fn a_window_still_accounts_for_the_tabs_its_daemon_has_yet_to_bring_back() {
        let local = DaemonId::new("local");
        let mut composition = holding(&["t3", "t1", "t2"]);
        composition.show(&TabId::new("t3"));
        let last = account(&composition);

        for back in [&[][..], &["t1"], &["t1", "t2"]] {
            composition.reconcile(&local, &restoring(back));
            let mut record = account(&composition);
            composition.keep_missing(&mut record, &last);
            assert_eq!(record, last, "with {back:?} back");
        }

        composition.reconcile(&local, &complete(&["t1", "t2"]));
        let mut record = account(&composition);
        let without = record.clone();
        composition.keep_missing(&mut record, &last);
        assert_eq!(record, without, "a tab the daemon finished without is gone");
    }

    #[test]
    fn a_window_still_accounts_for_the_half_of_a_tab_a_machine_has_yet_to_bring_back() {
        let (mut composition, _, remote) = sharing(&["t1", "t2"], "t2");
        let last = account(&composition);
        composition.reconcile(&remote, &restoring(&[]));
        let mut record = account(&composition);
        assert_ne!(record, last);
        composition.keep_missing(&mut record, &last);
        assert_eq!(record, last);
    }

    /// A window holding `names` from a laptop, with a devenv attached that holds a part of
    /// `shared` too.
    fn sharing(names: &[&str], shared: &str) -> (Composition, DaemonId, DaemonId) {
        let (local, remote) = (DaemonId::new("local"), DaemonId::new("devenv"));
        let mut composition = holding(names);
        composition.attach_daemon(Daemon {
            id: remote.clone(),
            endpoint: Endpoint::Local { socket_path: None },
        });
        composition.open_region(&remote, TabId::new(shared));
        (composition, local, remote)
    }

    #[test]
    fn a_shared_tab_whose_other_half_closes_while_a_machine_is_away_returns_to_its_place() {
        let (mut composition, local, remote) = sharing(&["t1", "t2", "t3"], "t2");
        composition.reconcile(&remote, &restoring(&[]));
        assert_eq!(tab_ids(&composition), ["t1", "t2", "t3"], "the laptop still holds its half");
        composition.reconcile(&local, &complete(&["t1", "t3"]));
        assert_eq!(tab_ids(&composition), ["t1", "t3"]);
        composition.reconcile(&remote, &complete(&["t2"]));
        assert_eq!(tab_ids(&composition), ["t1", "t2", "t3"]);
    }

    #[test]
    fn a_shared_tab_one_machine_ends_without_returns_to_its_place_from_the_other() {
        let (mut composition, local, remote) = sharing(&["t1", "t2", "t3"], "t2");
        composition.reconcile(&remote, &restoring(&[]));
        composition.reconcile(&local, &restoring(&["t1", "t3"]));
        composition.reconcile(&local, &complete(&["t1", "t3"]));
        composition.reconcile(&remote, &complete(&["t2"]));
        assert_eq!(tab_ids(&composition), ["t1", "t2", "t3"]);
    }

    #[test]
    fn a_shared_tab_hidden_and_shown_while_a_machine_is_away_opens_on_the_end() {
        let (mut composition, local, remote) = sharing(&["t1", "t2", "t3"], "t2");
        composition.reconcile(&remote, &restoring(&[]));
        composition.reconcile(&local, &complete(&["t1", "t3"]));
        composition.reconcile(&local, &complete(&["t1", "t2", "t3"]));
        assert_eq!(tab_ids(&composition), ["t1", "t3", "t2"]);
        composition.reconcile(&remote, &complete(&["t2"]));
        assert_eq!(tab_ids(&composition), ["t1", "t3", "t2"]);
    }

    #[test]
    fn a_tab_away_follows_the_tab_before_it_when_that_is_moved_and_then_closed() {
        let (local, remote) = (DaemonId::new("local"), DaemonId::new("devenv"));
        let mut composition = holding(&["t1", "t3", "t4", "t5"]);
        composition.attach_daemon(Daemon {
            id: remote.clone(),
            endpoint: Endpoint::Local { socket_path: None },
        });
        composition.hold_after(TabId::new("t2"), TabId::new("t1"));
        composition.open_region(&remote, TabId::new("t2"));
        assert_eq!(tab_ids(&composition), ["t1", "t2", "t3", "t4", "t5"]);

        composition.reconcile(&remote, &restoring(&[]));
        composition.reorder_tab(&TabId::new("t1"), None, Some(&TabId::new("t4")));
        composition.reconcile(&local, &complete(&["t3", "t4", "t5"]));
        composition.reconcile(&remote, &complete(&["t2"]));
        assert_eq!(tab_ids(&composition), ["t3", "t4", "t2", "t5"]);
    }

    #[test]
    fn a_tab_that_closed_or_left_the_window_opens_on_the_end_when_it_returns() {
        let local = DaemonId::new("local");
        let mut composition = holding(&["t1", "t2", "t3"]);
        composition.reconcile(&local, &complete(&["t2", "t3"]));
        composition.reconcile(&local, &complete(&["t1", "t2", "t3"]));
        assert_eq!(tab_ids(&composition), ["t2", "t3", "t1"]);

        composition.reconcile(&local, &restoring(&["t1", "t3"]));
        composition.let_go(&TabId::new("t2"));
        composition.hold(TabId::new("t2"));
        composition.reconcile(&local, &complete(&["t1", "t2", "t3"]));
        assert_eq!(tab_ids(&composition), ["t3", "t1", "t2"]);
    }

    #[test]
    fn reorder_tab_moves_before_after_and_to_end_without_changing_showing() {
        let mut composition = with_tabs(&["t1", "t2", "t3"]);
        composition.show(&TabId::new("t1"));

        assert!(composition.reorder_tab(&TabId::new("t3"), Some(&TabId::new("t1")), None));
        assert_eq!(tab_ids(&composition), ["t3", "t1", "t2"]);
        assert_eq!(composition.showing().map(TabId::as_str), Some("t1"));

        assert!(composition.reorder_tab(&TabId::new("t3"), None, Some(&TabId::new("t2"))));
        assert_eq!(tab_ids(&composition), ["t1", "t2", "t3"]);
        assert_eq!(composition.showing().map(TabId::as_str), Some("t1"));

        assert!(composition.reorder_tab(&TabId::new("t1"), None, None));
        assert_eq!(tab_ids(&composition), ["t2", "t3", "t1"]);
        assert_eq!(composition.showing().map(TabId::as_str), Some("t1"));

        assert!(!composition.reorder_tab(&TabId::new("t2"), Some(&TabId::new("t2")), None));
        assert!(!composition.reorder_tab(&TabId::new("t2"), Some(&TabId::new("t3")), None));
        assert!(!composition.reorder_tab(&TabId::new("t2"), Some(&TabId::new("missing")), None));
        assert!(!composition.reorder_tab(
            &TabId::new("t2"),
            Some(&TabId::new("t3")),
            Some(&TabId::new("t1")),
        ));
    }

    #[test]
    fn hold_before_and_hold_after_place_new_and_spanning_tabs() {
        let mut composition = with_tabs(&["t1", "t2"]);
        let local = DaemonId::new("local");
        let devenv = DaemonId::new("devenv");
        composition.attach_daemon(Daemon {
            id: devenv.clone(),
            endpoint: Endpoint::Local { socket_path: None },
        });

        composition.hold_before(TabId::new("t3"), TabId::new("t2"));
        composition.open_region(&local, TabId::new("t3"));
        composition.open_region(&devenv, TabId::new("t3"));
        assert_eq!(tab_ids(&composition), ["t1", "t3", "t2"]);
        assert_eq!(composition.tab(&TabId::new("t3")).expect("t3").regions.len(), 2);

        assert!(composition.reorder_tab(&TabId::new("t3"), Some(&TabId::new("t1")), None));
        assert_eq!(tab_ids(&composition), ["t3", "t1", "t2"]);
        assert_eq!(composition.tab(&TabId::new("t3")).expect("t3").regions.len(), 2);

        composition.hold_after(TabId::new("t4"), TabId::new("t1"));
        composition.open_region(&local, TabId::new("t4"));
        assert_eq!(tab_ids(&composition), ["t3", "t1", "t4", "t2"]);
    }
}
