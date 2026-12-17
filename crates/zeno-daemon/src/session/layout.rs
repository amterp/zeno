use std::collections::HashSet;

use proto::event::Event as Payload;
use proto::{pane_request, tab_request};
use zeno_core::color::parse_color;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::floating::Bounds;
use zeno_core::names::{Mint, Minter};
use zeno_core::telemetry::event::PaneEvent;
use zeno_core::zoom::{normalize_zoom, swap_zoomed};
use zeno_daemon_proto as proto;

use crate::persist::{self, Tab};
use crate::pty::Grid;
use crate::tab_layout::{self, Layout};
use crate::tree::{self, Node, Resized};

use super::{Reply, Session};

pub(super) fn put_back(layout: &mut Layout, pane: &str, place: Option<&persist::ClosedTab>) -> u64 {
    if let Some(floating) = place.and_then(|place| place.floating.as_ref()) {
        layout.restore_float(pane, floating);
    } else {
        layout.tile(pane, place.and_then(|place| place.neighbours.as_ref()));
    }
    restore_float_edit(layout, pane, place)
}

fn restore_float_edit(layout: &mut Layout, pane: &str, place: Option<&persist::ClosedTab>) -> u64 {
    let revision = place.and_then(|place| place.float_edit);
    if let Some(revision) = revision {
        layout.float_edits.insert(pane.to_string(), revision);
    }
    revision.unwrap_or_default()
}

/// Where `pane` is in `tab`, as a close or a hide remembers it, to put it back there.
pub(super) fn place_in(tab: &Tab, pane: &str) -> persist::ClosedTab {
    persist::ClosedTab {
        name: tab.name.clone(),
        label: tab.label.clone(),
        color: tab.color.clone(),
        hidden: tab.hidden,
        helpers_of: tab.helpers_of.clone(),
        neighbours: tab.layout.neighbours(pane),
        floating: tab.layout.float_location(pane),
        float_edit: tab.layout.float_edits.get(pane).copied(),
    }
}

/// Where a create or a move puts a pane, once checked against what is here.
#[derive(Debug)]
pub(super) enum Target {
    Beside {
        pane: String,
        side: tree::Side,
        ratio: f32,
        join_zoom: bool,
    },
    Over {
        pane: String,
        bounds: Bounds,
    },
    NewTab {
        name: String,
        label: proto::Label,
        hidden: bool,
        floating: Option<Bounds>,
    },
    /// Among `parent`'s helpers, which is decided as the pane is placed: two helpers started at
    /// once would otherwise each find no tab of helpers and make one. `name` and `label` are for
    /// the hidden tab made when no tab holds any of them yet.
    Helpers {
        parent: String,
        name: String,
        label: proto::Label,
    },
    /// At its leaf of `root`, a tree a window worked out over every machine the tab spans
    /// (MIP-8, Fencil: spanning-tab-replicated-tree-with-foreign-leaves). `makes` when this daemon
    /// holds no part of `tab` yet, which `label` and `hidden`
    /// are for.
    InTree {
        tab: String,
        layout: Layout,
        complete: bool,
        generation: u64,
        based_on: u64,
        based_on_local_float_revision: u64,
        makes: bool,
        label: proto::Label,
        color: Option<proto::TabColor>,
        hidden: bool,
        zoomed_panes: Vec<String>,
    },
    /// Where a reopened pane was, decided as it is placed ([`Session::place_reopened`]): the tab
    /// it closed out of may have changed or closed while it started. `fresh` names the tab it
    /// gets when it needs one.
    Reopened {
        tab: persist::ClosedTab,
        fresh: String,
    },
}

impl Target {
    /// The name of the tab this may make, reserved from when it is checked until it is placed.
    pub(super) fn new_tab(&self) -> Option<&str> {
        match self {
            Target::NewTab { name, .. }
            | Target::Helpers { name, .. }
            | Target::Reopened { fresh: name, .. } => Some(name),
            Target::InTree { tab, makes: true, .. } => Some(tab),
            Target::Beside { .. } | Target::Over { .. } | Target::InTree { .. } => None,
        }
    }
}

fn canonical_tab_color(mut color: proto::TabColor) -> Result<proto::TabColor, Reply> {
    color.value = parse_color(color.value.as_deref().unwrap_or("none")).map_err(Reply::refused)?;
    Ok(color)
}

/// Zeno's names are minted as short ASCII words (`p1w3r07bsd`). The daemon holds any name to
/// that shape, since it becomes an environment variable's value and, later, a line in a file.
pub(crate) fn valid_name(what: &str, name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(format!(
            "{name:?} is not a {what} name: one to 64 printable ASCII characters, no spaces"
        ));
    }
    Ok(())
}

pub(crate) fn valid_ratio(ratio: f32) -> Result<f32, String> {
    if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 {
        Ok(ratio)
    } else {
        Err(format!("a ratio is strictly between 0 and 1, and {ratio} is not"))
    }
}

pub(crate) fn grid(grid: proto::Grid) -> Result<Grid, String> {
    let cells = |count: u32| u16::try_from(count).ok().filter(|&count| count > 0);
    let pixels = |count: u32| u16::try_from(count).ok();
    match (cells(grid.cols), cells(grid.rows), pixels(grid.width_px), pixels(grid.height_px)) {
        (Some(cols), Some(rows), Some(width_px), Some(height_px)) => {
            Ok(Grid { cols, rows, width_px, height_px })
        }
        _ => Err(format!(
            "a grid of {}x{} cells over {}x{} pixels is not one a terminal can have",
            grid.cols, grid.rows, grid.width_px, grid.height_px
        )),
    }
}

pub(crate) fn side(side: i32) -> Option<tree::Side> {
    match proto::Side::try_from(side).ok()? {
        proto::Side::Left => Some(tree::Side::Left),
        proto::Side::Right => Some(tree::Side::Right),
        proto::Side::Up => Some(tree::Side::Up),
        proto::Side::Down => Some(tree::Side::Down),
        proto::Side::Unspecified => None,
    }
}

fn branch(branch: i32) -> Option<tree::Branch> {
    match proto::Branch::try_from(branch).ok()? {
        proto::Branch::First => Some(tree::Branch::First),
        proto::Branch::Second => Some(tree::Branch::Second),
        proto::Branch::Unspecified => None,
    }
}

pub(crate) fn node_record(node: &Node) -> proto::Node {
    let node = match node {
        Node::Pane(name) => proto::node::Node::Pane(name.clone()),
        Node::Foreign { pane, daemon } => proto::node::Node::Foreign(proto::Foreign {
            pane: pane.clone(),
            daemon: daemon.clone(),
        }),
        Node::Split { axis, ratio, first, second } => {
            proto::node::Node::Split(Box::new(proto::Split {
                axis: match axis {
                    tree::Axis::Columns => proto::Axis::Columns,
                    tree::Axis::Rows => proto::Axis::Rows,
                }
                .into(),
                ratio: *ratio,
                first: Some(Box::new(node_record(first))),
                second: Some(Box::new(node_record(second))),
            }))
        }
    };
    proto::Node { node: Some(node) }
}

/// A tree a window sent, refused when it is not one: a split with a child missing, an axis or
/// ratio no split has, or a leaf with no name.
pub(crate) fn node_from_record(node: &proto::Node) -> Result<Node, String> {
    match &node.node {
        Some(proto::node::Node::Pane(name)) => {
            valid_name("pane", name)?;
            Ok(Node::Pane(name.clone()))
        }
        Some(proto::node::Node::Foreign(foreign)) => {
            valid_name("pane", &foreign.pane)?;
            Ok(Node::Foreign { pane: foreign.pane.clone(), daemon: foreign.daemon.clone() })
        }
        Some(proto::node::Node::Split(split)) => {
            let axis = match proto::Axis::try_from(split.axis) {
                Ok(proto::Axis::Columns) => tree::Axis::Columns,
                Ok(proto::Axis::Rows) => tree::Axis::Rows,
                _ => return Err("a split's axis is neither columns nor rows".to_string()),
            };
            let ratio = valid_ratio(split.ratio)?;
            Ok(Node::Split {
                axis,
                ratio,
                first: Box::new(node_from_record(split_child(split.first.as_deref())?)?),
                second: Box::new(node_from_record(split_child(split.second.as_deref())?)?),
            })
        }
        None => Err("a node in the tree is empty".to_string()),
    }
}

fn split_child(child: Option<&proto::Node>) -> Result<&proto::Node, String> {
    child.ok_or_else(|| "a split is missing a child".to_string())
}

impl Session {
    fn quick_terminal_tab(&self, index: usize) -> bool {
        matches!(&self.tabs[index].layout.root, Some(Node::Pane(pane)) if self.is_quick_terminal(pane))
    }

    /// Why the tab at `index` takes no second pane, when it is one that holds a single pane by
    /// its nature.
    fn holds_one_pane_only(&self, index: usize) -> Option<Reply> {
        if self.quick_terminal_tab(index) {
            return Some(Reply::refused("the quick terminal cannot hold another pane"));
        }
        self.window_float_tab(index)
            .then(|| Reply::refused("a pane floating over a window holds no other pane beside it"))
    }

    pub(crate) fn is_quick_terminal(&self, pane: &str) -> bool {
        self.pane_index(pane).is_some_and(|index| self.panes[index].record.quick_terminal)
    }

    /// Checks a placement against what is here. `moving` is the pane being placed, which a
    /// placement may not name as its own neighbour, and `parent` the pane it is a helper of.
    pub(super) fn target(
        &self,
        placement: Option<proto::Placement>,
        moving: &str,
        parent: Option<&str>,
    ) -> Result<Target, Reply> {
        let Some(placement) = placement.and_then(|placement| placement.r#where) else {
            return Err(Reply::refused("the request does not say where the pane goes"));
        };
        match placement {
            proto::placement::Where::Beside(beside) => {
                let index = self.tab_of(&beside.pane).ok_or_else(|| {
                    Reply::not_there(format!("no pane {} on this daemon", beside.pane))
                })?;
                if let Some(refused) = self.holds_one_pane_only(index) {
                    return Err(refused);
                }
                if beside.pane == moving {
                    return Err(Reply::refused("a pane cannot be placed beside itself"));
                }
                if let Some(floating) = beside.floating {
                    if beside.side != 0 || beside.ratio.is_some() || beside.join_zoom {
                        return Err(Reply::refused(
                            "floating placement has no split side or ratio",
                        ));
                    }
                    if let Some(refused) = self.local_float_refusal(index) {
                        return Err(refused);
                    }
                    let bounds = tab_layout::bounds(floating).map_err(Reply::refused)?;
                    return Ok(Target::Over { pane: beside.pane, bounds });
                }
                if !self.tabs[index].layout.has_local_tile(&beside.pane) {
                    return Err(Reply::refused("split beside a tiled pane"));
                }
                let side = side(beside.side).ok_or_else(|| {
                    Reply::refused("the side is not one of left, right, up or down")
                })?;
                let ratio = beside.ratio.map_or(Ok(0.5), valid_ratio).map_err(Reply::refused)?;
                Ok(Target::Beside { pane: beside.pane, side, ratio, join_zoom: beside.join_zoom })
            }
            proto::placement::Where::NewTab(new_tab) => {
                self.free_tab(&new_tab.tab)?;
                let floating =
                    new_tab.floating.map(tab_layout::bounds).transpose().map_err(Reply::refused)?;
                if new_tab.hidden && floating.is_some() {
                    return Err(Reply::refused("a new pane cannot be both floating and hidden"));
                }
                Ok(Target::NewTab {
                    name: new_tab.tab,
                    label: new_tab.label.unwrap_or_default(),
                    hidden: new_tab.hidden,
                    floating,
                })
            }
            proto::placement::Where::Helpers(helpers) => {
                let Some(parent) = parent else {
                    return Err(Reply::refused(
                        "a pane placed among a parent's helpers needs a parent; say which pane it \
                         is a helper of",
                    ));
                };
                self.free_tab(&helpers.tab)?;
                Ok(Target::Helpers {
                    parent: parent.to_string(),
                    name: helpers.tab,
                    label: helpers.label.unwrap_or_default(),
                })
            }
            proto::placement::Where::InTree(in_tree) => {
                let complete = in_tree.floating.is_some();
                let layout = Layout::from_record(in_tree.root.as_ref(), in_tree.floating)
                    .map_err(Reply::refused)?;
                self.check_layout(
                    &in_tree.tab,
                    &layout,
                    complete,
                    (in_tree.generation, in_tree.based_on, in_tree.based_on_local_float_revision),
                    Some(moving),
                )?;
                let new_part = self.tab_index(&in_tree.tab).is_none();
                let color = if new_part {
                    self.free_tab(&in_tree.tab)?;
                    in_tree.color.map(canonical_tab_color).transpose()?
                } else {
                    None
                };
                Ok(Target::InTree {
                    zoomed_panes: in_tree.zoomed_panes,
                    tab: in_tree.tab,
                    layout,
                    complete,
                    generation: in_tree.generation,
                    based_on: in_tree.based_on,
                    based_on_local_float_revision: in_tree.based_on_local_float_revision,
                    makes: new_part,
                    label: in_tree.label.unwrap_or_default(),
                    color,
                    hidden: in_tree.hidden,
                })
            }
        }
    }

    /// Refuses a tree a window wrote for `tab` that would lose or invent one of this daemon's
    /// panes, or was worked out from an older tree than this daemon holds (MIP-8, section 4;
    /// Fencil: spanning-tab-merge-and-window-writes).
    /// `joining` is a pane being placed by the same request, which the tree names as this
    /// daemon's although it is in no tab here yet, or in another one.
    ///
    /// The checks on panes are what keep a window's write from undoing this daemon's own
    /// changes: a pane that opened or closed here after the window read the tree makes the tree
    /// name one too few or one too many.
    pub(super) fn check_layout(
        &self,
        tab: &str,
        layout: &Layout,
        complete: bool,
        (generation, based_on, based_on_local_float_revision): (u64, u64, u64),
        joining: Option<&str>,
    ) -> Result<(), Reply> {
        layout.validate_floating().map_err(Reply::refused)?;
        let mut seen = HashSet::new();
        if let Some(twice) = layout.members().into_iter().find(|leaf| !seen.insert(*leaf)) {
            return Err(Reply::refused(format!("the tree names {twice} twice")));
        }
        if generation <= based_on {
            return Err(Reply::refused(format!(
                "the tree's generation {generation} is not above the {based_on} it was worked \
                 out from"
            )));
        }
        if let Some(index) = self.tab_index(tab) {
            let moving_its_float = joining
                .is_some_and(|pane| self.is_window_float(pane) && self.tab_of(pane) == Some(index));
            if !moving_its_float && let Some(refused) = self.holds_one_pane_only(index) {
                return Err(refused);
            }
            let held = &self.tabs[index];
            if !complete && !held.layout.floating.is_empty() {
                return Err(Reply::refused(
                    "a layout write must account for the tab's floating panes",
                ));
            }
            if complete && based_on_local_float_revision != held.local_float_revision {
                return Err(Reply::refused(format!(
                    "the floating panes in tab {tab} changed after this layout was read"
                )));
            }
            if complete
                && held.layout.float_edits.iter().any(|(pane, revision)| {
                    held.layout.holds(pane) && layout.float_edits.get(pane) != Some(revision)
                })
            {
                return Err(Reply::refused(
                    "the layout does not include the latest local floating edits",
                ));
            }
            if based_on < held.layout_generation {
                return Err(Reply::refused(format!(
                    "tab {tab} is at layout generation {}, newer than the {based_on} this tree \
                     was worked out from; merge again from the newer tree",
                    held.layout_generation
                )));
            }
            if let Some(left_out) =
                held.layout.local_members().into_iter().find(|pane| !layout.holds(pane))
            {
                return Err(Reply::refused(format!(
                    "the tree leaves out {left_out}, which this daemon holds in tab {tab}"
                )));
            }
        }
        for pane in layout.local_members() {
            if Some(pane) == joining {
                continue;
            }
            match self.tab_of(pane) {
                None => {
                    return Err(Reply::refused(format!(
                        "the tree names {pane} as this daemon's, and it holds no such pane"
                    )));
                }
                Some(index) if self.tabs[index].name != tab => {
                    return Err(Reply::refused(format!(
                        "the tree names {pane}, which this daemon holds in tab {}",
                        self.tabs[index].name
                    )));
                }
                Some(_) => {}
            }
        }
        for pane in layout.members() {
            if !layout.holds(pane) && self.tab_of(pane).is_some() {
                return Err(Reply::refused(format!(
                    "the layout names local pane {pane} as foreign"
                )));
            }
        }
        if let Some(joining) = joining
            && !layout.holds(joining)
        {
            return Err(Reply::refused(format!(
                "the tree does not name {joining}, the pane it is to place, as this daemon's"
            )));
        }
        if layout.local_members().is_empty() {
            return Err(Reply::refused("the tree names none of this daemon's panes"));
        }
        Ok(())
    }

    /// Refuses a name for a new tab that is not one, or is already here or being made.
    pub(super) fn free_tab(&self, tab: &str) -> Result<(), Reply> {
        valid_name("tab", tab).map_err(Reply::refused)?;
        if self.tab_index(tab).is_some() || self.reserved.contains(tab) {
            return Err(Reply::refused(format!(
                "a tab {tab} is already on this daemon; place the pane beside one of its panes"
            )));
        }
        Ok(())
    }

    /// The tab a new helper of `parent` joins: the tab made for its helpers while it is hidden, or
    /// while Show Helpers has it on screen holding nothing but them. Else any hidden tab holding
    /// one of its helpers, as a tab made before tabs said whom they were made for does. Never a
    /// tab on screen that a person made, even of helpers alone.
    pub(super) fn helpers_tab(&self, parent: &str) -> Option<usize> {
        let helps = |pane: &str| {
            self.pane_index(pane)
                .is_some_and(|index| self.panes[index].record.parent.as_deref() == Some(parent))
        };
        let made_for = |tab: &Tab| tab.helpers_of.as_deref() == Some(parent);
        self.tabs
            .iter()
            .position(|tab| made_for(tab) && tab.hidden)
            .or_else(|| {
                self.tabs.iter().position(|tab| {
                    made_for(tab) && tab.layout.local_members().into_iter().all(helps)
                })
            })
            .or_else(|| {
                // Not the tab of a helper floating over a window, which holds that pane alone.
                self.tabs.iter().enumerate().position(|(index, tab)| {
                    tab.hidden
                        && !self.window_float_tab(index)
                        && tab.layout.local_members().into_iter().any(helps)
                })
            })
    }

    /// Puts a pane that is in no tab where `target` says, and announces the tab.
    pub(super) fn place(&mut self, pane: &str, target: Target) {
        match target {
            Target::Beside { pane: beside, side, ratio, join_zoom } => {
                let index = self.tab_of(&beside).expect("a checked neighbour is in a tab");
                let tab = &mut self.tabs[index];
                tab.layout
                    .root
                    .as_mut()
                    .expect("a checked tile has a split tree")
                    .insert(&beside, pane, side, ratio);
                if join_zoom && tab.zoomed().contains(&beside) {
                    let mut zoomed = tab.zoomed().to_vec();
                    zoomed.push(pane.to_string());
                    tab.set_zoom(zoomed);
                }
                let record = tab.record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
            }
            Target::Over { pane: anchor, bounds } => {
                let index = self.tab_of(&anchor).expect("a checked anchor is in a tab");
                self.tabs[index].layout.float(pane, bounds, None);
                let record = self.tabs[index].record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
            }
            Target::NewTab { name, label, hidden, floating } => {
                let mut layout = Layout::default();
                if let Some(bounds) = floating {
                    layout.float(pane, bounds, None);
                } else {
                    layout.tile(pane, None);
                }
                let tab = Tab {
                    name,
                    label,
                    color: None,
                    layout,
                    zoomed: None,
                    zoomed_panes: Vec::new(),
                    hidden,
                    helpers_of: None,
                    layout_generation: 0,
                    local_float_revision: 0,
                };
                let record = tab.record();
                self.tabs.push(tab);
                self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
            }
            Target::Helpers { parent, name, label } => {
                if let Some(index) = self.helpers_tab(&parent) {
                    self.tabs[index].layout.tile(pane, None);
                    let record = self.tabs[index].record();
                    self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                } else {
                    self.place(pane, Target::NewTab { name, label, hidden: true, floating: None });
                    self.tabs.last_mut().expect("a tab was just made").helpers_of = Some(parent);
                }
            }
            Target::Reopened { tab, fresh } => {
                self.place_reopened(pane, &tab, fresh);
            }
            Target::InTree {
                tab: name,
                layout,
                generation,
                label,
                color,
                hidden,
                zoomed_panes,
                ..
            } => {
                if let Some(index) = self.tab_index(&name) {
                    let tab = &mut self.tabs[index];
                    tab.layout = layout;
                    tab.layout_generation = generation;
                    if zoomed_panes.is_empty() {
                        tab.normalize_zoom();
                    } else {
                        tab.set_zoom(zoomed_panes);
                    }
                    let record = tab.record();
                    self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                } else {
                    let mut tab = Tab {
                        name,
                        label,
                        color,
                        layout,
                        zoomed: None,
                        zoomed_panes: Vec::new(),
                        hidden,
                        helpers_of: None,
                        layout_generation: generation,
                        local_float_revision: 0,
                    };
                    tab.set_zoom(zoomed_panes);
                    let record = tab.record();
                    self.tabs.push(tab);
                    self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
                }
            }
        }
    }

    /// Takes a pane out of its tab's tree, closing the tab if that left none of this daemon's
    /// panes in it: a part holding only other machines' panes has nothing here to run, and their
    /// own machines keep the tab (MIP-8, Fencil: spanning-tab-replicated-tree-with-foreign-leaves).
    /// Returns the tab's event, for the caller to emit when
    /// its own changes are done.
    pub(super) fn lift(&mut self, pane: &str) -> Payload {
        let index = self.tab_of(pane).expect("every pane is in a tab");
        let tab = &mut self.tabs[index];
        tab.layout.remove(pane);
        tab.normalize_zoom();
        if !tab.layout.local_members().is_empty() {
            return Payload::TabChanged(proto::TabChanged { tab: Some(tab.record()) });
        }
        let closed = self.tabs.remove(index);
        Payload::TabClosed(proto::TabClosed { tab: closed.name })
    }

    pub(super) fn resize(&mut self, resize: &pane_request::Resize) -> Reply {
        let Some(index) = self.tab_of(&resize.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", resize.pane));
        };
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let Some(direction) = side(resize.direction) else {
            return Reply::refused("the direction is not one of left, right, up or down");
        };
        let tab = &mut self.tabs[index];
        if let Some(floating) = tab.layout.float_index(&resize.pane) {
            let placement = &mut tab.layout.floating[floating].placement;
            let bounds = placement.bounds.resized(direction.shared(), resize.fraction);
            if placement.bounds == bounds {
                return Reply::already();
            }
            placement.bounds = bounds;
            return self.changed_float(index, &resize.pane);
        }
        let root = tab.layout.root.as_mut().expect("a non-floating pane is in the split tree");
        match root.resize(&resize.pane, direction, resize.fraction) {
            Resized::Moved => {
                let record = self.tabs[index].record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                Reply::done()
            }
            Resized::AtLimit => Reply::already(),
            Resized::NoDivider => Reply::refused(format!(
                "no split on that axis holds {}, so there is no divider to move",
                resize.pane
            )),
            Resized::Absent => unreachable!("the pane's tab was just found"),
        }
    }

    pub(super) fn zoom(&mut self, zoom: &pane_request::Zoom) -> Reply {
        let Some(index) = self.tab_of(&zoom.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", zoom.pane));
        };
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let tab = &mut self.tabs[index];
        if !tab.layout.has_local_tile(&zoom.pane) {
            return Reply::refused("split zoom applies to tiled panes");
        }
        if zoom.panes.is_empty()
            && !zoom.zoomed
            && tab.zoomed.as_ref().is_some_and(|current| current != &zoom.pane)
        {
            return Reply::already();
        }
        let zoomed = if zoom.panes.is_empty() && zoom.zoomed {
            vec![zoom.pane.clone()]
        } else {
            zoom.panes.clone()
        };
        let before = tab.zoomed().to_vec();
        tab.set_zoom(zoomed);
        if before == tab.zoomed() {
            return Reply::already();
        }
        let first = tab.zoomed().first().cloned();
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        if let Some(first) = first {
            self.record_pane(&first, PaneEvent::Zoomed);
        }
        Reply::done()
    }

    pub(super) fn swap(&mut self, swap: &pane_request::Swap) -> Reply {
        let (Some(index), Some(other)) = (self.tab_of(&swap.pane), self.tab_of(&swap.with)) else {
            return Reply::not_there(format!(
                "{} and {} are not both on this daemon",
                swap.pane, swap.with
            ));
        };
        if swap.pane == swap.with {
            return Reply::already();
        }
        if index != other {
            return Reply::refused("the two panes are in different tabs; move one instead");
        }
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let Some(root) = self.tabs[index]
            .layout
            .root
            .as_mut()
            .filter(|root| root.contains(&swap.pane) && root.contains(&swap.with))
        else {
            return Reply::refused("only tiled panes can swap split positions");
        };
        root.swap(&swap.pane, &swap.with);
        let mut zoomed = self.tabs[index].zoomed().to_vec();
        swap_zoomed(&mut zoomed, &swap.pane, &swap.with);
        self.tabs[index].set_zoom(zoomed);
        let record = self.tabs[index].record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    pub(super) fn set_floating(&mut self, set: &pane_request::SetFloating) -> Reply {
        use pane_request::set_floating::Change;

        let Some(index) = self.tab_of(&set.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", set.pane));
        };
        if self.quick_terminal_tab(index) {
            return Reply::refused("the quick terminal has its own panel");
        }
        if set.tab.as_ref().is_some_and(|tab| *tab != self.tabs[index].name) {
            return Reply::refused("the pane has moved to another tab");
        }
        if let Some(refused) = self.local_float_refusal(index) {
            return refused;
        }
        let Some(change) = set.change else {
            return Reply::refused("the request carries no floating change");
        };
        let tab = &mut self.tabs[index];
        let layout = &mut tab.layout;
        let floating = layout.float_index(&set.pane);
        match change {
            Change::Float(bounds) => {
                let bounds = match tab_layout::bounds(bounds) {
                    Ok(bounds) => bounds,
                    Err(why) => return Reply::refused(why),
                };
                if floating.is_some() {
                    return Reply::already();
                }
                let tiled = layout.neighbours(&set.pane);
                layout.remove(&set.pane);
                layout.float(&set.pane, bounds, tiled);
                tab.normalize_zoom();
            }
            Change::Tile(_) => {
                let Some(floating) = floating else { return Reply::already() };
                let entry = layout.floating.remove(floating);
                layout.tile(&set.pane, entry.placement.tiled.as_ref());
            }
            update => {
                let Some(floating) = floating else {
                    return Reply::refused("this pane is tiled; float it first");
                };
                let placement = &mut layout.floating[floating].placement;
                match update {
                    Change::Bounds(bounds) => {
                        let bounds = match tab_layout::bounds(bounds) {
                            Ok(bounds) => bounds,
                            Err(why) => return Reply::refused(why),
                        };
                        if placement.bounds == bounds {
                            return Reply::already();
                        }
                        placement.bounds = bounds;
                    }
                    Change::Minimized(minimized) => {
                        if placement.minimized == minimized {
                            return Reply::already();
                        }
                        placement.minimized = minimized;
                    }
                    Change::StackPosition(position) => {
                        use zeno_core::floating::StackPosition;
                        let position = match proto::StackPosition::try_from(position) {
                            Ok(proto::StackPosition::Front) => StackPosition::Front,
                            Ok(proto::StackPosition::Back) => StackPosition::Back,
                            _ => return Reply::refused("choose the front or back of the stack"),
                        };
                        let at = position.index(layout.floating.len());
                        if floating == at {
                            return Reply::already();
                        }
                        let entry = layout.floating.remove(floating);
                        layout.floating.insert(at, entry);
                    }
                    Change::Float(_) | Change::Tile(_) => unreachable!("handled before updates"),
                }
            }
        }
        self.changed_float(index, &set.pane)
    }

    fn changed_float(&mut self, index: usize, pane: &str) -> Reply {
        let tab = &mut self.tabs[index];
        tab.local_float_revision += 1;
        tab.layout.float_edits.insert(pane.to_string(), tab.local_float_revision);
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    pub(super) fn local_float_refusal(&self, index: usize) -> Option<Reply> {
        if self.tabs[index].hidden {
            return Some(Reply::refused(
                "show the hidden pane before changing its floating placement",
            ));
        }
        self.spans_machines(index)
    }

    /// Moves a pane where a request says. One floating over a window stops floating there.
    pub(super) fn move_pane(&mut self, moved: pane_request::Move) -> Reply {
        self.relocate(moved, false)
    }

    pub(super) fn relocate(&mut self, moved: pane_request::Move, keep_window_float: bool) -> Reply {
        let Some(source) = self.tab_of(&moved.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", moved.pane));
        };
        if self.quick_terminal_tab(source) {
            return Reply::refused("the quick terminal stays in its own hidden tab");
        }
        if matches!(
            moved.placement.as_ref().and_then(|placement| placement.r#where.as_ref()),
            Some(proto::placement::Where::Helpers(_))
        ) {
            return Reply::refused(
                "only a pane being made is placed among a parent's helpers; move this one beside \
                 one of them instead",
            );
        }
        let target = match self.target(moved.placement, &moved.pane, None) {
            Ok(target) => target,
            Err(reply) => return reply,
        };
        if matches!(target, Target::Beside { join_zoom: true, .. }) {
            return Reply::refused("only a pane being made can join the zoom beside its neighbour");
        }
        if let Target::Over { pane: anchor, bounds } = &target
            && self.tab_of(anchor) == Some(source)
        {
            use pane_request::set_floating::Change;
            let bounds = proto::floating::bounds_record(*bounds);
            let change = if self.tabs[source].layout.float_index(&moved.pane).is_some() {
                Change::Bounds(bounds)
            } else {
                Change::Float(bounds)
            };
            return self.set_floating(&pane_request::SetFloating {
                pane: moved.pane,
                tab: None,
                change: Some(change),
            });
        }
        let left_window_float = !keep_window_float && self.clear_window_float(&moved.pane);
        self.place_moved_pane(&moved.pane, source, target);
        // Reconciliation can move other panes, so finish using the checked layout first.
        if left_window_float {
            self.settle_window_floats_and_save();
        }
        Reply::done()
    }

    fn place_moved_pane(&mut self, pane: &str, source: usize, target: Target) {
        let source_name = self.tabs[source].name.clone();
        if matches!(&target, Target::InTree { tab, .. } if *tab == source_name) {
            // The tree already says where the pane goes in the tab it is in, and lifting it
            // first could close this daemon's part of the tab only to open it again.
            self.place(pane, target);
            log::info("daemon.pane.moved", fields! { "pane" => pane, "from" => source_name });
            return;
        }
        let staying = matches!(&target, Target::Beside { pane, .. }
            if self.tab_of(pane) == Some(source));
        let from_float = staying && self.tabs[source].layout.float_index(pane).is_some();
        let hiding = matches!(&target, Target::NewTab { hidden: true, .. });
        let hidden_from =
            (hiding && !self.tabs[source].hidden).then(|| place_in(&self.tabs[source], pane));
        if staying {
            self.tabs[source].layout.remove(pane);
        } else {
            let source_event = self.lift(pane);
            self.emit(source_event);
        }
        if from_float {
            let tab = &mut self.tabs[source];
            tab.local_float_revision += 1;
            tab.layout.float_edits.insert(pane.to_string(), tab.local_float_revision);
        }
        self.place(pane, target);
        if let Some(index) = self.pane_index(pane) {
            self.panes[index].hidden_from = hidden_from;
            self.persister.changed();
        }
        log::info("daemon.pane.moved", fields! { "pane" => pane, "from" => source_name });
    }

    // -----------------------------------------------------------------------------------------
    // Tabs

    pub(super) fn close_tab(&mut self, name: &str) -> Reply {
        let Some(index) = self.tab_index(name) else {
            return Reply::not_there(format!("no tab {name} on this daemon"));
        };
        for pane in self.tabs[index]
            .layout
            .local_members()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
        {
            self.remember_closing(&pane, false);
        }
        let tab = self.tabs.remove(index);
        self.emit(Payload::TabClosed(proto::TabClosed { tab: tab.name.clone() }));
        for pane in tab.layout.local_members() {
            self.forget(pane, proto::CloseReason::Requested, None);
        }
        Reply::done()
    }

    /// Moves a pane into a new hidden tab of its own, as a window's hide does. A pane in a
    /// hidden tab is left there.
    pub(crate) fn hide_pane(&mut self, pane: &str) -> Reply {
        let Some(tab) = self.tab_of(pane) else {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        };
        if self.is_window_float(pane) {
            // Already alone in a hidden tab: it stays, as a hidden pane.
            self.leave_window_float(pane);
            return Reply::done();
        }
        if self.tabs[tab].hidden {
            return Reply::already();
        }
        let new_tab = proto::placement::NewTab {
            floating: None,
            tab: Minter::new(Mint::Drawn).tab().to_string(),
            label: Some(proto::Label::default()),
            hidden: true,
        };
        self.move_pane(pane_request::Move {
            pane: pane.to_string(),
            placement: Some(proto::Placement {
                r#where: Some(proto::placement::Where::NewTab(new_tab)),
            }),
        })
    }

    /// Shows the hidden tab holding a pane, whole, as a window's show does. A pane in a tab
    /// that is shown is left there.
    pub(crate) fn show_pane(&mut self, pane: &str) -> Reply {
        let Some(tab) = self.tab_of(pane) else {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        };
        if !self.tabs[tab].hidden {
            return Reply::already();
        }
        let label = self
            .pane_index(pane)
            .and_then(|held| self.panes[held].record.parent.as_deref())
            .and_then(|parent| self.pane_index(parent))
            .and_then(|parent| self.panes[parent].record.name_or_callsign())
            .and_then(|parent_name| {
                proto::making::restored_helpers_label(parent_name, Some(&self.tabs[tab].label))
            });
        let tab = self.tabs[tab].name.clone();
        self.set_tab_hidden(tab_request::SetHidden { tab, hidden: false, label })
    }

    pub(super) fn set_tab_hidden(&mut self, set: tab_request::SetHidden) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        if !set.hidden && self.quick_terminal_tab(index) {
            return Reply::refused("show the quick terminal with core.toggle_quick_terminal");
        }
        if !set.hidden {
            let floating: Vec<String> = self.tabs[index]
                .layout
                .local_members()
                .into_iter()
                .filter(|pane| self.is_window_float(pane))
                .map(str::to_string)
                .collect();
            for pane in floating {
                self.leave_window_float(&pane);
            }
        }
        if self.tabs[index].hidden && !set.hidden {
            if let Some(reply) = self.show_where_hidden_from(index) {
                return reply;
            }
            self.forget_hidden_from(index);
        }
        let tab = &mut self.tabs[index];
        let label = set
            .label
            .filter(|label| label.generation >= tab.label.generation && *label != tab.label);
        if tab.hidden == set.hidden && label.is_none() {
            return Reply::already();
        }
        let brought_forward = tab.hidden && !set.hidden;
        tab.hidden = set.hidden;
        if let Some(label) = label {
            tab.label = label;
        }
        let record = tab.record();
        if brought_forward {
            self.keep_shown_helpers(index);
        }
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    /// Shows the pane alone in hidden tab `index` back where somebody hid it from: the tab it
    /// left, as Reopen Pane puts a closed pane back. None, to show the tab as it is, when the
    /// tab holds more than that pane, the pane was hidden as it was made, or the tab it left
    /// cannot take it back. In the last case a float still gets its bounds in the current tab.
    fn show_where_hidden_from(&mut self, index: usize) -> Option<Reply> {
        let pane = match self.tabs[index].layout.members().as_slice() {
            [pane] => (*pane).to_string(),
            _ => return None,
        };
        let held = self.pane_index(&pane)?;
        let mut from = self.panes[held].hidden_from.clone()?;
        let back = self.tab_index(&from.name).filter(|&old| {
            let old = &self.tabs[old];
            !old.hidden && !old.layout.has_foreign()
        });
        if let Some(floating) = &mut from.floating {
            floating.placement.minimized = false;
            if back.is_none() {
                let tab = &mut self.tabs[index];
                tab.layout.remove(&pane);
                tab.layout.restore_float(&pane, floating);
            }
        }
        if back.is_none() {
            let tab = &mut self.tabs[index];
            let revision = restore_float_edit(&mut tab.layout, &pane, Some(&from));
            tab.local_float_revision = tab.local_float_revision.max(revision);
        }
        let back = back?;
        let lifted = self.lift(&pane);
        self.emit(lifted);
        // The lift closed the hidden tab, which may have come before the one going back.
        let back = self.tab_index(&from.name).unwrap_or(back);
        let tab = self.put_back_into(back, &pane, Some(&from));
        self.panes[held].hidden_from = None;
        self.persister.changed();
        log::info("daemon.pane.shown_back", fields! { "pane" => pane, "tab" => tab });
        Some(Reply::done())
    }

    /// Forgets where the panes of tab `index` were hidden from, as it is shown whole.
    fn forget_hidden_from(&mut self, index: usize) {
        let held: Vec<String> =
            self.tabs[index].layout.local_members().into_iter().map(str::to_string).collect();
        for pane in &mut self.panes {
            if pane.hidden_from.is_some() && held.contains(&pane.record.pane) {
                pane.hidden_from = None;
                self.persister.changed();
            }
        }
    }

    pub(super) fn rename_tab(&mut self, rename: tab_request::Rename) -> Reply {
        let Some(index) = self.tab_index(&rename.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", rename.tab));
        };
        let Some(label) = rename.label else {
            return Reply::refused("the rename carries no label");
        };
        let tab = &mut self.tabs[index];
        if label.generation < tab.label.generation {
            return Reply::refused(format!(
                "this tab's name is at generation {}, newer than the {} this rename carries",
                tab.label.generation, label.generation
            ));
        }
        if label == tab.label {
            return Reply::already();
        }
        tab.label = label;
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    pub(super) fn set_tab_color(&mut self, set: tab_request::SetColor) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        let Some(color) = set.color else {
            return Reply::refused("the request carries no tab color generation");
        };
        let color = match canonical_tab_color(color) {
            Ok(color) => color,
            Err(refusal) => return refusal,
        };
        let tab = &mut self.tabs[index];
        let current = tab
            .color
            .as_ref()
            .map_or((0, None), |color| (color.generation, color.value.as_deref()));
        match (color.generation, color.value.as_deref()).cmp(&current) {
            std::cmp::Ordering::Less => {
                return Reply::refused("this tab already holds a newer color");
            }
            std::cmp::Ordering::Equal => return Reply::already(),
            std::cmp::Ordering::Greater => {}
        }
        tab.color = Some(color);
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    pub(super) fn set_split_ratio(&mut self, set: &tab_request::SetSplitRatio) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let path: Option<Vec<tree::Branch>> = set.path.iter().map(|&step| branch(step)).collect();
        let Some(path) = path else {
            return Reply::refused("a step in the path is neither first nor second");
        };
        let Some(root) = self.tabs[index].layout.root.as_mut() else {
            return Reply::refused("the tab has no split tree");
        };
        match root.set_ratio(&path, set.ratio) {
            Ok(true) => {
                let record = self.tabs[index].record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                Reply::done()
            }
            Ok(false) => Reply::already(),
            Err(why) => Reply::refused(why),
        }
    }

    pub(super) fn set_tree(&mut self, set: tab_request::SetTree) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        let complete = set.floating.is_some();
        let layout = match Layout::from_record(set.root.as_ref(), set.floating) {
            Ok(layout) => layout,
            Err(why) => return Reply::refused(why),
        };
        if !set.zoomed_panes.is_empty() && (set.zoomed.is_some() || set.zoomed_panes.len() < 2) {
            return Reply::refused("use zoomed_panes for two or more tiles and zoomed for one");
        }
        if let Some(zoomed) = &set.zoomed
            && !layout.has_tile(zoomed)
        {
            return Reply::refused(format!(
                "the tree is zoomed on {zoomed}, which it does not name"
            ));
        }
        let mut zoomed = set.zoomed_panes;
        zoomed.extend(set.zoomed);
        let zoomed = normalize_zoom(zoomed, layout.root.iter().flat_map(Node::leaves));
        let held = &self.tabs[index];
        if held.layout == layout
            && held.zoomed() == zoomed
            && held.layout_generation == set.generation
        {
            return Reply::already();
        }
        if let Err(refused) = self.check_layout(
            &set.tab,
            &layout,
            complete,
            (set.generation, set.based_on, set.based_on_local_float_revision),
            None,
        ) {
            return refused;
        }
        let tab = &mut self.tabs[index];
        tab.layout = layout;
        tab.set_zoom(zoomed);
        tab.layout_generation = set.generation;
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    /// The refusal for a change to the arrangement of a tab whose tree holds another machine's
    /// panes. A window writes that tab's tree whole (`SetTree`); a change made here would race
    /// the window's next write and could be lost to it (MIP-8, section 3; Fencil:
    /// spanning-tab-merge-and-window-writes).
    fn spans_machines(&self, index: usize) -> Option<Reply> {
        let tab = &self.tabs[index];
        tab.layout.has_foreign().then(|| {
            Reply::refused(format!(
                "tab {} spans machines, so its arrangement is the window's to write as a whole \
                 tree; ask the window, which sends it to every machine the tab is on",
                tab.name
            ))
        })
    }
}
