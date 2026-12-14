//! Starting a daemon Muster manages again, once it has gone.
//!
//! A devenv rebooted and took its daemon with it, and the window went on retrying a socket
//! nothing would ever answer again: its panes stayed stale until Muster was relaunched, which is
//! the only thing that started a daemon (kan a_2cJ6cgiLw). A window attached to a machine is
//! asking to show it, so the start a launch would make is made here too, the moment the daemon
//! stops answering - and the daemon it starts brings its panes back from its saved state, with
//! every agent whose harness reported its session resumed in it.
//!
//! The window starts its own local daemon again. The daemon itself restarts the remote daemons
//! it manages, whether or not a window is open.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use muster_core::composition::DaemonId;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::mirror::Mirror;
use muster_core::mirror::backend::Health;
use muster_core::reconnect;
use muster_daemon_client::launch;

use super::{SESSION, Unattached, start_here};

/// The daemons a thread is starting again, so that a daemon that goes stale on every reconnect
/// it tries is started by one thread at a time - each with the claim of the thread starting it.
static STARTING: Mutex<BTreeMap<DaemonId, u64>> = Mutex::new(BTreeMap::new());

/// Where each claim's number comes from.
static CLAIMS: AtomicU64 = AtomicU64::new(0);

/// One thread's claim on starting a daemon again, given back when it is dropped - by a thread
/// that finished, panicked or never started alike.
///
/// Numbered, because [`forget`] empties the set while a thread from before may still be asleep
/// in its backoff: when that one wakes and lets go, it must not take back a claim a thread
/// started since has made on the same daemon.
struct Claim {
    daemon: DaemonId,
    number: u64,
}

impl Claim {
    /// Claims `daemon`, unless a thread is starting it already.
    fn on(daemon: &DaemonId) -> Option<Claim> {
        let number = CLAIMS.fetch_add(1, Ordering::Relaxed);
        let mut starting = poison::lock(&STARTING, "starting-again");
        if starting.contains_key(daemon) {
            return None;
        }
        starting.insert(daemon.clone(), number);
        Some(Claim { daemon: daemon.clone(), number })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut starting = poison::lock(&STARTING, "starting-again");
        if starting.get(&self.daemon) == Some(&self.number) {
            starting.remove(&self.daemon);
        }
    }
}

/// Forgets which daemons are being started again, for a session starting over. A thread still
/// asleep finds the daemon no longer followed when it wakes, and stops.
pub(super) fn forget() {
    poison::lock(&STARTING, "starting-again").clear();
}

/// `daemon` has stopped answering: starts it again, on a thread of its own, if Muster manages
/// it and nothing is starting it already.
pub(super) fn gone(daemon: &DaemonId) {
    let mirror = {
        let session = poison::lock(&SESSION, "session");
        if session.quitting {
            return;
        }
        let Some(backend) = session.backends.get(daemon) else { return };
        if !backend.start_again {
            return;
        }
        Arc::clone(&backend.mirror)
    };
    let Some(claim) = Claim::on(daemon) else { return };
    let spawned =
        std::thread::Builder::new().name(format!("muster-start-again-{daemon}")).spawn(move || {
            start_again(&claim.daemon, &mirror);
        });
    // A thread that could not be made dropped its claim with the closure that held it.
    if let Err(error) = spawned {
        log::warn(
            "daemon.start_again.unstarted",
            fields! {
                "daemon" => daemon.to_string(),
                "error" => error.to_string(),
                "impact" => "nothing starts this daemon again, so its panes stay unreachable \
                             until something else does or Muster is relaunched",
                "check" => "whether this process has run out of threads",
            },
        );
    }
}

/// Tries to start `daemon` on the reconnect backoff for as long as it is gone and this session
/// still follows it.
fn start_again(daemon: &DaemonId, mirror: &Arc<Mutex<Mirror>>) {
    let mut attempts = reconnect::Attempts::new();
    while still_gone(daemon, mirror) {
        match start_here("this machine's panes stay unreachable until its daemon answers") {
            Ok(here) => {
                here.here().look_at_its_app();
                answered(daemon, mirror, here.reached);
                return;
            }
            Err(problem) => {
                let why = match problem {
                    Unattached::Failed(detail) | Unattached::Lasting(detail) => detail,
                    Unattached::Abandoned | Unattached::Pending => return,
                };
                let retry = attempts.failed();
                if retry.logged {
                    log::warn(
                        "daemon.start_again.failed",
                        fields! {
                            "daemon" => daemon.to_string(),
                            "attempt" => attempts.failures(),
                            "detail" => why,
                            "impact" => "this daemon's panes stay unreachable in the window; \
                                         Muster tries again on the reconnect backoff",
                            "check" => "the detail says which step failed; the daemon's log is \
                                        beside its socket",
                        },
                    );
                }
                std::thread::sleep(std::time::Duration::from_nanos(retry.after));
            }
        }
    }
}

/// Whether this session still follows the daemon with this mirror, and it still does not
/// answer. A reset, a detach or a quit ends the attempts; so does the daemon answering, whoever
/// started it.
fn still_gone(daemon: &DaemonId, mirror: &Arc<Mutex<Mirror>>) -> bool {
    let session = poison::lock(&SESSION, "session");
    !session.quitting
        && session.backends.get(daemon).is_some_and(|backend| Arc::ptr_eq(&backend.mirror, mirror))
        && poison::lock(mirror, "mirror").health() != Health::Connected
}

/// A daemon answers again, started by this attempt or by somebody else - `muster msg` starts
/// one too. Either way the follower is told to dial it now: it may be part-way through a
/// reconnect backoff of half a minute, and the panes would read unreachable for all of it.
fn answered(daemon: &DaemonId, mirror: &Arc<Mutex<Mirror>>, reached: launch::Reached) {
    let started = reached == launch::Reached::Started;
    if started {
        log::info(
            "daemon.started_again",
            fields! {
                "daemon" => daemon.to_string(),
                "impact" => "every process in its panes is new: they come back from its saved \
                             state, and an agent comes back in its session only where its \
                             harness reported one",
            },
        );
    } else {
        log::info("daemon.start_again.adopted", fields! { "daemon" => daemon.to_string() });
    }
    let mut session = poison::lock(&SESSION, "session");
    let Some(backend) =
        session.backends.get_mut(daemon).filter(|backend| Arc::ptr_eq(&backend.mirror, mirror))
    else {
        return;
    };
    // Muster's now, whoever started the one before: `muster window` says so, which is what
    // tells somebody deciding whether to end it that this window made it.
    if started {
        backend.started = true;
    }
    backend.follower.retry_now();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_from_before_a_reset_lets_go_of_nothing_claimed_since() {
        let daemon = DaemonId::new("claimed-across-a-reset");
        let before = Claim::on(&daemon).expect("nothing is starting it");
        assert!(Claim::on(&daemon).is_none(), "two threads may start one daemon");

        forget();
        let since = Claim::on(&daemon).expect("a reset forgets every claim");
        drop(before);
        assert!(Claim::on(&daemon).is_none(), "the old claim let go of the new one");

        drop(since);
        assert!(Claim::on(&daemon).is_some(), "a dropped claim is given back");
    }
}
