//! When the connection to an SSH machine has been slow for long enough to say so.
//!
//! A slow link and a slow program look the same from inside a pane, so the window times a request
//! to each SSH machine's daemon at an interval and raises a problem once the link stays slow. One
//! stall is not worth a line in the list, and a link that hovers around one limit would raise and
//! clear it over and over, so it takes several slow round trips in a row to raise it and a couple
//! under a lower limit to clear it.

use std::time::Duration;

/// How many round trips in a row have to be slow before the link is.
pub const SLOW_IN_A_ROW: u32 = 3;

/// How many in a row have to be quick again before it no longer is.
pub const QUICK_IN_A_ROW: u32 = 2;

/// `[ssh_latency]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SshLatency {
    /// `warn_above_ms`: a round trip longer than this is slow.
    pub warn_above: Duration,
    /// `clear_below_ms`: one no longer than this is quick again.
    pub clear_below: Duration,
    /// `measure_every_seconds`, or none where the file says 0.
    pub measure_every: Option<Duration>,
}

impl Default for SshLatency {
    fn default() -> SshLatency {
        SshLatency {
            warn_above: Duration::from_millis(500),
            clear_below: Duration::from_millis(300),
            measure_every: Some(Duration::from_secs(15)),
        }
    }
}

impl SshLatency {
    /// How long a round trip may take before it counts as unanswered: long enough to be slow.
    pub fn unanswered_after(&self) -> Duration {
        self.warn_above.max(self.measure_every.unwrap_or_default())
    }
}

/// What a round trip changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turned {
    Slow,
    Quick,
}

/// One SSH machine's round trips since its connection came up.
#[derive(Debug, Clone, Default)]
pub struct LinkLatency {
    last: Option<Duration>,
    slow_in_a_row: u32,
    quick_in_a_row: u32,
    slow: bool,
}

impl LinkLatency {
    /// The last round trip, unless it was never answered.
    pub fn last(&self) -> Option<Duration> {
        self.last
    }

    pub fn is_slow(&self) -> bool {
        self.slow
    }

    /// Takes one round trip, none for one that was never answered, and says whether the link
    /// turned slow or quick with it.
    pub fn measured(&mut self, took: Option<Duration>, limits: &SshLatency) -> Option<Turned> {
        self.last = took;
        let slow = took.is_none_or(|took| took > limits.warn_above);
        let quick = took.is_some_and(|took| took <= limits.clear_below);
        self.slow_in_a_row = if slow { self.slow_in_a_row + 1 } else { 0 };
        self.quick_in_a_row = if quick { self.quick_in_a_row + 1 } else { 0 };
        if !self.slow && self.slow_in_a_row >= SLOW_IN_A_ROW {
            self.slow = true;
            return Some(Turned::Slow);
        }
        if self.slow && self.quick_in_a_row >= QUICK_IN_A_ROW {
            self.slow = false;
            return Some(Turned::Quick);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What each round trip turned the link, in milliseconds, with 0 for one never answered.
    fn turns(took_ms: &[u64]) -> Vec<Option<Turned>> {
        let mut latency = LinkLatency::default();
        took_ms
            .iter()
            .map(|&ms| {
                let took = (ms > 0).then(|| Duration::from_millis(ms));
                latency.measured(took, &SshLatency::default())
            })
            .collect()
    }

    #[test]
    fn a_stall_or_two_is_not_a_slow_link() {
        assert_eq!(turns(&[900, 900, 20, 900, 900]), [None; 5]);
    }

    #[test]
    fn a_link_that_stays_slow_turns_slow_once_and_quick_once() {
        assert_eq!(
            turns(&[900, 900, 900, 900, 20, 20, 20]),
            [None, None, Some(Turned::Slow), None, None, Some(Turned::Quick), None]
        );
    }

    /// Between the two limits it is neither, so a link hovering there keeps what it was.
    #[test]
    fn a_link_between_the_limits_stays_as_it_was() {
        assert_eq!(turns(&[400; 6]), [None; 6]);
        assert_eq!(
            turns(&[900, 900, 900, 400, 20, 400, 20, 400]),
            [None, None, Some(Turned::Slow), None, None, None, None, None]
        );
    }

    #[test]
    fn a_round_trip_never_answered_is_a_slow_one_with_no_time() {
        assert_eq!(turns(&[0, 900, 0]), [None, None, Some(Turned::Slow)]);
        let mut latency = LinkLatency::default();
        let _ = latency.measured(Some(Duration::from_millis(20)), &SshLatency::default());
        assert_eq!(latency.last(), Some(Duration::from_millis(20)));
        let _ = latency.measured(None, &SshLatency::default());
        assert_eq!(latency.last(), None);
    }
}
