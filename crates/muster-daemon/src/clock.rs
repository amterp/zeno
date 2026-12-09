//! The daemon's two clocks.
//!
//! [`now`] and [`now_ms`] time what the daemon waits on an agent, a person, a surface or a policy
//! for, and date what it records. [`machine_now`] and [`machine_wall`] time what it waits on the
//! machine for: a process to end, a disk, a socket, its own next look at a pane. `clippy.toml`
//! refuses any other reading of the time, so that a new one says which of the two it is.
//!
//! The two agree, except in a debug build whose test holds the first still and moves it itself
//! (`test_clock.rs`). Nothing holds the machine's: a wait on the machine is over only when the
//! machine is done.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(debug_assertions)]
pub(crate) use held::{Held, hold};
pub(crate) use muster_detect::Moment;

/// Both clocks, read at once.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Both {
    pub(crate) daemon: Moment,
    pub(crate) machine: Instant,
}

#[cfg(test)]
impl std::ops::Add<Duration> for Both {
    type Output = Both;

    fn add(self, by: Duration) -> Both {
        Both { daemon: self.daemon + by, machine: self.machine + by }
    }
}

pub(crate) fn both() -> Both {
    let machine = machine_now();
    #[cfg(debug_assertions)]
    if let Some(held) = held::get() {
        return Both { daemon: held.moment(), machine };
    }
    Both { daemon: Moment::at(machine), machine }
}

pub(crate) fn now() -> Moment {
    both().daemon
}

#[cfg(debug_assertions)]
pub(crate) fn is_held() -> bool {
    held::get().is_some()
}

/// How long ago `at` was.
pub(crate) fn since(at: Moment) -> Duration {
    now().saturating_duration_since(at)
}

/// The wall time, in milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    #[cfg(debug_assertions)]
    if let Some(held) = held::get() {
        return held.now_ms();
    }
    let since = machine_wall().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// How long to sleep until something due in `left` by the daemon's clock. A held clock comes no
/// nearer to it, so a loop that slept for just `left` could wake over and over to find it no
/// closer.
pub(crate) fn nap(left: Duration) -> Duration {
    #[cfg(debug_assertions)]
    if held::get().is_some() && !left.is_zero() {
        return left.max(Duration::from_millis(100));
    }
    left
}

#[allow(clippy::disallowed_methods, reason = "the daemon's one reading of it")]
pub(crate) fn machine_now() -> Instant {
    Instant::now()
}

#[allow(clippy::disallowed_methods, reason = "the daemon's one reading of it")]
pub(crate) fn machine_wall() -> SystemTime {
    SystemTime::now()
}

/// The daemon's clock, held by a test.
#[cfg(debug_assertions)]
mod held {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use std::time::{Duration, Instant};

    use super::{Moment, machine_now};

    static HELD: OnceLock<Held> = OnceLock::new();

    #[derive(Debug)]
    pub(crate) struct Held {
        began: Instant,
        began_ms: u64,
        advanced_ms: AtomicU64,
        reads: AtomicU64,
    }

    /// Holds the clock at `now_ms` from here on. Called once, before any thread reads it.
    pub(crate) fn hold(now_ms: u64) -> &'static Held {
        HELD.get_or_init(|| Held::at(now_ms))
    }

    pub(super) fn get() -> Option<&'static Held> {
        HELD.get()
    }

    impl Held {
        fn at(now_ms: u64) -> Held {
            Held {
                // Far enough on that a wait a handoff carries over can be dated back from here,
                // which an `Instant` soon after the machine started cannot be.
                began: machine_now() + Duration::from_hours(365 * 24),
                began_ms: now_ms,
                advanced_ms: AtomicU64::new(0),
                reads: AtomicU64::new(0),
            }
        }

        pub(crate) fn advance(&self, by_ms: u64) {
            self.advanced_ms.fetch_add(by_ms, SeqCst);
        }

        pub(super) fn now_ms(&self) -> u64 {
            self.began_ms + self.advanced_ms.load(SeqCst)
        }

        /// Each is a nanosecond after the last, so that two events are still in the order they
        /// happened.
        pub(super) fn moment(&self) -> Moment {
            let advanced = Duration::from_millis(self.advanced_ms.load(SeqCst));
            let reads = Duration::from_nanos(self.reads.fetch_add(1, SeqCst));
            Moment::at(self.began + advanced + reads)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_held_clock_moves_only_as_far_as_it_is_advanced() {
            let held = Held::at(5_000);
            let before = held.moment();
            let after = held.moment();
            assert!(after > before, "two reads are in order");
            assert!(after.saturating_duration_since(before) < Duration::from_millis(1));
            assert_eq!(held.now_ms(), 5_000);

            held.advance(3_000);
            assert_eq!(held.now_ms(), 8_000);
            let moved = held.moment().saturating_duration_since(before);
            assert!(moved >= Duration::from_secs(3) && moved < Duration::from_millis(3_001));
        }

        #[test]
        fn a_held_clock_can_be_dated_back_from() {
            assert!(Held::at(0).moment().checked_sub(Duration::from_hours(24)).is_some());
        }
    }
}
