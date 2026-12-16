//! What the records plus a daemon's mirror add up to on screen.
//!
//! The whole answer every time, absolute and idempotent, in the same discipline as the
//! events a daemon sends. That is what lets the shell stay dumb: it renders what it is
//! handed and holds no picture of its own to patch, so there is no state up there to drift.
//!
//! Structure and identity only. What an agent is doing is not here, and deliberately: a
//! pane's state moves far more often than the arrangement it sits in, and joining the two
//! would repaint the tree every time an agent blinked. It has its own per-pane message and
//! one writer, and gains nothing from a second (`architecture.md`, agent state has one
//! writer).
//!
//! Derived and disposable, unlike the records next door. Nothing here is saved, and nothing
//! here is authoritative: a view is correct exactly as long as the mirror behind it is.

use std::collections::BTreeSet;

use crate::attention::GroupKey;
use crate::composition::record::{Composition, DaemonId, PaneKey, Region, ZenoTab};
use crate::mirror::Mirror;
use crate::mirror::backend::{LayoutNode, PaneId, SplitAxis, Tab, TabId};
use crate::spanning::{self, SpanNode};

/// Everything one window is showing.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// The Zeno tab on screen, or nothing when this window holds none it may open onto.
    ///
    /// One at a time, which is what a window holding an ordered list of tabs means (MIP-2, Fencil:
    /// zeno-units-window-tab-pane).
    pub tab: Option<TabId>,
    /// The tab's one tree over every machine it spans, as a window draws it: merged from each
    /// machine's copy (`crate::spanning`, MIP-8; Fencil:
    /// spanning-tab-replicated-tree-with-foreign-leaves) without the panes no part this window
    /// holds runs,
    /// and a tab on one machine taking its one copy. Zoom leaves just its tiles in the tree.
    ///
    /// `None` while no machine has said how the tab is arranged. A real state rather than a
    /// failure - a pane moving between tabs is counted in the tab it left until that tab's tree
    /// changes - and a distinct one from a tab with no panes: a shell told `None` leaves what it
    /// has alone, where a shell told "no panes" would tear down surfaces that are about to be
    /// described.
    pub tree: Option<ViewTree>,
    /// The tab's floats in back-to-front order. Minimized panes keep their placement.
    pub floating: Vec<ViewFloat>,
    /// The panes floating over the window whichever tab it shows, in back-to-front order and
    /// in front of every one of the tab's ([`View::floating_over_window`]).
    pub window_floating: Vec<ViewFloat>,
    /// The pane filling the tab, when it is zoomed: the one the keyboard is on, wherever in the
    /// tab it runs, which is how a window draws a zoom.
    pub zoomed: Option<PaneKey>,
    pub zoomed_panes: Vec<PaneId>,
    pub recorded_zoom: Vec<PaneId>,
    pub tab_tile_count: usize,
    /// The pane Zeno's keyboard feeds.
    pub keyboard: Option<PaneKey>,
    /// Every machine holding a part of the tab on screen that this window follows, with where its
    /// panes' bridges dial, in the order its regions sit, and then each other machine a pane
    /// floating over the window runs on.
    pub machines: Vec<ViewMachine>,
    /// The group of the conversation pane with the keyboard.
    pub conversation: Option<GroupKey>,
    /// Every pane this window has on screen, named by its daemon.
    ///
    /// Held rather than derived from `tree`, because it is not the same question and reading it
    /// off the tree got it wrong. A tab on screen has its panes on screen; the tree says how they
    /// are arranged, and a tree the daemon has not published or has just contradicted does not
    /// put those panes away. A derivation that walked the trees answered "nothing at all" for a
    /// tab the window was still drawing, which is how a pane painting frames came to report
    /// itself hidden.
    ///
    /// When the tree is known, its leaves say which tiles are showing.
    showing: BTreeSet<PaneKey>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewFloat {
    pub key: PaneKey,
    pub pane: Option<ViewPane>,
    pub bounds: crate::floating::Bounds,
    pub minimized: bool,
}

impl ViewFloat {
    fn of<Machine>(
        float: &crate::floating::FloatingPane<Machine>,
        daemon: &DaemonId,
        pane: Option<ViewPane>,
    ) -> Self {
        Self {
            key: PaneKey::new(daemon, &float.pane),
            pane,
            bounds: float.bounds,
            minimized: float.minimized,
        }
    }
}

/// A machine a tab's panes run on, as a window's bridges reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewMachine {
    pub daemon: DaemonId,
    /// The socket a pane's bridge dials to draw it: the daemon's own, or for a daemon on another
    /// machine the local end of the ssh forward to it. `None` for a daemon this window has not
    /// reached.
    pub socket: Option<String>,
    /// Whether the daemon is on another machine, which is where a bridge asks for a window of
    /// unacknowledged output sized for the link.
    pub remote: bool,
}

/// A tab's tree over every machine it spans, with the panes filled in and each leaf naming the
/// machine running it.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewTree {
    Pane {
        daemon: DaemonId,
        pane: ViewPane,
    },
    /// A pane whose machine this window follows or is attaching, and which no part of the tab it
    /// can reach runs: a window opened while that machine was down, or one still restoring. It
    /// keeps its place, drawn as unreachable, and becomes its pane when its machine answers, so
    /// nothing else in the tab moves (MIP-8, section 7; Fencil: spanning-tab-unreachable-machine).
    /// No surface, so no keyboard and no place
    /// among [`View::places`].
    Unreachable {
        daemon: DaemonId,
        pane: PaneId,
    },
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<ViewTree>,
        second: Box<ViewTree>,
    },
}

impl ViewTree {
    pub fn visit_panes(&self, visit: &mut impl FnMut(&DaemonId, &ViewPane)) {
        match self {
            Self::Pane { daemon, pane } => visit(daemon, pane),
            Self::Split { first, second, .. } => {
                first.visit_panes(visit);
                second.visit_panes(visit);
            }
            Self::Unreachable { .. } => {}
        }
    }

    pub fn visit_panes_mut(&mut self, visit: &mut impl FnMut(&DaemonId, &mut ViewPane)) {
        match self {
            Self::Pane { daemon, pane } => visit(daemon, pane),
            Self::Split { first, second, .. } => {
                first.visit_panes_mut(visit);
                second.visit_panes_mut(visit);
            }
            Self::Unreachable { .. } => {}
        }
    }

    fn of(
        tree: &SpanNode,
        held: &impl Fn(&PaneId) -> bool,
        pane: &impl Fn(&DaemonId, &PaneId) -> ViewPane,
    ) -> ViewTree {
        match tree {
            SpanNode::Pane { pane: id, daemon } if held(id) => {
                ViewTree::Pane { daemon: daemon.clone(), pane: pane(daemon, id) }
            }
            SpanNode::Pane { pane: id, daemon } => {
                ViewTree::Unreachable { daemon: daemon.clone(), pane: id.clone() }
            }
            SpanNode::Split { axis, ratio, first, second } => ViewTree::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(ViewTree::of(first, held, pane)),
                second: Box::new(ViewTree::of(second, held, pane)),
            },
        }
    }
}

impl ViewTree {
    /// One machine's tree, every leaf its pane.
    fn own(
        node: &LayoutNode,
        daemon: &DaemonId,
        pane: &impl Fn(&DaemonId, &PaneId) -> ViewPane,
    ) -> ViewTree {
        match node {
            LayoutNode::Pane(id) => {
                ViewTree::Pane { daemon: daemon.clone(), pane: pane(daemon, id) }
            }
            LayoutNode::Split { axis, ratio, first, second } => ViewTree::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(ViewTree::own(first, daemon, pane)),
                second: Box::new(ViewTree::own(second, daemon, pane)),
            },
        }
    }
}

/// `columns(p1@laptop, x@devenv@0.5)`, as `crate::spanning::SpanNode` is written, with an
/// unreachable pane as `?x@devenv`.
impl std::fmt::Display for ViewTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ViewTree::Pane { daemon, pane } => write!(f, "{}@{daemon}", pane.id),
            ViewTree::Unreachable { daemon, pane } => write!(f, "?{pane}@{daemon}"),
            ViewTree::Split { axis, ratio, first, second } => {
                let axis = match axis {
                    SplitAxis::Columns => "columns",
                    SplitAxis::Rows => "rows",
                };
                write!(f, "{axis}({first}, {second}@{ratio})")
            }
        }
    }
}

/// One pane, as a window needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewPane {
    pub id: PaneId,
    pub zoom_selected: bool,
    pub canvas: Option<crate::canvas::CanvasInfo>,
    pub conversation: Option<GroupKey>,
    /// The socket this pane's bridge reports on, once the core has bound one.
    ///
    /// `None` means none is bound yet, and a surface built from it would have a bridge the
    /// window cannot hear from. Absent rather than empty so that a shell cannot spawn a bridge
    /// pointed at nothing and then wait for it.
    pub link_socket_path: Option<String>,

    /// How big this pane's text is, in points away from what the config file asked for.
    ///
    /// Here rather than on a message of its own, although it is chrome and not daemon truth,
    /// for the reason `RosterPane::on_screen` is resolved rather than left to the shell: a
    /// shell that had to join two messages would render a pane at the wrong size for as long
    /// as they disagreed. A surface is built from a leaf, so the size belongs on the leaf.
    ///
    /// Zero is the ordinary answer and means the size the config file named, or the one the
    /// renderer chose when it named none.
    pub font_size_offset: i32,

    /// How many times this window has replaced this pane's bridge, counting from zero.
    ///
    /// Two things the shell reads off one number. It builds a new surface whenever this
    /// changes, because a bridge is a surface's command and there is no other way to start
    /// one; and a number that is not zero says this window has had a bridge for this pane
    /// before, which is when taking the terminal over is a re-attach rather than stealing it
    /// from another window (`crate::respawn`).
    pub bridge_restarts: u32,
}

impl ViewPane {
    pub fn for_canvas(
        id: PaneId,
        canvas: crate::canvas::CanvasInfo,
        font_size_offset: i32,
    ) -> Self {
        Self {
            id,
            zoom_selected: false,
            canvas: Some(canvas),
            conversation: None,
            link_socket_path: None,
            font_size_offset,
            bridge_restarts: 0,
        }
    }

    pub fn for_conversation(id: PaneId, conversation: GroupKey) -> Self {
        Self {
            id,
            zoom_selected: false,
            canvas: None,
            conversation: Some(conversation),
            link_socket_path: None,
            font_size_offset: 0,
            bridge_restarts: 0,
        }
    }
}

impl View {
    /// What one window is showing, given a way to reach each daemon's mirror.
    ///
    /// A closure rather than a map of mirrors, because in a running app each one is behind
    /// its own lock and the caller is the only thing that knows how to hold them. A part of the
    /// tab whose daemon answers `None` is left out: it names a daemon nothing is following, so
    /// there is nothing to render and no honest thing to say about it.
    ///
    /// `pane` answers everything about one pane that the layout cannot: the socket its bridge
    /// reports on, the size somebody chose, and how many times its bridge has been replaced.
    /// One closure rather than one per field, because several of the same shape in a row is a
    /// call site nobody can check.
    ///
    /// It answers with the id it was handed. Not enforced here, because putting it back would
    /// cost a clone per pane on a path with a budget against it (`perf/baseline.json`,
    /// `view.build`) to guard a mistake that has to be made on purpose.
    ///
    /// `attaching` names the machines the window is still attaching, which have no mirror yet:
    /// their panes in a tab spanning machines are drawn unreachable in their places.
    pub fn of<'a>(
        composition: &Composition,
        mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
        attaching: impl Fn(&DaemonId) -> bool,
        daemon_socket: impl Fn(&DaemonId) -> Option<String>,
        remote: impl Fn(&DaemonId) -> bool,
        pane: impl Fn(&DaemonId, &PaneId) -> ViewPane,
    ) -> View {
        match composition.showing().and_then(|tab| composition.tab(tab)) {
            Some(tab) => {
                View::built(tab, Zoom::Resolved, mirror, attaching, daemon_socket, remote, pane)
            }
            None => View {
                tab: None,
                tree: None,
                floating: Vec::new(),
                window_floating: Vec::new(),
                zoomed: None,
                zoomed_panes: Vec::new(),
                recorded_zoom: Vec::new(),
                tab_tile_count: 0,
                keyboard: None,
                machines: Vec::new(),
                conversation: None,
                showing: BTreeSet::new(),
            },
        }
    }

    /// How any tab this window holds is arranged, whether or not it is on screen: what `of`
    /// would answer once it was shown, except that its places are the whole tree's even while it
    /// is zoomed.
    ///
    /// The tree rather than the zoomed pane, because this answers how the tab is laid out rather
    /// than what is drawn, and a zoom covers that arrangement without changing it - unzooming
    /// puts it back. `zoomed` still says which pane fills it.
    ///
    /// `None` for a tab this window does not hold. Built on request, for a caller describing the
    /// layout, and never on the path that publishes a view.
    pub fn arranged<'a>(
        composition: &Composition,
        tab: &TabId,
        mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
        attaching: impl Fn(&DaemonId) -> bool,
        daemon_socket: impl Fn(&DaemonId) -> Option<String>,
        remote: impl Fn(&DaemonId) -> bool,
        pane: impl Fn(&DaemonId, &PaneId) -> ViewPane,
    ) -> Option<View> {
        let tab = composition.tab(tab)?;
        Some(View::built(tab, Zoom::Kept, mirror, attaching, daemon_socket, remote, pane))
    }

    fn built<'a>(
        held: &ZenoTab,
        zoom: Zoom,
        mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
        attaching: impl Fn(&DaemonId) -> bool,
        daemon_socket: impl Fn(&DaemonId) -> Option<String>,
        remote: impl Fn(&DaemonId) -> bool,
        pane: impl Fn(&DaemonId, &PaneId) -> ViewPane,
    ) -> View {
        let tab = held.id.clone();
        let arranged = |region: &Region| {
            let daemon = mirror(&region.daemon)?;
            daemon.tab(&tab).filter(|layout| arranges(daemon, &tab, layout))
        };
        let keyboard = held
            .focused_region()
            .and_then(|region| Some(PaneKey::new(&region.daemon, region.pane.as_ref()?)));
        let LayoutView { tree, recorded_zoom, zoomed_panes, tab_tile_count, floating } =
            if spanning::spans(held, &mirror) {
                spanning_tree(held, &mirror, &attaching, keyboard.as_ref(), zoom, &pane)
            } else {
                held.regions()
                    .next()
                    .and_then(|region| {
                        Some(local_tree(held, region, arranged(region)?, zoom, &pane))
                    })
                    .unwrap_or_default()
            };
        let mut tiles = BTreeSet::new();
        if let Some(tree) = &tree {
            tree.visit_panes(&mut |daemon, pane| {
                tiles.insert(PaneKey::new(daemon, &pane.id));
            });
        }
        let zoomed = match zoomed_panes.as_slice() {
            [only] => tiles.iter().find(|pane| pane.pane == *only).cloned(),
            _ => None,
        };
        let mut showing = match &tree {
            Some(_) => tiles,
            None => held
                .regions()
                .filter_map(|region| Some((&region.daemon, mirror(&region.daemon)?)))
                .flat_map(|(daemon, held)| {
                    held.panes_in_tab(&tab).map(move |pane| PaneKey::new(daemon, &pane.id))
                })
                .collect(),
        };
        for float in &floating {
            if float.minimized || float.pane.is_none() {
                showing.remove(&float.key);
            } else {
                showing.insert(float.key.clone());
            }
        }
        let keyboard = keyboard.filter(|key| showing.contains(key));
        let mut machines: Vec<ViewMachine> = Vec::new();
        for region in held.regions() {
            if mirror(&region.daemon).is_some()
                && machines.iter().all(|machine| machine.daemon != region.daemon)
            {
                machines.push(ViewMachine {
                    daemon: region.daemon.clone(),
                    socket: daemon_socket(&region.daemon),
                    remote: remote(&region.daemon),
                });
            }
        }
        let conversation = keyboard
            .as_ref()
            .filter(|key| {
                mirror(&key.daemon)
                    .and_then(|held| held.pane(&key.pane))
                    .is_some_and(|record| record.kind.conversation().is_some())
            })
            .and_then(|key| pane(&key.daemon, &key.pane).conversation)
            .filter(|group| !group.daemon.as_str().is_empty());
        View {
            tab: Some(tab),
            tree,
            floating,
            window_floating: Vec::new(),
            zoomed,
            zoomed_panes,
            recorded_zoom,
            tab_tile_count,
            keyboard,
            machines,
            conversation,
            showing,
        }
    }

    /// Every pane this window has on screen, named by its daemon.
    ///
    /// Two things read it and they are the same question: what a row in the agent list says
    /// about a pane, and what seen-ness is answered against - a pane nobody is showing cannot
    /// have been seen, however focused the window is.
    ///
    /// This used to be read off the published trees, and that is the bug it is written down for.
    /// A tree is how a tab's panes are arranged; it is not which panes exist, and it goes absent
    /// for reasons that have nothing to do with what is drawn - a tab whose arrangement has not
    /// arrived, and a tree the daemon has contradicted since. A window in either state is still
    /// drawing the panes it had, and reported every one of them hidden, which is a pane painting
    /// frames and telling an agent that it needs surfacing.
    /// This view with the window's own floating panes over it, which a tab switch leaves
    /// where they are. `keyboard` is the one of them the window's keyboard is on, if any: it
    /// takes the keyboard from the tab's pane while it is on screen.
    #[must_use]
    pub fn floating_over_window(
        mut self,
        floats: &[super::workspace::WindowFloat],
        keyboard: Option<&PaneKey>,
        machine: impl Fn(&DaemonId) -> ViewMachine,
        pane: impl Fn(&DaemonId, &PaneId) -> ViewPane,
    ) -> View {
        for float in floats {
            let shown = pane(&float.pane.daemon, &float.pane.pane);
            if self.machines.iter().all(|held| held.daemon != float.pane.daemon) {
                self.machines.push(machine(&float.pane.daemon));
            }
            if float.minimized {
                self.showing.remove(&float.pane);
            } else {
                self.showing.insert(float.pane.clone());
            }
            if keyboard == Some(&float.pane) && !float.minimized {
                self.keyboard = Some(float.pane.clone());
                self.conversation =
                    shown.conversation.clone().filter(|group| !group.daemon.as_str().is_empty());
            }
            self.window_floating.push(ViewFloat {
                key: float.pane.clone(),
                pane: Some(shown),
                bounds: float.bounds,
                minimized: float.minimized,
            });
        }
        self
    }

    pub fn showing(&self) -> &BTreeSet<PaneKey> {
        &self.showing
    }

    /// Where the keyboard lands after stepping one pane.
    ///
    /// Reading order across the tab's whole tree, not within one machine's panes: a laptop pane
    /// beside a devenv pane is one thing to a person looking at them, and a step that stopped at
    /// a machine's edge would leave panes no keystroke could reach. It wraps, because a window has no edge to
    /// bump against and a step that silently did nothing is indistinguishable from a dead key.
    ///
    /// Here rather than in the shell because it is a decision, and because the CLI and the
    /// agent-facing API ask for it in the same words. Here rather than on [`Composition`]
    /// because the order is the tab's tree, and composition holds no tree - it is daemon truth
    /// (`architecture.md`, one action path).
    pub fn step(&self, direction: Step) -> Option<PaneKey> {
        if let Some(axis) = direction.axis() {
            return self.neighbour(axis, direction.towards_start());
        }
        let order: Vec<PaneKey> = self.places().into_iter().map(|(pane, _)| pane).collect();
        let at = self
            .keyboard
            .as_ref()
            .and_then(|keyboard| order.iter().position(|pane| pane == keyboard));
        match at {
            Some(at) => {
                // Only the two ordinal steps reach here; the four directions returned above.
                let step = match direction {
                    Step::Previous => order.len().checked_sub(1)?,
                    _ => 1,
                };
                order.get((at + step) % order.len()).cloned()
            }
            // The keyboard is on a pane no tree names, which is an ordinary moment rather
            // than a bug: a tab mid-split publishes its panes and its tree separately. A step
            // from nowhere goes to the end it came from rather than refusing.
            None => match direction {
                Step::Previous => order.last().cloned(),
                _ => order.first().cloned(),
            },
        }
    }

    /// The pane in a given direction from the one with the keyboard.
    ///
    /// Geometric rather than a walk up the tree, and that is the decision worth recording.
    /// Walking up to the first ancestor split on the matching axis and back down the near
    /// side is cheaper and disagrees with the screen: on a perpendicular split it has to pick
    /// a child by position in the tree rather than by where it actually is, so in any
    /// arrangement that is not symmetric it lands somewhere the user did not point at.
    ///
    /// The ratios are already here, and the tab is one tree over every machine it spans, so the
    /// whole window is one normalized space and the honest answer is a rectangle comparison. Asking the daemon was the other option and was rejected:
    /// `BackendChannel::submit` is write-only by design, and every future backend would owe
    /// us a read to answer a question about an arrangement Zeno is already holding.
    ///
    /// A candidate has to be on the far side and overlap the source across the direction of
    /// travel, so nothing diagonal is reachable in one move. That is deliberate: next and
    /// previous already reach every pane and wrap, so this one can afford to be predictable
    /// instead. It does not wrap either - falling off the edge of a window and reappearing on
    /// the other side is disorienting in a way stepping through an order is not.
    fn neighbour(&self, axis: Axis, towards_start: bool) -> Option<PaneKey> {
        let places = self.places();
        let keyboard = self.keyboard.as_ref()?;
        let from = places.iter().find(|(pane, _)| pane == keyboard).map(|(_, rect)| *rect)?;

        places
            .iter()
            .enumerate()
            .filter(|(_, (pane, _))| pane != keyboard)
            .filter_map(|(index, (pane, rect))| {
                let gap = from.gap_to(*rect, axis, towards_start)?;
                let overlap = from.overlap(*rect, axis.across())?;
                Some((gap, overlap, index, pane.clone()))
            })
            // Nearest first; then the one sharing the most edge with where the keyboard was,
            // which is what "straight on" means when two panes are the same distance away.
            // Reading order last, so the answer is the same every time rather than whichever
            // pane the tree happened to yield first.
            .min_by(|left, right| {
                left.0
                    .total_cmp(&right.0)
                    .then(right.1.total_cmp(&left.1))
                    .then(left.2.cmp(&right.2))
            })
            .map(|(_, _, _, found)| found)
    }

    /// Where every pane on screen sits, as fractions of the tab, in reading order: the one pane
    /// filling a zoomed tab while it is drawn that way, and the whole tree otherwise.
    ///
    /// Normalized rather than in points, because the core has no window and needs none: which
    /// pane is to the left of which is the same answer at any size.
    ///
    /// Public because `zeno window` answers with it, and that is the same question the four
    /// directional moves ask: an agent arranging a window has no eyes, and the shares each pane
    /// ended up with are what tells it whether a resize landed. One answer for both, rather than
    /// a second walk of the same tree that could disagree with what the keyboard does.
    pub fn places(&self) -> Vec<(PaneKey, Rect)> {
        let whole = Rect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 };
        let mut places = self.tree.as_ref().map(|tree| places_in(tree, whole)).unwrap_or_default();
        places.extend(
            self.floating
                .iter()
                .chain(&self.window_floating)
                .filter(|float| !float.minimized && float.pane.is_some())
                .map(|float| {
                    let bounds = float.bounds;
                    (
                        float.key.clone(),
                        Rect {
                            x: bounds.x_fraction,
                            y: bounds.y_fraction,
                            width: bounds.width_fraction,
                            height: bounds.height_fraction,
                        },
                    )
                }),
        );
        places
    }
}

/// A tab spanning machines as a window draws it: the merge of its copies, with each pane no part
/// this window holds runs drawn unreachable in its place when the window follows or is attaching
/// its machine and left out when it does not ([`spanning::drawable`]), and the pane filling it
/// when it is zoomed.
#[derive(Default)]
struct LayoutView {
    tree: Option<ViewTree>,
    recorded_zoom: Vec<PaneId>,
    zoomed_panes: Vec<PaneId>,
    tab_tile_count: usize,
    floating: Vec<ViewFloat>,
}

fn local_tree(
    held: &ZenoTab,
    region: &Region,
    layout: &Tab,
    zoom: Zoom,
    pane: &impl Fn(&DaemonId, &PaneId) -> ViewPane,
) -> LayoutView {
    let daemon = &region.daemon;
    let mut view = LayoutView {
        floating: layout
            .copy
            .floating
            .iter()
            .filter(|float| float.daemon.is_none())
            .map(|float| ViewFloat::of(float, daemon, Some(pane(daemon, &float.pane))))
            .collect(),
        ..LayoutView::default()
    };
    if let Some(root) = &layout.root {
        let tiles = root.panes();
        let effective = held.zoom_focus.zoom_filling(&layout.zoomed, region.pane.as_ref(), &tiles);
        let drawn = (zoom == Zoom::Resolved && !effective.is_empty())
            .then(|| root.drawn(&|pane| effective.contains(pane)))
            .flatten();
        view.tree = Some(ViewTree::own(drawn.as_ref().unwrap_or(root), daemon, pane));
        view.recorded_zoom.clone_from(&layout.zoomed);
        view.zoomed_panes = effective;
        view.tab_tile_count = tiles.len();
    }
    view
}

fn spanning_tree<'a>(
    held: &ZenoTab,
    mirror: &impl Fn(&DaemonId) -> Option<&'a Mirror>,
    attaching: &impl Fn(&DaemonId) -> bool,
    keyboard: Option<&PaneKey>,
    zoom: Zoom,
    pane: &impl Fn(&DaemonId, &PaneId) -> ViewPane,
) -> LayoutView {
    let (parts, settled) = spanning::parts_of(held, mirror, |_| false, |_| false, attaching);
    let Some(merged) = spanning::merge(&parts, &settled) else { return LayoutView::default() };
    let ran = |pane: &PaneId| spanning::held(&parts, pane);
    let tiles: Vec<_> =
        merged.tree.iter().flat_map(SpanNode::leaves).map(|(pane, _)| pane).collect();
    let recorded_zoom = if parts.iter().any(|part| part.generation > 0) {
        merged.zoomed
    } else {
        held.focused_region()
            .and_then(|region| Some(mirror(&region.daemon)?.tab(&held.id)?.zoomed.clone()))
            .unwrap_or_default()
    };
    let recorded_zoom = spanning::live_zoom(recorded_zoom, &parts, mirror);
    let drawable = merged
        .tree
        .as_ref()
        .map(|tree| spanning::drawable(tree, &parts, &settled))
        .unwrap_or_default();
    let focus_for_zoom =
        keyboard.filter(|_| recorded_zoom.iter().any(|pane| drawable.contains(pane)));
    let effective =
        held.zoom_focus.zoom_filling(&recorded_zoom, focus_for_zoom.map(|key| &key.pane), &tiles);
    let drawn = merged.tree.as_ref().and_then(|tree| {
        let restrict =
            zoom == Zoom::Resolved && effective.iter().any(|pane| drawable.contains(pane));
        spanning::drawn(tree, &|pane| {
            drawable.contains(pane) && (!restrict || effective.contains(pane))
        })
    });
    let floating = merged
        .floating
        .iter()
        .filter_map(|float| {
            let held = ran(&float.pane);
            if held || settled.contains_key(&float.daemon) {
                Some(ViewFloat::of(
                    float,
                    &float.daemon,
                    held.then(|| pane(&float.daemon, &float.pane)),
                ))
            } else {
                None
            }
        })
        .collect();
    LayoutView {
        tree: drawn.map(|drawn| ViewTree::of(&drawn, &ran, pane)),
        recorded_zoom,
        zoomed_panes: effective,
        tab_tile_count: tiles.len(),
        floating,
    }
}

/// Whether a zoomed tab is placed as the one pane filling it, or kept as its whole tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zoom {
    Resolved,
    Kept,
}

/// Which way a rectangle is being measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    fn across(self) -> Axis {
        match self {
            Axis::Horizontal => Axis::Vertical,
            Axis::Vertical => Axis::Horizontal,
        }
    }
}

/// A pane's place in the window, as fractions of it.
///
/// Fractions and never points, on the rule the whole backend contract follows: a layout is
/// proportions, and a daemon publishes a tree of ratios rather than rectangles, because cells
/// on its side would describe a grid that is nobody's window (`architecture.md`, the
/// vocabulary). `x` and `y` are from the window's top
/// left, and the tab is one tree over every machine it spans - so two panes on two machines are
/// measured in one space, which is the only way "which of these is wider" has an answer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// How close two rectangles have to be before they count as touching.
///
/// Every number here is arrived at by dividing, so two edges that are the same line come out
/// a few bits apart. Small enough that no real arrangement is inside it: a window would have
/// to hold ten thousand panes across before two of them were this close by accident.
const TOUCHING: f32 = 1e-4;

impl Rect {
    fn span(self, axis: Axis) -> (f32, f32) {
        match axis {
            Axis::Horizontal => (self.x, self.x + self.width),
            Axis::Vertical => (self.y, self.y + self.height),
        }
    }

    /// The distance to a rectangle lying in the given direction, or `None` if it does not.
    fn gap_to(self, other: Rect, axis: Axis, towards_start: bool) -> Option<f32> {
        let (start, end) = self.span(axis);
        let (other_start, other_end) = other.span(axis);
        let gap = if towards_start { start - other_end } else { other_start - end };
        (gap >= -TOUCHING).then_some(gap.max(0.0))
    }

    /// How much of an edge two rectangles share, or `None` when they share none.
    fn overlap(self, other: Rect, axis: Axis) -> Option<f32> {
        let (start, end) = self.span(axis);
        let (other_start, other_end) = other.span(axis);
        let shared = end.min(other_end) - start.max(other_start);
        (shared > TOUCHING).then_some(shared)
    }
}

/// Cuts a rectangle up the way a tree says, down to one rectangle per pane.
///
/// Public for a tree no window holds: with no window answering, `zeno window --layout` places
/// a daemon's panes in their tab with this, so its fractions are the window's own arithmetic
/// rather than a copy of it.
pub fn places_in(root: &ViewTree, rect: Rect) -> Vec<(PaneKey, Rect)> {
    let mut found = Vec::new();
    place(root, rect, &mut found);
    found
}

fn place(node: &ViewTree, rect: Rect, found: &mut Vec<(PaneKey, Rect)>) {
    match node {
        ViewTree::Pane { daemon, pane } => found.push((PaneKey::new(daemon, &pane.id), rect)),
        ViewTree::Unreachable { .. } => {}
        ViewTree::Split { axis, ratio, first, second } => {
            // A ratio is a backend's number and is not this core's to trust. An unusable one
            // splits evenly rather than collapsing a pane to nothing, on the same terms as
            // the shell's own geometry.
            let ratio = if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 0.5 };
            match axis {
                SplitAxis::Columns => {
                    let width = rect.width * ratio;
                    place(first, Rect { width, ..rect }, found);
                    let beyond = Rect { x: rect.x + width, width: rect.width - width, ..rect };
                    place(second, beyond, found);
                }
                SplitAxis::Rows => {
                    let height = rect.height * ratio;
                    place(first, Rect { height, ..rect }, found);
                    let beyond = Rect { y: rect.y + height, height: rect.height - height, ..rect };
                    place(second, beyond, found);
                }
            }
        }
    }
}

/// Which way a step through the window's panes goes.
///
/// Two kinds in one word, deliberately. Next and previous walk the reading order and wrap, so
/// between them they reach every pane - that is what makes them the guarantee. The four
/// directions are geometric and do not wrap, so they can be predictable instead: they go where
/// the user pointed or nowhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Next,
    Previous,
    Left,
    Right,
    Up,
    Down,
}

impl Step {
    pub fn parse(name: &str) -> Option<Step> {
        match name {
            "next" => Some(Step::Next),
            "previous" => Some(Step::Previous),
            "left" => Some(Step::Left),
            "right" => Some(Step::Right),
            "up" => Some(Step::Up),
            "down" => Some(Step::Down),
            _ => None,
        }
    }

    /// Every step there is, so a test can assert nothing has been left unspelled.
    pub const ALL: [Step; 6] =
        [Step::Next, Step::Previous, Step::Left, Step::Right, Step::Up, Step::Down];

    pub fn as_str(self) -> &'static str {
        match self {
            Step::Next => "next",
            Step::Previous => "previous",
            Step::Left => "left",
            Step::Right => "right",
            Step::Up => "up",
            Step::Down => "down",
        }
    }

    /// The axis a direction travels along, or `None` for the two that walk an order instead.
    fn axis(self) -> Option<Axis> {
        match self {
            Step::Left | Step::Right => Some(Axis::Horizontal),
            Step::Up | Step::Down => Some(Axis::Vertical),
            Step::Next | Step::Previous => None,
        }
    }

    fn towards_start(self) -> bool {
        matches!(self, Step::Left | Step::Up)
    }
}

/// Whether a tab's tree describes the panes that tab actually holds.
///
/// A pane moving between two tabs changes both trees, in two events: between them the pane is
/// named by the tree it now sits in and still counted in the tab it left, so that tab's tree
/// names fewer panes than it holds.
///
/// A tree that disagrees is withheld rather than repaired. Repairing it means inventing a
/// place to put a pane no daemon put anywhere, and rendering it as it stands means dropping
/// every pane it omits - which costs those panes their surfaces and, with them, the bridges
/// that feed them. Withholding is a state the shell already understands and already has the
/// right answer to: it leaves what it is showing alone, and the real tree arrives on its own
/// event a moment later.
fn arranges(mirror: &Mirror, tab: &TabId, layout: &Tab) -> bool {
    let mut arranged = layout.local_members();
    arranged.sort_unstable();
    let mut held: Vec<&PaneId> = mirror.panes_in_tab(tab).map(|pane| &pane.id).collect();
    held.sort_unstable();
    arranged == held
}
