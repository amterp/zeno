//! A tab's panes as a binary tree of splits.
//!
//! The daemon holds the tree itself rather than rectangles, and sends it as a tree: a client
//! draws it at whatever size its window is, and nobody reconstructs a shape from coordinates
//! (MIP-3, section 2). Pure: nothing here knows a PTY exists.

use zeno_core::intent;
use zeno_core::mirror::backend::SplitAxis;
use zeno_core::resize;

/// How a split divides its area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Axis {
    /// Side by side; `first` is the left child.
    Columns,
    /// One above the other; `first` is the upper child.
    Rows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Side {
    fn axis(self) -> Axis {
        match self {
            Side::Left | Side::Right => Axis::Columns,
            Side::Up | Side::Down => Axis::Rows,
        }
    }

    /// Whether this side is the second child of a split on its axis.
    fn is_after(self) -> bool {
        matches!(self, Side::Right | Side::Down)
    }

    /// The core's word for it, whose resize rule this tree shares with a window's.
    pub(crate) fn shared(self) -> intent::Side {
        match self {
            Side::Left => intent::Side::Left,
            Side::Right => intent::Side::Right,
            Side::Up => intent::Side::Up,
            Side::Down => intent::Side::Down,
        }
    }
}

impl Axis {
    fn shared(self) -> SplitAxis {
        match self {
            Axis::Columns => SplitAxis::Columns,
            Axis::Rows => SplitAxis::Rows,
        }
    }
}

/// Which child a step down the tree takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Branch {
    First,
    Second,
}

impl Branch {
    fn shared(self) -> intent::Branch {
        match self {
            Branch::First => intent::Branch::First,
            Branch::Second => intent::Branch::Second,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Node {
    Pane(String),
    /// A pane on another machine, in a tab that spans machines (MIP-8, Fencil:
    /// spanning-tab-replicated-tree-with-foreign-leaves). Kept in its place and
    /// carried through every save, restore and handoff, and never run: `daemon` is the name the
    /// window that wrote it gives that machine, and only a window reads it.
    Foreign {
        pane: String,
        daemon: String,
    },
    Split {
        axis: Axis,
        /// The first child's share of the area, strictly between 0 and 1.
        ratio: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

/// Where a pane sat in its tab, for putting it back after it closes: the panes on the other side
/// of the split that held it, which side of them it was on, and their share of that split.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Neighbours {
    pub(crate) leaves: Vec<String>,
    pub(crate) side: Side,
    pub(crate) ratio: f32,
}

/// What a resize did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resized {
    Moved,
    /// The divider was already as far as it goes.
    AtLimit,
    /// No split on that axis holds the pane.
    NoDivider,
    Absent,
}

impl Node {
    pub(crate) fn contains(&self, pane: &str) -> bool {
        self.path_to(pane).is_some()
    }

    /// Every pane this daemon runs, first child before second: left to right and top to bottom.
    /// A foreign leaf is not one of them.
    pub(crate) fn panes(&self) -> Vec<&str> {
        let mut found = Vec::new();
        self.collect(&mut found, false);
        found
    }

    /// Every leaf, this daemon's panes and other machines' alike, in the same order.
    pub(crate) fn leaves(&self) -> Vec<&str> {
        let mut found = Vec::new();
        self.collect(&mut found, true);
        found
    }

    /// Whether any leaf, this daemon's or another machine's, is `pane`.
    pub(crate) fn has_leaf(&self, pane: &str) -> bool {
        self.leaves().contains(&pane)
    }

    pub(crate) fn has_foreign(&self) -> bool {
        match self {
            Node::Pane(_) => false,
            Node::Foreign { .. } => true,
            Node::Split { first, second, .. } => first.has_foreign() || second.has_foreign(),
        }
    }

    fn collect<'a>(&'a self, into: &mut Vec<&'a str>, foreign: bool) {
        match self {
            Node::Pane(name) => into.push(name),
            Node::Foreign { pane, .. } if foreign => into.push(pane),
            Node::Foreign { .. } => {}
            Node::Split { first, second, .. } => {
                first.collect(into, foreign);
                second.collect(into, foreign);
            }
        }
    }

    /// Puts `new` on `side` of `beside`, with `beside` keeping `ratio` of the area they share.
    /// False when `beside` is not in this tree.
    pub(crate) fn insert(&mut self, beside: &str, new: &str, side: Side, ratio: f32) -> bool {
        let Some(path) = self.path_to(beside) else { return false };
        let leaf = self.at_mut(&path).expect("the path was just found");
        let existing = Node::Pane(beside.to_string());
        let added = Node::Pane(new.to_string());
        *leaf = if side.is_after() {
            split(side.axis(), ratio, existing, added)
        } else {
            split(side.axis(), clamp_ratio(1.0 - ratio), added, existing)
        };
        true
    }

    /// Puts `new` after everything here, as a column as wide as the share each pane already in
    /// the tree would have if they were columns too: a tree only ever grown this way stays even.
    pub(crate) fn append_column(&mut self, new: &str) {
        #[expect(clippy::cast_precision_loss, reason = "a tab holds a handful of panes")]
        let held = self.leaves().len() as f32;
        let existing = Box::new(std::mem::replace(self, Node::Pane(String::new())));
        *self = Node::Split {
            axis: Axis::Columns,
            ratio: held / (held + 1.0),
            first: existing,
            second: Box::new(Node::Pane(new.to_string())),
        };
    }

    /// This tree without `pane`, its sibling taking the parent split's place. `None` when the
    /// pane was the whole tree. Also says whether the pane was here at all.
    pub(crate) fn without(self, pane: &str) -> (Option<Node>, bool) {
        match self {
            Node::Pane(name) if name == pane => (None, true),
            leaf @ (Node::Pane(_) | Node::Foreign { .. }) => (Some(leaf), false),
            Node::Split { axis, ratio, first, second } => {
                let (first, found) = first.without(pane);
                if found {
                    let rest = match first {
                        Some(first) => split(axis, ratio, first, *second),
                        None => *second,
                    };
                    return (Some(rest), true);
                }
                let first = first.expect("a pane not found leaves its subtree whole");
                let (second, found) = second.without(pane);
                match second {
                    Some(second) => (Some(split(axis, ratio, first, second)), found),
                    None => (Some(first), found),
                }
            }
        }
    }

    /// Where `pane` sits ([`Neighbours`]). None when it is the whole tree, or not here.
    pub(crate) fn neighbours(&self, pane: &str) -> Option<Neighbours> {
        let path = self.path_to(pane)?;
        let (last, above) = path.split_last()?;
        let Some(Node::Split { axis, ratio, first, second }) = self.at(above) else {
            unreachable!("a pane's parent is a split")
        };
        let (sibling, after) = match last {
            Branch::First => (second, false),
            Branch::Second => (first, true),
        };
        let side = match (axis, after) {
            (Axis::Columns, false) => Side::Left,
            (Axis::Columns, true) => Side::Right,
            (Axis::Rows, false) => Side::Up,
            (Axis::Rows, true) => Side::Down,
        };
        let ratio = if after { *ratio } else { clamp_ratio(1.0 - *ratio) };
        let leaves = sibling.leaves().into_iter().map(str::to_string).collect();
        Some(Neighbours { leaves, side, ratio })
    }

    /// Puts `pane` back where [`Node::neighbours`] said it was. Exactly there when a subtree
    /// holds just those leaves, in that order; beside the first of them still here when the tree
    /// has changed since; false, changing nothing, when none of them is here.
    pub(crate) fn put_back(&mut self, pane: &str, neighbours: &Neighbours) -> bool {
        let Neighbours { leaves, side, ratio } = neighbours;
        let ratio = clamp_ratio(*ratio);
        if let Some(path) = self.path_holding_exactly(leaves) {
            let node = self.at_mut(&path).expect("the path was just found");
            let existing = std::mem::replace(node, Node::Pane(String::new()));
            let added = Node::Pane(pane.to_string());
            *node = if side.is_after() {
                split(side.axis(), ratio, existing, added)
            } else {
                split(side.axis(), clamp_ratio(1.0 - ratio), added, existing)
            };
            return true;
        }
        let present = self.leaves().into_iter().find(|leaf| leaves.iter().any(|held| held == leaf));
        match present.map(str::to_string) {
            Some(beside) => self.insert(&beside, pane, *side, ratio),
            None => false,
        }
    }

    /// The path to the node whose leaves are exactly `leaves`, in order.
    fn path_holding_exactly(&self, leaves: &[String]) -> Option<Vec<Branch>> {
        if self.leaves() == leaves.iter().map(String::as_str).collect::<Vec<_>>() {
            return Some(Vec::new());
        }
        let Node::Split { first, second, .. } = self else { return None };
        for (branch, child) in [(Branch::First, first), (Branch::Second, second)] {
            if let Some(mut path) = child.path_holding_exactly(leaves) {
                path.insert(0, branch);
                return Some(path);
            }
        }
        None
    }

    /// Exchanges two panes' places. False unless both are here.
    pub(crate) fn swap(&mut self, one: &str, other: &str) -> bool {
        if !self.contains(one) || !self.contains(other) {
            return false;
        }
        self.rename_each(&mut |name| {
            if name == one {
                other.to_string()
            } else if name == other {
                one.to_string()
            } else {
                name.to_string()
            }
        });
        true
    }

    fn rename_each(&mut self, rename: &mut impl FnMut(&str) -> String) {
        match self {
            Node::Pane(name) => *name = rename(name),
            Node::Foreign { .. } => {}
            Node::Split { first, second, .. } => {
                first.rename_each(rename);
                second.rename_each(rename);
            }
        }
    }

    /// Moves the split at `path` to `ratio`. `Ok(false)` when it was already there.
    pub(crate) fn set_ratio(&mut self, path: &[Branch], ratio: f32) -> Result<bool, String> {
        if !(ratio.is_finite() && ratio > 0.0 && ratio < 1.0) {
            return Err(format!("a ratio is strictly between 0 and 1, and {ratio} is not"));
        }
        match self.at_mut(path) {
            Some(Node::Split { ratio: current, .. }) => {
                let changed = (*current - ratio).abs() > f32::EPSILON;
                *current = ratio;
                Ok(changed)
            }
            Some(Node::Pane(_) | Node::Foreign { .. }) | None => {
                Err(format!("there is no split at {path:?}"))
            }
        }
    }

    /// Moves the divider nearest `pane` on `direction`'s axis, in that direction.
    ///
    /// The divider is the one on `direction`'s side of the pane when there is one, else the one
    /// on the other side - so "resize right" moves a divider right whichever side of it the pane
    /// is on. `fraction` is a share of that split's area.
    pub(crate) fn resize(&mut self, pane: &str, direction: Side, fraction: Option<f32>) -> Resized {
        let Some(path) = self.path_to(pane) else { return Resized::Absent };
        let turns: Vec<resize::Turn> = path
            .iter()
            .enumerate()
            .filter_map(|(depth, branch)| match self.at(&path[..depth]) {
                Some(Node::Split { axis, .. }) => {
                    Some(resize::Turn { branch: branch.shared(), axis: axis.shared() })
                }
                _ => None,
            })
            .collect();
        let Some(depth) = resize::divider(&turns, direction.shared()) else {
            return Resized::NoDivider;
        };
        let Some(Node::Split { ratio, .. }) = self.at_mut(&path[..depth]) else {
            unreachable!("the depth was chosen because a split is there")
        };
        let Some(moved) = resize::stepped(*ratio, direction.shared(), fraction) else {
            return Resized::AtLimit;
        };
        *ratio = moved;
        Resized::Moved
    }

    fn path_to(&self, pane: &str) -> Option<Vec<Branch>> {
        match self {
            Node::Pane(name) => (name == pane).then(Vec::new),
            Node::Foreign { .. } => None,
            Node::Split { first, second, .. } => {
                for (branch, child) in [(Branch::First, first), (Branch::Second, second)] {
                    if let Some(mut path) = child.path_to(pane) {
                        path.insert(0, branch);
                        return Some(path);
                    }
                }
                None
            }
        }
    }

    fn at(&self, path: &[Branch]) -> Option<&Node> {
        let Some((step, rest)) = path.split_first() else { return Some(self) };
        match (self, step) {
            (Node::Split { first, .. }, Branch::First) => first.at(rest),
            (Node::Split { second, .. }, Branch::Second) => second.at(rest),
            (Node::Pane(_) | Node::Foreign { .. }, _) => None,
        }
    }

    fn at_mut(&mut self, path: &[Branch]) -> Option<&mut Node> {
        let Some((step, rest)) = path.split_first() else { return Some(self) };
        match (self, step) {
            (Node::Split { first, .. }, Branch::First) => first.at_mut(rest),
            (Node::Split { second, .. }, Branch::Second) => second.at_mut(rest),
            (Node::Pane(_) | Node::Foreign { .. }, _) => None,
        }
    }
}

// Subtracting a tiny share from 1.0 can round to 1.0, including in older saved neighbours.
fn clamp_ratio(ratio: f32) -> f32 {
    ratio.clamp(0.0_f32.next_up(), 1.0_f32.next_down())
}

fn split(axis: Axis, ratio: f32, first: Node, second: Node) -> Node {
    Node::Split { axis, ratio, first: Box::new(first), second: Box::new(second) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(name: &str) -> Node {
        Node::Pane(name.to_string())
    }

    /// `a | b` at `ratio`.
    fn columns(ratio: f32, first: Node, second: Node) -> Node {
        split(Axis::Columns, ratio, first, second)
    }

    fn rows(ratio: f32, first: Node, second: Node) -> Node {
        split(Axis::Rows, ratio, first, second)
    }

    /// The same shape, with ratios equal to within float rounding.
    #[track_caller]
    fn assert_shaped(actual: &Node, expected: &Node) {
        fn same(actual: &Node, expected: &Node) -> bool {
            match (actual, expected) {
                (Node::Pane(a), Node::Pane(b)) => a == b,
                (Node::Foreign { .. }, Node::Foreign { .. }) => actual == expected,
                (
                    Node::Split { axis, ratio, first, second },
                    Node::Split { axis: axis_b, ratio: ratio_b, first: first_b, second: second_b },
                ) => {
                    axis == axis_b
                        && (ratio - ratio_b).abs() < 1e-5
                        && same(first, first_b)
                        && same(second, second_b)
                }
                _ => false,
            }
        }
        assert!(same(actual, expected), "got {actual:?}\nwanted {expected:?}");
    }

    #[test]
    fn a_pane_goes_on_the_side_asked_and_the_existing_pane_keeps_its_share() {
        let cases = [
            (Side::Right, columns(0.7, pane("a"), pane("b"))),
            (Side::Down, rows(0.7, pane("a"), pane("b"))),
            (Side::Left, columns(1.0 - 0.7, pane("b"), pane("a"))),
            (Side::Up, rows(1.0 - 0.7, pane("b"), pane("a"))),
        ];
        for (side, expected) in cases {
            let mut tree = pane("a");
            assert!(tree.insert("a", "b", side, 0.7));
            assert_shaped(&tree, &expected);
        }
    }

    #[test]
    fn inserting_beside_a_nested_pane_splits_only_that_leaf() {
        let mut tree = columns(0.5, pane("a"), pane("b"));
        assert!(tree.insert("b", "c", Side::Down, 0.5));
        assert_shaped(&tree, &columns(0.5, pane("a"), rows(0.5, pane("b"), pane("c"))));
        assert_eq!(tree.panes(), ["a", "b", "c"]);
        assert!(!tree.insert("missing", "d", Side::Down, 0.5));
    }

    #[test]
    fn columns_appended_one_by_one_stay_even() {
        let mut tree = pane("a");
        tree.append_column("b");
        tree.append_column("c");
        let thirds = columns(2.0 / 3.0, columns(0.5, pane("a"), pane("b")), pane("c"));
        assert_shaped(&tree, &thirds);
        assert_eq!(tree.panes(), ["a", "b", "c"]);
    }

    #[test]
    fn removing_a_pane_hands_its_place_to_its_sibling() {
        let tree = columns(0.3, pane("a"), rows(0.6, pane("b"), pane("c")));
        assert_eq!(tree.clone().without("b"), (Some(columns(0.3, pane("a"), pane("c"))), true));
        assert_eq!(tree.clone().without("a"), (Some(rows(0.6, pane("b"), pane("c"))), true));
        assert_eq!(tree.clone().without("missing"), (Some(tree.clone()), false));
        assert_eq!(pane("a").without("a"), (None, true));
    }

    #[test]
    fn swapping_exchanges_places_and_leaves_ratios_alone() {
        let mut tree = columns(0.3, pane("a"), rows(0.6, pane("b"), pane("c")));
        assert!(tree.swap("a", "c"));
        assert_shaped(&tree, &columns(0.3, pane("c"), rows(0.6, pane("b"), pane("a"))));
        assert!(!tree.swap("a", "missing"));
    }

    #[test]
    fn a_ratio_is_set_by_the_turns_to_its_split() {
        let mut tree = columns(0.5, pane("a"), rows(0.5, pane("b"), pane("c")));
        assert_eq!(tree.set_ratio(&[Branch::Second], 0.25), Ok(true));
        assert_eq!(tree.set_ratio(&[Branch::Second], 0.25), Ok(false));
        assert_shaped(&tree, &columns(0.5, pane("a"), rows(0.25, pane("b"), pane("c"))));
        assert!(tree.set_ratio(&[Branch::First], 0.5).is_err(), "a pane is not a split");
        assert!(tree.set_ratio(&[], 1.0).is_err(), "1 leaves the second child nothing");
        assert!(tree.set_ratio(&[], f32::NAN).is_err());
    }

    #[test]
    fn resizing_moves_the_divider_on_the_named_side_in_that_direction() {
        let mut tree = columns(0.5, pane("a"), pane("b"));
        assert_eq!(tree.resize("a", Side::Right, Some(0.1)), Resized::Moved);
        assert_shaped(&tree, &columns(0.6, pane("a"), pane("b")));
        // `b` has no neighbour to its right, so the divider on its left moves right instead.
        assert_eq!(tree.resize("b", Side::Right, Some(0.1)), Resized::Moved);
        assert_shaped(&tree, &columns(0.7, pane("a"), pane("b")));
        assert_eq!(tree.resize("a", Side::Left, None), Resized::Moved);
        assert_shaped(&tree, &columns(0.65, pane("a"), pane("b")));
    }

    #[test]
    fn resizing_takes_the_nearest_split_on_the_axis() {
        let mut tree = columns(0.5, pane("a"), columns(0.5, pane("b"), pane("c")));
        assert_eq!(tree.resize("b", Side::Right, Some(0.1)), Resized::Moved);
        assert_shaped(&tree, &columns(0.5, pane("a"), columns(0.6, pane("b"), pane("c"))));
        assert_eq!(tree.resize("b", Side::Left, Some(0.1)), Resized::Moved);
        assert_shaped(&tree, &columns(0.4, pane("a"), columns(0.6, pane("b"), pane("c"))));
    }

    #[test]
    fn a_resize_saturates_and_then_says_so() {
        let mut tree = rows(0.5, pane("a"), pane("b"));
        assert_eq!(tree.resize("a", Side::Down, Some(10.0)), Resized::Moved);
        assert_shaped(&tree, &rows(0.9, pane("a"), pane("b")));
        assert_eq!(tree.resize("a", Side::Down, None), Resized::AtLimit);
        assert_eq!(tree.resize("a", Side::Right, None), Resized::NoDivider);
        assert_eq!(tree.resize("missing", Side::Down, None), Resized::Absent);
    }

    fn foreign(name: &str) -> Node {
        Node::Foreign { pane: name.to_string(), daemon: "devenv".to_string() }
    }

    #[test]
    fn a_foreign_leaf_is_a_leaf_and_not_one_of_this_daemons_panes() {
        let tree = columns(0.5, pane("a"), rows(0.5, foreign("x"), pane("b")));
        assert_eq!(tree.panes(), ["a", "b"]);
        assert_eq!(tree.leaves(), ["a", "x", "b"]);
        assert!(tree.has_foreign());
        assert!(!columns(0.5, pane("a"), pane("b")).has_foreign());
        assert!(!tree.contains("x"), "only this daemon's panes are found by name");
    }

    #[test]
    fn local_changes_keep_every_foreign_leaf_where_it_was() {
        let mut tree = columns(0.5, pane("a"), foreign("x"));
        assert!(tree.insert("a", "b", Side::Down, 0.5));
        assert_shaped(&tree, &columns(0.5, rows(0.5, pane("a"), pane("b")), foreign("x")));
        assert!(!tree.insert("x", "c", Side::Down, 0.5), "a foreign leaf is split by a window");
        assert!(tree.swap("a", "b"));
        assert_shaped(&tree, &columns(0.5, rows(0.5, pane("b"), pane("a")), foreign("x")));
        assert!(!tree.swap("a", "x"));
        let (rest, found) = tree.without("a");
        assert!(found);
        assert_shaped(&rest.expect("b and x remain"), &columns(0.5, pane("b"), foreign("x")));
    }

    #[test]
    fn a_column_appended_beside_foreign_leaves_counts_them() {
        let mut tree = columns(0.5, pane("a"), foreign("x"));
        tree.append_column("b");
        assert_shaped(&tree, &columns(2.0 / 3.0, columns(0.5, pane("a"), foreign("x")), pane("b")));
    }

    #[test]
    fn a_foreign_leaf_serializes_under_its_own_tag() {
        let json = serde_json::to_string(&foreign("x")).expect("a tree serializes");
        assert_eq!(json, r#"{"foreign":{"pane":"x","daemon":"devenv"}}"#);
        let back: Node = serde_json::from_str(&json).expect("and reads back");
        assert_eq!(back, foreign("x"));
    }

    /// A pane closed out of an unchanged tab goes back exactly where it was, whichever side of
    /// its split it was on and however deep.
    #[test]
    fn a_closed_pane_goes_back_exactly_where_it_was() {
        let trees = [
            columns(0.3, pane("a"), rows(0.6, pane("b"), pane("c"))),
            columns(0.3, rows(0.6, pane("b"), pane("c")), pane("a")),
            rows(0.25, pane("a"), columns(0.5, pane("b"), pane("c"))),
            columns(0.7, pane("b"), rows(0.4, pane("a"), pane("c"))),
        ];
        for tree in trees {
            for closing in ["a", "b", "c"] {
                let neighbours = tree.neighbours(closing).expect("each pane shares its tab");
                let (rest, found) = tree.clone().without(closing);
                assert!(found);
                let mut rest = rest.expect("two panes are left");
                assert!(rest.put_back(closing, &neighbours), "{closing} out of {tree:?}");
                assert_shaped(&rest, &tree);
            }
        }
    }

    /// Once the panes beside it have moved, it goes beside the first of them that is still
    /// there, and nowhere when none is.
    #[test]
    fn a_closed_pane_goes_beside_a_neighbour_left_once_its_place_is_gone() {
        let tree = columns(0.3, pane("a"), rows(0.6, pane("b"), pane("c")));
        let neighbours = tree.neighbours("a").unwrap();
        assert_eq!(neighbours.leaves, ["b", "c"]);
        assert_eq!(neighbours.side, Side::Left);

        let mut rearranged = columns(0.5, pane("c"), pane("d"));
        assert!(rearranged.put_back("a", &neighbours));
        assert_shaped(&rearranged, &columns(0.5, columns(0.3, pane("a"), pane("c")), pane("d")));

        let mut elsewhere = columns(0.5, pane("d"), pane("e"));
        assert!(!elsewhere.put_back("a", &neighbours));
        assert_shaped(&elsewhere, &columns(0.5, pane("d"), pane("e")));
    }

    #[test]
    fn a_pane_alone_in_its_tab_has_no_neighbours() {
        assert_eq!(pane("a").neighbours("a"), None);
        assert_eq!(columns(0.5, pane("a"), pane("b")).neighbours("z"), None);
    }
}
