//! Serving as Zeno, to macOS, rather than as the helper or an older app.
//!
//! macOS charges a pane's permission requests to the app its daemon is charged to, and two daemons
//! are charged to the wrong one. The helper application a bundle's daemon is started from is judged
//! apart from Zeno for some permissions, so a person would have to grant those to a daemon they
//! have never heard of. And a daemon taking over inherits the app of the one before it, by then an
//! old copy an update has moved or deleted, which what was granted to Zeno may not reach
//! (`docs/observations/macos-27.2.1.md`).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_client::responsibility;

use crate::clock;
use crate::session::Shared;

/// How long the second daemon may take to say its version. Whoever starts a daemon waits a minute,
/// and the helper needs some of that for macOS's check of its own file, and to serve or to say that
/// this one did not answer.
const MAIN_ANSWERS_WITHIN: Duration = Duration::from_secs(40);

/// The app a daemon was charged to, as it was when that daemon started itself again. The new run is
/// told by an argument, which also keeps it from starting itself twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Before {
    There,
    Gone,
}

impl Before {
    pub(crate) fn said_by(argument: &str) -> Option<Before> {
        [Before::There, Before::Gone].into_iter().find(|before| before.argument() == argument)
    }

    fn argument(self) -> &'static str {
        match self {
            Before::There => "--as-own-app",
            Before::Gone => "--app-was-gone",
        }
    }
}

#[derive(Debug)]
pub(crate) enum OwnApp {
    /// This daemon is in no app, or was its own from the start.
    AsStarted,
    Taken(Before),
    /// This daemon is still charged to the app it was started as or inherited, which macOS may not
    /// say.
    Refused {
        app: Option<PathBuf>,
        why: String,
    },
}

/// Starts this process again in place as its own app, which in a bundle is the bundle's. Returns in
/// the process that will serve. To be called before any thread exists.
///
/// A daemon `taking_over` does so even when the app it inherited has this one's path: macOS judges
/// the file that was there when the first daemon started, and does not say where an update has put
/// it.
pub(crate) fn take(started_again: Option<Before>, taking_over: bool) -> OwnApp {
    let Some(own) = responsibility::own_app() else { return OwnApp::AsStarted };
    let app = responsibility::charged_to(std::process::id());
    let already = app.as_ref().is_some_and(|app| {
        own == *app
            || std::fs::canonicalize(&own)
                .is_ok_and(|own| std::fs::canonicalize(app).is_ok_and(|app| app == own))
    });
    if let Some(before) = started_again {
        if already || app.is_none() {
            return OwnApp::Taken(before);
        }
        let why = "it started itself again, and macOS still charges it to that app".to_string();
        return OwnApp::Refused { app, why };
    }
    if already && !taking_over {
        return OwnApp::AsStarted;
    }
    // A daemon taking over was asked its version already. Nobody asked a cold start's, and serving
    // as the helper is better than ending with no daemon at all.
    if !taking_over && let Err(why) = check_main(&version()) {
        return OwnApp::Refused { app, why };
    }
    let gone = responsibility::app_gone(std::process::id()).is_some();
    let before = if gone { Before::Gone } else { Before::There };
    let mut arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    arguments.push(before.argument().into());
    let why = responsibility::become_own_app(&own, &arguments).to_string();
    OwnApp::Refused { app, why }
}

/// What this daemon answers `--version` with.
pub(crate) fn version() -> String {
    format!("zeno-daemon {} ({})", env!("CARGO_PKG_VERSION"), zeno_daemon_proto::install::INSTALL)
}

/// Runs the executable a helper becomes with `--version` too, and says why it does not give this
/// daemon's own answer, `said`. `Ok` for a daemon that becomes no other.
///
/// Whoever is about to start a daemon asks its version first and waits a minute for it, because
/// macOS checks a file the first time it runs, which has taken 15 s. A handoff's own steps wait
/// ten, so the file a successor becomes has to be checked by then as well.
pub(crate) fn check_main(said: &str) -> Result<(), String> {
    let main = std::env::current_exe().ok().and_then(|own| responsibility::main_of(&own));
    let Some(main) = main.filter(|main| main.is_file()) else { return Ok(()) };
    let why = match version_of(&main, MAIN_ANSWERS_WITHIN) {
        Ok(answer) if answer == said => return Ok(()),
        Ok(answer) => format!("it is {answer:?}, and this daemon is {said:?}"),
        Err(why) => why,
    };
    Err(format!(
        "{} is not the daemon this one is to become: {why}. The app was damaged or half replaced. \
         Install Zeno again.",
        main.display()
    ))
}

fn version_of(program: &Path, patience: Duration) -> Result<String, String> {
    let started = clock::machine_now();
    let (ours, theirs) = UnixStream::pair().map_err(|error| error.to_string())?;
    // So that a program it left running, still holding the other end, is not waited for either.
    ours.set_nonblocking(true).map_err(|error| error.to_string())?;
    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(theirs))
        // Whoever started this daemon takes words on its stderr, and no answer yet, for a daemon
        // that gave up.
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < patience => {
                std::thread::sleep(Duration::from_millis(5));
            }
            stalled => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match stalled {
                    Err(error) => format!("could not wait for its --version: {error}"),
                    Ok(_) => format!("--version did not end within {patience:?}"),
                });
            }
        }
    };
    if !status.success() {
        return Err(format!("--version ended with {status}"));
    }
    let mut said = Vec::new();
    match ours.take(4096).read_to_end(&mut said) {
        Err(error) if error.kind() != ErrorKind::WouldBlock => {
            Err(format!("could not read its --version: {error}"))
        }
        _ => Ok(String::from_utf8_lossy(&said).trim().to_string()),
    }
}

/// Says how [`take`] went, once this daemon serves: in the log, and to the person when the app it
/// inherited was gone and it leaves panes charged to one that is. Those keep it for as long as
/// they run. Only then, since the daemons after it inherit an app that is there and find the same
/// panes.
pub(crate) fn say(shared: &Arc<Shared>, own_app: &OwnApp) {
    match own_app {
        OwnApp::AsStarted => {}
        OwnApp::Refused { app, why } => {
            let (impact, check) = refused(app.as_deref());
            log::warn(
                "daemon.own_app.refused",
                fields! {
                    "app" => app.as_ref().map(|app| app.display().to_string()).unwrap_or_default(),
                    "error" => why,
                    "impact" => impact,
                    "check" => check,
                },
            );
        }
        OwnApp::Taken(before) => {
            let left = panes_of_gone_apps(shared);
            log::info("daemon.own_app.taken", fields! { "panes_left" => left.panes.len() });
            if *before == Before::There {
                return;
            }
            let Some(body) = left.told() else { return };
            if let Err(why) = crate::messages::tell_person_as_zeno(shared, &body) {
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

/// What it means for this daemon's panes that macOS still charges them to `app`, and what to check.
fn refused(app: Option<&Path>) -> (&'static str, &'static str) {
    match app {
        Some(app) if responsibility::main_of(app).is_some() => (
            "macOS judges this daemon's panes as Zeno Daemon for Accessibility and Input \
             Monitoring, so those granted to Zeno do not reach them",
            "whether Zeno Daemon is turned on for them in System Settings",
        ),
        Some(_) => (
            "macOS judges this daemon's panes by that app, which may be an older copy of Zeno. \
             What was granted to Zeno reaches them while that copy is kept, and may not after",
            "that the copy is still there, under a name ending in .app",
        ),
        None => (
            "macOS did not say which app it judges this daemon's panes by, so what was granted to \
             Zeno may not reach them",
            "whether a program in a new pane is refused a permission Zeno has",
        ),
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
             - Close the pane and reopen it: `zeno pane close --pane {first}`, then `zeno \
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
    #[cfg(target_os = "macos")]
    fn a_second_daemon_that_never_answers_is_ended_and_not_waited_for() {
        let started = clock::machine_now();
        let patience = Duration::from_millis(50);
        // `yes --version` prints without end, so it neither exits nor closes its output.
        let why = version_of(Path::new("/usr/bin/yes"), patience).unwrap_err();
        assert_eq!(why, "--version did not end within 50ms");
        assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    }

    #[test]
    fn a_refusal_names_zeno_daemon_only_when_the_panes_are_judged_as_it() {
        let helper = "/A/Zeno.app/Contents/Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon";
        let main = "/Old/Zeno.app/Contents/MacOS/zeno-daemon-main";
        assert!(refused(Some(Path::new(helper))).1.contains("Zeno Daemon"));
        for app in [Some(Path::new(main)), None] {
            let (impact, check) = refused(app);
            assert!(!format!("{impact}{check}").contains("Zeno Daemon"), "{app:?}");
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
