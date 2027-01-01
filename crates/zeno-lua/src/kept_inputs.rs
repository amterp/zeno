//! The inputs of a pane that wait until its lists are where their moves take them, so that Down and
//! then Return act on one row. A type's code is in Lua or a program of its own, and both keep them
//! here.

use std::collections::VecDeque;
use std::time::Duration;

use zeno_rows::{Board, Outcome};

use crate::pane_code::Queued;

/// How long an input waits for a list before the next key ends the wait.
const MOST_WAIT: Duration = Duration::from_secs(2);

/// How many inputs wait for a list before the next one ends the wait. The daemon holds no more than
/// twice as many that are not done, and once that is full it takes the next when half are done.
const MOST_KEPT: usize = 500;

/// An input, and when it came on the monotonic clock.
#[derive(Debug)]
pub struct Came {
    pub queued: Queued,
    pub at: Duration,
}

#[derive(Debug, Default)]
pub struct KeptInputs {
    /// What waits for the lists. What it means was settled when it came.
    first: Option<(Outcome, Came)>,
    /// Those after it. What they mean depends on what it does.
    later: VecDeque<Came>,
    /// What had the keys when they came.
    keys_went_to: Option<(String, bool)>,
}

impl KeptInputs {
    /// Whether an input with this outcome is the first that has to wait. The others need nothing of
    /// the type's code.
    pub fn has_to_wait(outcome: &Outcome, board: &Board) -> bool {
        let is_told = matches!(
            outcome,
            Outcome::Run { .. }
                | Outcome::Submit { .. }
                | Outcome::Cancel { .. }
                | Outcome::Drop(_)
        );
        is_told && board.is_moving()
    }

    /// Keeps the first that waits.
    pub fn keep(&mut self, outcome: Outcome, came: Came, board: &Board) {
        came.queued.waits();
        self.keys_went_to = keys_go_to(board);
        self.first = Some((outcome, came));
    }

    /// Whether an input that comes now has to be added to those that wait.
    pub fn is_waiting(&self) -> bool {
        self.first.is_some() || !self.later.is_empty()
    }

    pub fn add(&mut self, came: Came) {
        self.later.push_back(came);
    }

    /// Drops them all when another input comes and the first has waited too long, or too many wait.
    /// The caller then drops the move that they waited for. Without it they would act on the item
    /// that the person has left.
    #[must_use]
    pub fn end_a_long_wait(&mut self, now: Duration, is_key: bool) -> bool {
        let first = self.first.as_ref().map(|(_, came)| came);
        let Some(oldest) = first.or(self.later.front()) else { return false };
        let is_long = now.saturating_sub(oldest.at) >= MOST_WAIT;
        let count = usize::from(first.is_some()) + self.later.len();
        if !(is_key && is_long) && count < MOST_KEPT {
            return false;
        }
        let first = self.first.take().map(|(_, came)| came);
        for came in first.into_iter().chain(self.later.drain(..)) {
            came.queued.dropped();
        }
        true
    }

    /// Drops what came after the first when the code has given the keys to something else since,
    /// which it was not meant for. Files stay, as they were dropped on what was under the pointer.
    /// The first is dropped too when it is the Return or Escape of an input that is gone.
    pub fn see_where_keys_go(&mut self, board: &Board) {
        if !self.is_waiting() {
            return;
        }
        let is_gone = |(outcome, _): &mut (Outcome, Came)| match outcome {
            Outcome::Submit { id, .. } | Outcome::Cancel { id } => !board.has_input(id),
            _ => false,
        };
        if let Some((_, came)) = self.first.take_if(is_gone) {
            came.queued.dropped();
        }
        let keys_go_to = keys_go_to(board);
        if self.keys_went_to == keys_go_to {
            return;
        }
        self.keys_went_to = keys_go_to;
        self.later.retain(|came| {
            let stays = came.queued.is_drop();
            if !stays {
                came.queued.dropped();
            }
            stays
        });
    }

    /// The first, once the lists are where it waited for them to be.
    pub fn take_first(&mut self) -> Option<(Outcome, Queued)> {
        let (outcome, came) = self.first.take()?;
        came.queued.done();
        Some((outcome, came.queued))
    }

    /// The next of those after it, unless one waits again.
    pub fn take_next(&mut self) -> Option<Came> {
        if self.first.is_some() { None } else { self.later.pop_front() }
    }

    /// Lets go of them all, since the code comes to no more.
    pub fn clear(&mut self) {
        self.first = None;
        self.later.clear();
    }
}

/// The piece that has the keys, and whether they are typed into it.
fn keys_go_to(board: &Board) -> Option<(String, bool)> {
    Some((board.focus()?.to_string(), board.is_input_focused()))
}
