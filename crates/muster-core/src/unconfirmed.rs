//! Panes a daemon was asked to make and never said it had, until it does or it is plain that it
//! did not.
//!
//! A split goes to the daemon as one request with the new pane's name already minted, and the
//! window waits for the answer. On a link that stalls - a devenv over slow Wi-Fi - the answer can
//! come too late for the window, which then knows only that the pane may exist. Nothing on screen
//! said so, and the daemon's event showing the pane is held up on the same link, so somebody
//! split again and the two panes arrived together (kan a_3B5ssvGi0).
//!
//! So such a pane is kept here and shown as a warning until the daemon settles it, and a second
//! split of the same pane is refused while it is kept. It is settled by:
//!
//! - **the pane arriving**, in that daemon's events or the description a reconnect brings;
//! - **the daemon being let go of**;
//! - **time**, for a daemon that never mentions the pane.
//!
//! Nothing the daemon leaves out settles it. The daemon starts a pane on a thread of its own and
//! places it once its process is running, so a later answer, or a reconnect's description of
//! everything it holds, can come while the pane is still starting.
//!
//! Pure - no clock, no sockets. Time arrives as a number.

use std::collections::BTreeMap;

use crate::composition::{DaemonId, PaneKey};
use crate::mirror::backend::PaneId;
use crate::problems::{Problem, Severity};

/// One pane a daemon was asked for and has not confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    /// The pane split to make it, when it was a split.
    from: Option<PaneKey>,
    /// When the window stopped waiting for it, in the caller's units.
    at: u64,
}

/// Why a pane stopped being unconfirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// The daemon showed the pane.
    Arrived,
    /// The window stopped following the daemon.
    LetGo,
    /// Nothing settled it before the allowance ran out.
    Expired,
}

impl Settled {
    pub fn as_str(self) -> &'static str {
        match self {
            Settled::Arrived => "arrived",
            Settled::LetGo => "let_go",
            Settled::Expired => "expired",
        }
    }
}

/// Every pane asked for and not confirmed, across daemons.
#[derive(Debug, Default)]
pub struct Unconfirmed {
    pending: BTreeMap<PaneKey, Pending>,
}

impl Unconfirmed {
    pub const fn new() -> Unconfirmed {
        Unconfirmed { pending: BTreeMap::new() }
    }

    /// A request for `made` was not answered in time, at `at`. Answers the problem to raise.
    pub fn unanswered(&mut self, made: PaneKey, from: Option<PaneKey>, at: u64) -> Problem {
        let problem = problem(&made, from.as_ref());
        self.pending.insert(made, Pending { from, at });
        problem
    }

    /// The pane still unconfirmed that a split of `from` made, if any: another split of it now
    /// may make a second.
    pub fn split_from(&self, from: &PaneKey) -> Option<&PaneKey> {
        self.pending
            .iter()
            .find(|(_, pending)| pending.from.as_ref() == Some(from))
            .map(|(made, _)| made)
    }

    /// The panes kept for `daemon`, for a caller to look up in what it holds.
    pub fn kept_on(&self, daemon: &DaemonId) -> Vec<PaneId> {
        self.pending
            .keys()
            .filter(|made| made.daemon == *daemon)
            .map(|made| made.pane.clone())
            .collect()
    }

    /// `daemon` holds what `holds` says. Settles every pane of its that arrived.
    pub fn seen(
        &mut self,
        daemon: &DaemonId,
        holds: impl Fn(&PaneId) -> bool,
    ) -> Vec<(String, Settled)> {
        self.settle(|made, _| {
            (made.daemon == *daemon && holds(&made.pane)).then_some(Settled::Arrived)
        })
    }

    /// The window stopped following `daemon`.
    pub fn let_go(&mut self, daemon: &DaemonId) -> Vec<(String, Settled)> {
        self.settle(|made, _| (made.daemon == *daemon).then_some(Settled::LetGo))
    }

    /// Settles every pane kept for `allowance` or longer by `now`.
    pub fn expire(&mut self, now: u64, allowance: u64) -> Vec<(String, Settled)> {
        self.settle(|_, pending| {
            (now.saturating_sub(pending.at) >= allowance).then_some(Settled::Expired)
        })
    }

    fn settle(
        &mut self,
        how: impl Fn(&PaneKey, &Pending) -> Option<Settled>,
    ) -> Vec<(String, Settled)> {
        let settled: Vec<(PaneKey, Settled)> = self
            .pending
            .iter()
            .filter_map(|(made, pending)| how(made, pending).map(|why| (made.clone(), why)))
            .collect();
        settled
            .into_iter()
            .map(|(made, why)| {
                self.pending.remove(&made);
                (key(&made), why)
            })
            .collect()
    }
}

/// Names the condition: this pane may or may not exist.
pub fn key(made: &PaneKey) -> String {
    format!("pane:{made}:unconfirmed")
}

/// What the roster says about a pane asked for and not confirmed.
fn problem(made: &PaneKey, from: Option<&PaneKey>) -> Problem {
    let asked = match from {
        Some(from) => format!("a pane beside {from}"),
        None => "a pane".to_string(),
    };
    Problem {
        key: key(made),
        severity: Severity::Warning,
        detail: format!(
            "Muster asked {} for {asked}, to be called {}, and has not heard back, so it may \
             still appear. The window shows it as soon as {} says so. Splitting the same pane \
             again before then may make two; `muster window` lists what the machine holds once \
             it answers, and `muster pane close --pane {}` ends a pane that was made after all.",
            made.daemon, made.pane, made.daemon, made.pane
        ),
        remedy: None,
    }
}

/// The refusal for a second split of a pane whose first is still unconfirmed.
pub fn split_again(from: &PaneKey, made: &PaneKey) -> String {
    format!(
        "the last split of {from} has not been confirmed by {}: the pane it asked for, {}, may \
         still appear, so nothing was split again. The window shows that pane as soon as {} \
         says so, and splitting it works again then.",
        made.daemon, made.pane, made.daemon
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(daemon: &str, pane: &str) -> PaneKey {
        PaneKey::new(&DaemonId::new(daemon), &PaneId::new(pane))
    }

    #[test]
    fn an_unanswered_split_blocks_another_of_the_same_pane_until_its_pane_arrives() {
        let mut kept = Unconfirmed::new();
        let from = pane("devenv", "p1");
        let raised = kept.unanswered(pane("devenv", "p2"), Some(from.clone()), 0);
        assert_eq!(raised.key, "pane:devenv/p2:unconfirmed");
        assert_eq!(raised.severity, Severity::Warning);
        assert_eq!(kept.split_from(&from), Some(&pane("devenv", "p2")));
        assert_eq!(kept.split_from(&pane("devenv", "p9")), None, "other panes split freely");

        assert!(kept.seen(&DaemonId::new("devenv"), |held| held.as_str() == "p1").is_empty());
        let settled = kept.seen(&DaemonId::new("devenv"), |held| held.as_str() == "p2");
        assert_eq!(settled, vec![("pane:devenv/p2:unconfirmed".to_string(), Settled::Arrived)]);
        assert_eq!(kept.split_from(&from), None);
    }

    #[test]
    fn a_kept_pane_expires_and_goes_with_its_daemon() {
        let mut kept = Unconfirmed::new();
        kept.unanswered(pane("devenv", "p2"), None, 100);
        kept.unanswered(pane("laptop", "p3"), None, 200);
        assert_eq!(
            kept.let_go(&DaemonId::new("laptop")),
            vec![("pane:laptop/p3:unconfirmed".to_string(), Settled::LetGo)]
        );
        assert!(kept.expire(149, 50).is_empty());
        assert_eq!(
            kept.expire(150, 50),
            vec![("pane:devenv/p2:unconfirmed".to_string(), Settled::Expired)]
        );
        assert_eq!(kept.kept_on(&DaemonId::new("devenv")), Vec::<PaneId>::new());
    }
}
