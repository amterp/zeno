//! The rules that settle a pane floating over a window, which two daemons each know half of.
//!
//! The daemon that runs the pane keeps that it is a window's float, and whose. The workstation's
//! daemon keeps where it sits, as an entry in that window. Each half is written by a request of
//! its own, the entry first, so the halves can disagree: a request was lost, a daemon restarted
//! from an older file, a window closed while the pane's machine was away.
//!
//! `rev` is one number per pane. The workstation raises it as it writes an entry, and the pane's
//! daemon raises it as the pane stops floating there. Moving or resizing a float leaves it
//! alone, so the higher number is always the later decision about whether the pane floats.
//!
//! Pure: whoever holds both accounts asks, and sends what the verdict says.

/// What the pane's daemon says of one pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner<'a> {
    /// Its daemon has not said since it last connected, so nothing is decided.
    Unheard,
    /// Its daemon runs no such pane.
    Gone,
    Held {
        /// The window it floats over, when it floats over one.
        floats_over: Option<Claim<'a>>,
        rev: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim<'a> {
    /// The identity of the daemon whose window it is.
    pub workstation: &'a str,
    pub window: &'a str,
}

/// The workstation's entry for the pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry<'a> {
    pub window: &'a str,
    pub rev: u64,
    /// Whether that window is open.
    pub window_open: bool,
}

/// What to ask of each daemon. Both absent when the halves agree, or nothing can be decided.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Verdict {
    pub owner: Option<OwnerAsk>,
    pub drop_entry: bool,
}

/// What a pane's own daemon says the pane floats over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloatsOver {
    /// The identity of the daemon keeping the window.
    pub workstation: String,
    pub window: String,
}

/// A request to the pane's daemon. Each carries the `rev` it was decided at, and the daemon
/// refuses one older than its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerAsk {
    /// The pane stops floating and stays running, hidden.
    Hide { rev: u64 },
    /// The pane floats over this window of this workstation.
    Float { window: String, rev: u64 },
}

impl Verdict {
    fn hide(rev: u64) -> Verdict {
        Verdict { owner: Some(OwnerAsk::Hide { rev }), drop_entry: false }
    }

    fn drop_entry() -> Verdict {
        Verdict { owner: None, drop_entry: true }
    }

    fn and_drop_entry(self) -> Verdict {
        Verdict { drop_entry: true, ..self }
    }
}

/// Settles one pane between its daemon and the workstation called `workstation`.
pub fn reconcile(workstation: &str, owner: Owner<'_>, entry: Option<Entry<'_>>) -> Verdict {
    let (floats_over, owner_rev) = match owner {
        Owner::Unheard => return Verdict::default(),
        Owner::Gone => return Verdict { owner: None, drop_entry: entry.is_some() },
        Owner::Held { floats_over, rev } => (floats_over, rev),
    };
    let here = floats_over.filter(|claim| claim.workstation == workstation);
    let Some(entry) = entry else {
        return here.map_or_else(Verdict::default, |_| Verdict::hide(owner_rev));
    };
    if here.is_some_and(|claim| claim.window == entry.window) {
        return if entry.window_open {
            Verdict::default()
        } else {
            Verdict::hide(owner_rev).and_drop_entry()
        };
    }
    // They disagree: the entry is in a window the pane's daemon does not say it floats over.
    if entry.rev > owner_rev && entry.window_open {
        return Verdict {
            owner: Some(OwnerAsk::Float { window: entry.window.to_string(), rev: entry.rev }),
            drop_entry: false,
        };
    }
    // The entry is the older decision, or its window closed before the pane heard of it. A
    // pane still claiming another window here has no entry there, so it stops floating too.
    here.map_or_else(Verdict::drop_entry, |_| Verdict::hide(owner_rev).and_drop_entry())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: &str = "d-here";

    fn floating(workstation: &'static str, window: &'static str, rev: u64) -> Owner<'static> {
        Owner::Held { floats_over: Some(Claim { workstation, window }), rev }
    }

    fn placed(rev: u64) -> Owner<'static> {
        Owner::Held { floats_over: None, rev }
    }

    fn entry(window: &'static str, rev: u64) -> Entry<'static> {
        Entry { window, rev, window_open: true }
    }

    fn closed(window: &'static str, rev: u64) -> Entry<'static> {
        Entry { window, rev, window_open: false }
    }

    fn settled(owner: Owner<'_>, entry: Entry<'_>) -> Verdict {
        reconcile(HERE, owner, Some(entry))
    }

    fn take(window: &str, rev: u64) -> Verdict {
        Verdict {
            owner: Some(OwnerAsk::Float { window: window.to_string(), rev }),
            drop_entry: false,
        }
    }

    #[test]
    fn nothing_is_decided_about_a_pane_whose_daemon_has_not_said() {
        assert_eq!(settled(Owner::Unheard, entry("w1", 3)), Verdict::default());
        assert_eq!(reconcile(HERE, Owner::Unheard, None), Verdict::default());
    }

    #[test]
    fn a_pane_that_is_gone_loses_its_entry() {
        assert_eq!(settled(Owner::Gone, entry("w1", 3)), Verdict::drop_entry());
        assert_eq!(reconcile(HERE, Owner::Gone, None), Verdict::default());
    }

    #[test]
    fn the_same_window_on_both_sides_agrees_whatever_the_numbers() {
        assert_eq!(settled(floating(HERE, "w1", 3), entry("w1", 3)), Verdict::default());
        assert_eq!(settled(floating(HERE, "w1", 2), entry("w1", 5)), Verdict::default());
    }

    #[test]
    fn a_float_whose_entry_is_gone_is_hidden() {
        assert_eq!(reconcile(HERE, floating(HERE, "w1", 3), None), Verdict::hide(3));
    }

    #[test]
    fn a_float_whose_window_closed_is_hidden_and_its_entry_dropped() {
        assert_eq!(
            settled(floating(HERE, "w1", 3), closed("w1", 3)),
            Verdict::hide(3).and_drop_entry()
        );
    }

    #[test]
    fn a_newer_entry_in_another_window_moves_the_float_there() {
        assert_eq!(settled(floating(HERE, "w1", 3), entry("w2", 4)), take("w2", 4));
    }

    #[test]
    fn an_older_entry_in_another_window_is_dropped_and_the_float_it_left_behind_hidden() {
        assert_eq!(
            settled(floating(HERE, "w1", 4), entry("w2", 4)),
            Verdict::hide(4).and_drop_entry()
        );
    }

    #[test]
    fn a_newer_entry_finishes_a_float_the_pane_never_heard_of() {
        assert_eq!(settled(placed(3), entry("w1", 4)), take("w1", 4));
        assert_eq!(settled(placed(0), entry("w1", 1)), take("w1", 1));
    }

    #[test]
    fn an_entry_for_a_pane_placed_elsewhere_since_is_dropped() {
        assert_eq!(settled(placed(4), entry("w1", 3)), Verdict::drop_entry());
        assert_eq!(settled(placed(4), entry("w1", 4)), Verdict::drop_entry());
    }

    #[test]
    fn an_entry_in_a_closed_window_is_dropped_without_moving_the_pane() {
        assert_eq!(settled(placed(3), closed("w1", 4)), Verdict::drop_entry());
    }

    #[test]
    fn a_pane_floating_over_another_workstations_window_is_left_there() {
        assert_eq!(reconcile(HERE, floating("d-other", "w1", 5), None), Verdict::default());
        assert_eq!(settled(floating("d-other", "w1", 5), entry("w1", 4)), Verdict::drop_entry());
    }

    #[test]
    fn a_newer_entry_takes_a_pane_from_another_workstation() {
        assert_eq!(settled(floating("d-other", "w1", 5), entry("w1", 6)), take("w1", 6));
    }

    #[test]
    fn a_pane_that_floats_nowhere_and_has_no_entry_agrees() {
        assert_eq!(reconcile(HERE, placed(7), None), Verdict::default());
    }
}
