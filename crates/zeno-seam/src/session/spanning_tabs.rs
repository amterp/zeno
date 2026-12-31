//! Multi-machine spanning tab trees, floating panes on spanning tabs, departed parts, and
//! cross-machine tab name, color, and tree catch-up.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};

use zeno_core::color::TabColor;
use zeno_core::composition::{DaemonId, PaneKey, Step, ZenoTab};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::intent::{
    BackendChannel, BackendIntent, Branch, InTree, MoveDestination, NewPane, Outcome,
    PanePlacement, Refusal, Side,
};
use zeno_core::mirror::Health;
use zeno_core::mirror::backend::{ClosedPane, LayoutNode, PaneId, SplitAxis, Tab, TabId};
use zeno_core::problems::Severity;
use zeno_core::spanning;

use super::intents::submit_on;
use super::tree_writes;
use super::{
    Beside, Keyboard, SESSION, Session, WindowId, mint_tab, publish, reconcile, submit,
    submit_from, tab_is_hidden, tab_of,
};

pub(super) type PendingTabMetadata = BTreeMap<TabId, Weak<Mutex<TabMetadata>>>;

#[derive(Debug, Default)]
pub(super) struct TabMetadata {
    name: Option<String>,
    name_generation: u64,
    color: TabColor,
}

impl TabMetadata {
    fn observe(&mut self, part: &Tab) {
        self.keep_newest(part.generation, part.label.as_deref(), &part.color);
    }

    fn keep_newest(&mut self, name_generation: u64, name: Option<&str>, color: &TabColor) {
        if name_generation > self.name_generation {
            self.name_generation = name_generation;
            self.name = name.map(str::to_string);
        }
        if color > &self.color {
            self.color.clone_from(color);
        }
    }
}

/// Keep the last name and color even if every part of this tab closes while a move is in flight.
struct PendingPlacement {
    tab: TabId,
    latest: Arc<Mutex<TabMetadata>>,
    channel: Arc<dyn BackendChannel>,
}

impl PendingPlacement {
    fn begin(
        session: &mut Session,
        daemon: &DaemonId,
        tab: &TabId,
        initial: TabMetadata,
    ) -> Option<Self> {
        let channel = session.channel_of(daemon)?;
        let held = session.pending_tab_metadata.entry(tab.clone()).or_default();
        let latest = if let Some(latest) = held.upgrade() {
            poison::lock(&latest, "pending tab metadata").keep_newest(
                initial.name_generation,
                initial.name.as_deref(),
                &initial.color,
            );
            latest
        } else {
            let latest = Arc::new(Mutex::new(initial));
            *held = Arc::downgrade(&latest);
            latest
        };
        Some(Self { tab: tab.clone(), latest, channel })
    }

    fn is_current(&self, session: &Session) -> bool {
        session
            .pending_tab_metadata
            .get(&self.tab)
            .is_some_and(|held| std::ptr::eq(held.as_ptr(), Arc::as_ptr(&self.latest)))
    }

    fn reconcile(&self, daemon: &DaemonId, placed: bool) {
        let intents = {
            let session = poison::lock(&SESSION, "session");
            if !self.is_current(&session) {
                return;
            }
            let Some(channel) = session.channel_of(daemon) else { return };
            if !Arc::ptr_eq(&channel, &self.channel) {
                return;
            }
            let mirrors = session.mirrors();
            let part = mirrors.get(daemon).and_then(|mirror| mirror.tab(&self.tab));
            if !placed && part.is_none() {
                return;
            }
            let mut latest = poison::lock(&self.latest, "pending tab metadata");
            for seen in mirrors.values().filter_map(|mirror| mirror.tab(&self.tab)) {
                latest.observe(seen);
            }
            let local_name_generation = part.map_or(0, |part| part.generation);
            let default_color = TabColor::default();
            let local_color = part.map_or(&default_color, |part| &part.color);
            let name = (latest.name_generation > local_name_generation).then(|| {
                BackendIntent::RenameTab {
                    tab: self.tab.clone(),
                    name: latest.name.clone(),
                    generation: latest.name_generation,
                }
            });
            let color = (&latest.color > local_color).then(|| BackendIntent::SetTabColor {
                tab: self.tab.clone(),
                color: latest.color.clone(),
            });
            [name, color]
        };
        for intent in intents.into_iter().flatten() {
            if let Err(refusal) = submit_on(self.channel.as_ref(), &intent) {
                log::warn(
                    "tab.metadata.catch_up_failed",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "tab" => self.tab.to_string(),
                        "detail" => refusal.to_string(),
                    },
                );
            }
        }
    }
}

impl Drop for PendingPlacement {
    fn drop(&mut self) {
        let mut session = poison::lock(&SESSION, "session");
        if self.is_current(&session) && Arc::strong_count(&self.latest) == 1 {
            session.pending_tab_metadata.remove(&self.tab);
        }
    }
}

pub(super) fn remember_tab_metadata(daemon: &DaemonId, tab: Option<&TabId>) {
    let session = poison::lock(&SESSION, "session");
    if session.pending_tab_metadata.is_empty() {
        return;
    }
    let Some(backend) = session.backends.get(daemon) else { return };
    let mirror = poison::lock(&backend.mirror, "mirror");
    for (id, held) in &session.pending_tab_metadata {
        if tab.is_none_or(|tab| tab == id)
            && let (Some(latest), Some(part)) = (held.upgrade(), mirror.tab(id))
        {
            poison::lock(&latest, "pending tab metadata").observe(part);
        }
    }
}

impl Session {
    pub(super) fn pending_tab_generations(&self, tab: &TabId) -> (u64, u64) {
        let Some(held) = self.pending_tab_metadata.get(tab).and_then(Weak::upgrade) else {
            return (0, 0);
        };
        let latest = poison::lock(&held, "pending tab metadata");
        (latest.name_generation, latest.color.generation)
    }

    /// Keeps out of each window's tabs the parts `daemon` holds of them that were taken out while
    /// it could not be reached - by Remove from Tab, or by its leaving the config - and queues
    /// each to be moved into a tab of its own (`spanning::departed`, owner's decision
    /// spanning-tab-departed-machine). Before the composition is reconciled, which would
    /// otherwise take each part back into its tab and put its panes beside their old neighbours.
    pub(super) fn part_ways(&mut self, daemon: &DaemonId) {
        if !self.holds_spanning_trees(daemon) {
            return;
        }
        let mut found: Vec<Departure> = Vec::new();
        let mut gone = Vec::new();
        {
            let mirrors = self.mirrors();
            let Some(arriving) = mirrors.get(daemon) else { return };
            // Not waiting for a restore to finish: a daemon restores each tab with its panes at
            // once, and the reconcile that sees a restored tab would otherwise take it into its
            // tab before this could ask.
            if arriving.health() != Health::Connected || arriving.stopping() {
                return;
            }
            for (id, window) in self.windows.iter().filter(|(_, window)| !window.is_closed()) {
                let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
                let other_tabs = window
                    .departed_parts
                    .iter()
                    .filter(|(tab, machine)| {
                        machine == daemon && window.composition.tab(tab).is_none()
                    })
                    .map(|(tab, _)| tab);
                for tab_id in window.composition.tabs().map(|tab| &tab.id).chain(other_tabs) {
                    if window.composition.kept_apart(daemon, tab_id) {
                        continue;
                    }
                    let recorded = !window.departed_parts.is_empty()
                        && window.departed_parts.contains(&(tab_id.clone(), daemon.clone()));
                    let Some(layout) = arriving.tab(tab_id).filter(|layout| !layout.hidden) else {
                        if recorded && !arriving.restoring() {
                            gone.push((id, tab_id.clone()));
                        }
                        continue;
                    };
                    let own = layout.root.clone();
                    let floating: Vec<_> = layout
                        .copy
                        .floating
                        .iter()
                        .filter(|float| float.daemon.is_none())
                        .cloned()
                        .collect();
                    let departure = |own, floating, rest_rejoins: bool| Departure {
                        window: id,
                        daemon: daemon.clone(),
                        tab: tab_id.clone(),
                        label: layout.label.clone(),
                        own,
                        floating,
                        rest_rejoins,
                    };
                    if recorded {
                        found.push(departure(own, floating, false));
                        continue;
                    }
                    let holds: BTreeSet<PaneId> =
                        arriving.panes_in_tab(tab_id).map(|pane| pane.id.clone()).collect();
                    // A part already in the tab - a region the saved arrangement reopened - is
                    // asked only about the panes this window removed.
                    if let Some(tab) = window.composition.tab(tab_id)
                        && !tab.daemons().any(|part| part == daemon)
                    {
                        let part = spanning::Part {
                            daemon: daemon.clone(),
                            copy: layout.copy.clone(),
                            zoomed: layout.copy_zoomed.clone(),
                            generation: layout.layout_generation,
                            local_float_revision: layout.local_float_revision,
                            holds: holds.clone(),
                            weight: 1.0,
                            writable: true,
                            supports_floats: self.supports_floats(daemon),
                        };
                        let (others, _) =
                            spanning::parts_of(tab, mirror, |_| true, |_| false, |_| false);
                        if spanning::departed(&part, &others) {
                            found.push(departure(own, floating, false));
                            continue;
                        }
                    }
                    let removed: BTreeSet<PaneId> = holds
                        .into_iter()
                        .filter(|pane| window.removed.contains(&(tab_id.clone(), pane.clone())))
                        .collect();
                    let own = own.as_ref().and_then(|own| only(own, &removed));
                    let floating: Vec<_> = floating
                        .into_iter()
                        .filter(|float| removed.contains(&float.pane))
                        .collect();
                    if own.is_some() || !floating.is_empty() {
                        found.push(departure(own, floating, true));
                    }
                }
            }
        }
        for (window, tab) in gone {
            self.windows[window].departed_parts.remove(&(tab, daemon.clone()));
        }
        for departure in found {
            self.queue_departure(departure);
        }
    }

    fn queue_departure(&mut self, departure: Departure) {
        let window = &mut self.windows[departure.window];
        if window.composition.keep_apart(&departure.daemon, &departure.tab) {
            log::info(
                "tab.part.departed",
                fields! {
                    "window" => window.name.to_string(),
                    "daemon" => departure.daemon.to_string(),
                    "tab" => departure.tab.to_string(),
                },
            );
            self.departing.push(departure);
        }
    }

    /// Whether `machine` speaks a protocol that keeps a tab's whole tree, other machines' panes
    /// included (MIP-8, Fencil: spanning-tab-replicated-tree-with-foreign-leaves), so a window may
    /// write one to it.
    fn holds_spanning_trees(&self, machine: &DaemonId) -> bool {
        !self.before_spanning.contains(machine)
            && self
                .backends
                .get(machine)
                .and_then(|backend| backend.follower.connection().control())
                .is_some_and(|control| {
                    zeno_daemon_proto::version::too_old(
                        machine.as_str(),
                        control.welcome().protocol.as_ref(),
                        zeno_daemon_proto::version::SPANNING,
                        "hold a tab spanning machines",
                        "written",
                    )
                    .is_none()
                })
    }

    fn supports_floats(&self, machine: &DaemonId) -> bool {
        let protocol = self
            .backends
            .get(machine)
            .and_then(|backend| backend.follower.connection().last_protocol());
        zeno_daemon_proto::version::too_old(
            machine.as_str(),
            protocol.as_ref(),
            zeno_daemon_proto::version::FLOATING_PANES,
            "arrange floating panes",
            "used",
        )
        .is_none()
            && protocol.is_some()
    }

    pub(super) fn multi_zoom_refusal(&self, machine: &DaemonId) -> Option<Refusal> {
        let protocol = self.backends.get(machine)?.follower.connection().last_protocol();
        zeno_daemon_proto::version::too_old(
            machine.as_str(),
            protocol.as_ref(),
            zeno_daemon_proto::version::MULTI_PANE_ZOOM,
            "zoom on multiple tiles",
            "changed",
        )
        .map(Refusal::Declined)
    }

    /// Why a pane `carrier` runs cannot be put into `tab` as a place in its one tree, or `None`
    /// when it can: the carrier has to answer and keep such a tree, and so does every part of the
    /// tab that answers. A part whose machine is unreachable does not stand in the way, since only
    /// the parts that answer are written (MIP-8, section 6; Fencil:
    /// spanning-tab-merge-and-window-writes).
    pub(super) fn tree_cannot_place(
        &self,
        window: WindowId,
        tab: &TabId,
        carrier: &DaemonId,
    ) -> Option<String> {
        let answers = |machine: &DaemonId| {
            self.backends
                .get(machine)
                .is_some_and(|backend| backend.follower.connection().control().is_some())
        };
        if !answers(carrier) {
            return Some(format!(
                "{carrier} is not answering, and putting one of its panes there needs it to act"
            ));
        }
        let too_old = |machine: &DaemonId| {
            format!(
                "{machine} runs a zeno-daemon older than this Zeno, which cannot keep a tab \
                 holding another machine's panes; restarting that daemon on this version's build \
                 lets it"
            )
        };
        if !self.holds_spanning_trees(carrier) {
            return Some(too_old(carrier));
        }
        let held = self.windows[window].composition.tab(tab)?;
        held.daemons()
            .find(|machine| answers(machine) && !self.holds_spanning_trees(machine))
            .map(too_old)
    }
}

/// Why a pane `carrier` runs cannot go into `tab` beside another machine's pane, or `None` when
/// it can ([`Session::tree_cannot_place`]).
pub(crate) fn tree_cannot_place(
    window: WindowId,
    tab: &TabId,
    carrier: &DaemonId,
) -> Option<String> {
    poison::lock(&SESSION, "session").tree_cannot_place(window, tab, carrier)
}

/// Moves each part a reconcile found taken out of its tab into a tab of its own. After every
/// place that reconciles under the session's lock, since the moves are requests that need it.
pub(super) fn move_departed_parts() {
    let departing = std::mem::take(&mut poison::lock(&SESSION, "session").departing);
    for departure in departing {
        departure.move_into_a_tab_of_its_own();
    }
}

/// A machine's part of a tab that was taken out of the tab while the machine was unreachable,
/// and goes into a tab of its own on that machine now that it answers.
#[derive(Debug)]
pub(super) struct Departure {
    window: WindowId,
    daemon: DaemonId,
    tab: TabId,
    label: Option<String>,
    /// The panes to move, arranged as the part's copy has them.
    own: Option<LayoutNode>,
    floating: Vec<zeno_core::floating::FloatingPane<Option<String>>>,
    /// Whether the part's other panes go back into the tab once these have left it: only some of
    /// its panes were removed.
    rest_rejoins: bool,
}

impl Departure {
    /// Moves the part's panes into a new tab, its first pane making the tab and each split of
    /// its own tree made again by moving the first pane of its second side beside the first pane
    /// of its first, at the copy's ratio. One request per pane, so a refusal part way leaves
    /// some panes in each tab, every one still running; it is logged, and nothing is retried.
    fn move_into_a_tab_of_its_own(self) {
        use zeno_core::mirror::backend::{CopyLayout, CopyNode};

        let into = mint_tab();
        let mut asked = Vec::new();
        let mut layout = CopyLayout::default();
        if let Some(root) = &self.own {
            let panes = root.panes();
            asked.push(BackendIntent::MovePane {
                pane: panes[0].clone(),
                to: MoveDestination::NewTab {
                    tab: into.clone(),
                    name: self.label.clone(),
                    hidden: false,
                },
            });
            rebuilt(root, &into, &mut Vec::new(), &mut asked);
            layout.root = Some(CopyNode::of(root));
        }
        for (index, float) in self.floating.iter().enumerate() {
            layout.floating.push(float.clone());
            let based_on = u64::try_from(index).expect("number of floats fits in u64");
            let at = InTree {
                zoomed_panes: Vec::new(),
                tab: into.clone(),
                layout: layout.clone(),
                generation: based_on + 1,
                based_on,
                based_on_local_float_revision: 0,
                hidden: false,
                color: None,
            };
            asked.push(BackendIntent::MovePane {
                pane: float.pane.clone(),
                to: MoveDestination::InTree(at),
            });
        }
        // Stops at the first refusal; the panes moved by then stay in the new tab.
        let mut moved_all = true;
        for intent in &asked {
            if let Err(refusal) = submit(self.window, &self.daemon, intent, Keyboard::StaysPut) {
                self.unmoved(&into, &refusal);
                moved_all = false;
                break;
            }
        }
        let mut session = poison::lock(&SESSION, "session");
        let window = &mut session.windows[self.window];
        if moved_all {
            window.departed_parts.remove(&(self.tab.clone(), self.daemon.clone()));
        }
        // Forgotten even when a move was refused, so the panes rejoin the tab rather than the next
        // reconcile asking again, which would ask again for as long as the refusal lasts.
        for pane in self
            .own
            .iter()
            .flat_map(LayoutNode::panes)
            .chain(self.floating.iter().map(|float| &float.pane))
        {
            window.removed.remove(&(self.tab.clone(), pane.clone()));
        }
        if self.rest_rejoins {
            window.composition.let_in(&self.daemon, &self.tab);
            drop(session);
            reconcile(&self.daemon);
        }
    }

    fn unmoved(&self, into: &TabId, refusal: &Refusal) {
        log::warn(
            "tab.part.departed.unmoved",
            fields! {
                "daemon" => self.daemon.to_string(),
                "tab" => self.tab.to_string(),
                "into" => into.to_string(),
                "detail" => refusal.to_string(),
                "impact" => "some panes taken out of the tab while their machine was \
                             unreachable did not reach a tab of their own: they are left out of \
                             every tab this window shows, or back in the tab they were taken out \
                             of; every pane is still running",
                "check" => "`zeno window` for where the machine's panes are, and `zeno pane \
                            move --tab` to put them where they belong",
            },
        );
    }
}

/// `node` with only the panes in `keep`, each split left with one side giving way to it.
fn only(node: &LayoutNode, keep: &BTreeSet<PaneId>) -> Option<LayoutNode> {
    match node {
        LayoutNode::Pane(pane) => keep.contains(pane).then(|| node.clone()),
        LayoutNode::Split { axis, ratio, first, second } => {
            match (only(first, keep), only(second, keep)) {
                (Some(first), Some(second)) => Some(LayoutNode::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (one, None) | (None, one) => one,
            }
        }
    }
}

/// The moves and divider settings that make `node`, whose first pane is in `tab` already, again
/// in `tab`: each split's second side's first pane moved beside its first side's first pane,
/// then each side made in its half.
fn rebuilt(node: &LayoutNode, tab: &TabId, path: &mut Vec<Branch>, asked: &mut Vec<BackendIntent>) {
    let LayoutNode::Split { axis, ratio, first, second } = node else { return };
    let (Some(near), Some(moved)) =
        (first.panes().first().copied(), second.panes().first().copied())
    else {
        return;
    };
    let side = match axis {
        SplitAxis::Columns => Side::Right,
        SplitAxis::Rows => Side::Down,
    };
    asked.push(BackendIntent::MovePane {
        pane: moved.clone(),
        to: MoveDestination::Beside { tab: tab.clone(), pane: near.clone(), side },
    });
    asked.push(BackendIntent::SetSplitRatio {
        tab: tab.clone(),
        path: path.clone(),
        ratio: *ratio,
    });
    path.push(Branch::First);
    rebuilt(first, tab, path, asked);
    path.pop();
    path.push(Branch::Second);
    rebuilt(second, tab, path, asked);
    path.pop();
}

/// Renames this machine's part of each grouped tab whose name is behind another part's.
///
/// A tab spanning machines holds its name on each of them, ordered by a generation, and a
/// machine that was away when the tab was renamed comes back with the old name (MIP-3, section
/// 2). The part with the highest generation holds the name; a lagging part is told it, at that
/// generation, when its machine answers again, and a part a move just made is told it at once.
pub(super) fn catch_up_tab_names(daemon: &DaemonId) {
    let lagging: Vec<(TabId, Option<String>, u64)> = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else { return };
        let here: Vec<(TabId, u64)> = poison::lock(&backend.mirror, "mirror")
            .tabs()
            .map(|tab| (tab.id.clone(), tab.generation))
            .collect();
        here.into_iter()
            .filter_map(|(tab, generation)| {
                let (newest, label) = session
                    .backends
                    .iter()
                    .filter(|(other, _)| *other != daemon)
                    .filter_map(|(_, other)| {
                        let mirror = poison::lock(&other.mirror, "mirror");
                        mirror.tab(&tab).map(|part| (part.generation, part.label.clone()))
                    })
                    .max_by_key(|(generation, _)| *generation)?;
                (newest > generation).then_some((tab, label, newest))
            })
            .collect()
    };
    // A rename names its tab and moves no keyboard, so any window can send it.
    let window = poison::lock(&SESSION, "session").front;
    for (tab, name, generation) in lagging {
        let intent = BackendIntent::RenameTab { tab: tab.clone(), name, generation };
        if let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut) {
            log::warn(
                "tab.name.catch_up_failed",
                fields! {
                    "daemon" => daemon.to_string(),
                    "tab" => tab.to_string(),
                    "detail" => refusal.to_string(),
                    "impact" => "this machine's part of the tab keeps an older name; the \
                                 window shows the newest one, and another window reading only \
                                 this machine shows the old one",
                    "check" => "`zeno tab rename` sets the name on every part again",
                },
            );
        }
    }
}

pub(super) fn tab_color_parts(session: &Session, tab: &TabId) -> Vec<(DaemonId, TabColor)> {
    session
        .backends
        .iter()
        .filter_map(|(daemon, backend)| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.tab(tab).map(|part| (daemon.clone(), part.color.clone()))
        })
        .collect()
}

pub(super) fn catch_up_tab_colors(daemon: &DaemonId) {
    let tabs: Vec<_> = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else { return };
        poison::lock(&backend.mirror, "mirror").tabs().map(|tab| tab.id.clone()).collect()
    };
    for tab in tabs {
        catch_up_tab_color(&tab);
    }
}

pub(super) fn catch_up_tab_color(tab: &TabId) {
    let (parts, window) = {
        let session = poison::lock(&SESSION, "session");
        (tab_color_parts(&session, tab), session.front)
    };
    let Some(newest) = parts.iter().map(|(_, color)| color).max() else { return };
    let intent = BackendIntent::SetTabColor { tab: tab.clone(), color: newest.clone() };
    for (daemon, color) in &parts {
        if color < newest
            && let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut)
        {
            log::warn(
                "tab.color.catch_up_failed",
                fields! {
                    "daemon" => daemon.to_string(),
                    "tab" => tab.to_string(),
                    "detail" => refusal.to_string(),
                },
            );
        }
    }
}

/// Owes each tab spanning machines a write to every part of it whose copy the merge of all of
/// them has moved past, for the tabs `daemon` holds a part of (MIP-8, `zeno_core::spanning`;
/// Fencil: spanning-tab-merge-and-window-writes).
///
/// Owed rather than sent: each machine's own worker sends it (`tree_writes`), so this returns at
/// once and the change that ran it is published without waiting on a machine slow to answer.
/// A write a daemon refuses is one it had moved on from - a pane of its own opened or closed
/// after the mirrors were read - and the change that moved it arrives as an event that runs this
/// again, so nothing is retried here.
pub(super) fn catch_up_tab_trees(daemon: &DaemonId) {
    let mut session = poison::lock(&SESSION, "session");
    let behind = tree_catch_ups(&mut session, |tab| tab.daemons().any(|part| part == daemon));
    for (tab, write) in behind {
        session.tree_writers.behind(&write.daemon, tab);
    }
}

/// The write `daemon`'s copy of `tab` is owed now, if any, and the channel to send it on - read
/// under the same lock as the tree, so a daemon name a later session reuses is never sent this
/// one's tree.
pub(super) fn catch_up_write(
    daemon: &DaemonId,
    tab: &TabId,
) -> Option<(Arc<dyn BackendChannel>, spanning::Write)> {
    let mut session = poison::lock(&SESSION, "session");
    let write = tree_catch_ups(&mut session, |held| held.id == *tab)
        .into_iter()
        .map(|(_, write)| write)
        .find(|write| write.daemon == *daemon)?;
    let channel = session.channel_of(daemon)?;
    Some((channel, write))
}

/// Every write the merge owes a part of the spanning tabs `involving` picks, across windows.
fn tree_catch_ups(
    session: &mut Session,
    involving: impl Fn(&ZenoTab) -> bool,
) -> Vec<(TabId, spanning::Write)> {
    let mirrors = session.mirrors();
    let writable = |machine: &DaemonId| session.holds_spanning_trees(machine);
    let mut writes = Vec::new();
    let mut departed_parts = Vec::new();
    for (window, held) in session.windows.iter() {
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        for tab in held
            .composition
            .tabs()
            .filter(|tab| involving(tab))
            .filter(|tab| spanning::spans(tab, mirror))
        {
            let (parts, mut settled) = spanning::parts_of(
                tab,
                mirror,
                writable,
                |machine| session.supports_floats(machine),
                |_| false,
            );
            held.count_departed(&mut settled, &session.backends);
            let Some(merged) = spanning::merge(&parts, &settled) else { continue };
            if !held.departed.is_empty() {
                for machine in parts.iter().flat_map(|part| spanning::machines_in(&part.copy)) {
                    if held.departed.contains_key(&machine)
                        && !session.backends.contains_key(&machine)
                    {
                        departed_parts.push((window, tab.id.clone(), machine));
                    }
                }
            }
            if merged.zoomed.len() > 1
                && parts
                    .iter()
                    .any(|part| part.writable && session.multi_zoom_refusal(&part.daemon).is_some())
            {
                continue;
            }
            writes.extend(
                merged
                    .writes
                    .into_iter()
                    .filter(|write| {
                        write.layout.floating.is_empty() || session.supports_floats(&write.daemon)
                    })
                    .map(|write| (tab.id.clone(), write)),
            );
        }
    }
    drop(mirrors);
    for (window, tab, machine) in departed_parts {
        session.windows[window].departed_parts.insert((tab, machine));
    }
    writes
}

/// Takes `pane` out of the tab of this window's that keeps a place for it, without closing it: a
/// pane on a machine that is not answering, which only that machine could close (MIP-8,
/// section 7; Fencil: spanning-tab-departed-machine). Every part that answers is written without
/// it, and its machine keeps the pane.
pub(crate) fn remove_from_tab(window: WindowId, pane: &PaneId) -> Result<(), String> {
    let tab = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        session.windows[window]
            .composition
            .tabs()
            .find(|tab| {
                tab.daemons().any(|daemon| {
                    mirrors
                        .get(daemon)
                        .and_then(|held| held.tab(&tab.id))
                        .is_some_and(|layout| layout.copy.keeps_foreign(pane))
                })
            })
            .map(|tab| tab.id.clone())
    };
    let Some(tab) = tab else {
        return Err(format!(
            "no tab this window holds keeps a place for {pane} on another machine, so nothing \
             was removed. Either a window has already removed it, or its machine answered and \
             it is a pane to close rather than remove - `zeno window --layout` shows the tab."
        ));
    };
    match rearrange(window, &tab, &spanning::Change::Remove { pane: pane.clone() }) {
        Some(Ok(_)) => {
            poison::lock(&SESSION, "session").windows[window].removed.insert((tab, pane.clone()));
            publish("intent");
            Ok(())
        }
        Some(Err(refusal)) => Err(refusal.to_string()),
        None => Err(format!(
            "{tab} is arranged by its machines one at a time, so {pane} has no place in it to \
             remove"
        )),
    }
}

/// A change to the arrangement of a tab written as one tree, worked out on that tree and written
/// to every part of it; `None` for any other request, which goes to its daemon as asked.
///
/// Here, on the one path every request takes, so a chord, a menu and the CLI all reach it: a part
/// holding another machine's panes refuses a resize, zoom or swap asked of it alone (MIP-8,
/// section 3; Fencil: spanning-tab-merge-and-window-writes). A divider is named in the tree a
/// window draws, so it is found before it gets here
/// (`set_split_ratio`).
pub(super) fn rearranged_as_tree(
    window: WindowId,
    daemon: &DaemonId,
    intent: &BackendIntent,
) -> Option<Result<Outcome, Refusal>> {
    let tab_of = |pane: &PaneId| {
        let session = poison::lock(&SESSION, "session");
        let backend = session.backends.get(daemon)?;
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane).map(|held| held.tab.clone())
    };
    let (tab, change) = match intent {
        BackendIntent::ResizePane { pane, direction, fraction } => (
            tab_of(pane)?,
            spanning::Change::Resize { pane: pane.clone(), side: *direction, fraction: *fraction },
        ),
        BackendIntent::ZoomPane { pane } => {
            (tab_of(pane)?, spanning::Change::Zoom { pane: pane.clone() })
        }
        BackendIntent::SetZoom { pane, panes } => {
            (tab_of(pane)?, spanning::Change::SetZoom { panes: panes.clone() })
        }
        BackendIntent::SwapPanes { pane, with } => {
            (tab_of(pane)?, spanning::Change::Swap { pane: pane.clone(), with: with.clone() })
        }
        // A move inside the tab, so that the daemon's copy never changes shape at the generation
        // the other parts hold, where the merge's tie between them could undo it.
        BackendIntent::MovePane { pane, to: MoveDestination::Beside { tab, pane: onto, side } }
            if tab_of(pane).as_ref() == Some(tab) =>
        {
            let at = spanning::Spot::Beside { pane: onto.clone(), side: *side, ratio: None };
            (
                tab.clone(),
                spanning::Change::Place {
                    pane: pane.clone(),
                    daemon: daemon.clone(),
                    at,
                    join_zoom: false,
                },
            )
        }
        _ => return None,
    };
    rearrange(window, &tab, &change)
}

/// `change` made to `tab`'s whole tree and written to every part that can take it, when the tab
/// is written as one tree (`spanning::written`); `None` when it is not, and each machine
/// arranges its own part as asked.
///
/// Done once some part has taken the write: a part that refused it had moved on, and the
/// accepted write's own `TabChanged` runs the merge that catches it up.
pub(crate) fn floating_tab(
    window: WindowId,
    tab: &TabId,
    carrier: &DaemonId,
) -> Result<bool, Refusal> {
    let session = poison::lock(&SESSION, "session");
    let Some(tab) = session.windows[window].composition.tab(tab) else {
        return Err(Refusal::NotThere(format!("the window holds no tab {}", tab.as_str())));
    };
    let mirrors = session.mirrors();
    let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
    let parts = tab.daemons().cloned().collect::<BTreeSet<_>>();
    let participants = parts.iter().cloned().chain(std::iter::once(carrier.clone())).chain(
        parts
            .iter()
            .filter_map(|daemon| mirror(daemon)?.tab(&tab.id))
            .flat_map(|layout| spanning::foreign_panes(&layout.copy))
            .map(|(pane, alias)| {
                mirrors
                    .iter()
                    .find(|(_, mirror)| mirror.pane(pane).is_some_and(|pane| pane.tab == tab.id))
                    .map_or(alias, |(machine, _)| (*machine).clone())
            }),
    );
    if let Some(machine) =
        participants.into_iter().find(|machine| !session.supports_floats(machine))
    {
        return Err(Refusal::Declined(format!(
            "cannot confirm that {machine} supports floating panes; connect to a current daemon first"
        )));
    }
    Ok(!parts.contains(carrier) || spanning::spans(tab, mirror))
}

pub(crate) fn set_floating(
    window: WindowId,
    key: &PaneKey,
    expected_tab: Option<&TabId>,
    change: zeno_core::floating::Change,
) -> Result<(), Refusal> {
    use zeno_core::floating::{Change, StackPosition};
    if super::window_floats::floats(key) {
        // A pane floating over its window has no tab to be floated in or tiled out of.
        if matches!(change, Change::Float(_)) {
            return Err(Refusal::Declined("the pane already floats over its window".into()));
        }
        return super::window_floats::change(window, key, change);
    }
    let Some(tab) = tab_of(&key.daemon, &key.pane) else {
        return Err(Refusal::NotThere(format!("no pane {} on {}", key.pane, key.daemon)));
    };
    if expected_tab.is_some_and(|expected| expected != &tab) {
        return Err(Refusal::Declined("the pane has moved to another tab".into()));
    }
    if tab_is_hidden(&tab) {
        return Err(Refusal::Declined(
            "show the hidden pane before changing its floating placement".into(),
        ));
    }
    let keyboard_follows =
        matches!(change, Change::Minimized(true) | Change::StackPosition(StackPosition::Back))
            && poison::lock(&SESSION, "session").keyboard_key(window).as_ref() == Some(key);
    if floating_tab(window, &tab, &key.daemon)? {
        if let Some(result) =
            rearrange(window, &tab, &spanning::Change::Floating { pane: key.pane.clone(), change })
        {
            result?;
        } else {
            return Err(Refusal::Declined(
                "the tab changed while its floating placement was being arranged".into(),
            ));
        }
    } else {
        let intent = BackendIntent::SetFloating { pane: key.pane.clone(), tab, change };
        submit(window, &key.daemon, &intent, Keyboard::StaysPut)?;
    }
    if keyboard_follows {
        let mut session = poison::lock(&SESSION, "session");
        if session.keyboard_key(window).as_ref().is_some_and(|current| current != key) {
            return Ok(());
        }
        let view = session.view(window);
        let next = match change {
            Change::Minimized(true) => session.windows[window]
                .focus_history
                .clone()
                .back(|pane| view.showing().contains(pane))
                .or_else(|| view.step(Step::Next)),
            Change::StackPosition(StackPosition::Back) => view
                .floating
                .iter()
                .rev()
                .find(|float| !float.minimized && float.pane.is_some() && &float.key != key)
                .map(|float| float.key.clone()),
            _ => None,
        };
        if let Some(next) = next {
            session.point_keyboard_at(window, &next.daemon, &next.pane)?;
            drop(session);
            publish("focus");
        }
    }
    Ok(())
}

pub(super) fn rearrange(
    window: WindowId,
    tab: &TabId,
    change: &spanning::Change,
) -> Option<Result<Outcome, Refusal>> {
    let (writes, mut read) = match worked_out(window, tab, change)? {
        Ok(worked_out) => worked_out,
        Err(refusal) => return Some(Err(refusal)),
    };
    let mut answered = write_trees(tab, writes);
    // Every part refused, which is what a part says when a newer write landed after its copy was
    // read: another window's, or this one's own catch-up as it attached. Merged again from the
    // copies as they are now and asked again, so a person pressing a key in that moment gets
    // the change rather than a refusal they can do nothing with. Only when nothing was taken: a
    // part that took the change holds it, and the merge carries it to the rest, where doing it
    // again would step a resize twice or zoom back out.
    for _ in 0..STALE_TREE_RETRIES {
        let Err(refusal) = &answered else { break };
        if matches!(refusal, Refusal::Unanswered { .. }) {
            break;
        }
        let Ok((writes, now)) = worked_out(window, tab, change)? else { break };
        if now == read {
            break;
        }
        log::info(
            "tab.layout.rearrange_retried",
            fields! { "tab" => tab.to_string(), "refused" => refusal.to_string() },
        );
        read = now;
        answered = write_trees(tab, writes);
    }
    Some(answered)
}

/// How many times a change refused as worked out from an old tree is worked out again. One change
/// can leave several writes on their way to the same tab, and each can land just before a retry.
const STALE_TREE_RETRIES: usize = 5;

/// What a part of a tab had said when a change was worked out: its generation and the panes it
/// holds, which are what a part checks a write against.
type Read = Vec<(DaemonId, u64, u64, BTreeSet<PaneId>)>;

/// `change` worked out on `tab`'s whole tree as the mirrors hold it now, with what each part had
/// said; `None` when the tab is not written as one tree ([`rearrange`]).
fn worked_out(
    window: WindowId,
    tab: &TabId,
    change: &spanning::Change,
) -> Option<Result<(Vec<spanning::Write>, Read), Refusal>> {
    let mut session = poison::lock(&SESSION, "session");
    let behind = session.take_stale_read();
    let mirrors = session.mirrors();
    let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
    let held = session.windows[window].composition.tab(tab)?;
    if !spanning::written(held, mirror, |machine| session.holds_spanning_trees(machine)) {
        return None;
    }
    let attaching = session.attaching();
    let (mut parts, mut settled) = spanning::parts_of(
        held,
        mirror,
        |machine| session.holds_spanning_trees(machine),
        |machine| session.supports_floats(machine),
        |machine| attaching.contains(machine),
    );
    session.windows[window].count_departed(&mut settled, &session.backends);
    for part in &mut parts {
        part.generation = part.generation.saturating_sub(behind);
    }
    let read = parts
        .iter()
        .map(|part| {
            (part.daemon.clone(), part.generation, part.local_float_revision, part.holds.clone())
        })
        .collect();
    let view = matches!(
        change,
        spanning::Change::Ratio { .. }
            | spanning::Change::Resize { .. }
            | spanning::Change::Even { .. }
    )
    .then(|| session.view_with(window, &mirrors));
    let shown = view
        .as_ref()
        .filter(|view| view.tab.as_ref() == Some(tab))
        .map(|view| view.zoomed_panes.as_slice());
    Some(match spanning::rearrange_with_zoom(&parts, &settled, change, shown) {
        Ok(merged) => {
            if merged.zoomed.len() > 1
                && let Some(refusal) = parts
                    .iter()
                    .filter(|part| part.writable)
                    .find_map(|part| session.multi_zoom_refusal(&part.daemon))
            {
                return Some(Err(refusal));
            }
            Ok((merged.writes, read))
        }
        Err(detail) => Err(Refusal::Declined(format!(
            "{detail}, so the tab {tab} was not rearranged. It spans machines, so its \
             arrangement is worked out on its whole tree; `zeno window --json` says what that \
             tree holds now"
        ))),
    })
}

/// Writes each part's copy of a tab's tree, done once some part has taken it: a part that refused
/// had moved on, and the accepted write's own `TabChanged` runs the merge that catches it up.
///
/// Each part's write goes to its machine's worker (`tree_writes`), so a machine slow to answer
/// does not hold up the others, and this returns as soon as one part has taken the change. The
/// rest go on being written; one that does not answer is asked again by its worker.
fn write_trees(tab: &TabId, writes: Vec<spanning::Write>) -> Result<Outcome, Refusal> {
    let (reply, answers) = std::sync::mpsc::channel();
    let (asked, mut refused) = queue_trees(tab, writes, Some(&reply));
    drop(reply);
    if asked == 0 {
        return match refused {
            Some(refusal) => Err(refusal),
            None => Ok(Outcome::default()),
        };
    }
    // Long enough for a write queued behind one already in flight to that machine.
    let wait = super::patience(zeno_daemon_client::follow::PATIENCE).saturating_mul(2);
    let deadline = std::time::Instant::now() + wait;
    for _ in 0..asked {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match answers.recv_timeout(left) {
            Ok(Ok(_)) => {
                publish("intent");
                return Ok(Outcome::default());
            }
            Ok(Err(refusal)) => record_tree_refusal(&mut refused, refusal),
            Err(_) => {
                record_tree_refusal(
                    &mut refused,
                    Refusal::Unanswered {
                        detail: format!(
                            "no machine holding the tab {tab} answered within {}s; the change \
                             may still happen, and arrives on their events if it does",
                            wait.as_secs()
                        ),
                        made: None,
                    },
                );
                break;
            }
        }
    }
    Err(refused.expect("every part answered, and none took it"))
}

/// Hands each part's write to its machine's worker, with `reply` to answer on. Answers how many
/// were handed over, and the refusal for any that could not be.
fn queue_trees(
    tab: &TabId,
    writes: Vec<spanning::Write>,
    reply: Option<&std::sync::mpsc::Sender<tree_writes::Answer>>,
) -> (usize, Option<Refusal>) {
    let mut session = poison::lock(&SESSION, "session");
    let (mut asked, mut refused) = (0, None);
    for write in writes {
        let channel = if session.refusing_tree_writes.remove(&write.daemon) {
            Err(Refusal::Declined(format!("a test refused this write to {}", write.daemon)))
        } else {
            session.channel_of(&write.daemon).ok_or_else(|| {
                Refusal::Declined(format!(
                    "the daemon {} is in this tab and is not being followed, so its copy was \
                     not written",
                    write.daemon
                ))
            })
        };
        match channel {
            Ok(channel) => {
                let daemon = write.daemon.clone();
                let wanted = tree_writes::Wanted { write, channel, reply: reply.cloned() };
                session.tree_writers.want(&daemon, tab.clone(), wanted);
                asked += 1;
            }
            Err(refusal) => {
                log::warn(
                    "tab.layout.rearrange_refused",
                    fields! {
                        "daemon" => write.daemon.to_string(),
                        "tab" => tab.to_string(),
                        "generation" => write.generation.to_string(),
                        "detail" => refusal.to_string(),
                        "impact" => "this machine's copy of the tab keeps its arrangement from \
                                     before the change until the window catches it up",
                        "check" => "a refusal naming a newer tree or a pane opened or closed is \
                                    ordinary, and the next merge catches the copy up; one that \
                                    repeats for the same tab is a bug in the merge or the \
                                    daemon's checks, and the daemon's log holds its side",
                    },
                );
                record_tree_refusal(&mut refused, refusal);
            }
        }
    }
    (asked, refused)
}

/// Keeps the first refusal from writing a spanning tab's parts, except that an unanswered reply
/// always wins over a decline because that machine may have applied the change.
fn record_tree_refusal(refused: &mut Option<Refusal>, refusal: Refusal) {
    match (&refused, &refusal) {
        (Some(Refusal::Unanswered { .. }), _) => {}
        (_, Refusal::Unanswered { .. }) | (None, _) => *refused = Some(refusal),
        (Some(_), _) => {}
    }
}

/// How a pane arrives in a tab's tree: made there, or moved in from another tab.
pub(crate) enum Arriving<'a> {
    Made { new: NewPane, keyboard: Keyboard, split: Option<&'a Beside> },
    Moved { pane: PaneId },
    Reopened { pane: PaneId },
}

pub(crate) fn reopen_pane(
    window: WindowId,
    daemon: &DaemonId,
    pane: &ClosedPane,
    keyboard: Keyboard,
) -> Result<Outcome, Refusal> {
    let spanning = {
        let session = poison::lock(&SESSION, "session");
        session.window_holding(&pane.tab).and_then(|owner| {
            let held = session.windows[owner].composition.tab(&pane.tab)?;
            if !held.daemons().any(|machine| machine != daemon) {
                return None;
            }
            let missing = held.daemons().find(|machine| {
                session.backends.get(machine).is_none_or(|backend| {
                    backend.follower.connection().control().is_none()
                        || !poison::lock(&backend.mirror, "mirror").is_complete()
                })
            });
            let why = missing
                .map(|machine| format!("{machine} is unreachable"))
                .or_else(|| session.tree_cannot_place(owner, &pane.tab, daemon))
                .or_else(|| {
                    let protocol =
                        session.backends.get(daemon)?.follower.connection().last_protocol();
                    zeno_daemon_proto::version::too_old(
                        daemon.as_str(),
                        protocol.as_ref(),
                        zeno_daemon_proto::version::REOPEN_IN_TREE,
                        "reopen into a spanning tab",
                        "reopened",
                    )
                });
            Some((owner, why))
        })
    };
    let warning = match spanning {
        Some((owner, None)) => {
            let spot = pane
                .former_placement
                .clone()
                .map_or(spanning::Spot::Column, spanning::Spot::Reopened);
            let outcome = arrive(
                owner,
                daemon,
                &pane.tab,
                &spot,
                &Arriving::Reopened { pane: pane.id.clone() },
            )?;
            super::clear_problem("pane.reopen", "the pane reopened in its spanning tab");
            return Ok(outcome);
        }
        Some((_, why)) => why,
        None => None,
    };

    let fresh = mint_tab();
    let placed = hold_reopened_tab_place(window, pane, &fresh);
    let intent =
        BackendIntent::ReopenPane { pane: pane.id.to_string(), tab: fresh.clone(), at: None };
    let outcome = match submit(window, daemon, &intent, keyboard) {
        Ok(outcome) => {
            finish_reopened_tab_place(window, pane, &fresh, placed, outcome.created_tab.as_ref());
            outcome
        }
        Err(refusal) => {
            if placed && !matches!(refusal, Refusal::Unanswered { .. }) {
                let mut session = poison::lock(&SESSION, "session");
                session.windows[window].composition.let_go(&fresh);
            }
            return Err(refusal);
        }
    };
    if let Some(why) = warning {
        super::raise_problem(
            "pane.reopen",
            Severity::Warning,
            &format!("Reopened {} in a tab of its own because {why}.", pane.callsign),
        );
    } else {
        super::clear_problem("pane.reopen", "the pane reopened");
    }
    Ok(outcome)
}

fn hold_reopened_tab_place(window: WindowId, pane: &ClosedPane, fresh: &TabId) -> bool {
    let mut session = poison::lock(&SESSION, "session");
    // A window lists a closed tab until it has come to the news, so its machines are asked too.
    let tab_still_open =
        session.windows.values().any(|held| held.composition.tab(&pane.tab).is_some())
            && session
                .backends
                .values()
                .any(|backend| poison::lock(&backend.mirror, "mirror").tab(&pane.tab).is_some());
    if tab_still_open {
        return false;
    }
    let held = &session.windows[window];
    let noted = held.closed_tab_places.get(&pane.id).cloned();
    let Some(place) = noted.or_else(|| held.tab_place(&pane.tab)) else {
        return false;
    };
    if let Some(before) = place
        .before
        .iter()
        .find(|id| session.windows[window].composition.tab(id).is_some())
        .cloned()
    {
        session.windows[window].composition.hold_before(fresh.clone(), before);
        true
    } else if let Some(after) =
        place.after.iter().find(|id| session.windows[window].composition.tab(id).is_some()).cloned()
    {
        session.windows[window].composition.hold_after(fresh.clone(), after);
        true
    } else {
        false
    }
}

fn finish_reopened_tab_place(
    window: WindowId,
    pane: &ClosedPane,
    fresh: &TabId,
    placed: bool,
    created_tab: Option<&TabId>,
) {
    let mut session = poison::lock(&SESSION, "session");
    if let Some(created_tab) = created_tab {
        session.windows[window].closed_tab_places.remove(&pane.id);
        session.windows[window].removed_tab_places.remove(&pane.tab);
        for place in session.windows[window].closed_tab_places.values_mut() {
            place.replace(&pane.tab, created_tab);
        }
        for place in session.windows[window].removed_tab_places.values_mut() {
            place.replace(&pane.tab, created_tab);
        }
    } else if placed {
        session.windows[window].composition.let_go(fresh);
    }
}

/// Puts a pane `daemon` runs into `tab` at `spot`, worked out on the tab's whole tree: the pane's
/// own machine places it, made or moved in, with the tree as it leaves the tab, and then every
/// other part that can take it is written the same tree (MIP-8, section 6; Fencil:
/// spanning-tab-merge-and-window-writes). Nothing is written
/// to the others when the pane's machine refuses, so no copy names a pane that was never placed.
///
/// Used for a place below another machine's pane and for splits that carry a new zoom set.
/// [`Session::tree_cannot_place`] says when the machines involved cannot keep the shared tree.
pub(crate) fn arrive(
    window: WindowId,
    daemon: &DaemonId,
    tab: &TabId,
    spot: &spanning::Spot,
    arriving: &Arriving<'_>,
) -> Result<Outcome, Refusal> {
    let pane = match arriving {
        Arriving::Made { .. } => {
            poison::lock(&poison::lock(&SESSION, "session").minter, "minter").pane()
        }
        Arriving::Moved { pane } | Arriving::Reopened { pane } => pane.clone(),
    };
    if let spanning::Spot::Beside { pane: near, .. } = spot {
        take_in_the_part_holding(window, tab, near);
    }
    let join_zoom = matches!(arriving, Arriving::Made { keyboard, .. } if keyboard.wants_to_follow())
        && matches!(spot, spanning::Spot::Beside { .. });
    let lock = join_zoom.then(|| super::zoom::write_lock(tab));
    let _zoom_write = lock.as_ref().map(|lock| poison::lock(lock, "tab zoom write"));
    let Arrival { at, mut writes, mut read, mut pending } =
        arrival(window, daemon, tab, &pane, spot.clone(), join_zoom)?;
    // The pane's own machine refused, which is what it says when a newer write landed after its
    // copy was read: another window's, or this one's own catch-up. Nothing was placed, so the
    // pane it was to be is placed again, on the tree as the copies hold it now, as a
    // rearrangement is ([`rearrange`]). A pane id minted for it was never used, so it is kept.
    let mut placed = place(window, daemon, &pane, at, arriving);
    for _ in 0..STALE_TREE_RETRIES {
        let Err(refusal) = &placed else { break };
        if matches!(refusal, Refusal::Unanswered { .. }) {
            break;
        }
        let Ok(retry) = arrival(window, daemon, tab, &pane, spot.clone(), join_zoom) else { break };
        if retry.read == read {
            break;
        }
        log::info(
            "tab.layout.arrive_retried",
            fields! {
                "tab" => tab.to_string(),
                "pane" => pane.to_string(),
                "refused" => refusal.to_string(),
            },
        );
        pending = retry.pending.or(pending);
        writes = retry.writes;
        read = retry.read;
        placed = place(window, daemon, &pane, retry.at, arriving);
    }
    if matches!(placed, Err(Refusal::Unanswered { .. }))
        && let Some(pending) = &pending
    {
        pending.reconcile(daemon, false);
    }
    let outcome = placed?;
    // The pane is placed whatever the other parts answer, so their answer is not this request's:
    // each refusal is logged as it comes, and the next merge catches that part up from the
    // pane's own machine, whose copy is now the newest. Answering with a refusal here would tell
    // a caller a pane it can see was never made, and asking again would make a second one.
    queue_trees(tab, writes, None);
    if let Some(pending) = pending {
        pending.reconcile(daemon, true);
    }
    Ok(outcome)
}

/// Gives the machine holding `near` its region in `tab`, when the window has heard of the pane and
/// not yet reconciled the news: the tab's tree is worked out from its regions, and would leave the
/// pane out.
fn take_in_the_part_holding(window: WindowId, tab: &TabId, near: &PaneId) {
    let unreconciled = {
        let session = poison::lock(&SESSION, "session");
        let composition = &session.windows[window].composition;
        session.locate(near).map(|(machine, _)| machine).filter(|machine| {
            composition.tab(tab).is_some() && composition.region_of(machine, tab).is_none()
        })
    };
    if let Some(machine) = unreconciled {
        reconcile(&machine);
    }
}

struct Arrival {
    at: InTree,
    writes: Vec<spanning::Write>,
    read: Read,
    pending: Option<PendingPlacement>,
}

/// Where `pane` goes in `tab` at `spot`, worked out on the tab's whole tree as the mirrors hold
/// it now: its own machine's place, the trees for every other part, and what each part had said.
fn arrival(
    window: WindowId,
    daemon: &DaemonId,
    tab: &TabId,
    pane: &PaneId,
    spot: spanning::Spot,
    join_zoom: bool,
) -> Result<Arrival, Refusal> {
    let mut session = poison::lock(&SESSION, "session");
    let (worked_out, read, hidden, metadata, new_part) = {
        let behind = session.take_stale_read();
        let held = session.windows[window].composition.tab(tab).ok_or_else(|| {
            Refusal::NotThere(format!(
                "this window holds no tab called {tab}, so nothing was placed in it. Either it \
                 closed while this was in flight, or the name came from another window - \
                 `zeno window` lists the tabs this one holds."
            ))
        })?;
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        let (mut parts, settled) = spanning::parts_of(
            held,
            mirror,
            |machine| session.holds_spanning_trees(machine),
            |machine| session.supports_floats(machine),
            |_| false,
        );
        for part in &mut parts {
            part.generation = part.generation.saturating_sub(behind);
        }
        let read: Read = parts
            .iter()
            .map(|part| {
                (
                    part.daemon.clone(),
                    part.generation,
                    part.local_float_revision,
                    part.holds.clone(),
                )
            })
            .collect();
        let mut participants = std::iter::once(daemon)
            .chain(parts.iter().filter(|part| part.writable).map(|part| &part.daemon));
        let join_zoom = join_zoom
            && participants.clone().any(|machine| session.multi_zoom_refusal(machine).is_none());
        let change = spanning::Change::Place {
            pane: pane.clone(),
            daemon: daemon.clone(),
            at: spot,
            join_zoom,
        };
        let hidden = mirrors.values().any(|held| held.tab(tab).is_some_and(|part| part.hidden));
        let mut metadata = TabMetadata::default();
        for part in mirrors.values().filter_map(|mirror| mirror.tab(tab)) {
            metadata.observe(part);
        }
        let new_part = mirrors.get(daemon).is_none_or(|mirror| mirror.tab(tab).is_none());
        let view = join_zoom.then(|| session.view_with(window, &mirrors));
        let shown = view
            .as_ref()
            .filter(|view| view.tab.as_ref() == Some(tab))
            .map(|view| view.zoomed_panes.as_slice());
        let worked_out = spanning::rearrange_with_zoom(&parts, &settled, &change, shown);
        if worked_out.as_ref().is_ok_and(|merged| merged.zoomed.len() > 1)
            && let Some(refusal) =
                participants.find_map(|machine| session.multi_zoom_refusal(machine))
        {
            return Err(refusal);
        }
        (worked_out, read, hidden, metadata, new_part)
    };
    let mut writes = worked_out
        .map_err(|detail| {
            Refusal::Declined(format!(
                "{detail}, so {pane} was not placed in the tab {tab}. Where a pane goes in a tab \
                 spanning machines is worked out on the tab's whole tree; `zeno window --json` \
                 says what that tree holds now"
            ))
        })?
        .writes;
    // Missing when the tab's tree already names the pane: a part that has not yet said the pane
    // left it still lists it there, so the merge reads this as a move inside the tab and has
    // nothing for the pane's own machine to do.
    let Some(own) = writes.iter().position(|write| write.daemon == *daemon) else {
        return Err(Refusal::Declined(format!(
            "a part of the tab {tab} still names {pane} as one of its panes, though {daemon} \
             holds it elsewhere, so it was not placed: placing it needs {daemon} to move it, and \
             the tab's tree says it is already there. That part is caught up once it answers; \
             asking again then places it."
        )));
    };
    let own = writes.remove(own);
    let color = (metadata.color != TabColor::default()).then(|| metadata.color.clone());
    let at = InTree {
        tab: tab.clone(),
        layout: own.layout,
        generation: own.generation,
        based_on: own.based_on,
        based_on_local_float_revision: own.based_on_local_float_revision,
        zoomed_panes: if own.zoomed.len() > 1 { own.zoomed } else { Vec::new() },
        hidden,
        color,
    };
    let pending =
        new_part.then(|| PendingPlacement::begin(&mut session, daemon, tab, metadata)).flatten();
    Ok(Arrival { at, writes, read, pending })
}

/// Has `daemon` make or move in `pane` at `at`.
fn place(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    at: InTree,
    arriving: &Arriving<'_>,
) -> Result<Outcome, Refusal> {
    match arriving {
        Arriving::Made { new, keyboard, split } => {
            let intent = BackendIntent::CreatePane {
                placement: PanePlacement::InTree { pane: pane.clone(), at },
                new: new.clone(),
            };
            submit_from(window, daemon, &intent, *keyboard, *split)
        }
        Arriving::Moved { .. } => {
            let intent =
                BackendIntent::MovePane { pane: pane.clone(), to: MoveDestination::InTree(at) };
            submit(window, daemon, &intent, Keyboard::StaysPut)
        }
        Arriving::Reopened { .. } => {
            let intent = BackendIntent::ReopenPane {
                pane: pane.to_string(),
                tab: at.tab.clone(),
                at: Some(Box::new(at)),
            };
            submit(window, daemon, &intent, Keyboard::StaysPut)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_tree_write_cannot_reach_a_later_sessions_daemon_with_the_same_name() {
        use zeno_core::mirror::backend::CopyNode;
        use zeno_harness::Daemon as TestDaemon;
        use zeno_harness::requests::{create, in_new_tab, make, snapshot};

        let turn = crate::testing::fresh_session();
        let original = TestDaemon::start_built();
        let replacement = TestDaemon::start_built();
        for daemon in [&original, &replacement] {
            make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
        }
        crate::testing::open_window(&original.zeno_config());
        let local = DaemonId::new("local");
        // Read the way every write reads its channel: under the lock, with the tree.
        let channel = poison::lock(&SESSION, "session")
            .channel_of(&local)
            .expect("the window follows the original daemon");
        let write = spanning::Write {
            daemon: local.clone(),
            layout: zeno_core::mirror::backend::CopyLayout::tiled(CopyNode::Own(PaneId::new("p1"))),
            zoomed: vec![PaneId::new("p1")],
            generation: 1,
            based_on: 0,
            based_on_local_float_revision: 0,
        };
        turn.relaunch();
        crate::testing::open_window(&replacement.zeno_config());
        let _ = tree_writes::send(&local, &TabId::new("t1"), channel.as_ref(), write);

        let actual = snapshot(&mut replacement.connect());
        let tab = actual.tabs.iter().find(|tab| tab.tab == "t1").expect("the replacement's tab");
        assert_eq!(tab.layout_generation, 0, "an earlier session wrote to the replacement daemon");
        assert!(tab.zoomed.is_none(), "an earlier session zoomed the replacement's pane");
    }

    /// A mirror takes a machine's news in before the window gives that machine a region in the
    /// tab, so a pane can be found by name while the tab's parts still leave its machine out.
    #[test]
    fn a_pane_goes_beside_one_whose_machine_has_only_just_joined_the_tab() {
        use zeno_core::mirror::BackendEvent;
        use zeno_core::mirror::backend::{CopyLayout, CopyNode};
        use zeno_harness::Daemon as TestDaemon;
        use zeno_harness::requests::{create, in_new_tab, make, snapshot};

        let _turn = crate::testing::fresh_session();
        let laptop = TestDaemon::start_built();
        let devenv = TestDaemon::start_built();
        make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
        make(&mut devenv.connect(), create("p2", in_new_tab("t2")));
        crate::testing::open_window(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]));
        let (laptop_id, devenv_id) = (DaemonId::new("laptop"), DaemonId::new("devenv"));
        let (tab, joined) = (TabId::new("t2"), PaneId::new("p9"));
        zeno_harness::until(
            "the window to show both machines' tabs",
            || {
                let session = poison::lock(&SESSION, "session");
                let composition = &session.windows[WindowId::default()].composition;
                composition.region_of(&laptop_id, &TabId::new("t1")).is_some()
                    && composition.region_of(&devenv_id, &tab).is_some()
            },
            || "it does not".to_string(),
        );
        {
            let session = poison::lock(&SESSION, "session");
            let mut mirror = poison::lock(&session.backends[&laptop_id].mirror, "mirror");
            let mut pane = mirror.pane(&PaneId::new("p1")).expect("the laptop's pane").clone();
            pane.id = joined.clone();
            let mut part = mirror.tab(&TabId::new("t1")).expect("the laptop's tab").clone();
            part.id = tab.clone();
            part.root = Some(LayoutNode::Pane(joined.clone()));
            part.copy = CopyLayout::tiled(CopyNode::Own(joined.clone()));
            mirror.apply(BackendEvent::PaneOpened(pane));
            mirror.apply(BackendEvent::TabOpened(part));
        }

        let spot = spanning::Spot::Beside { pane: joined, side: Side::Right, ratio: None };
        let arriving =
            Arriving::Made { new: NewPane::default(), keyboard: Keyboard::StaysPut, split: None };
        let placed = arrive(WindowId::default(), &devenv_id, &tab, &spot, &arriving);

        assert!(placed.is_ok(), "{placed:?}");
        let held = snapshot(&mut devenv.connect());
        let part = held.tabs.iter().find(|held| held.tab == "t2").expect("the devenv's tab");
        assert!(format!("{:?}", part.root).contains("p9"), "{:?}", part.root);
    }

    #[test]
    fn record_tree_refusal_prefers_unanswered_over_declined() {
        let mut refused = None;
        record_tree_refusal(&mut refused, Refusal::Declined("stale".to_string()));
        record_tree_refusal(
            &mut refused,
            Refusal::Unanswered { detail: "timed out".to_string(), made: None },
        );
        assert!(
            matches!(refused, Some(Refusal::Unanswered { ref detail, made: None }) if detail == "timed out"),
            "expected Unanswered to win over Declined, got {refused:?}"
        );
    }
}
