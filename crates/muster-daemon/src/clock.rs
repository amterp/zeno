//! The daemon's two clocks.
//!
//! [`now`] and [`now_ms`] time what the daemon waits on an agent, a person or a policy for, and
//! date what it records. [`machine_now`] and [`machine_wall`] time what it waits on the machine
//! for: a process to end, a disk, a socket, its own next look at a pane. `clippy.toml` refuses
//! any other reading of the time, so that a new one says which of the two it is.
//!
//! The two agree. They are apart because a test has to be able to control the first, and a wait
//! on the machine is over only when the machine is done.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    Both { daemon: Moment::at(machine), machine }
}

pub(crate) fn now() -> Moment {
    both().daemon
}

/// How long ago `at` was.
pub(crate) fn since(at: Moment) -> Duration {
    now().saturating_duration_since(at)
}

/// The wall time, in milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    let since = machine_wall().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

#[allow(clippy::disallowed_methods, reason = "the daemon's one reading of it")]
pub(crate) fn machine_now() -> Instant {
    Instant::now()
}

#[allow(clippy::disallowed_methods, reason = "the daemon's one reading of it")]
pub(crate) fn machine_wall() -> SystemTime {
    SystemTime::now()
}
