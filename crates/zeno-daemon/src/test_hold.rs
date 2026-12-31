//! Where a test can stop a daemon part way through something it otherwise does too fast to see.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use crate::clock;

/// Names a file that keeps a daemon from bringing back the panes its last run saved.
pub(crate) const RESTORE: &str = "ZENO_DAEMON_RESTORE_HOLD";
/// Names a file that keeps a daemon that has closed its panes to stop from exiting.
pub(crate) const STOP: &str = "ZENO_DAEMON_STOP_HOLD";
/// Names a file that keeps the doorbell, having typed for a line left in a prompt, from ringing.
pub(crate) const RING: &str = "ZENO_DAEMON_RING_HOLD";
/// Names a file that holds a queued command just before the typist writes it.
pub(crate) const TYPING: &str = "ZENO_DAEMON_TYPING_HOLD";
/// Names a file that holds a peer registration after the accepting daemon sends its introduction.
pub(crate) const PEER_REGISTRATION: &str = "ZENO_DAEMON_PEER_REGISTRATION_HOLD";

/// The most a hold lasts. Longer than a test waits for anything, so that one that never lets go
/// fails rather than hanging.
const PATIENCE: Duration = Duration::from_mins(2);

/// Waits while the file `variable` names exists, in a debug build.
pub(crate) fn wait(variable: &str) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(hold) = std::env::var_os(variable) else { return };
    wait_for_removal(Path::new(&hold));
}

/// Marks that the daemon has reached a hold, if the test requested one by creating the file.
pub(crate) fn mark_and_wait(hold: &Path) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(mut file) = OpenOptions::new().write(true).open(hold) else { return };
    file.write_all(b"held").expect("could not mark the test hold");
    wait_for_removal(hold);
}

/// Holds only the first to come here, if the test requested it by creating the file: it renames the
/// file to the ending `held` and waits until that is removed.
pub(crate) fn hold_first(hold: &Path) {
    if !cfg!(debug_assertions) {
        return;
    }
    let reached = hold.with_extension("held");
    if std::fs::rename(hold, &reached).is_ok() {
        wait_for_removal(&reached);
    }
}

fn wait_for_removal(hold: &Path) {
    let until = clock::machine_now() + PATIENCE;
    while hold.exists() && clock::machine_now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}
