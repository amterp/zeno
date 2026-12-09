//! Whether this window is handing its local daemon's panes over, for the installs that reach
//! another machine through that daemon's SSH master.
//!
//! The local daemon owns every SSH master (`machine_links`), so while an older one hands over
//! to this build's, the master an install rides goes away with it. An install is therefore
//! made after any local handoff in flight, and one that fails across a local handoff is made
//! once more on the new daemon's master.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use muster_core::diagnostics::poison;

pub(super) static LOCAL_HANDOFFS: LazyLock<Arc<LocalHandoffs>> = LazyLock::new(LocalHandoffs::new);

#[derive(Debug, Default)]
pub(super) struct LocalHandoffs {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    in_flight: usize,
    /// How many local handoffs have finished, so that a caller can tell whether one ran since
    /// it last looked.
    finished: u64,
    /// How many callers are waiting for the handoffs in flight, so that a test can tell when
    /// one has started to wait.
    waiting: usize,
}

impl LocalHandoffs {
    pub(super) fn new() -> Arc<LocalHandoffs> {
        Arc::new(LocalHandoffs::default())
    }

    /// Marks a local handoff in flight until the returned value finishes or drops.
    pub(super) fn begin(self: &Arc<Self>) -> LocalHandoff {
        poison::lock(&self.state, "local handoffs").in_flight += 1;
        LocalHandoff { handoffs: Arc::clone(self), finished: AtomicBool::new(false) }
    }

    /// Waits, for at most `patience`, until no local handoff is in flight, and says how many
    /// have finished, for `ran_since`.
    fn settled(&self, patience: Duration) -> u64 {
        let deadline = Instant::now() + patience;
        let mut state = poison::lock(&self.state, "local handoffs");
        state.waiting += 1;
        while state.in_flight > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else { break };
            state = match self.changed.wait_timeout(state, left) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        state.waiting -= 1;
        state.finished
    }

    fn ran_since(&self, finished: u64) -> bool {
        let state = poison::lock(&self.state, "local handoffs");
        state.in_flight > 0 || state.finished != finished
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        poison::lock(&self.state, "local handoffs").waiting
    }
}

/// A local handoff in flight. It finishes when it is told to or dropped, whichever is first,
/// so a handoff abandoned on any path does not hold installs back.
#[derive(Debug)]
pub(super) struct LocalHandoff {
    handoffs: Arc<LocalHandoffs>,
    finished: AtomicBool,
}

impl LocalHandoff {
    pub(super) fn finish(&self) {
        if self.finished.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut state = poison::lock(&self.handoffs.state, "local handoffs");
        state.in_flight -= 1;
        state.finished += 1;
        drop(state);
        self.handoffs.changed.notify_all();
    }
}

impl Drop for LocalHandoff {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Runs `install` over `master` once no local handoff is in flight. When it fails and a local
/// handoff ran meanwhile, waits for that to finish, takes a fresh master from `refresh` and
/// installs once more. A failure with no local handoff in between is not retried: nothing has
/// changed that would make a second try go differently.
///
/// The error is the last install's, or the first one's when no fresh master came.
pub(super) fn install_around<M>(
    handoffs: &LocalHandoffs,
    patience: Duration,
    master: &M,
    mut install: impl FnMut(&M) -> Result<(), String>,
    refresh: impl FnOnce() -> Option<M>,
) -> Result<(), String> {
    let before = handoffs.settled(patience);
    let Err(first) = install(master) else { return Ok(()) };
    if !handoffs.ran_since(before) {
        return Err(first);
    }
    handoffs.settled(patience);
    let Some(fresh) = refresh() else { return Err(first) };
    install(&fresh)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(30);

    #[test]
    fn an_install_that_failed_across_a_local_handoff_is_made_again_on_a_fresh_master() {
        let handoffs = LocalHandoffs::new();
        let mut tried = Vec::new();
        let installed = install_around(
            &handoffs,
            PATIENCE,
            &"old master",
            |master| {
                tried.push(*master);
                if *master == "old master" {
                    drop(handoffs.begin());
                    return Err("the master went away".to_string());
                }
                Ok(())
            },
            || Some("new master"),
        );
        assert_eq!(installed, Ok(()));
        assert_eq!(tried, ["old master", "new master"]);
    }

    #[test]
    fn an_install_that_failed_with_no_local_handoff_is_not_made_again() {
        let handoffs = LocalHandoffs::new();
        let mut tries = 0;
        let mut refreshed = false;
        let installed = install_around(
            &handoffs,
            PATIENCE,
            &(),
            |()| {
                tries += 1;
                Err("the disk is full".to_string())
            },
            || {
                refreshed = true;
                Some(())
            },
        );
        assert_eq!(installed, Err("the disk is full".to_string()));
        assert_eq!(tries, 1);
        assert!(!refreshed, "a master was refreshed though no local handoff ran");
    }

    #[test]
    fn an_install_is_made_again_only_once() {
        let handoffs = LocalHandoffs::new();
        let mut tries = 0;
        let installed = install_around(
            &handoffs,
            PATIENCE,
            &(),
            |()| {
                tries += 1;
                drop(handoffs.begin());
                Err(format!("try {tries} failed"))
            },
            || Some(()),
        );
        assert_eq!(installed, Err("try 2 failed".to_string()));
        assert_eq!(tries, 2);
    }

    #[test]
    fn an_install_waits_for_a_local_handoff_in_flight() {
        let handoffs = LocalHandoffs::new();
        let handoff = handoffs.begin();
        let (saw, seen) = mpsc::channel();
        let installing = {
            let handoffs = Arc::clone(&handoffs);
            std::thread::spawn(move || {
                install_around(
                    &handoffs,
                    PATIENCE,
                    &(),
                    |()| {
                        saw.send(handoffs.ran_since(1)).unwrap();
                        Ok(())
                    },
                    || None,
                )
            })
        };
        while handoffs.waiting() == 0 {
            assert!(
                seen.try_recv().is_err(),
                "the install ran while a local handoff was in flight"
            );
            std::thread::yield_now();
        }
        handoff.finish();
        assert_eq!(installing.join().unwrap(), Ok(()));
        assert!(!seen.recv().unwrap(), "the install saw a local handoff in flight");
        drop(handoff);
        assert_eq!(handoffs.settled(Duration::ZERO), 1, "a handoff finished twice");
    }
}
