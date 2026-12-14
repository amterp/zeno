//! Serving as this daemon's own app, when the app it inherited is gone.
//!
//! macOS charges a pane's permission requests to the app its daemon is charged to. A daemon taking
//! over is started by the one before it and inherits that one's app, so an update that removed the
//! app would leave every later daemon, and every pane they make, open to being refused external
//! drives and protected folders without a prompt (`docs/observations/macos-27.2.1.md`).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_daemon_client::responsibility;

use crate::session::Shared;

/// Tells the daemon that it has already started itself again, so that it never does twice.
pub(crate) const APP_WAS_GONE: &str = "--app-was-gone";

#[derive(Debug)]
pub(crate) enum OwnApp {
    /// The app this daemon inherited is still there, or macOS does not say which it is.
    Inherited,
    /// That app was gone, and this daemon is now charged to its own.
    Taken,
    /// That app is gone, and this daemon is still charged to it.
    Refused { app: PathBuf, why: String },
}

/// Starts this process again in place as its own app, if the one it inherited is gone. Returns
/// in the process that will serve. To be called before any thread exists.
pub(crate) fn take(already_started_again: bool) -> OwnApp {
    let Some(app) = responsibility::inherited_from_a_gone_app() else {
        return if already_started_again { OwnApp::Taken } else { OwnApp::Inherited };
    };
    if already_started_again {
        let why = "it started itself again, and macOS still charges it to that app".to_string();
        return OwnApp::Refused { app, why };
    }
    let mut arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    arguments.push(APP_WAS_GONE.into());
    let why = responsibility::start_again_as_own(&arguments).to_string();
    OwnApp::Refused { app, why }
}

/// Says how [`take`] went, once this daemon serves: in the log, and to the person when it leaves
/// panes charged to an app that is gone. Those keep it for as long as they run.
pub(crate) fn say(shared: &Arc<Shared>, own_app: &OwnApp) {
    match own_app {
        OwnApp::Inherited => {}
        OwnApp::Refused { app, why } => log::warn(
            "daemon.own_app.refused",
            fields! {
                "app" => app.display(),
                "error" => why,
                "impact" => "macOS may refuse this daemon's panes external drives and protected \
                             folders without asking, since the app it charges them to is gone",
                "check" => "that Muster is installed where that app was. Failing that, stopping \
                            this daemon and opening Muster again starts one as its own app, and \
                            ends what every pane is running",
            },
        ),
        OwnApp::Taken => {
            let left = panes_of_gone_apps(shared);
            log::info("daemon.own_app.taken", fields! { "panes_left" => left.panes.len() });
            let Some(body) = left.told() else { return };
            if let Err(why) = crate::messages::tell_person_as_muster(shared, &body) {
                log::warn(
                    "daemon.own_app.not_told",
                    fields! {
                        "panes" => left.panes.join(","),
                        "error" => why,
                        "impact" => "no banner says that macOS may refuse these panes external \
                                     drives and protected folders",
                        "check" => "closing and reopening a pane that is refused one",
                    },
                );
            }
        }
    }
}

#[derive(Debug, Default)]
struct Left {
    /// By callsign.
    panes: Vec<String>,
    apps: BTreeSet<PathBuf>,
}

fn panes_of_gone_apps(shared: &Shared) -> Left {
    let shells = shared.lock().pane_shells();
    let mut left = Left::default();
    for (callsign, pid) in shells {
        if let Some(app) = responsibility::app_gone(pid) {
            left.panes.push(callsign);
            left.apps.insert(responsibility::bundle_of(&app).to_path_buf());
        }
    }
    left
}

impl Left {
    fn told(&self) -> Option<String> {
        let first = self.panes.first()?;
        let (panes, they, any) = match self.panes.len() {
            1 => ("1 pane".to_string(), "It was", "it"),
            count => (format!("{count} panes"), "They were", "one of them"),
        };
        let apps: Vec<String> =
            self.apps.iter().map(|app| format!("`{}`", app.display())).collect();
        let (apps, are) = (apps.join(" and "), if self.apps.len() == 1 { "is" } else { "are" });
        Some(format!(
            "**macOS may refuse files to {panes}.** {they} started by {apps}, which {are} no \
             longer there. Programs in {any} may get \"Operation not permitted\" on an external \
             drive or in a protected folder, with no prompt, as if the drive had failed. New \
             panes are not affected.\n\n\
             If that happens, either of these helps:\n\n\
             - Close the pane and reopen it: `muster pane close --pane {first}`, then `muster \
             pane reopen --pane {first}`. This ends what it is running. An agent with a saved \
             session comes back in it.\n\
             - Put the app back where it was, if you moved it. This ends nothing.\n\n\
             Started that way: {}.",
            self.panes.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(panes: &[&str]) -> Left {
        Left {
            panes: panes.iter().map(ToString::to_string).collect(),
            apps: BTreeSet::from([PathBuf::from("/Applications/Old.app")]),
        }
    }

    #[test]
    fn the_person_is_told_which_panes_and_only_when_there_are_some() {
        assert_eq!(left(&[]).told(), None);
        let one = left(&["otter"]).told().unwrap();
        assert!(
            one.starts_with(
                "**macOS may refuse files to 1 pane.** It was started by `/Applications/Old.app`, \
                 which is no longer there."
            ),
            "{one}"
        );
        let two = left(&["otter", "heron"]).told().unwrap();
        assert!(two.starts_with("**macOS may refuse files to 2 panes.** They were"), "{two}");
        assert!(two.ends_with("Started that way: otter, heron."), "{two}");
    }
}
