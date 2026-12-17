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
pub(crate) use zeno_detect::Moment;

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

/// Maps moments onto a clock shared by the two processes in a handoff.
pub(crate) mod handoff_time {
    use std::sync::OnceLock;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[cfg(debug_assertions)]
    use super::held;
    use super::{Duration, Moment, UNIX_EPOCH, machine_wall, now};

    fn anchor() -> (Moment, u64) {
        static ANCHOR: OnceLock<(Moment, u64)> = OnceLock::new();
        #[cfg(debug_assertions)]
        if let Some(held) = held::get() {
            return held.handoff_anchor();
        }
        *ANCHOR.get_or_init(|| {
            let now = now();
            let wall = machine_wall().duration_since(UNIX_EPOCH).unwrap_or_default();
            (now, u64::try_from(wall.as_nanos()).unwrap_or(u64::MAX))
        })
    }

    fn to_ns(moment: Moment) -> u64 {
        let (anchor, epoch_ns) = anchor();
        let ns = |span: Duration| u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        if moment >= anchor {
            epoch_ns.saturating_add(ns(moment.saturating_duration_since(anchor)))
        } else {
            epoch_ns.saturating_sub(ns(anchor.saturating_duration_since(moment)))
        }
    }

    fn from_ns(at_ns: u64) -> Option<Moment> {
        let (anchor, epoch_ns) = anchor();
        let span = Duration::from_nanos(at_ns.abs_diff(epoch_ns));
        if at_ns >= epoch_ns { anchor.checked_add(span) } else { anchor.checked_sub(span) }
    }

    fn from_past_ns(at_ns: u64) -> Option<Moment> {
        // The two clock samples can differ slightly, including in a held clock whose
        // read counter restarts. Imported input must precede any new typing.
        static ADOPTED: OnceLock<Moment> = OnceLock::new();
        let adopted = *ADOPTED.get_or_init(now);
        from_ns(at_ns).map(|at| at.min(adopted))
    }

    pub(crate) fn serialize<S: Serializer>(value: &Moment, output: S) -> Result<S::Ok, S::Error> {
        to_ns(*value).serialize(output)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Moment, D::Error> {
        from_past_ns(u64::deserialize(input)?)
            .ok_or_else(|| serde::de::Error::custom("handoff timestamp is out of range"))
    }

    pub(crate) mod optional {
        use serde::{Deserializer, Serialize, Serializer};

        use super::{Moment, decode_optional, from_past_ns, to_ns};

        #[expect(clippy::ref_option, reason = "serde passes the field by reference")]
        pub(crate) fn serialize<S: Serializer>(
            value: &Option<Moment>,
            output: S,
        ) -> Result<S::Ok, S::Error> {
            value.map(to_ns).serialize(output)
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            input: D,
        ) -> Result<Option<Moment>, D::Error> {
            decode_optional(input, from_past_ns)
        }
    }

    pub(crate) mod deadline {
        use serde::Deserializer;

        use super::{Moment, decode_optional, from_ns};

        pub(crate) use super::optional::serialize;

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            input: D,
        ) -> Result<Option<Moment>, D::Error> {
            decode_optional(input, from_ns)
        }
    }

    fn decode_optional<'de, D: Deserializer<'de>>(
        input: D,
        decode: impl Fn(u64) -> Option<Moment>,
    ) -> Result<Option<Moment>, D::Error> {
        Option::<u64>::deserialize(input)?
            .map(|ns| {
                decode(ns)
                    .ok_or_else(|| serde::de::Error::custom("handoff timestamp is out of range"))
            })
            .transpose()
    }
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

        pub(super) fn handoff_anchor(&self) -> (Moment, u64) {
            (Moment::at(self.began), self.began_ms.saturating_mul(1_000_000))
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
