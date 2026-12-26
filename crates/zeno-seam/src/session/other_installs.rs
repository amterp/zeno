//! Saying so when another install's daemon holds panes this window cannot show.
//!
//! Each install has a daemon of its own, so a build put in place of the installed Zeno without
//! being built for its install (`ZENO_INSTALL`) starts a second, empty daemon beside the one
//! holding every agent. The window opened on one blank pane and said nothing, and the agents went
//! on running out of sight (kan a_2gNXMhi6k). Zeno's own records of the daemons it started are
//! what can tell: one in this home, of another install, answering with panes, is that case.
//!
//! A home of its own sees no other install's records, so `tools/run-checkout` and the contract
//! tier, which each run a build under a separate `ZENO_HOME`, never raise this.

use std::path::Path;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::problems::Severity;
use zeno_daemon_client::records::{self, Census, Holding, State};
use zeno_daemon_proto::install;

use super::patience::patience;
use super::problems::{clear_problem, raise_problem};
use super::startup::daemon_records_path;

const KEY: &str = "daemon.other-install";

/// Asks every daemon in the records, on a thread of its own, and raises or clears the problem.
///
/// Off the attach path because the census dials each record and asks each answering daemon for
/// its panes, five seconds at most apiece, and a window should not wait on that to draw.
pub(crate) fn look_beside(ours: String) {
    let Some(directory) = daemon_records_path() else { return };
    let spawned =
        std::thread::Builder::new().name("zeno-other-installs".to_string()).spawn(move || {
            let found = records::census(&directory, patience(records::PATIENCE));
            let others = beside(&ours, &found);
            if others.is_empty() {
                clear_problem(KEY, "no other install's daemon in this home holds panes");
                return;
            }
            let detail = sentence(install::INSTALL, install::IS_CHECKOUT, &others);
            let sockets: Vec<&str> = others.iter().map(|other| other.socket.as_str()).collect();
            log::warn(
                "daemon.other_install",
                fields! {
                    "ours" => &ours,
                    "others" => sockets.join(", "),
                    "impact" => "the agents in those panes keep running, and this window cannot \
                                 show them",
                    "check" => "whether this build was meant to replace the installed Zeno: \
                                if so it needed ZENO_INSTALL set to that install's name; \
                                `zeno daemons` lists every daemon in this home",
                },
            );
            raise_problem(KEY, Severity::Error, &detail);
        });
    if let Err(error) = spawned {
        log::warn(
            "daemon.other_install.unchecked",
            fields! {
                "error" => error.to_string(),
                "impact" => "a daemon of another install holding panes goes unmentioned",
            },
        );
    }
}

/// The daemons in `found` that answer and hold panes on a socket other than `ours`: another
/// install in this home.
///
/// Sockets are matched by file name, as `app_lock::adopt` matches arrangements. Every record in
/// this home's directory names a daemon started in this home's `daemon/`, and a home reached
/// through a symlink spells that directory differently from one process to the next.
fn beside<'a>(ours: &str, found: &'a [Census]) -> Vec<&'a Census> {
    let ours = Path::new(ours).file_name();
    found
        .iter()
        .filter(|other| {
            other.state == State::Answering
                && held_panes(other) > 0
                && Path::new(&other.socket).file_name() != ours
        })
        .collect()
}

/// How many panes a daemon is known to hold. A daemon whose holding could not be read counts as
/// none here: this notice is a claim about panes a window cannot show, and it is not made on a
/// guess. `zeno daemons` is where that daemon says its count is unknown.
fn held_panes(daemon: &Census) -> u32 {
    match daemon.holding {
        Holding::Known { panes, .. } => panes,
        Holding::Unknown(_) | Holding::NotAsked => 0,
    }
}

/// What the person is told, naming each install by its socket's name as `zeno daemons` does.
fn sentence(ours: &str, ours_is_checkout: bool, others: &[&Census]) -> String {
    let named: Vec<String> = others
        .iter()
        .map(|other| {
            let install = Path::new(&other.socket)
                .file_stem()
                .map_or_else(|| other.socket.clone(), |stem| stem.to_string_lossy().into_owned());
            let version = if other.version.is_empty() {
                String::new()
            } else {
                format!("{}, ", other.version)
            };
            let count = held_panes(other);
            let panes = if count == 1 { "1 pane".to_string() } else { format!("{count} panes") };
            format!("{install} ({version}{panes}) at {}", other.socket)
        })
        .collect();
    let mut detail = format!(
        "Another Zeno install's daemon on this machine holds panes this window cannot show: {}. \
         This Zeno is install {ours} and runs a daemon of its own, so the agents in those panes \
         keep running out of its sight. Open the Zeno they belong to to see them; `zeno \
         daemons` lists every daemon here and how to end one.",
        named.join("; ")
    );
    if ours_is_checkout {
        detail.push_str(
            " A build meant to replace the installed Zeno has to be built for its install, \
             with ZENO_INSTALL: tools/install-main in a Zeno checkout does that.",
        );
    }
    detail
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon(socket: &str, state: State, panes: u32) -> Census {
        Census {
            socket: socket.to_string(),
            started: 0,
            state,
            holding: Holding::Known { panes, directories: Vec::new() },
            version: "0.17.0".to_string(),
        }
    }

    #[test]
    fn only_another_install_holding_panes_counts() {
        let ours = "/home/a/.zeno/daemon/dev-0a1b2c3d4e5f.sock";
        let found = [
            daemon(ours, State::Answering, 1),
            daemon("/home/a/.zeno/daemon/release.sock", State::Answering, 18),
            daemon("/home/a/.zeno/daemon/dev-ffffffffffff.sock", State::Answering, 0),
            daemon("/home/a/.zeno/daemon/dev-eeeeeeeeeeee.sock", State::Silent, 0),
        ];
        let others: Vec<&str> =
            beside(ours, &found).iter().map(|other| other.socket.as_str()).collect();
        assert_eq!(others, ["/home/a/.zeno/daemon/release.sock"]);
    }

    /// The same home reached through a symlink is the same daemon, however a record spells it.
    #[test]
    fn a_home_spelled_through_a_symlink_is_still_this_home() {
        let ours = "/Users/a/.zeno/daemon/release.sock";
        let found = [
            daemon("/private/link/a/.zeno/daemon/release.sock", State::Answering, 18),
            daemon("/private/link/a/.zeno/daemon/dev-0a1b2c3d4e5f.sock", State::Answering, 1),
        ];
        let others: Vec<&str> =
            beside(ours, &found).iter().map(|other| other.socket.as_str()).collect();
        assert_eq!(others, ["/private/link/a/.zeno/daemon/dev-0a1b2c3d4e5f.sock"]);
    }

    #[test]
    fn a_development_build_is_told_how_to_replace_the_installed_zeno() {
        let release = daemon("/home/a/.zeno/daemon/release.sock", State::Answering, 18);
        let detail = sentence("dev-0a1b2c3d4e5f", true, &[&release]);
        assert!(
            detail.contains("release (0.17.0, 18 panes) at /home/a/.zeno/daemon/release.sock"),
            "{detail}"
        );
        assert!(detail.contains("install dev-0a1b2c3d4e5f"), "{detail}");
        assert!(detail.contains("ZENO_INSTALL"), "{detail}");
    }

    #[test]
    fn a_release_finding_a_stray_development_daemon_is_not_told_about_building() {
        let stray = daemon("/home/a/.zeno/daemon/dev-0a1b2c3d4e5f.sock", State::Answering, 1);
        let detail = sentence("release", false, &[&stray]);
        assert!(detail.contains("dev-0a1b2c3d4e5f (0.17.0, 1 pane)"), "{detail}");
        assert!(!detail.contains("ZENO_INSTALL"), "{detail}");
    }
}
