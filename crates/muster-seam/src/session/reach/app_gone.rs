//! This machine's daemon, once the app macOS charges it to is gone.
//!
//! Its panes may then be refused external drives and protected folders without a prompt
//! (`docs/observations/macos-27.2.1.md`). A daemon taking over serves as its own app, so a handoff
//! mends that for every pane made after it, even to a daemon of the same version.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use muster_core::composition::DaemonId;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::problems::Severity;
use muster_daemon_client::handover::{self, Age};
use muster_daemon_client::launch::{self, Route};
use muster_daemon_client::responsibility;
use muster_daemon_proto::ConnectionKind;

use super::Here;
use crate::session::problems::{clear_problem, raise_problem};

const KEY: &str = "daemon.app-gone";

/// The app `pid` is charged to, if that is gone and `carried`, the daemon this build would put in
/// its place, is in an app of its own to be charged to instead.
pub(super) fn gone(pid: u32, carried: &Path) -> Option<PathBuf> {
    matches!(launch::route(carried), Route::Open { .. })
        .then(|| responsibility::app_gone(pid))
        .flatten()
}

/// The daemons already asked to hand over because their app was gone.
pub(super) static ASKED: LazyLock<Asked> = LazyLock::new(Asked::default);

/// Which daemons were asked, for as long as the app runs: one whose successor is charged to an
/// app that is gone too would otherwise be replaced at every attach.
#[derive(Debug, Default)]
pub(super) struct Asked(Mutex<BTreeSet<DaemonId>>);

impl Asked {
    pub(super) fn already(&self, daemon: &DaemonId) -> bool {
        poison::lock(&self.0, "daemons asked for a gone app").contains(daemon)
    }

    /// Whether this is the first time `daemon` is to be asked, which it then has been.
    pub(super) fn first(&self, daemon: &DaemonId) -> bool {
        poison::lock(&self.0, "daemons asked for a gone app").insert(daemon.clone())
    }
}

/// Held from asking the daemon until the problem agrees with the answer. Attaches, handoffs and
/// reconnects each look on a thread of their own, and the slowest could otherwise clear what a
/// later look had raised.
static LOOKING: Mutex<()> = Mutex::new(());

/// Raises the problem while the daemon serving at `here` is charged to an app that is gone, and
/// clears it otherwise. One that does not answer changes nothing: the window says that itself, and
/// looks again when it has reconnected.
pub(super) fn look(here: &Here) {
    let _looking = poison::lock(&LOOKING, "looking at the daemon's app");
    let Ok((_, serving)) =
        muster_daemon_client::dial(&here.socket, ConnectionKind::Control, "muster daemon's app")
    else {
        return;
    };
    let Some(app) = gone(serving.pid, &here.carried) else {
        clear_problem(KEY, "nothing says that the app of the daemon now serving is gone");
        return;
    };
    log::warn(
        "daemon.app_gone",
        fields! {
            "daemon_pid" => serving.pid,
            "version" => &serving.daemon_version,
            "app" => app.display(),
            "impact" => "macOS may refuse this daemon's panes external drives and protected \
                         folders, with no prompt",
            "check" => "daemon.handover records before this one, for why its panes were not \
                        handed to this Muster's daemon",
        },
    );
    raise_problem(KEY, Severity::Warning, &sentence(&app, handover::age(&serving.daemon_version)));
}

/// [`look`], on a thread of its own, since the daemon may take seconds to answer.
pub(in crate::session) fn look_later(here: Here) {
    if matches!(launch::route(&here.carried), Route::Spawn) {
        return;
    }
    let spawned =
        std::thread::Builder::new().name("muster-app-gone".to_string()).spawn(move || look(&here));
    if let Err(error) = spawned {
        log::warn(
            "daemon.app_gone.unasked",
            fields! {
                "error" => error.to_string(),
                "impact" => "the window does not say whether macOS may refuse files to this \
                             machine's panes, or goes on saying so after it is over",
                "check" => "whether this process has run out of threads",
            },
        );
    }
}

fn sentence(app: &Path, age: Age) -> String {
    let remedy = match age {
        Age::Older | Age::Same => {
            "Quit Muster and open it again: it asks that daemon to hand its panes to this \
             Muster's, which ends nothing"
        }
        Age::Newer | Age::Unreadable => {
            "This Muster cannot replace that daemon. Updating Muster does, and ends nothing"
        }
    };
    format!(
        "macOS may refuse files to panes on this machine. Their daemon was started by {}, which is \
         no longer there, so programs in them may get \"Operation not permitted\" on an external \
         drive or in a protected folder, with no prompt. {remedy}.",
        responsibility::bundle_of(app).display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_remedy_is_one_that_works_for_the_daemons_version() {
        let app = Path::new("/Applications/Old.app/Contents/MacOS/muster-daemon");
        for (age, remedy) in [
            (Age::Older, "Quit Muster and open it again"),
            (Age::Same, "Quit Muster and open it again"),
            (Age::Newer, "Updating Muster does"),
            (Age::Unreadable, "Updating Muster does"),
        ] {
            let said = sentence(app, age);
            assert!(said.contains(remedy), "{age:?}: {said}");
            assert!(said.contains("started by /Applications/Old.app,"), "{said}");
        }
    }
}
