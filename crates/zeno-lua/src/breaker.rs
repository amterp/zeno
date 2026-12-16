//! The circuit breaker: when a handler that keeps failing stops being run
//! (`docs/lua-plugins.md`, section 7.3).

use std::collections::VecDeque;
use std::time::Duration;

/// A handler is disabled after this many failures with no success between them.
pub const IN_A_ROW: u32 = 5;
/// Or after this many failures within [`WINDOW`], whatever succeeded between them.
pub const IN_WINDOW: usize = 10;
pub const WINDOW: Duration = Duration::from_mins(10);

/// One handler's record of failing: one listener, one timer, one action or one command.
///
/// Nothing re-enables a disabled handler but a reload, which makes a new breaker: a handler
/// that failed five times on the same input fails a sixth time.
#[derive(Clone, Debug, Default)]
pub struct Breaker {
    in_a_row: u32,
    recent: VecDeque<Duration>,
    failures: u64,
    disabled: bool,
    warned_slow: bool,
    last_error: Option<String>,
}

impl Breaker {
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// How many times the handler has failed since it was loaded.
    pub fn failures(&self) -> u64 {
        self.failures
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn succeeded(&mut self) {
        self.in_a_row = 0;
    }

    pub(crate) fn take_slow_warning(&mut self) -> bool {
        !std::mem::replace(&mut self.warned_slow, true)
    }

    /// Records a failure at `now`, a monotonic reading. Returns whether this one disabled the
    /// handler.
    pub fn failed(&mut self, now: Duration, error: &str) -> bool {
        self.failures += 1;
        self.in_a_row += 1;
        self.last_error = Some(error.to_string());
        self.recent.push_back(now);
        while self.recent.front().is_some_and(|oldest| now.saturating_sub(*oldest) > WINDOW) {
            self.recent.pop_front();
        }
        if self.disabled {
            return false;
        }
        self.disabled = self.in_a_row >= IN_A_ROW || self.recent.len() >= IN_WINDOW;
        self.disabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minutes(count: u64) -> Duration {
        Duration::from_secs(count * 60)
    }

    #[test]
    fn five_failures_in_a_row_disable_a_handler() {
        let mut breaker = Breaker::default();
        for _ in 0..4 {
            assert!(!breaker.failed(Duration::ZERO, "boom"));
        }
        assert!(breaker.failed(Duration::ZERO, "boom"));
        assert!(breaker.is_disabled());
        assert_eq!(breaker.last_error(), Some("boom"));
    }

    #[test]
    fn a_success_starts_the_run_again() {
        let mut breaker = Breaker::default();
        for _ in 0..4 {
            breaker.failed(Duration::ZERO, "boom");
        }
        breaker.succeeded();
        for _ in 0..4 {
            assert!(!breaker.failed(Duration::ZERO, "boom"));
        }
        assert!(!breaker.is_disabled());
    }

    #[test]
    fn ten_failures_in_ten_minutes_disable_a_handler_that_also_succeeds() {
        let mut breaker = Breaker::default();
        for second in 0..9 {
            assert!(!breaker.failed(Duration::from_secs(second), "boom"));
            breaker.succeeded();
        }
        assert!(breaker.failed(Duration::from_secs(9), "boom"));
    }

    #[test]
    fn failures_older_than_ten_minutes_do_not_count() {
        let mut breaker = Breaker::default();
        for round in 0..30 {
            assert!(!breaker.failed(minutes(round * 2), "boom"));
            breaker.succeeded();
        }
        assert!(!breaker.is_disabled());
        assert_eq!(breaker.failures(), 30);
    }

    #[test]
    fn a_disabled_handler_is_reported_as_newly_disabled_once() {
        let mut breaker = Breaker::default();
        let disabled: Vec<bool> = (0..7).map(|_| breaker.failed(Duration::ZERO, "boom")).collect();
        assert_eq!(disabled, [false, false, false, false, true, false, false]);
    }
}
