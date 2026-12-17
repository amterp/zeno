//! One tree over a tab that spans machines, merged from the copy each machine keeps (MIP-8, Fencil:
//! spanning-tab-replicated-tree-with-foreign-leaves, spanning-tab-merge-and-window-writes).
//!
//! Every daemon holding a part of a tab keeps the whole tab's tree, with the panes on other
//! machines as foreign leaves it never runs. No daemon knows another exists, so only a window
//! sees every copy, and this is where it decides what they add up to: start from the copy a
//! window wrote last, drop a pane only on its own machine's word, add a pane a machine holds
//! that the tree lacks where that machine's copy put it, and say which copies to write back.
//!
//! Pure: copies, generations and what each machine holds in, a tree and the writes out. The seam
//! reads them out of its mirrors and sends the writes; the view draws the tree.

use std::collections::{BTreeMap, BTreeSet};

use crate::composition::{DaemonId, ZenoTab};
use crate::equalize::{self, Evenly};
use crate::floating::{self, Bounds, FloatingPane, TileLocation};
use crate::intent::{Branch, Side};
use crate::mirror::Mirror;
use crate::mirror::backend::{CopyLayout, CopyNode, Health, LayoutNode, PaneId, SplitAxis};
use crate::resize;
use crate::zoom::{normalize_zoom, swap_zoomed};

/// A tab's tree over every machine it spans, each leaf naming the machine running its pane.
#[derive(Debug, Clone, PartialEq)]
pub enum SpanNode {
    Pane { pane: PaneId, daemon: DaemonId },
    Split { axis: SplitAxis, ratio: f32, first: Box<SpanNode>, second: Box<SpanNode> },
}

/// One machine's part of a tab, as its mirror holds it.
#[derive(Debug, Clone)]
pub struct Part {
    pub daemon: DaemonId,
    pub copy: CopyLayout,
    pub zoomed: Vec<PaneId>,
    pub generation: u64,
    pub local_float_revision: u64,
    /// The panes this machine holds in the tab.
    pub holds: BTreeSet<PaneId>,
    /// Its share of the tab's width, as the window's region for it has it: what a tab no window
    /// has written yet is arranged by.
    pub weight: f32,
    /// Whether this machine can be written to: it answers, has finished restoring what it saved,
    /// and speaks a protocol that knows a spanning tree.
    pub writable: bool,
    pub supports_floats: bool,
}

/// What the copies add up to.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    pub tree: Option<SpanNode>,
    pub floating: Vec<FloatingPane<DaemonId>>,
    pub zoomed: Vec<PaneId>,
    float_edits: BTreeMap<PaneId, u64>,
    /// The copies to write, so that every writable part holds `tree`.
    pub writes: Vec<Write>,
}

/// One part's copy, as the merged tree has it.
#[derive(Debug, Clone, PartialEq)]
pub struct Write {
    pub daemon: DaemonId,
    pub layout: CopyLayout,
    pub zoomed: Vec<PaneId>,
    pub generation: u64,
    pub based_on: u64,
    pub based_on_local_float_revision: u64,
}

/// Whether a tab spans machines: it has a part on more than one, or its one part keeps panes on
/// another. A tab that does not is its one machine's tree, with nothing to merge and nothing to
/// write, which is how nearly every tab is, so this is asked before its parts are read.
pub fn spans<'a>(tab: &ZenoTab, mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>) -> bool {
    let mut regions = tab.regions();
    let Some(first) = regions.next() else { return false };
    regions.next().is_some()
        || mirror(&first.daemon)
            .and_then(|held| held.tab(&tab.id))
            .is_some_and(|layout| layout.copy.has_foreign())
}

/// A tab's parts as a window's mirrors hold them, in the order its regions sit, with which
/// machines have said all they are going to about their panes: connected, finished restoring,
/// and not stopping, so a pane they do not hold is one they do not have. A stopping daemon
/// closes every pane it holds and brings them back on its next run, and a merge that took
/// those closes at their word would drop the panes from every other machine's copy.
///
/// A machine whose mirror holds the tab, where the tab has no region onto it yet, has not
/// said either: a mirror moves on before the window reconciles what it heard, and its part of
/// the tab, with the panes it holds there, is not among the parts until then. `writable` says which machines
/// speak a protocol that holds a spanning tree.
///
/// A machine the window is still attaching, which has no mirror yet, has not said either, and
/// `attaching` names it: the window expects it, so its panes are drawn as unreachable
/// ([`drawable`]) rather than left out as those of a machine the window does not follow.
pub fn parts_of<'a>(
    tab: &ZenoTab,
    mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
    writable: impl Fn(&DaemonId) -> bool,
    supports_floats: impl Fn(&DaemonId) -> bool,
    attaching: impl Fn(&DaemonId) -> bool,
) -> (Vec<Part>, BTreeMap<DaemonId, bool>) {
    let mut parts = Vec::new();
    let mut said = BTreeMap::new();
    for region in tab.regions() {
        let Some(held) = mirror(&region.daemon) else { continue };
        said.insert(region.daemon.clone(), held.is_complete());
        let Some(layout) = held.tab(&tab.id) else { continue };
        for foreign in machines_in(&layout.copy) {
            if tab.daemons().any(|part| *part == foreign) {
                continue;
            }
            match mirror(&foreign) {
                Some(other) => {
                    said.insert(foreign, other.is_complete() && other.tab(&tab.id).is_none());
                }
                None if attaching(&foreign) => {
                    said.insert(foreign, false);
                }
                None => {}
            }
        }
        parts.push(Part {
            daemon: region.daemon.clone(),
            copy: layout.copy.clone(),
            zoomed: layout.copy_zoomed.clone(),
            generation: layout.layout_generation,
            local_float_revision: layout.local_float_revision,
            holds: held.panes_in_tab(&tab.id).map(|pane| pane.id.clone()).collect(),
            weight: region.weight,
            writable: held.is_complete() && writable(&region.daemon),
            supports_floats: supports_floats(&region.daemon),
        });
    }
    (parts, said)
}

pub fn machines_in(copy: &CopyLayout) -> impl Iterator<Item = DaemonId> + '_ {
    foreign_panes(copy).map(|(_, daemon)| daemon)
}

pub fn foreign_panes(copy: &CopyLayout) -> impl Iterator<Item = (&PaneId, DaemonId)> + '_ {
    copy.root.iter().flat_map(foreign_tiles).chain(
        copy.floating
            .iter()
            .filter_map(|float| Some((&float.pane, DaemonId::new(float.daemon.as_deref()?)))),
    )
}

fn foreign_tiles(copy: &CopyNode) -> Vec<(&PaneId, DaemonId)> {
    match copy {
        CopyNode::Own(_) => Vec::new(),
        CopyNode::Foreign { pane, daemon } => vec![(pane, DaemonId::new(daemon))],
        CopyNode::Split { first, second, .. } => {
            let mut tiles = foreign_tiles(first);
            tiles.extend(foreign_tiles(second));
            tiles
        }
    }
}

/// Merges a tab's parts, in the order the window's regions for them sit. `settled` says, for
/// every machine the window knows, whether it is connected and has finished restoring: a leaf is
/// dropped only when its machine is settled and does not hold its pane.
///
/// A tab whose copies no window has written - every generation zero - starts from its parts side
/// by side, at their regions' weights, which is how a window drew it before this, and is written
/// to every part that can take it, at generation one (MIP-8, section 9).
///
/// `None` for a tab with no parts.
pub fn merge(parts: &[Part], settled: &BTreeMap<DaemonId, bool>) -> Option<Merged> {
    let written = parts.iter().map(|part| part.generation).max()?;
    let current = newest(parts);
    let (tree, zoomed) = if written == 0 {
        side_by_side(parts)
    } else {
        (
            current.copy.root.as_ref().map(|root| spanned(root, &current.daemon)),
            current.zoomed.clone(),
        )
    };
    let holder = |pane: &PaneId| {
        parts.iter().find(|part| part.holds.contains(pane)).map(|part| part.daemon.clone())
    };
    let mut tree = tree.and_then(|tree| pruned(tree, &holder, settled));
    let mut floating = Vec::new();
    for float in &current.copy.floating {
        let recorded =
            float.daemon.as_deref().map_or_else(|| current.daemon.clone(), DaemonId::new);
        if let Some(daemon) = holder(&float.pane)
            .or_else(|| (settled.get(&recorded) != Some(&true)).then_some(recorded))
        {
            floating.push(float.with_daemon(daemon));
        }
    }
    let mut tiled: BTreeSet<PaneId> =
        tree.iter().flat_map(SpanNode::leaves).map(|(pane, _)| pane.clone()).collect();
    let mut named = tiled.clone();
    named.extend(floating.iter().map(|float| float.pane.clone()));
    for part in parts {
        for pane in panes_of(&part.copy) {
            if part.holds.contains(pane) && named.insert(pane.clone()) {
                if let Some(float) = part.copy.floating.iter().find(|float| &float.pane == pane) {
                    floating.push(float.with_daemon(part.daemon.clone()));
                } else {
                    tree = Some(added(tree, pane, part, &tiled));
                    tiled.insert(pane.clone());
                }
            }
        }
    }
    if tree.is_none() && floating.is_empty() {
        return None;
    }
    let mut merged = Merged {
        tree,
        floating,
        zoomed,
        float_edits: current.copy.float_edits.clone(),
        writes: Vec::new(),
    };
    merged.keep_local_edits(parts);
    merged.normalize_zoom();
    let mut edits = std::mem::take(&mut merged.float_edits);
    edits.retain(|pane, _| merged.names(pane));
    merged.float_edits = edits;
    merged.writes = writes(parts, &merged, written);
    Some(merged)
}

/// The copy a window wrote last. On a tie use the lowest held pane id so machine aliases
/// cannot change the result.
fn newest(parts: &[Part]) -> &Part {
    parts
        .iter()
        .max_by(|one, other| {
            one.generation.cmp(&other.generation).then_with(|| match (lowest(one), lowest(other)) {
                (Some(one), Some(other)) => other.cmp(one),
                (one, other) => one.is_some().cmp(&other.is_some()),
            })
        })
        .expect("merge is given at least one part")
}

fn lowest(part: &Part) -> Option<&PaneId> {
    panes_of(&part.copy).into_iter().filter(|pane| part.holds.contains(*pane)).min()
}

fn side_by_side(parts: &[Part]) -> (Option<SpanNode>, Vec<PaneId>) {
    let mut tiles = parts
        .iter()
        .rev()
        .filter_map(|part| Some((part, spanned(part.copy.root.as_ref()?, &part.daemon))));
    let tree = tiles.next().map(|(last, mut tree)| {
        let mut after = last.weight;
        for (part, first) in tiles {
            let ratio = part.weight / (part.weight + after);
            tree = SpanNode::Split {
                axis: SplitAxis::Columns,
                ratio: if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 { ratio } else { 0.5 },
                first: Box::new(first),
                second: Box::new(tree),
            };
            after += part.weight;
        }
        tree
    });
    let zoomed = parts
        .iter()
        .find(|part| !part.zoomed.is_empty())
        .map(|part| part.zoomed.clone())
        .unwrap_or_default();
    (tree, zoomed)
}

/// Whether `arriving`, a machine's part of a tab that the window is about to take into it, was
/// taken out of the tab while that machine could not be reached: the newest copy among the
/// tab's other parts was written after `arriving`'s, and every pane it names is one of theirs.
/// Only a window drops every pane of a machine from a tree - Remove from Tab, or the machine
/// taken out of the config - so that part goes into a tab of its own rather than back into this
/// one (MIP-8, section 7; Fencil: spanning-tab-departed-machine).
///
/// Cautious on purpose: a pane the newer copy names that no other part runs may be one of this
/// machine's, closed and replaced while apart, and the name the copy gives its machine is only
/// the writing window's, so that is never read as a removal, though it may be a pane on a third
/// machine that is down. Moving panes nobody removed into a new tab is the worse mistake; the
/// window that removed them remembers them anyway. A tab whose copies no window has written yet
/// is never newer. Only for a part that can hold a spanning tree: an older machine's copy is
/// never written, so it is always behind.
pub fn departed(arriving: &Part, others: &[Part]) -> bool {
    if arriving.holds.is_empty() || !arriving.writable {
        return false;
    }
    let Some(newest) = others.iter().max_by_key(|part| part.generation) else { return false };
    newest.generation > arriving.generation
        && panes_of(&newest.copy).into_iter().all(|pane| held(others, pane))
}

/// The panes of a merged `tree` a window draws: those a part holds, and those whose machine the
/// window follows or is attaching but which no part holds, which it draws as unreachable in
/// their places (MIP-8, section 7; Fencil: spanning-tab-unreachable-machine). A pane whose machine
/// the window does not follow at all is
/// left out, as a window attached to only some of a tab's machines leaves it.
pub fn drawable(
    tree: &SpanNode,
    parts: &[Part],
    settled: &BTreeMap<DaemonId, bool>,
) -> BTreeSet<PaneId> {
    tree.leaves()
        .into_iter()
        .filter(|(pane, daemon)| held(parts, pane) || settled.contains_key(*daemon))
        .map(|(pane, _)| pane.clone())
        .collect()
}

/// The zoom a window draws and toggles from: `zoomed`, or none when every pane it fills is run
/// by a part whose machine's connection is down.
///
/// A mirror keeps what its daemon last said while the connection is down, zoom included, so a
/// zoom recorded there would otherwise fill the tab with a pane drawn unreachable and hide every
/// machine still answering, and an unzoom would be sent to the daemon that cannot take it (kan
/// a_2cbxInJnk). The zoom comes back with the connection. A pane no part runs is left to
/// [`drawable`], as before.
pub fn live_zoom<'a>(
    zoomed: Vec<PaneId>,
    parts: &[Part],
    mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
) -> Vec<PaneId> {
    let lost = |pane: &PaneId| {
        parts
            .iter()
            .filter(|part| part.holds.contains(pane))
            .all(|part| mirror(&part.daemon).is_none_or(|held| held.health() != Health::Connected))
    };
    if zoomed.iter().all(|pane| held(parts, pane) && lost(pane)) { Vec::new() } else { zoomed }
}

/// Whether some part of the tab runs `pane`: a pane the window can draw a surface for, rather
/// than one it can only say is unreachable.
pub fn held(parts: &[Part], pane: &PaneId) -> bool {
    parts.iter().any(|part| part.holds.contains(pane))
}

/// `tree` without the panes `held` says no, each split left with one child giving way to that
/// child: the tree a window draws when `held` answers [`drawable`]. `None` when it says no to
/// every pane.
pub fn drawn(tree: &SpanNode, held: &impl Fn(&PaneId) -> bool) -> Option<SpanNode> {
    match tree {
        SpanNode::Pane { pane, .. } => held(pane).then(|| tree.clone()),
        SpanNode::Split { axis, ratio, first, second } => {
            match (drawn(first, held), drawn(second, held)) {
                (Some(first), Some(second)) => Some(SpanNode::Split {
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            }
        }
    }
}

/// The way down `tree` to the split a window drew at `path` in [`drawn`]'s tree of it: a split
/// it did not draw, because one side holds nothing it runs, takes no turn of `path`.
fn whole_path(
    tree: &SpanNode,
    path: &[Branch],
    held: &impl Fn(&PaneId) -> bool,
) -> Option<Vec<Branch>> {
    let SpanNode::Split { first, second, .. } = tree else { return None };
    let drawing = |node: &SpanNode| node.leaves().into_iter().any(|(pane, _)| held(pane));
    let (branch, child, rest) = match (drawing(first), drawing(second)) {
        (true, true) => match path.split_first() {
            None => return Some(Vec::new()),
            Some((Branch::First, rest)) => (Branch::First, first, rest),
            Some((Branch::Second, rest)) => (Branch::Second, second, rest),
        },
        (true, false) => (Branch::First, first, path),
        (false, true) => (Branch::Second, second, path),
        (false, false) => return None,
    };
    let mut way = whole_path(child, rest, held)?;
    way.insert(0, branch);
    Some(way)
}

/// Which line a divider a window drew in a tab no window has written is, by the turns down to it
/// in that tab's tree, its parts side by side in region order: the column between a part and the
/// parts after it, which is the window's own region weights, or a split inside one part, which is
/// that part's own tree. How a tab whose machines are all too old to hold a spanning tree is
/// arranged (MIP-8, section 9). `None` for a path that names no split there.
pub fn side_by_side_divider(parts: &[Part], path: &[Branch]) -> Option<Divider> {
    let within = |part: &Part, path: &[Branch]| {
        part.copy
            .root
            .as_ref()
            .is_some_and(|root| splits_at(root, path))
            .then(|| Divider::Within { daemon: part.daemon.clone(), path: path.to_vec() })
    };
    let mut rest = path;
    let mut tiles = parts.iter().filter(|part| part.copy.root.is_some()).peekable();
    while let Some(part) = tiles.next() {
        if tiles.peek().is_none() {
            return within(part, rest);
        }
        match rest.split_first() {
            None => return Some(Divider::Column { left: part.daemon.clone() }),
            Some((Branch::First, inner)) => return within(part, inner),
            Some((Branch::Second, further)) => rest = further,
        }
    }
    None
}

fn splits_at(copy: &CopyNode, path: &[Branch]) -> bool {
    match (copy, path.split_first()) {
        (CopyNode::Split { .. }, None) => true,
        (CopyNode::Split { first, .. }, Some((Branch::First, rest))) => splits_at(first, rest),
        (CopyNode::Split { second, .. }, Some((Branch::Second, rest))) => splits_at(second, rest),
        _ => false,
    }
}

/// A divider in a tab drawn as its parts side by side.
#[derive(Debug, Clone, PartialEq)]
pub enum Divider {
    /// The line between the part on `left` and every part after it.
    Column { left: DaemonId },
    /// A split at `path` in the tree of the part on `daemon`.
    Within { daemon: DaemonId, path: Vec<Branch> },
}

/// A copy with every leaf naming its machine: its own daemon's for its own panes, and the name
/// the copy was written with for another machine's.
fn spanned(copy: &CopyNode, daemon: &DaemonId) -> SpanNode {
    match copy {
        CopyNode::Own(pane) => SpanNode::Pane { pane: pane.clone(), daemon: daemon.clone() },
        CopyNode::Foreign { pane, daemon } => {
            SpanNode::Pane { pane: pane.clone(), daemon: DaemonId::new(daemon) }
        }
        CopyNode::Split { axis, ratio, first, second } => SpanNode::Split {
            axis: *axis,
            ratio: *ratio,
            first: Box::new(spanned(first, daemon)),
            second: Box::new(spanned(second, daemon)),
        },
    }
}

/// The tree without the leaves whose machine has said it does not hold their pane, each kept
/// leaf naming the machine that does hold it. A name a copy was written with is only the
/// writing window's, so the machine found holding a pane wins over it.
fn pruned(
    tree: SpanNode,
    holder: &impl Fn(&PaneId) -> Option<DaemonId>,
    settled: &BTreeMap<DaemonId, bool>,
) -> Option<SpanNode> {
    match tree {
        SpanNode::Pane { pane, daemon } => match holder(&pane) {
            Some(holder) => Some(SpanNode::Pane { pane, daemon: holder }),
            None if settled.get(&daemon) == Some(&true) => None,
            None => Some(SpanNode::Pane { pane, daemon }),
        },
        SpanNode::Split { axis, ratio, first, second } => {
            match (pruned(*first, holder, settled), pruned(*second, holder, settled)) {
                (Some(first), Some(second)) => Some(SpanNode::Split {
                    axis,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            }
        }
    }
}

/// `tree`, whose panes are `named`, with `pane` where `part`'s copy put it: beside the first pane
/// of its sibling that the tree names, on the same side and at the same share. Else a column at
/// the right, as wide as each pane would be if they were all columns.
fn added(tree: Option<SpanNode>, pane: &PaneId, part: &Part, named: &BTreeSet<PaneId>) -> SpanNode {
    let leaf = SpanNode::Pane { pane: pane.clone(), daemon: part.daemon.clone() };
    let Some(tree) = tree else { return leaf };
    if let Some(beside) = part.copy.root.as_ref().and_then(|root| sibling(root, pane))
        && let Some(neighbour) =
            tiled_panes(beside.sibling).into_iter().find(|near| named.contains(*near))
    {
        let neighbour = neighbour.clone();
        return sharing(tree, &neighbour, &leaf, beside.axis, beside.first, beside.ratio);
    }
    with_column(tree, leaf)
}

/// `tree` with `leaf` sharing `near`'s place in a split on `axis`, as its first child when
/// `first`, the first child's share `ratio`.
fn sharing(
    tree: SpanNode,
    near: &PaneId,
    leaf: &SpanNode,
    axis: SplitAxis,
    first: bool,
    ratio: f32,
) -> SpanNode {
    tree.replacing(near, &mut |near| {
        let (one, other) = if first { (leaf.clone(), near) } else { (near, leaf.clone()) };
        SpanNode::Split { axis, ratio, first: Box::new(one), second: Box::new(other) }
    })
}

/// `tree` with `leaf` as a column at its right, as wide as each pane would be if they were all
/// columns.
fn with_column(tree: SpanNode, leaf: SpanNode) -> SpanNode {
    #[expect(clippy::cast_precision_loss, reason = "a tab holds a handful of panes")]
    let held = tree.leaves().len() as f32;
    SpanNode::Split {
        axis: SplitAxis::Columns,
        ratio: held / (held + 1.0),
        first: Box::new(tree),
        second: Box::new(leaf),
    }
}

/// A change to a tab's arrangement, worked out on the tab's whole tree rather than asked of one
/// machine: a part holding other machines' panes refuses those requests, since a change it made
/// on its own would race the window's next write (MIP-8, section 3; Fencil:
/// spanning-tab-merge-and-window-writes).
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// The split at `path`, in the tab's tree as a window draws it ([`drawn`]), to `ratio`.
    Ratio {
        path: Vec<Branch>,
        ratio: f32,
    },
    /// The divider nearest `pane` toward `side`, by the rule a daemon resizes its own tree by.
    Resize {
        pane: PaneId,
        side: Side,
        fraction: Option<f32>,
    },
    /// Two panes trading places.
    Swap {
        pane: PaneId,
        with: PaneId,
    },
    /// `pane` filling the tab, or nothing zoomed when it already does.
    Zoom {
        pane: PaneId,
    },
    SetZoom {
        panes: Vec<PaneId>,
    },
    /// The panes around `pane` evened out, as [`equalize::dividers`] has it.
    Even {
        pane: PaneId,
        evenly: Evenly,
    },
    /// `pane`, which `daemon` runs, put at `at`: moved there when the tree holds it already, and
    /// otherwise arriving, made there or moved in from another tab. An arriving pane's machine has
    /// to act, so it is written to whether or not it holds a part of the tab yet.
    Place {
        pane: PaneId,
        daemon: DaemonId,
        at: Spot,
        join_zoom: bool,
    },
    Floating {
        pane: PaneId,
        change: floating::Change,
    },
    /// `pane` taken out of the tab without closing it: a pane on a machine that is not answering,
    /// which only that machine could close. Its machine keeps the pane, and its part of the tab
    /// comes back as a tab of its own when it answers (MIP-8, section 7; Fencil:
    /// spanning-tab-departed-machine).
    Remove {
        pane: PaneId,
    },
}

/// Where in a tab's tree a pane is put.
#[derive(Debug, Clone, PartialEq)]
pub enum Spot {
    /// Beside `pane`, on `side` of it, the two sharing its place: `ratio` is `pane`'s share
    /// afterwards, half when absent, as a split means it.
    Beside {
        pane: PaneId,
        side: Side,
        ratio: Option<f32>,
    },
    /// A column at the right of the whole tree, as wide as each pane would be if they were all
    /// columns: where a pane dropped on a tab with nothing to go beside lands.
    Column,
    Floating(Bounds),
    Reopened(crate::mirror::backend::ClosedPlacement),
}

/// Whether a tab's arrangement is the window's to write as one tree, so every change to it goes
/// through [`rearrange`]: it spans machines, and some part's copy already holds another machine's
/// pane or some part's machine `speaks` a protocol that holds a spanning tree. A part holding
/// foreign leaves refuses a change asked of it alone, and one that can hold them is about to be
/// written them. A tab whose machines are all too old for either keeps its region weights.
pub fn written<'a>(
    tab: &ZenoTab,
    mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>,
    speaks: impl Fn(&DaemonId) -> bool,
) -> bool {
    spans(tab, &mirror)
        && tab.regions().any(|region| {
            speaks(&region.daemon)
                || mirror(&region.daemon)
                    .and_then(|held| held.tab(&tab.id))
                    .is_some_and(|layout| layout.copy.has_foreign())
        })
}

/// Whether the daemons keep a tab's arrangement: some part's copy is one a window has written, so
/// the window's region weights for it say nothing any more.
pub fn tree_kept<'a>(tab: &ZenoTab, mirror: impl Fn(&DaemonId) -> Option<&'a Mirror>) -> bool {
    tab.regions().any(|region| {
        mirror(&region.daemon)
            .and_then(|held| held.tab(&tab.id))
            .is_some_and(|layout| layout.layout_generation > 0)
    })
}

/// The tab merged as [`merge`] has it, with `change` made to it and written to every part that
/// can take it, one generation above the newest copy. A change that leaves the tree as it was
/// writes only what the merge would have.
///
/// Refused, saying why, when the change names a pane or a split the tree does not hold, or no
/// part can take a write.
pub fn rearrange(
    parts: &[Part],
    settled: &BTreeMap<DaemonId, bool>,
    change: &Change,
) -> Result<Merged, String> {
    rearrange_with_zoom(parts, settled, change, None)
}

pub fn rearrange_with_zoom(
    parts: &[Part],
    settled: &BTreeMap<DaemonId, bool>,
    change: &Change,
    shown: Option<&[PaneId]>,
) -> Result<Merged, String> {
    let merged = merge(parts, settled).ok_or("the tab has no part on any machine")?;
    let written = parts.iter().map(|part| part.generation).max().unwrap_or_default();
    if let Change::Remove { pane } = change
        && held(parts, pane)
    {
        return Err(format!(
            "{pane} is running on a machine that answers, so it is closed rather than removed \
             from its tab: only a pane whose machine is unreachable is removed"
        ));
    }
    let mut next = merged.clone();
    apply_change(&mut next, parts, settled, change, shown)?;
    next.normalize_zoom();
    if next.tree == merged.tree && next.floating == merged.floating && next.zoomed == merged.zoomed
    {
        return Ok(merged);
    }
    let generation = written + 1;
    let mut writes: Vec<_> = parts
        .iter()
        .filter(|part| part.writable)
        .map(|part| Write {
            daemon: part.daemon.clone(),
            layout: next.copy_for(&part.daemon, part.supports_floats),
            zoomed: next.zoomed.clone(),
            generation,
            based_on: part.generation,
            based_on_local_float_revision: part.local_float_revision,
        })
        .collect();
    if let Change::Place { pane, daemon, .. } = change
        && !merged.names(pane)
    {
        match parts.iter().find(|part| part.daemon == *daemon) {
            Some(part) if !part.writable => {
                return Err(format!(
                    "{daemon} cannot take {pane} into the tab just now: it is unreachable, still \
                     restoring, stopping, or too old to hold a tree spanning machines"
                ));
            }
            Some(_) => {}
            None => writes.push(Write {
                daemon: daemon.clone(),
                layout: next.copy_for(daemon, true),
                zoomed: next.zoomed.clone(),
                generation,
                based_on: 0,
                based_on_local_float_revision: 0,
            }),
        }
    }
    if writes.is_empty() {
        return Err("no machine holding a part of the tab can take its layout just now".to_string());
    }
    next.writes = writes;
    Ok(next)
}

impl Merged {
    fn normalize_zoom(&mut self) {
        let tiles = self.tree.iter().flat_map(SpanNode::leaves).map(|(pane, _)| pane);
        self.zoomed = normalize_zoom(std::mem::take(&mut self.zoomed), tiles);
    }

    pub fn names(&self, pane: &PaneId) -> bool {
        self.tree.as_ref().is_some_and(|tree| tree.turns_to(pane).is_some())
            || self.floating.iter().any(|float| &float.pane == pane)
    }

    fn keep_local_edits(&mut self, parts: &[Part]) {
        for part in parts {
            for (pane, revision) in &part.copy.float_edits {
                if part.holds.contains(pane)
                    && self.float_edits.get(pane).is_none_or(|seen| seen < revision)
                {
                    self.apply_local_edit(part, pane);
                    self.float_edits.insert(pane.clone(), *revision);
                }
            }
        }
    }

    fn apply_local_edit(&mut self, part: &Part, pane: &PaneId) {
        let previous = self.floating.iter().position(|float| &float.pane == pane);
        let owning_float = part.copy.floating.iter().position(|float| &float.pane == pane);
        if previous.is_none() && owning_float.is_none() && self.names(pane) {
            return;
        }
        if let Some(index) = previous {
            self.floating.remove(index);
        }
        self.tree = self.tree.take().and_then(|tree| drawn(&tree, &|id| id != pane));
        if let Some(index) = owning_float {
            let slot = |id: &PaneId| self.floating.iter().position(|float| &float.pane == id);
            let at = part.copy.floating[..index]
                .iter()
                .rev()
                .find_map(|float| slot(&float.pane).map(|at| at + 1))
                .or_else(|| {
                    part.copy.floating[index + 1..].iter().find_map(|float| slot(&float.pane))
                })
                .or(previous)
                .unwrap_or(self.floating.len());
            let float = part.copy.floating[index].with_daemon(part.daemon.clone());
            self.floating.insert(at, float);
        } else {
            let tiled = part.copy.root.as_ref().map(|root| spanned(root, &part.daemon));
            let location = tiled.as_ref().and_then(|tree| tile_location(tree, pane));
            let leaf = SpanNode::Pane { pane: pane.clone(), daemon: part.daemon.clone() };
            self.tree = Some(put_back(self.tree.take(), leaf, location.as_ref()));
        }
    }

    fn copy_for(&self, daemon: &DaemonId, supports_floats: bool) -> CopyLayout {
        CopyLayout {
            root: self.tree.as_ref().map(|tree| tree.copy_for(daemon)),
            floating: self
                .floating
                .iter()
                .map(|float| {
                    float.with_daemon((&float.daemon != daemon).then(|| float.daemon.to_string()))
                })
                .collect(),
            float_edits: if supports_floats { self.float_edits.clone() } else { BTreeMap::new() },
        }
    }
}

fn apply_change(
    layout: &mut Merged,
    parts: &[Part],
    settled: &BTreeMap<DaemonId, bool>,
    change: &Change,
    shown: Option<&[PaneId]>,
) -> Result<(), String> {
    if let Change::SetZoom { panes } = change {
        layout.zoomed.clone_from(panes);
        return Ok(());
    }
    if let Change::Floating { pane, change } = change {
        if !held(parts, pane) {
            return Err(format!("{pane} is not on a machine that answers"));
        }
        return change_float(layout, pane, *change);
    }
    if let Change::Place { pane, daemon, at: Spot::Floating(bounds), .. } = change {
        if !bounds.is_inside_tab() {
            return Err("floating bounds must fit inside the tab".to_string());
        }
        layout.floating.retain(|float| &float.pane != pane);
        let tiled = layout.tree.as_ref().and_then(|tree| tile_location(tree, pane));
        remove_tile(layout, pane);
        layout.floating.push(FloatingPane {
            pane: pane.clone(),
            daemon: daemon.clone(),
            bounds: *bounds,
            minimized: false,
            tiled,
        });
        return Ok(());
    }
    if let Change::Place { pane, daemon, at: Spot::Reopened(place), .. } = change {
        use crate::mirror::backend::ClosedPlacement;

        remove_tile(layout, pane);
        layout.floating.retain(|float| &float.pane != pane);
        match place {
            ClosedPlacement::Tiled(place) => {
                let leaf = SpanNode::Pane { pane: pane.clone(), daemon: daemon.clone() };
                layout.tree = Some(put_back(layout.tree.take(), leaf, Some(place)));
            }
            ClosedPlacement::Floating { pane, index } => {
                let index = (*index).min(layout.floating.len());
                layout.floating.insert(index, pane.with_daemon(daemon.clone()));
            }
        }
        return Ok(());
    }
    if let Change::Remove { pane } = change {
        if !layout.names(pane) {
            return Err(format!("{pane} is not in this tab"));
        }
        remove_tile(layout, pane);
        layout.floating.retain(|float| &float.pane != pane);
        layout.float_edits.remove(pane);
        if layout.tree.is_none() && layout.floating.is_empty() {
            return Err(format!("{pane} is the tab's only pane, so its tab is closed instead"));
        }
        return Ok(());
    }
    if let Change::Place { pane, daemon, at, .. } = change {
        layout.floating.retain(|float| &float.pane != pane);
        if matches!(at, Spot::Column) && layout.tree.is_none() {
            layout.tree = Some(SpanNode::Pane { pane: pane.clone(), daemon: daemon.clone() });
            return Ok(());
        }
    }
    if let Change::Resize { pane, side, fraction } = change
        && let Some(float) = layout.floating.iter_mut().find(|float| &float.pane == pane)
    {
        float.bounds = float.bounds.resized(*side, *fraction);
        return Ok(());
    }
    refuse_floating(layout, change)?;
    let tree = layout.tree.as_ref().ok_or("the tab has no tiled panes")?;
    let drawable = drawable(tree, parts, settled);
    let (tree, zoomed) = changed(tree, &layout.zoomed, change, &drawable, shown)?;
    layout.tree = Some(tree);
    layout.zoomed = zoomed;
    Ok(())
}

/// Refuses a change that needs a place in the split tree for a pane floating above it, in the words
/// a daemon refuses the same change in on its own tab.
fn refuse_floating(layout: &Merged, change: &Change) -> Result<(), String> {
    let floats = |pane: &&PaneId| layout.floating.iter().any(|float| &float.pane == *pane);
    match change {
        Change::Place { at: Spot::Beside { pane, .. }, .. } if floats(&pane) => {
            Err(format!("{pane} is floating; split beside a tiled pane"))
        }
        Change::Swap { pane, with } => match [pane, with].into_iter().find(floats) {
            Some(pane) => {
                Err(format!("{pane} is floating; only tiled panes can swap split positions"))
            }
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

fn remove_tile(layout: &mut Merged, pane: &PaneId) {
    if let Some(tree) = &layout.tree
        && tree.turns_to(pane).is_some()
    {
        layout.tree = drawn(tree, &|leaf| leaf != pane);
    }
}

fn change_float(
    layout: &mut Merged,
    pane: &PaneId,
    change: floating::Change,
) -> Result<(), String> {
    use floating::Change::{Bounds, Float, Minimized, StackPosition, Tile};
    let index = layout.floating.iter().position(|float| &float.pane == pane);
    match (index, change) {
        (_, Float(bounds) | Bounds(bounds)) if !bounds.is_inside_tab() => {
            return Err("floating bounds must fit inside the tab".to_string());
        }
        (None, Float(bounds)) => {
            let tree = layout.tree.as_ref().ok_or("the tab has no tiled panes")?;
            let daemon = tree
                .leaves()
                .into_iter()
                .find(|(leaf, _)| *leaf == pane)
                .map(|(_, daemon)| daemon.clone())
                .ok_or_else(|| format!("{pane} is not in this tab"))?;
            let tiled = tile_location(tree, pane);
            remove_tile(layout, pane);
            layout.floating.push(FloatingPane {
                pane: pane.clone(),
                daemon,
                bounds,
                minimized: false,
                tiled,
            });
        }
        (Some(index), Tile) => {
            let float = layout.floating.remove(index);
            let leaf = SpanNode::Pane { pane: float.pane, daemon: float.daemon };
            layout.tree = Some(put_back(layout.tree.take(), leaf, float.tiled.as_ref()));
        }
        (Some(index), Bounds(bounds)) => layout.floating[index].bounds = bounds,
        (Some(index), Minimized(minimized)) => layout.floating[index].minimized = minimized,
        (Some(index), StackPosition(position)) => {
            let at = position.index(layout.floating.len());
            let pane = layout.floating.remove(index);
            layout.floating.insert(at, pane);
        }
        (None, Tile) | (Some(_), Float(_)) => {}
        (None, _) => return Err(format!("{pane} is tiled; float it first")),
    }
    Ok(())
}

fn tile_location(tree: &SpanNode, pane: &PaneId) -> Option<TileLocation> {
    let turns = tree.turns_to(pane)?;
    let (child, parent) = turns.split_last()?;
    let path: Vec<_> = parent.iter().map(|turn| turn.branch).collect();
    let SpanNode::Split { axis, ratio, first, second } = tree.at(&path)? else { return None };
    let (sibling, side, ratio) = match (axis, child.branch) {
        (SplitAxis::Columns, Branch::First) => (second, Side::Left, other_share(*ratio)),
        (SplitAxis::Columns, Branch::Second) => (first, Side::Right, *ratio),
        (SplitAxis::Rows, Branch::First) => (second, Side::Up, other_share(*ratio)),
        (SplitAxis::Rows, Branch::Second) => (first, Side::Down, *ratio),
    };
    let neighbours = sibling.leaves().into_iter().map(|(pane, _)| pane.clone()).collect();
    Some(TileLocation { neighbours, side, ratio })
}

fn put_back(tree: Option<SpanNode>, leaf: SpanNode, place: Option<&TileLocation>) -> SpanNode {
    let Some(tree) = tree else { return leaf };
    let Some(place) = place else { return with_column(tree, leaf) };
    let on_first = matches!(place.side, Side::Left | Side::Up);
    let axis = match place.side {
        Side::Left | Side::Right => SplitAxis::Columns,
        Side::Up | Side::Down => SplitAxis::Rows,
    };
    let ratio = if on_first { other_share(place.ratio) } else { place.ratio };
    if let Some(near) = matching_subtree(&tree, &place.neighbours) {
        return replace_subtree(tree, &near, leaf, axis, on_first, ratio);
    }
    if let Some(near) = place.neighbours.iter().find(|pane| tree.turns_to(pane).is_some()) {
        return sharing(tree, near, &leaf, axis, on_first, ratio);
    }
    with_column(tree, leaf)
}

fn other_share(ratio: f32) -> f32 {
    (1.0 - ratio).clamp(0.0_f32.next_up(), 1.0_f32.next_down())
}

fn matching_subtree(tree: &SpanNode, neighbours: &[PaneId]) -> Option<Vec<Branch>> {
    if tree.leaves().into_iter().map(|(pane, _)| pane).eq(neighbours) {
        return Some(Vec::new());
    }
    if let SpanNode::Split { first, second, .. } = tree {
        for (branch, tree) in [(Branch::First, first), (Branch::Second, second)] {
            if let Some(mut path) = matching_subtree(tree, neighbours) {
                path.insert(0, branch);
                return Some(path);
            }
        }
    }
    None
}

fn replace_subtree(
    tree: SpanNode,
    path: &[Branch],
    leaf: SpanNode,
    axis: SplitAxis,
    first: bool,
    ratio: f32,
) -> SpanNode {
    let Some((step, rest)) = path.split_first() else {
        let (one, other) = if first { (leaf, tree) } else { (tree, leaf) };
        return SpanNode::Split { axis, ratio, first: Box::new(one), second: Box::new(other) };
    };
    let SpanNode::Split { axis: at, ratio: held, first: one, second: other } = tree else {
        unreachable!("the path was found in this tree")
    };
    let (one, other) = match step {
        Branch::First => (Box::new(replace_subtree(*one, rest, leaf, axis, first, ratio)), other),
        Branch::Second => (one, Box::new(replace_subtree(*other, rest, leaf, axis, first, ratio))),
    };
    SpanNode::Split { axis: at, ratio: held, first: one, second: other }
}

/// `tree` with `change` made to it. A change naming a divider names one the window drew, in the
/// tree of the `drawable` panes, and moves that split in the whole tree: a split with nothing
/// drawn on one side is not on screen, so no chord or drag means it.
fn changed(
    tree: &SpanNode,
    zoomed: &[PaneId],
    change: &Change,
    drawable: &BTreeSet<PaneId>,
    shown: Option<&[PaneId]>,
) -> Result<(SpanNode, Vec<PaneId>), String> {
    let shown = shown.unwrap_or(zoomed);
    let zoom_visible = shown.iter().any(|pane| drawable.contains(pane));
    let draws = |pane: &PaneId| drawable.contains(pane) && (!zoom_visible || shown.contains(pane));
    let on_screen = |pane: &PaneId| {
        named_in(tree, pane)?;
        let drawing = drawn(tree, &draws).filter(|_| draws(pane)).ok_or_else(|| {
            format!("{pane} is not drawn in this window, so it has no divider here to move")
        })?;
        Ok::<SpanNode, String>(drawing)
    };
    let whole = |path: &[Branch]| {
        whole_path(tree, path, &draws)
            .ok_or_else(|| format!("the tab's tree has no split at {path:?}"))
    };
    let named = |pane: &PaneId| named_in(tree, pane);
    let mut zoomed = zoomed.to_vec();
    match change {
        Change::Ratio { path, ratio } => {
            let path = whole(path)?;
            let Some(SpanNode::Split { .. }) = tree.at(&path) else {
                return Err(format!("the tab's tree has no split at {path:?}"));
            };
            Ok((tree.with_ratio(&path, *ratio)?, zoomed))
        }
        Change::Resize { pane, side, fraction } => {
            let drawing = on_screen(pane)?;
            let turns = drawing.turns_to(pane).unwrap_or_default();
            let Some(depth) = resize::divider(&turns, *side) else {
                return Err(format!(
                    "no split on that axis holds {pane}, so there is no divider to move"
                ));
            };
            let path: Vec<Branch> = turns[..depth].iter().map(|turn| turn.branch).collect();
            let Some(SpanNode::Split { ratio, .. }) = drawing.at(&path) else {
                unreachable!("the depth was chosen because a split is there")
            };
            match resize::stepped(*ratio, *side, *fraction) {
                Some(moved) => Ok((tree.with_ratio(&whole(&path)?, moved)?, zoomed)),
                None => Ok((tree.clone(), zoomed)),
            }
        }
        Change::Swap { pane, with } => {
            named(pane)?;
            named(with)?;
            swap_zoomed(&mut zoomed, pane, with);
            Ok((tree.swapped(pane, with), zoomed))
        }
        Change::Zoom { pane } => {
            named(pane)?;
            let zoomed = if zoomed.contains(pane) { Vec::new() } else { vec![pane.clone()] };
            Ok((tree.clone(), zoomed))
        }
        Change::Place { pane, daemon, at, join_zoom } => {
            let leaf = SpanNode::Pane { pane: pane.clone(), daemon: daemon.clone() };
            if let Spot::Beside { pane: near, .. } = at {
                if near == pane {
                    return Err(format!("{pane} cannot go beside itself"));
                }
                named(near)?;
                if *join_zoom && shown.contains(near) {
                    zoomed = shown.iter().cloned().chain(std::iter::once(pane.clone())).collect();
                }
            }
            let Some(rest) = drawn(tree, &|leaf: &PaneId| leaf != pane) else {
                return Ok((leaf, zoomed));
            };
            let placed = match at {
                Spot::Beside { pane: near, side, ratio } => {
                    let axis = match side {
                        Side::Left | Side::Right => SplitAxis::Columns,
                        Side::Up | Side::Down => SplitAxis::Rows,
                    };
                    let first = matches!(side, Side::Left | Side::Up);
                    let kept = ratio.unwrap_or(0.5);
                    sharing(rest, near, &leaf, axis, first, if first { 1.0 - kept } else { kept })
                }
                Spot::Column => with_column(rest, leaf),
                Spot::Floating(_) | Spot::Reopened(_) => unreachable!(),
            };
            Ok((placed, zoomed))
        }
        Change::Remove { .. } | Change::Floating { .. } | Change::SetZoom { .. } => {
            unreachable!("handled at the layout level")
        }
        Change::Even { pane, evenly } => {
            let drawing = on_screen(pane)?;
            let dividers =
                equalize::dividers(&drawing.layout(), pane, *evenly).ok_or_else(|| {
                    format!(
                        "the pane {pane} sits in no {} that could be evened out",
                        evenly.as_str()
                    )
                })?;
            let mut evened = tree.clone();
            for divider in dividers {
                evened = evened.with_ratio(&whole(&divider.path)?, divider.ratio)?;
            }
            Ok((evened, zoomed))
        }
    }
}

fn named_in(tree: &SpanNode, pane: &PaneId) -> Result<(), String> {
    if tree.leaves().iter().any(|(leaf, _)| *leaf == pane) {
        Ok(())
    } else {
        Err(format!("the tab's tree holds no pane {pane}"))
    }
}

/// Where a pane sits in a copy: the split holding it, whether it is that split's first child,
/// and the other child.
struct Beside<'a> {
    axis: SplitAxis,
    ratio: f32,
    first: bool,
    sibling: &'a CopyNode,
}

fn sibling<'a>(copy: &'a CopyNode, pane: &PaneId) -> Option<Beside<'a>> {
    let CopyNode::Split { axis, ratio, first, second } = copy else { return None };
    let is = |node: &CopyNode| matches!(node, CopyNode::Own(own) if own == pane);
    if is(first) {
        return Some(Beside { axis: *axis, ratio: *ratio, first: true, sibling: second });
    }
    if is(second) {
        return Some(Beside { axis: *axis, ratio: *ratio, first: false, sibling: first });
    }
    sibling(first, pane).or_else(|| sibling(second, pane))
}

/// The copies to send so that every writable part holds `tree`. At the generation already
/// written when every copy that differs is behind it, so catching up a lagging part does not
/// rewrite the rest; one above it when a part already at that generation holds something else.
///
/// A copy differs by its tree and its zoom, never by what it calls another machine: that name
/// is only the writing window's (MIP-8, section 1; Fencil:
/// spanning-tab-replicated-tree-with-foreign-leaves), so two windows naming one machine
/// differently would otherwise rewrite each other's copies, each a generation above the last.
fn writes(parts: &[Part], merged: &Merged, written: u64) -> Vec<Write> {
    let wanted: Vec<_> = parts
        .iter()
        .filter(|part| part.writable)
        .map(|part| (part, merged.copy_for(&part.daemon, part.supports_floats)))
        .collect();
    let differs = |part: &Part, layout: &CopyLayout| {
        !same_layout(&part.copy, layout) || part.zoomed != merged.zoomed
    };
    let generation = if wanted
        .iter()
        .any(|(part, layout)| differs(part, layout) && part.generation >= written)
    {
        written + 1
    } else {
        written
    };
    wanted
        .into_iter()
        .filter(|(part, layout)| differs(part, layout) || part.generation < generation)
        .map(|(part, layout)| Write {
            daemon: part.daemon.clone(),
            layout,
            zoomed: merged.zoomed.clone(),
            generation,
            based_on: part.generation,
            based_on_local_float_revision: part.local_float_revision,
        })
        .collect()
}

fn same_layout(one: &CopyLayout, other: &CopyLayout) -> bool {
    let same_tiles = match (&one.root, &other.root) {
        (Some(one), Some(other)) => alike(one, other),
        (None, None) => true,
        _ => false,
    };
    same_tiles
        && one.float_edits == other.float_edits
        && one.floating.len() == other.floating.len()
        && one.floating.iter().zip(&other.floating).all(|(one, other)| {
            one.pane == other.pane
                && one.daemon.is_some() == other.daemon.is_some()
                && one.bounds == other.bounds
                && one.minimized == other.minimized
                && one.tiled == other.tiled
        })
}

#[expect(clippy::float_cmp, reason = "a ratio a daemon stores comes back as the bits it was sent")]
fn alike(one: &CopyNode, other: &CopyNode) -> bool {
    match (one, other) {
        (CopyNode::Own(one), CopyNode::Own(other))
        | (CopyNode::Foreign { pane: one, .. }, CopyNode::Foreign { pane: other, .. }) => {
            one == other
        }
        (
            CopyNode::Split { axis, ratio, first, second },
            CopyNode::Split {
                axis: other_axis,
                ratio: other_ratio,
                first: other_first,
                second: other_second,
            },
        ) => {
            axis == other_axis
                && ratio == other_ratio
                && alike(first, other_first)
                && alike(second, other_second)
        }
        _ => false,
    }
}

fn panes_of(copy: &CopyLayout) -> Vec<&PaneId> {
    let mut panes = copy.root.as_ref().map_or_else(Vec::new, tiled_panes);
    panes.extend(copy.floating.iter().map(|float| &float.pane));
    panes
}

fn tiled_panes(copy: &CopyNode) -> Vec<&PaneId> {
    match copy {
        CopyNode::Own(pane) | CopyNode::Foreign { pane, .. } => vec![pane],
        CopyNode::Split { first, second, .. } => {
            let mut panes = tiled_panes(first);
            panes.extend(tiled_panes(second));
            panes
        }
    }
}

impl SpanNode {
    /// Every leaf, in reading order, with the machine running it.
    pub fn leaves(&self) -> Vec<(&PaneId, &DaemonId)> {
        match self {
            SpanNode::Pane { pane, daemon } => vec![(pane, daemon)],
            SpanNode::Split { first, second, .. } => {
                let mut leaves = first.leaves();
                leaves.extend(second.leaves());
                leaves
            }
        }
    }

    /// Whether any two leaves are on different machines.
    pub fn spans(&self) -> bool {
        let machines: BTreeSet<&DaemonId> =
            self.leaves().into_iter().map(|(_, daemon)| daemon).collect();
        machines.len() > 1
    }

    /// The copy `daemon` keeps of this tree: its own panes, and every other machine's as a
    /// foreign leaf under the name this window gives that machine.
    pub fn copy_for(&self, daemon: &DaemonId) -> CopyNode {
        match self {
            SpanNode::Pane { pane, daemon: holder } if holder == daemon => {
                CopyNode::Own(pane.clone())
            }
            SpanNode::Pane { pane, daemon: holder } => {
                CopyNode::Foreign { pane: pane.clone(), daemon: holder.as_str().to_string() }
            }
            SpanNode::Split { axis, ratio, first, second } => CopyNode::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(first.copy_for(daemon)),
                second: Box::new(second.copy_for(daemon)),
            },
        }
    }

    /// The way down to `pane`: each split's axis and the child taken there.
    fn turns_to(&self, pane: &PaneId) -> Option<Vec<resize::Turn>> {
        match self {
            SpanNode::Pane { pane: leaf, .. } => (leaf == pane).then(Vec::new),
            SpanNode::Split { axis, first, second, .. } => {
                for (branch, child) in [(Branch::First, first), (Branch::Second, second)] {
                    if let Some(mut turns) = child.turns_to(pane) {
                        turns.insert(0, resize::Turn { branch, axis: *axis });
                        return Some(turns);
                    }
                }
                None
            }
        }
    }

    fn at(&self, path: &[Branch]) -> Option<&SpanNode> {
        let Some((step, rest)) = path.split_first() else { return Some(self) };
        match (self, step) {
            (SpanNode::Split { first, .. }, Branch::First) => first.at(rest),
            (SpanNode::Split { second, .. }, Branch::Second) => second.at(rest),
            (SpanNode::Pane { .. }, _) => None,
        }
    }

    /// This tree with the split at `path` at `ratio`.
    fn with_ratio(&self, path: &[Branch], ratio: f32) -> Result<SpanNode, String> {
        if !(ratio.is_finite() && ratio > 0.0 && ratio < 1.0) {
            return Err(format!("a ratio is strictly between 0 and 1, and {ratio} is not"));
        }
        match (self, path.split_first()) {
            (SpanNode::Split { axis, first, second, .. }, None) => Ok(SpanNode::Split {
                axis: *axis,
                ratio,
                first: first.clone(),
                second: second.clone(),
            }),
            (SpanNode::Split { axis, ratio: held, first, second }, Some((step, rest))) => {
                let (first, second) = match step {
                    Branch::First => (Box::new(first.with_ratio(rest, ratio)?), second.clone()),
                    Branch::Second => (first.clone(), Box::new(second.with_ratio(rest, ratio)?)),
                };
                Ok(SpanNode::Split { axis: *axis, ratio: *held, first, second })
            }
            (SpanNode::Pane { .. }, _) => Err(format!("the tab's tree has no split at {path:?}")),
        }
    }

    /// This tree with `one` and `other` in each other's places, each leaf keeping its machine.
    fn swapped(&self, one: &PaneId, other: &PaneId) -> SpanNode {
        let leaf = |pane: &PaneId| {
            self.leaves()
                .into_iter()
                .find(|(leaf, _)| *leaf == pane)
                .map(|(pane, daemon)| SpanNode::Pane { pane: pane.clone(), daemon: daemon.clone() })
        };
        let (Some(first), Some(second)) = (leaf(one), leaf(other)) else { return self.clone() };
        self.mapped(&|pane| {
            if pane == one {
                Some(second.clone())
            } else if pane == other {
                Some(first.clone())
            } else {
                None
            }
        })
    }

    /// This tree with each leaf `swap` answers for put in its place.
    fn mapped(&self, swap: &impl Fn(&PaneId) -> Option<SpanNode>) -> SpanNode {
        match self {
            SpanNode::Pane { pane, .. } => swap(pane).unwrap_or_else(|| self.clone()),
            SpanNode::Split { axis, ratio, first, second } => SpanNode::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(first.mapped(swap)),
                second: Box::new(second.mapped(swap)),
            },
        }
    }

    /// The tree with each leaf a pane alone, which is how a daemon's own tree is shaped: pane ids
    /// are unique across machines, so the arithmetic written for one machine's tree reads it.
    fn layout(&self) -> LayoutNode {
        match self {
            SpanNode::Pane { pane, .. } => LayoutNode::Pane(pane.clone()),
            SpanNode::Split { axis, ratio, first, second } => LayoutNode::Split {
                axis: *axis,
                ratio: *ratio,
                first: Box::new(first.layout()),
                second: Box::new(second.layout()),
            },
        }
    }

    fn replacing(self, pane: &PaneId, with: &mut impl FnMut(SpanNode) -> SpanNode) -> SpanNode {
        match self {
            SpanNode::Pane { pane: ref leaf, .. } if leaf == pane => with(self),
            SpanNode::Pane { .. } => self,
            SpanNode::Split { axis, ratio, first, second } => SpanNode::Split {
                axis,
                ratio,
                first: Box::new(first.replacing(pane, with)),
                second: Box::new(second.replacing(pane, with)),
            },
        }
    }
}

/// `columns(p1@laptop, rows(p2@devenv, p3@laptop@0.5)@0.5)`, as the conformance cases spell it.
impl std::fmt::Display for SpanNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpanNode::Pane { pane, daemon } => write!(f, "{pane}@{daemon}"),
            SpanNode::Split { axis, ratio, first, second } => {
                let axis = match axis {
                    SplitAxis::Columns => "columns",
                    SplitAxis::Rows => "rows",
                };
                write!(f, "{axis}({first}, {second}@{ratio})")
            }
        }
    }
}
