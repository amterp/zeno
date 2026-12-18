//! Whether this window is handing its local daemon's panes over, for the installs that reach
//! another machine through that daemon's SSH master.
//!
//! The local daemon owns every SSH master (`machine_links`), so while an older one hands over
//! to this build's, the master an install rides goes away with it. An install is therefore
//! made after any local handoff in flight, and one that fails across a local handoff is made
//! once more on the new daemon's master.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::poison;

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
    /// The runs of this machine's daemon that were to hand over and are staying instead.
    stayed: BTreeSet<u64>,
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

    /// Where local handoffs stand now, for [`LocalHandoffs::ran_since`] to compare with later.
    pub(super) fn seen(&self) -> Seen {
        let state = poison::lock(&self.state, "local handoffs");
        Seen { finished: state.finished, in_flight: state.in_flight > 0 }
    }

    /// Waits, for at most `patience`, until no local handoff is in flight, and says where they
    /// stand then.
    fn settled(&self, patience: Duration) -> Seen {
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
        Seen { finished: state.finished, in_flight: state.in_flight > 0 }
    }

    /// The run `instance` of this machine's daemon was to hand over and is staying.
    pub(super) fn stayed(&self, instance: u64) {
        poison::lock(&self.state, "local handoffs").stayed.insert(instance);
    }

    /// Whether the run `instance` was to hand over and is staying.
    pub(super) fn has_stayed(&self, instance: u64) -> bool {
        poison::lock(&self.state, "local handoffs").stayed.contains(&instance)
    }

    /// How many local handoffs have finished, for [`LocalHandoffs::finished_since`].
    pub(super) fn finished(&self) -> u64 {
        poison::lock(&self.state, "local handoffs").finished
    }

    /// Waits, for at most `patience`, until a local handoff has finished since `finished` were
    /// and none is in flight, and says whether that happened.
    pub(super) fn finished_since(&self, finished: u64, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        let mut state = poison::lock(&self.state, "local handoffs");
        state.waiting += 1;
        while state.finished == finished || state.in_flight > 0 {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else { break };
            state = match self.changed.wait_timeout(state, left) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        state.waiting -= 1;
        state.finished != finished && state.in_flight == 0
    }

    /// Whether a local handoff was in flight at `seen`, is in flight now, or ran in between.
    fn ran_since(&self, seen: Seen) -> bool {
        let state = poison::lock(&self.state, "local handoffs");
        seen.in_flight || state.in_flight > 0 || state.finished != seen.finished
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        poison::lock(&self.state, "local handoffs").waiting
    }
}

/// Where local handoffs stood at one moment: how many had finished, and whether one was in
/// flight.
#[derive(Debug, Clone, Copy)]
pub(super) struct Seen {
    finished: u64,
    in_flight: bool,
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

/// Runs `install` over `master`, obtained when local handoffs stood at `obtained`, once no local
/// handoff is in flight. A master obtained before a local handoff ran is the old daemon's, so
/// `refresh` gives a fresh one first. When the install fails and a local handoff ran meanwhile,
/// waits for that to finish, takes a fresh master and installs once more. A failure with no local
/// handoff in between is not retried: nothing has changed that would make a second try go
/// differently.
///
/// The error is the last install's, or the first one's when no fresh master came.
pub(super) fn install_around<M>(
    handoffs: &LocalHandoffs,
    patience: Duration,
    obtained: Seen,
    master: &M,
    mut install: impl FnMut(&M) -> Result<(), String>,
    mut refresh: impl FnMut() -> Option<M>,
) -> Result<(), String> {
    let before = handoffs.settled(patience);
    let replaced = if handoffs.ran_since(obtained) { refresh() } else { None };
    let Err(first) = install(replaced.as_ref().unwrap_or(master)) else { return Ok(()) };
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
            handoffs.seen(),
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
            handoffs.seen(),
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
    fn a_wait_for_a_local_handoff_ends_when_one_begun_after_it_finishes() {
        let handoffs = LocalHandoffs::new();
        let before = handoffs.finished();
        let handoff = handoffs.begin();
        let waiting = Arc::clone(&handoffs);
        let waited = std::thread::spawn(move || waiting.finished_since(before, PATIENCE));
        while handoffs.waiting() == 0 {
            std::thread::yield_now();
        }
        handoff.finish();
        assert!(waited.join().unwrap(), "the wait ended without the handoff finishing");
    }

    #[test]
    fn a_wait_for_a_local_handoff_that_never_begins_gives_up() {
        let handoffs = LocalHandoffs::new();
        let before = handoffs.finished();
        assert!(!handoffs.finished_since(before, Duration::from_millis(10)));
    }

    #[test]
    fn an_install_is_made_again_only_once() {
        let handoffs = LocalHandoffs::new();
        let mut tries = 0;
        let installed = install_around(
            &handoffs,
            PATIENCE,
            handoffs.seen(),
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
    fn a_master_obtained_before_a_local_handoff_is_replaced_before_the_install() {
        let handoffs = LocalHandoffs::new();
        let obtained = handoffs.seen();
        drop(handoffs.begin());
        let mut tried = Vec::new();
        let installed = install_around(
            &handoffs,
            PATIENCE,
            obtained,
            &"old master",
            |master| {
                tried.push(*master);
                Ok(())
            },
            || Some("new master"),
        );
        assert_eq!(installed, Ok(()));
        assert_eq!(tried, ["new master"]);
    }

    #[test]
    fn an_install_waits_for_a_local_handoff_in_flight_and_takes_a_fresh_master() {
        let handoffs = LocalHandoffs::new();
        let handoff = handoffs.begin();
        let obtained = handoffs.seen();
        let (saw, seen) = mpsc::channel();
        let installing = {
            let handoffs = Arc::clone(&handoffs);
            std::thread::spawn(move || {
                install_around(
                    &handoffs,
                    PATIENCE,
                    obtained,
                    &"old master",
                    |master| {
                        saw.send((*master, handoffs.seen().in_flight)).unwrap();
                        Ok(())
                    },
                    || Some("new master"),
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
        assert_eq!(seen.recv().unwrap(), ("new master", false));
        drop(handoff);
        assert_eq!(handoffs.seen().finished, 1, "a handoff finished twice");
    }
}
