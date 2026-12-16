//! When a pane's scrollback is written to disk.
//!
//! A save reads the whole history under the pane's lock, so it waits for the pane to go quiet,
//! and a pane that never does is saved anyway once enough has gone unsaved. Each save also puts
//! off the next by far longer than it took, so however large a history is, reading it for saves
//! holds its pane's lock a small, fixed share of the time.

use std::time::{Duration, Instant};

/// How long a pane prints nothing before what it printed is saved.
const QUIET: Duration = Duration::from_secs(5);
/// How long output may go unsaved in a pane that never goes quiet.
const LONGEST_UNSAVED: Duration = Duration::from_mins(1);
/// The least time between two saves of a pane.
const APART: Duration = Duration::from_secs(30);
/// A save is followed by at least this many times as long without one as its read of the pane
/// took: half a percent of the pane's time at most.
const REST_PER_READ: u32 = 200;

/// One pane's schedule, kept by its reader.
#[derive(Debug, Default)]
pub(crate) struct Schedule {
    /// When the oldest output not yet saved arrived.
    unsaved_since: Option<Instant>,
    last_output: Option<Instant>,
    not_before: Option<Instant>,
    /// The store's count of times saving was turned on or off, as last seen.
    switched: u64,
}

impl Schedule {
    /// The pane printed something.
    pub(crate) fn wrote(&mut self, now: Instant) {
        self.unsaved_since.get_or_insert(now);
        self.last_output = Some(now);
    }

    /// When the pane is next to be saved, if it holds anything unsaved.
    pub(crate) fn due(&self) -> Option<Instant> {
        let (unsaved_since, last_output) = (self.unsaved_since?, self.last_output?);
        let due = (last_output + QUIET).min(unsaved_since + LONGEST_UNSAVED);
        Some(self.not_before.map_or(due, |not_before| due.max(not_before)))
    }

    /// Whether to save now. `switched` is the store's count of times saving was turned on or
    /// off: turning it off deleted every file, so once it is on again every pane is unsaved.
    pub(crate) fn visit(&mut self, on: bool, switched: u64, now: Instant) -> bool {
        if !on {
            // Nothing is due while nothing is saved: a time left standing would have the pane's
            // reader wake for it without end.
            self.unsaved_since = None;
            self.switched = switched;
            return false;
        }
        if switched != self.switched {
            self.switched = switched;
            self.wrote(now);
        }
        self.due().is_some_and(|due| now >= due)
    }

    /// The pane was saved, and reading it held its lock for `read`.
    pub(crate) fn saved(&mut self, now: Instant, read: Duration) {
        self.unsaved_since = None;
        self.not_before = Some(now + APART.max(read * REST_PER_READ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_pane_is_saved_once_it_has_been_quiet_and_not_again_until_it_prints() {
        let start = Instant::now();
        let mut schedule = Schedule::default();
        assert!(!schedule.visit(true, 0, start), "a pane that printed nothing has nothing to save");
        assert_eq!(schedule.due(), None);

        schedule.wrote(start);
        schedule.wrote(start + 2 * SECOND);
        assert!(!schedule.visit(true, 0, start + 6 * SECOND), "quiet for four seconds");
        assert_eq!(schedule.due(), Some(start + 7 * SECOND));
        assert!(schedule.visit(true, 0, start + 7 * SECOND));

        schedule.saved(start + 7 * SECOND, Duration::from_millis(1));
        assert_eq!(schedule.due(), None);
        assert!(!schedule.visit(true, 0, start + 600 * SECOND));
    }

    #[test]
    fn a_pane_that_never_goes_quiet_is_saved_once_a_minute() {
        let start = Instant::now();
        let mut schedule = Schedule::default();
        for second in 0..60 {
            schedule.wrote(start + second * SECOND);
            assert!(!schedule.visit(true, 0, start + second * SECOND), "at {second} s");
        }
        schedule.wrote(start + 60 * SECOND);
        assert!(schedule.visit(true, 0, start + 60 * SECOND));
    }

    #[test]
    fn saves_are_kept_apart_and_further_apart_the_longer_one_takes() {
        let start = Instant::now();
        let mut schedule = Schedule::default();
        schedule.saved(start, Duration::from_millis(1));
        schedule.wrote(start + SECOND);
        assert!(!schedule.visit(true, 0, start + 29 * SECOND), "quiet, and too soon");
        assert!(schedule.visit(true, 0, start + 30 * SECOND));

        schedule.saved(start + 30 * SECOND, Duration::from_millis(500));
        schedule.wrote(start + 31 * SECOND);
        assert!(!schedule.visit(true, 0, start + 129 * SECOND));
        assert!(schedule.visit(true, 0, start + 130 * SECOND));
    }

    #[test]
    fn nothing_is_saved_while_saving_is_off_and_everything_once_it_is_on_again() {
        let start = Instant::now();
        let mut schedule = Schedule::default();
        schedule.wrote(start);
        assert!(!schedule.visit(false, 1, start + 10 * SECOND));
        assert_eq!(schedule.due(), None, "a time left due would wake the reader without end");
        assert!(!schedule.visit(false, 1, start + 20 * SECOND), "off since the daemon started");
        assert_eq!(schedule.due(), None);

        schedule.saved(start, Duration::ZERO);
        assert!(!schedule.visit(true, 2, start + 40 * SECOND), "unsaved again, and not yet quiet");
        assert!(schedule.visit(true, 2, start + 45 * SECOND));
    }
}
