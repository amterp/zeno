//! zeno-daemon-client's integration tests, as one binary rather than one per file: see docs/testing.md.

use std::path::Path;

use zeno_daemon_client::follow::Following;

mod control;
mod devenv;
mod environment;
mod follow;
mod handover;
mod images;
mod input;
mod launch;
mod plugins;
mod replacement_input;
mod stream;

/// Follows the daemon at `socket` as a window does one on this machine, with as long to answer as
/// any other wait in a test.
fn following(socket: &Path) -> Following {
    Following {
        socket: socket.to_path_buf(),
        client: "test".to_string(),
        daemon: "local".to_string(),
        remote: false,
        runs_core_actions: false,
        patience: zeno_harness::PATIENCE,
        handing_over: None,
    }
}
