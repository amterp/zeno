//! The copies between machines that a person is shown, and the way to end one.
//!
//! This machine's daemon runs them (`zeno-daemon`'s `copies`) and says how each is going. What a
//! copy is called on screen is decided here.

use std::collections::BTreeSet;
use std::sync::Mutex;

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as daemon_proto;

use crate::ffi;
use crate::proto::{self, Event, Response, event};
use crate::session::machine_links::{self, NotCopied};

/// The copies this process asked for, each of which ends with it.
static ASKED_HERE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether the shell was last told of any copy.
static SHOWN: Mutex<bool> = Mutex::new(false);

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

/// Tells the shell about every running copy, or that there is none if it was told of one.
pub(crate) fn changed(copies: &[daemon_proto::RunningCopy]) {
    let mut shown = poison::lock(&SHOWN, "copies shown");
    if copies.is_empty() && !*shown {
        return;
    }
    *shown = !copies.is_empty();
    let copies = {
        let ours = poison::lock(&ASKED_HERE, "copies asked for here");
        copies.iter().map(|copy| described(copy, ours.contains(&copy.id))).collect()
    };
    ffi::emit(&Event::new(event::Payload::CopiesChanged(proto::CopiesChanged { copies })));
}

pub(crate) fn cancel(asked: proto::CancelCopy) -> Response {
    // Off the shell's main thread, which a daemon that is slow to answer would hold up.
    let spawned = std::thread::Builder::new().name("cancel copy".into()).spawn(move || {
        if let Err(why) = machine_links::cancel_copy(asked.id) {
            log::warn(
                "copy.not_canceled",
                fields! {
                    "why" => why,
                    "impact" => "the copy goes on, and its row stays",
                    "check" => "whether the daemon on this machine answers (`zeno daemons`)",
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
}
