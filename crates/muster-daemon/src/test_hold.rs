//! Where a test can stop a daemon part way through something it otherwise does too fast to see.

use std::path::Path;
use std::time::Duration;

use crate::clock;

/// Names a file that keeps a daemon from bringing back the panes its last run saved.
pub(crate) const RESTORE: &str = "MUSTER_DAEMON_RESTORE_HOLD";
/// Names a file that keeps a daemon that has closed its panes to stop from exiting.
pub(crate) const STOP: &str = "MUSTER_DAEMON_STOP_HOLD";
/// Names a file that keeps the doorbell, having typed for a line left in a prompt, from ringing.
pub(crate) const RING: &str = "MUSTER_DAEMON_RING_HOLD";

/// The most a hold lasts. Longer than a test waits for anything, so that one that never lets go
/// fails rather than hanging.
const PATIENCE: Duration = Duration::from_mins(2);

/// Waits while the file `variable` names exists, in a debug build.
pub(crate) fn wait(variable: &str) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(hold) = std::env::var_os(variable) else { return };
    let until = clock::machine_now() + PATIENCE;
    while Path::new(&hold).exists() && clock::machine_now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}
