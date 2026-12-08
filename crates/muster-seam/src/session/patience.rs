//! How long the window waits for a daemon, or for the shell.

use std::sync::Mutex;
use std::time::Duration;

use muster_core::diagnostics::poison;

/// Every one of the window's limits, as a test set it.
static SET: Mutex<Option<Duration>> = Mutex::new(None);

/// `usual`, unless a test has set how long the window waits.
pub(crate) fn patience(usual: Duration) -> Duration {
    poison::lock(&SET, "patience").unwrap_or(usual)
}

pub(crate) fn set(patience: Option<Duration>) {
    *poison::lock(&SET, "patience") = patience;
}
