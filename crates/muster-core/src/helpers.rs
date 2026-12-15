//! Which helpers a list of panes shows under their parent (MIP-7, section 3; Fencil:
//! shown-helper-stays-nested, helper-pills), decided once for
//! the agent list and for `muster window`, so that the two never disagree about where a helper
//! is. And whether a quiet helper asks for the person after all, decided once for a window and
//! for the daemon keeping what waits on the human (MIP-10, section 4; Fencil:
//! public-api-subscription-events-and-budgets). And which parents have
//! closed, for a window to tell the machines that cannot see it (MIP-7, section 6; Fencil:
//! helpers-close-with-maker).

use std::collections::{BTreeMap, BTreeSet};

use crate::composition::DaemonId;
use crate::mirror::Mirror;
use crate::mirror::backend::{ClosedPane, Closing, PaneId};

/// Rank helpers by tab and daemon, keeping the pane order within each daemon's part.
pub fn order<'a>(mut helpers: Vec<(&str, &str, &'a str)>) -> BTreeMap<&'a str, usize> {
    helpers.sort_by_key(|(tab, daemon, _)| (*tab, *daemon));
    helpers.into_iter().enumerate().map(|(index, (_, _, pane))| (pane, index + 1)).collect()
}

/// Whether a pane's parent can hear from it, as whoever asks can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParentHearing {
    /// The pane is no helper, or its parent has closed.
    None,
    /// The parent's pane holds an agent, on a machine that answers.
    Hears,
    /// The parent's pane holds no agent, or its machine is not answering.
    CannotHear,
}

/// Whether a pane asks for nobody: it is quiet, and it is not a helper whose parent cannot hear
/// it. Such a helper asks for the person as if it were not quiet, since nobody else can act
/// (MIP-7, section 4; Fencil: helper-notices-to-parent-and-escalation).
#[must_use]
pub fn quiet_in_effect(quiet: bool, parent: ParentHearing) -> bool {
    quiet && parent != ParentHearing::CannotHear
}

/// A parent that has closed, and a machine holding helpers of it that does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedParent {
    pub parent: PaneId,
    pub untold: DaemonId,
    /// What it was called and which closing this was, while its own machine remembers it.
    pub called: Option<String>,
    pub closing: Option<Closing>,
}

/// The parents no machine holds, once for each machine whose helpers of one do not know it has
/// closed. `machines` is every machine a parent may be on, with no mirror for one not yet reached.
///
/// None while any machine cannot say all it holds, because the parent may be there. A machine told
/// too late keeps a helper running; one told wrongly closes it.
#[must_use]
pub fn closed_parents<'a>(
    machines: impl IntoIterator<Item = (&'a DaemonId, Option<&'a Mirror>)>,
    now_ms: u64,
) -> Vec<ClosedParent> {
    let machines: Option<Vec<(&DaemonId, &Mirror)>> = machines
        .into_iter()
        .map(|(daemon, mirror)| Some((daemon, mirror.filter(|mirror| mirror.is_complete())?)))
        .collect();
    let Some(machines) = machines else { return Vec::new() };
    let untold: BTreeSet<(&PaneId, &DaemonId)> = machines
        .iter()
        .flat_map(|(daemon, mirror)| {
            let helpers = mirror.panes().filter(|pane| !pane.parent_closed);
            helpers.filter_map(|pane| Some((pane.parent.as_ref()?, *daemon)))
        })
        .filter(|(parent, _)| !machines.iter().any(|(_, mirror)| mirror.holds_pane(parent)))
        .collect();
    untold
        .into_iter()
        .map(|(parent, untold)| {
            let remembered = machines
                .iter()
                .flat_map(|(_, mirror)| mirror.closed(now_ms))
                .find(|closed| closed.id == *parent && closed.closing().is_some());
            ClosedParent {
                parent: parent.clone(),
                untold: untold.clone(),
                called: remembered
                    .map(|closed| closed.label.as_ref().unwrap_or(&closed.callsign).clone()),
                closing: remembered.and_then(ClosedPane::closing),
            }
        })
        .collect()
}

/// A helper listed under a pane rather than where its tab would put it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nested<'a> {
    pub helper: &'a str,
    /// The pane whose row it is listed beneath: its parent.
    pub under: &'a str,
    /// How many levels in its row is, one for a helper of a pane that keeps its own row.
    pub depth: usize,
}

/// Which eligible helpers go under their parent, given the panes this list includes.
///
/// A candidate is a pane and its parent, if it has one. Only move it if its parent is listed.
///
/// Walked down from every pane that keeps a row of its own, so each helper is listed once and
/// none is lost to a loop of parents, which no daemon writes and nothing here relies on. Helpers
/// come out in the order the walk meets them, each parent's in the order `candidates` gives them.
pub fn nest<'a>(listed: &[&'a str], candidates: &[(&'a str, Option<&'a str>)]) -> Vec<Nested<'a>> {
    let children: Vec<(&str, &str)> = candidates
        .iter()
        .filter_map(|(helper, parent)| Some((*helper, (*parent)?)))
        .filter(|(_, parent)| listed.contains(parent))
        .collect();
    let goes_under = |pane: &str| children.iter().any(|(helper, _)| *helper == pane);

    let mut nested: Vec<Nested<'a>> = Vec::new();
    let mut waiting: Vec<(&'a str, usize)> =
        listed.iter().rev().filter(|pane| !goes_under(pane)).map(|pane| (*pane, 0)).collect();
    while let Some((parent, depth)) = waiting.pop() {
        let mut under: Vec<&'a str> = Vec::new();
        for (helper, _) in children.iter().filter(|(_, of)| *of == parent) {
            if !nested.iter().any(|nested| nested.helper == *helper) {
                nested.push(Nested { helper, under: parent, depth: depth + 1 });
                under.push(helper);
            }
        }
        waiting.extend(under.into_iter().rev().map(|helper| (helper, depth + 1)));
    }
    nested
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(nested: &[Nested<'_>]) -> Vec<String> {
        nested.iter().map(|n| format!("{} under {} at {}", n.helper, n.under, n.depth)).collect()
    }

    #[test]
    fn a_hidden_helper_goes_under_a_parent_that_has_a_row() {
        let listed = ["p1", "p2", "p3"];
        let hidden = [("p2", Some("p1")), ("p3", None)];
        assert_eq!(said(&nest(&listed, &hidden)), ["p2 under p1 at 1"]);
    }

    #[test]
    fn a_helpers_own_helpers_go_under_it_a_level_further_in() {
        let listed = ["p1", "p2", "p3", "p4"];
        let hidden = [("p2", Some("p1")), ("p3", Some("p2")), ("p4", Some("p1"))];
        assert_eq!(
            said(&nest(&listed, &hidden)),
            ["p2 under p1 at 1", "p4 under p1 at 1", "p3 under p2 at 2"]
        );
    }

    #[test]
    fn a_helper_whose_parent_has_no_row_stays_where_it_is() {
        let listed = ["p2"];
        let hidden = [("p2", Some("p1"))];
        assert!(nest(&listed, &hidden).is_empty());
    }

    #[test]
    fn a_quiet_helper_asks_only_while_its_parent_cannot_hear_it() {
        assert!(quiet_in_effect(true, ParentHearing::None));
        assert!(quiet_in_effect(true, ParentHearing::Hears));
        assert!(!quiet_in_effect(true, ParentHearing::CannotHear));
        assert!(!quiet_in_effect(false, ParentHearing::Hears));
    }

    #[test]
    fn a_loop_of_parents_stays_where_it_is() {
        let listed = ["p0", "p1", "p2"];
        let hidden = [("p1", Some("p2")), ("p2", Some("p1"))];
        assert!(nest(&listed, &hidden).is_empty(), "neither keeps a row to start the walk from");
    }
}
