use std::ops::Add;
use std::time::{Duration, Instant};

/// When something happened, by the clock an agent is judged by: how long it has been idle, how
/// long since it said it was at work. What waits on the machine, such as the next look for a
/// pane's processes, is timed with `Instant`s instead. The two types cannot be measured against
/// each other, so a test can hold this clock still while the machine goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Moment(Instant);

impl Moment {
    pub fn at(instant: Instant) -> Moment {
        Moment(instant)
    }

    pub fn saturating_duration_since(self, earlier: Moment) -> Duration {
        self.0.saturating_duration_since(earlier.0)
    }

    pub fn checked_add(self, by: Duration) -> Option<Moment> {
        self.0.checked_add(by).map(Moment)
    }

    pub fn checked_sub(self, by: Duration) -> Option<Moment> {
        self.0.checked_sub(by).map(Moment)
    }
}

impl Add<Duration> for Moment {
    type Output = Moment;

    fn add(self, by: Duration) -> Moment {
        Moment(self.0 + by)
    }
}
