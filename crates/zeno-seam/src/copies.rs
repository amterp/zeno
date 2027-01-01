//! The copies that a person is shown, and the way to end one.
//!
//! This machine's daemon runs those between machines, and an SSH machine's those that stay within
//! it (`zeno-daemon`'s `copies`). Each says how its own are going. What a copy is called on screen
//! is decided here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as daemon_proto;

use crate::ffi;
use crate::proto::{self, Event, Response, event};
use crate::session;
use crate::session::machine_links::{self, NotCopied};

/// The copies this process asked for, each of which ends with it.
static ASKED_HERE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The copies the shell was last told of, by the daemon that runs them.
static SHOWN: Mutex<Shown> = Mutex::new(Shown(BTreeMap::new()));

struct Shown(BTreeMap<DaemonId, Vec<daemon_proto::RunningCopy>>);

/// Runs a copy to its end. `started` is handed the connection it lasts as long as.
pub(crate) fn run(
    asked: daemon_proto::RunCopy,
    started: impl FnOnce(std::os::unix::net::UnixStream),
) -> Result<Vec<String>, NotCopied> {
    let id = asked.id.clone();
    poison::lock(&ASKED_HERE, "copies asked for here").insert(id.clone());
    let copied = machine_links::run_copy(asked, started);
    poison::lock(&ASKED_HERE, "copies asked for here").remove(&id);
    copied
}

/// Takes in every copy that `daemon` is running now, and tells the shell if there is news.
pub(crate) fn changed(daemon: &DaemonId, is_remote: bool, copies: Vec<daemon_proto::RunningCopy>) {
    let mut shown = poison::lock(&SHOWN, "copies shown");
    if !shown.take(daemon, is_remote, copies) {
        return;
    }
    let copies = {
        let ours = poison::lock(&ASKED_HERE, "copies asked for here");
        let running = shown.0.values().flatten();
        running.map(|copy| described(copy, ours.contains(&copy.id))).collect()
    };
    ffi::emit(&Event::new(event::Payload::CopiesChanged(proto::CopiesChanged { copies })));
}

/// Forgets the copies of a machine that this app is no longer attached to. They go on there.
pub(crate) fn detached(daemon: &DaemonId) {
    changed(daemon, true, Vec::new());
}

impl Shown {
    /// Whether there is anything to tell.
    fn take(
        &mut self,
        daemon: &DaemonId,
        is_remote: bool,
        mut copies: Vec<daemon_proto::RunningCopy>,
    ) -> bool {
        if copies.is_empty() {
            return self.0.remove(daemon).is_some();
        }
        for copy in &mut copies {
            // A daemon names its own machine with nothing.
            if is_remote && copy.from_machine.is_empty() && copy.to_machine.is_empty() {
                copy.to_machine = daemon.to_string();
            }
        }
        self.0.insert(daemon.clone(), copies);
        true
    }

    /// The daemon that runs the copy, as far as this process was told.
    fn runs(&self, id: &str) -> Option<&DaemonId> {
        let mut daemons = self.0.iter();
        daemons
            .find(|(_, copies)| copies.iter().any(|copy| copy.id == id))
            .map(|(daemon, _)| daemon)
    }
}

pub(crate) fn cancel(asked: proto::CancelCopy) -> Response {
    // Off the shell's main thread, which a daemon that is slow to answer would hold up.
    let spawned = std::thread::Builder::new().name("cancel copy".into()).spawn(move || {
        let runs = poison::lock(&SHOWN, "copies shown").runs(&asked.id).cloned();
        let canceled = match runs.filter(session::is_remote) {
            Some(machine) => session::cancel_copy_on(&machine, asked.id),
            None => machine_links::cancel_copy(asked.id),
        };
        if let Err(why) = canceled {
            log::warn(
                "copy.not_canceled",
                fields! {
                    "why" => why,
                    "impact" => "the copy goes on, and its row stays",
                    "check" => "whether the daemon that runs it answers (`zeno daemons`)",
                },
            );
        }
    });
    match spawned {
        Ok(_) => Response::ok(),
        Err(error) => Response::failure(format!("could not cancel the copy: {error}")),
    }
}

fn described(copy: &daemon_proto::RunningCopy, ends_with_app: bool) -> proto::RunningCopy {
    let others = copy.source_count.saturating_sub(1);
    let title = if others == 0 { copy.name.clone() } else { format!("{} +{others}", copy.name) };
    let machine = if copy.to_machine.is_empty() { &copy.from_machine } else { &copy.to_machine };
    // Names travel too, so more can move than the files hold.
    #[expect(clippy::cast_precision_loss, reason = "a fraction for a progress bar")]
    let progress = (copy.total_bytes > 0)
        .then(|| (copy.moved_bytes as f64 / copy.total_bytes as f64).min(1.0));
    proto::RunningCopy {
        id: copy.id.clone(),
        title,
        machine: machine.clone(),
        progress,
        stalled: copy.stalled,
        ends_with_app,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_named_by_its_first_file_and_the_machine_at_its_far_end() {
        let copy = daemon_proto::RunningCopy {
            name: "shot.png".into(),
            source_count: 1,
            to_machine: "devenv".into(),
            moved_bytes: 1,
            total_bytes: 4,
            ..daemon_proto::RunningCopy::default()
        };
        let shown = described(&copy, true);
        assert_eq!((shown.title.as_str(), shown.machine.as_str()), ("shot.png", "devenv"));
        assert_eq!((shown.progress, shown.ends_with_app), (Some(0.25), true));

        let back = daemon_proto::RunningCopy {
            source_count: 3,
            from_machine: "devenv".into(),
            to_machine: String::new(),
            moved_bytes: 5,
            ..copy.clone()
        };
        let shown = described(&back, false);
        assert_eq!((shown.title.as_str(), shown.machine.as_str()), ("shot.png +2", "devenv"));
        assert_eq!(shown.progress, Some(1.0));

        let unmeasured = daemon_proto::RunningCopy { total_bytes: 0, ..copy };
        assert_eq!(described(&unmeasured, false).progress, None);
    }

    #[test]
    fn copies_of_every_daemon_are_shown_together_and_each_is_canceled_where_it_runs() {
        let copy = |id: &str, to: &str| daemon_proto::RunningCopy {
            id: id.into(),
            to_machine: to.into(),
            ..daemon_proto::RunningCopy::default()
        };
        let (here, devenv) = (DaemonId::new("local"), DaemonId::new("devenv"));
        let mut shown = Shown(BTreeMap::new());
        assert!(!shown.take(&here, false, Vec::new()), "nothing was shown and nothing is");
        assert!(shown.take(&here, false, vec![copy("up", "devenv"), copy("within", "")]));
        assert!(shown.take(&devenv, true, vec![copy("far", "")]));

        let rows = |shown: &Shown| {
            let copies = shown.0.values().flatten();
            let mut rows: Vec<_> =
                copies.map(|copy| (copy.id.clone(), described(copy, false).machine)).collect();
            rows.sort();
            rows
        };
        let row = |id: &str, machine: &str| (id.to_string(), machine.to_string());
        assert_eq!(rows(&shown), [row("far", "devenv"), row("up", "devenv"), row("within", "")]);
        assert_eq!(shown.runs("far"), Some(&devenv));
        assert_eq!(shown.runs("up"), Some(&here));
        assert_eq!(shown.runs("ended"), None);

        assert!(shown.take(&here, false, Vec::new()));
        assert_eq!(rows(&shown), [row("far", "devenv")], "each daemon clears only its own");
    }
}
